//! Executes the generated cache-device scripts against fake guest utilities.
//!
//! The scripts decide what to format and mount, so text assertions are not
//! enough: this suite runs them under a restricted `PATH` where `lsblk`,
//! `findmnt`, `blkid`, `udevadm`, `sudo`, `mount`, `umount`, `chown`, `mkdir`,
//! `mkfs.ext4`, `sync` and `sleep` are fakes that log every call. The log is
//! the evidence that a refusal never ran a destructive command.

#![cfg(unix)]

#[path = "cache_device_support/cases.rs"]
mod cases;
#[path = "cache_device_support/guest.rs"]
mod guest;
#[path = "cache_device_support/sandbox.rs"]
mod sandbox;
#[path = "cache_device_support/shell.rs"]
mod shell;
#[path = "cache_device_support/unmount_cases.rs"]
mod unmount_cases;

use anyhow::{Result, ensure};
use cases::{FORMAT_CASES, FormatCase, MOUNT_CASES};
use guest::{
    Guest,
    RecordType,
    StateFile,
    VOLUME_ID,
    format_case,
    mount_case,
    serial_line,
    serial_record,
};
use rstest::rstest;

/// Applies one format case's state to a fresh guest.
fn apply_format_state(guest: &Guest, case: &FormatCase) -> Result<()> {
    for &(name, raw) in case.state {
        let value = raw.trim_end();
        match name {
            "scsi" => match value {
                "duplicate" => {
                    let duplicate = format!(
                        "{}{}",
                        serial_line("sdb", VOLUME_ID),
                        serial_line("sdc", VOLUME_ID)
                    );
                    guest.set(StateFile::Scsi(&duplicate))?;
                }
                "root-disk" => guest.set(StateFile::Scsi(&serial_line("sda", VOLUME_ID)))?,
                "root-partition" => {
                    guest.set(StateFile::Scsi(&serial_line("sda1", VOLUME_ID)))?;
                }
                "partition-record" => {
                    guest.set(StateFile::Scsi(&serial_record(
                        "sdb",
                        VOLUME_ID,
                        RecordType::Part,
                    )))?;
                }
                other => guest.set(StateFile::Scsi(other))?,
            },
            _ => match StateFile::from_case(name, value) {
                Some(state) => guest.set(state)?,
                None => return Err(anyhow::anyhow!("unknown state file: {name}")),
            },
        }
    }
    Ok(())
}

#[rstest]
fn format_refuses_unsafe_devices(
    #[values(
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20
    )]
    index: usize,
) -> Result<()> {
    let case = FORMAT_CASES
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("format case {index} is out of range"))?;
    let guest = Guest::new()?;
    apply_format_state(&guest, case)?;
    ensure!(
        format_case(&guest)? == case.status,
        "case {index} expected {}",
        case.status
    );
    let log = guest.log()?;
    ensure!(
        log.contains("mkfs.ext4") == case.formats,
        "case {index} formatting mismatch: {log}"
    );
    if case.formats {
        ensure!(
            log.contains("mkfs.ext4 -F -L mriya-cache /dev/sdb"),
            "{log}"
        );
    }
    Ok(())
}

#[rstest]
fn mount_refuses_unsafe_sources(
    #[values(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10)] index: usize,
) -> Result<()> {
    let case = MOUNT_CASES
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("mount case {index} is out of range"))?;
    let guest = Guest::new()?;
    apply_format_state(
        &guest,
        &FormatCase {
            state: case.state,
            status: "",
            formats: false,
        },
    )?;
    let observed = mount_case(&guest)?;
    ensure!(
        observed == case.status,
        "case {index} expected {} but observed {observed}",
        case.status
    );
    let log = guest.log()?;
    ensure!(
        log.contains("mount -o defaults") == case.mounts,
        "case {index} mount mismatch: {log}"
    );
    if case.mounts {
        ensure!(log.contains("mount -o defaults /dev/sdb /mriya"), "{log}");
    }
    if case.status == "verified" {
        ensure!(log.contains("chown ubuntu /mriya"), "{log}");
    }
    Ok(())
}

#[test]
fn mount_refuses_when_ownership_fails() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::SignatureType("ext4"))?;
    guest.set(StateFile::ChownExit("1"))?;
    ensure!(mount_case(&guest)? == "ownership-failed");
    ensure!(guest.log()?.contains("chown"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn mount_refuses_the_root_disk_without_mounting() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::Scsi(&serial_line("sda", VOLUME_ID)))?;
    guest.set(StateFile::SignatureType("ext4"))?;
    ensure!(mount_case(&guest)? == "root-disk");
    let log = guest.log()?;
    ensure!(!log.contains("mount -o defaults"), "{log}");
    ensure!(!log.contains("chown"), "{log}");
    Ok(())
}

#[test]
fn mount_refuses_a_root_chain_deeper_than_the_walk_limit() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::SignatureType("ext4"))?;
    // The root resolves to `sda`; the parent queries form a cycle, so the
    // walk never reaches the candidate and never finishes.
    guest.set(StateFile::PknameSda("vg-root"))?;
    guest.set(StateFile::PknameVgRoot("dm-0"))?;
    guest.set(StateFile::PknameDm0("sda1"))?;
    guest.set(StateFile::PknameSda1("sda"))?;
    ensure!(mount_case(&guest)? == "root-unknown");
    ensure!(
        !guest.log()?.contains("mount -o defaults"),
        "{}",
        guest.log()?
    );
    Ok(())
}

#[rstest]
#[case::format("format", format_case as fn(&Guest) -> Result<String>)]
#[case::mount("mount", mount_case as fn(&Guest) -> Result<String>)]
fn a_layered_root_source_is_refused(
    #[case] label: &str,
    #[case] run: fn(&Guest) -> Result<String>,
) -> Result<()> {
    // A layered source can report one parent while other backing devices are
    // omitted, so the source itself must be a disk or partition.
    let guest = Guest::new()?;
    guest.set(StateFile::TypeRootSource("raid1"))?;
    guest.set(StateFile::PknameSda1("sda"))?;
    ensure!(run(&guest)? == "root-unknown", "{label}");
    let log = guest.log()?;
    ensure!(!log.contains("mkfs.ext4"), "{label}: {log}");
    ensure!(!log.contains("mount -o defaults"), "{label}: {log}");
    Ok(())
}

#[rstest]
#[case::layered_parent("sdc", "layered device with a parent")]
#[case::missing_parent("", "device with no parent")]
fn mount_refuses_an_untraceable_root_chain(
    #[case] parent: &str,
    #[case] label: &str,
) -> Result<()> {
    // A RAID device can report a parent while still hiding other backing
    // devices, and it can report no parent while other devices back the root
    // filesystem. Neither shape is a trustworthy end or link in the chain.
    let guest = Guest::new()?;
    guest.set(StateFile::PknameSda(parent))?;
    guest.set(StateFile::TypeSda("raid1"))?;
    ensure!(
        mount_case(&guest)? == "root-unknown",
        "{label} should be refused"
    );
    ensure!(
        !guest.log()?.contains("mount -o defaults"),
        "{label}: {}",
        guest.log()?
    );
    Ok(())
}

#[test]
fn a_terminated_probe_is_refused() -> Result<()> {
    // A signal death or wrapper failure is not a clean negative: only a
    // completed probe may be interpreted.
    let completed = Guest::new()?;
    completed.set(StateFile::SignatureType("code=2\n"))?;
    ensure!(mount_case(&completed)? == "not-ext4");
    let terminated = Guest::new()?;
    terminated.set(StateFile::SignatureType("code=143\n"))?;
    ensure!(mount_case(&terminated)? == "probe-failed");
    ensure!(
        !terminated.log()?.contains("mount -o defaults"),
        "{}",
        terminated.log()?
    );
    Ok(())
}

#[test]
fn a_terminated_partition_table_probe_is_refused() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::SignatureType("ext4"))?;
    guest.set(StateFile::SignaturePartitionTable("code=143"))?;
    ensure!(mount_case(&guest)? == "probe-failed");
    ensure!(
        !guest.log()?.contains("mount -o defaults"),
        "{}",
        guest.log()?
    );
    Ok(())
}

#[test]
fn a_mount_path_containing_a_field_cannot_rewrite_the_device() -> Result<()> {
    // The path travels on its own line, so a path that contains `DEVICE=...`
    // must not split into fields that overwrite the reported device.
    let guest = Guest::new()?;
    guest.set(StateFile::SignatureType("ext4"))?;
    let path = "/srv/build DEVICE=cache";
    let script = mriya::cache_device::mount_script(VOLUME_ID, path, "ubuntu");
    let (stdout, code) = guest.run(&script)?;
    ensure!(code == Some(0), "script exited {code:?}: {stdout}");
    let report = mriya::cache_device::parse_report(&stdout)
        .map_err(|error| anyhow::anyhow!("{error}: {stdout}"))?;
    ensure!(report.status().as_str() == "verified", "{stdout}");
    ensure!(report.device() == Some("/dev/sdb"), "{stdout}");
    ensure!(report.path() == Some(path), "{stdout}");
    Ok(())
}

#[rstest]
#[case::carriage_return("/srv/build\r")]
#[case::newline("/srv/build\nline")]
#[case::backslash("/srv/build\\cache")]
fn the_reported_mount_path_survives_control_characters(#[case] path: &str) -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::SignatureType("ext4"))?;
    let script = mriya::cache_device::mount_script(VOLUME_ID, path, "ubuntu");
    let (stdout, code) = guest.run(&script)?;
    ensure!(code == Some(0), "script exited {code:?}: {stdout}");
    let report = mriya::cache_device::parse_report(&stdout)
        .map_err(|error| anyhow::anyhow!("{error}: {stdout}"))?;
    ensure!(report.status().as_str() == "verified", "{stdout}");
    ensure!(
        report.path() == Some(path),
        "the reported path must round-trip: {stdout:?}"
    );
    Ok(())
}

#[test]
fn the_root_guard_queries_only_the_device_itself() -> Result<()> {
    // Without `--nodeps`, `lsblk` prints one row per child partition for a
    // whole-disk source, which the line-count guard refuses as unknown.
    let guest = Guest::new()?;
    guest.set(StateFile::RootSource("/dev/sda"))?;
    guest.set(StateFile::PknameSda(""))?;
    ensure!(format_case(&guest)? == "formatted");
    let log = guest.log()?;
    let pkname_lines: Vec<&str> = log
        .lines()
        .filter(|line| line.starts_with("lsblk ") && line.contains("PKNAME"))
        .collect();
    ensure!(
        pkname_lines.first() == Some(&"lsblk --nodeps -no PKNAME /dev/sda"),
        "the first root query must be restricted to the device itself: {log}"
    );
    Ok(())
}
