//! Unmount-script cases for the cache-device shell suite.
//!
//! These cases verify that the unmount script refuses to detach a volume whose
//! mount state cannot be established, and that it flushes before unmounting.

use anyhow::{Result, ensure};
use mriya::cache_device::{parse_report, unmount_script};
use rstest::rstest;

use super::guest::{Guest, MOUNT_PATH, StateFile, VOLUME_ID, status_of};

/// Runs the unmount script and returns the status it reported.
fn unmount_status(guest: &Guest) -> Result<String> {
    status_of(&unmount_script(VOLUME_ID, MOUNT_PATH), guest)
}

#[rstest]
#[case::flushed("0", "unmounted")]
#[case::flush_failed("1", "unmount-failed")]
fn unmount_reports_flush_and_command_outcomes(
    #[case] sync_exit: &str,
    #[case] expected: &str,
) -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::MountSource("/dev/sdb"))?;
    guest.set(StateFile::SyncExit(sync_exit))?;
    ensure!(
        unmount_status(&guest)? == expected,
        "sync exit {sync_exit} should report {expected}"
    );
    let log = guest.log()?;
    let sync_at = log
        .find("sync -f /mriya")
        .ok_or_else(|| anyhow::anyhow!("sync -f should be logged: {log}"))?;
    let umount_at = log
        .find("umount /mriya")
        .ok_or_else(|| anyhow::anyhow!("umount should be logged: {log}"))?;
    ensure!(
        sync_at < umount_at,
        "the cache must be flushed before it is unmounted: {log}"
    );
    Ok(())
}

#[test]
fn unmount_refuses_a_foreign_source() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::MountSource("/dev/sdc"))?;
    ensure!(status_of(&unmount_script(VOLUME_ID, MOUNT_PATH), &guest)? == "wrong-source");
    ensure!(!guest.log()?.contains("umount"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn unmount_refuses_a_missing_serial() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::Scsi(""))?;
    guest.set(StateFile::MountSource("/dev/sdb"))?;
    ensure!(status_of(&unmount_script(VOLUME_ID, MOUNT_PATH), &guest)? == "not-found");
    ensure!(!guest.log()?.contains("umount"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn unmount_reports_an_unresolvable_mount_as_a_failed_query() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::FindmntExit("4"))?;
    // A failing query must not be read as "nothing mounted": teardown would
    // then detach the volume under a live filesystem.
    ensure!(status_of(&unmount_script(VOLUME_ID, MOUNT_PATH), &guest)? == "query-failed");
    ensure!(!guest.log()?.contains("umount"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn unmount_reports_a_path_that_stays_mounted_without_a_source() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::MountpointExit("0"))?;
    ensure!(status_of(&unmount_script(VOLUME_ID, MOUNT_PATH), &guest)? == "query-failed");
    ensure!(!guest.log()?.contains("umount"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn unmount_reports_an_absent_path_as_unmounted() -> Result<()> {
    let guest = Guest::new()?;
    // `mountpoint` reports 1 for a missing path; the root probe confirms the
    // path is genuinely absent rather than unreadable.
    guest.set(StateFile::MountpointExit("1"))?;
    ensure!(unmount_status(&guest)? == "unmounted");
    ensure!(!guest.log()?.contains("umount"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn unmount_refuses_a_failed_absence_probe() -> Result<()> {
    let guest = Guest::new()?;
    // `mountpoint` reports 1 for an unreadable path as well as an absent one.
    // A probe error must not be read as "nothing mounted": the volume would be
    // detached under a live filesystem.
    guest.set(StateFile::MountpointExit("1"))?;
    guest.set(StateFile::StatError(
        "stat: cannot statx '/mriya': Permission denied",
    ))?;
    ensure!(unmount_status(&guest)? == "query-failed");
    ensure!(!guest.log()?.contains("umount"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn unmount_refuses_a_silent_absence_probe_failure() -> Result<()> {
    let guest = Guest::new()?;
    // A status without the explicit missing-path diagnostic cannot confirm
    // absence: it could be a permission or lookup failure.
    guest.set(StateFile::MountpointExit("1"))?;
    guest.set(StateFile::StatExit("1"))?;
    ensure!(unmount_status(&guest)? == "query-failed");
    ensure!(!guest.log()?.contains("umount"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn unmount_refuses_a_symlink_loop_diagnostic() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::MountpointExit("1"))?;
    guest.set(StateFile::StatError(
        "stat: cannot statx '/mriya': Too many levels of symbolic links",
    ))?;
    ensure!(unmount_status(&guest)? == "query-failed");
    ensure!(!guest.log()?.contains("umount"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn unmount_refuses_an_existing_path_that_is_not_a_mount() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::MountpointExit("1"))?;
    guest.set(StateFile::PathExists("1"))?;
    ensure!(unmount_status(&guest)? == "query-failed");
    ensure!(!guest.log()?.contains("umount"), "{}", guest.log()?);
    Ok(())
}

#[test]
fn unmount_reports_a_failure() -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::MountSource("/dev/sdb"))?;
    guest.set(StateFile::UmountExit("1"))?;
    ensure!(status_of(&unmount_script(VOLUME_ID, MOUNT_PATH), &guest)? == "unmount-failed");
    Ok(())
}

/// The unmount script reports a path with control characters unchanged.
#[rstest]
#[case::carriage_return("/srv/build\r")]
#[case::newline("/srv/build\nline")]
#[case::backslash("/srv/build\\cache")]
#[case::spaces("/srv/build cache")]
fn unmount_reports_the_encoded_mount_path(#[case] path: &str) -> Result<()> {
    let guest = Guest::new()?;
    guest.set(StateFile::MountSource("/dev/sdb"))?;
    let (stdout, code) = guest.run(&unmount_script(VOLUME_ID, path))?;
    ensure!(code == Some(0), "script exited {code:?}: {stdout}");
    let report = parse_report(&stdout).map_err(|error| anyhow::anyhow!("{error}: {stdout}"))?;
    ensure!(report.status().as_str() == "unmounted", "{stdout}");
    ensure!(
        report.path() == Some(path),
        "the reported unmount path must round-trip: {stdout:?}"
    );
    Ok(())
}
