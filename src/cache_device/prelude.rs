//! Shell preludes shared by the cache-device scripts.
//!
//! The resolver, root guard, probe helpers and mount-source queries are
//! built once here so the four public scripts cannot drift apart.

use super::script::{STATUS_PREFIX, quoted};

/// How many half-second attempts the resolver makes after `udevadm settle`.
const RESOLVE_ATTEMPTS: u32 = 20;

/// Builds the serial resolver shared by every script.
///
/// The resolver reads `lsblk --scsi -P`, which quotes each value, and keeps a
/// disk only when vendor, model and serial all match. It sets `mriya_device`,
/// or reports `not-found`/`ambiguous` and exits.
pub(super) fn resolver_prelude(volume_id: &str) -> String {
    let serial_name = format!("volume-{}", volume_id.trim().to_ascii_lowercase());
    let serial = quoted(&serial_name);
    format!(
        concat!(
            "mriya_serial={serial}\n",
            "mriya_device=''\n",
            "mriya_matches=''\n",
            "udevadm settle --timeout=10 >/dev/null 2>&1 || true\n",
            "mriya_tries=0\n",
            "while [ \"$mriya_tries\" -lt {attempts} ]; do\n",
            "  mriya_scsi=$(lsblk --scsi -P -o NAME,VENDOR,MODEL,SERIAL,TYPE 2>/dev/null)\n",
            "  if [ \"$?\" -ne 0 ]; then\n",
            "    echo \"{prefix}probe-failed DEVICE=serial:$mriya_serial REASON=lsblk\"\n",
            "    exit 0\n",
            "  fi\n",
            "  mriya_matches=$(printf '%s\\n' \"$mriya_scsi\" | awk -v want=\"$mriya_serial\" '\n",
            "    {{\n",
            "      name=\"\"; vendor=\"\"; model=\"\"; serial=\"\"; type=\"\";\n",
            "      for (i = 1; i <= NF; i++) {{\n",
            "        split($i, pair, \"=\");\n",
            "        key = pair[1]; value = pair[2]; gsub(/\"/, \"\", value);\n",
            "        if (key == \"NAME\") name = value;\n",
            "        else if (key == \"VENDOR\") vendor = value;\n",
            "        else if (key == \"MODEL\") model = value;\n",
            "        else if (key == \"SERIAL\") serial = value;\n",
            "        else if (key == \"TYPE\") type = value;\n",
            "      }}\n",
            "      if (vendor == \"SCW\" && model == \"sbs\" && serial == want && type == \"disk\") print name;\n",
            "    }}')\n",
            "  mriya_count=$(printf '%s\\n' \"$mriya_matches\" | awk 'NF {{ n++ }} END {{ print n + 0 }}')\n",
            "  if [ \"$mriya_count\" -ge 1 ]; then break; fi\n",
            "  mriya_tries=$((mriya_tries + 1))\n",
            "  sleep 0.5\n",
            "done\n",
            "if [ \"$mriya_count\" -eq 0 ]; then\n",
            "  echo \"{prefix}not-found DEVICE=serial:$mriya_serial\"\n",
            "  exit 0\n",
            "fi\n",
            "if [ \"$mriya_count\" -gt 1 ]; then\n",
            "  echo \"{prefix}ambiguous DEVICE=serial:$mriya_serial\"\n",
            "  exit 0\n",
            "fi\n",
            "mriya_device=\"/dev/$mriya_matches\"\n",
        ),
        serial = serial,
        attempts = RESOLVE_ATTEMPTS,
        prefix = STATUS_PREFIX,
    )
}

/// Builds the root-disk guard shared by the format and mount scripts.
///
/// The guard resolves the root mount source to its parent disk. It passes the
/// full source path to `lsblk`, so a device-mapper source is resolved through
/// its parents; a source that cannot be resolved is refused rather than
/// guessed. The candidate is refused when it is that disk, the root device, or
/// an ancestor of either. A parent chain longer than the walk limit is also
/// refused, because an unexamined ancestor could be the candidate. When a
/// device reports no parent, the walk continues only if the device is a whole
/// disk; a layered device such as RAID or device-mapper can hide its backing
/// devices from `PKNAME`, so the guard refuses a device that is neither a
/// whole disk nor a partition, and treats an empty parent of a partition as
/// unknown rather than as the end of the chain.
pub(super) fn root_guard() -> String { format!("{}{}", root_resolution_guard(), root_walk_guard()) }

/// Resolves the root mount source to the disk or partition that backs it.
///
/// Refuses a source that cannot be resolved rather than guessing.
fn root_resolution_guard() -> String {
    format!(
        concat!(
            "mriya_root_source=$(findmnt -no SOURCE / 2>/dev/null || true)\n",
            "case \"$mriya_root_source\" in\n",
            "  /dev/*) ;;\n",
            "  *)\n",
            "    echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "    exit 0\n",
            "    ;;\n",
            "esac\n",
            // The root source itself must be a disk or partition: a layered
            // source can report one parent while other devices back the root.
            "mriya_root_type=$(lsblk --nodeps -no TYPE \"$mriya_root_source\" 2>/dev/null)\n",
            "case \"$mriya_root_type\" in\n",
            "  disk|part) ;;\n",
            "  *)\n",
            "    echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "    exit 0\n",
            "    ;;\n",
            "esac\n",
            // Without `--nodeps` a whole-disk source reports one row per child
            // partition, which the line-count guard then refuses as unknown.
            "mriya_root_disk=$(lsblk --nodeps -no PKNAME \"$mriya_root_source\" 2>/dev/null)\n",
            "mriya_root_status=$?\n",
            "if [ \"$mriya_root_status\" -ne 0 ]; then\n",
            "  echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "  exit 0\n",
            "fi\n",
            "mriya_root_lines=$(printf '%s\\n' \"$mriya_root_disk\" | awk 'NF {{ n++ }} END {{ print n + 0 }}')\n",
            "if [ \"$mriya_root_lines\" -gt 1 ]; then\n",
            "  echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "  exit 0\n",
            "fi\n",
            "mriya_root_disk=$(printf '%s\\n' \"$mriya_root_disk\" | awk 'NF {{ print; exit }}')\n",
            "mriya_root_name=${{mriya_root_source##*/}}\n",
            "if [ -z \"$mriya_root_disk\" ]; then\n",
            "  case \"$mriya_root_source\" in\n",
            "    /dev/sd*|/dev/vd*|/dev/xvd*|/dev/nvme*n*) mriya_root_disk=\"$mriya_root_name\" ;;\n",
            "    *)\n",
            "      echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "      exit 0\n",
            "      ;;\n",
            "  esac\n",
            "fi\n",
        ),
        prefix = STATUS_PREFIX,
    )
}

/// Walks the root disk's parent chain and refuses a candidate that backs it.
fn root_walk_guard() -> String {
    format!(
        concat!(
            "mriya_candidate=${{mriya_device##*/}}\n",
            "mriya_walk=\"$mriya_root_disk\"\n",
            "mriya_depth=0\n",
            "while [ -n \"$mriya_walk\" ] && [ \"$mriya_depth\" -lt 8 ]; do\n",
            "  if [ \"$mriya_candidate\" = \"$mriya_walk\" ] || [ \"$mriya_candidate\" = \"$mriya_root_name\" ]; then\n",
            "    echo \"{prefix}root-disk DEVICE=$mriya_device\"\n",
            "    exit 0\n",
            "  fi\n",
            "  mriya_checked=\"$mriya_walk\"\n",
            // A layered device can hide backing devices from `PKNAME`, so only
            // a whole disk or a partition is a trustworthy link in the chain.
            "  mriya_checked_type=$(lsblk --nodeps -no TYPE \"/dev/$mriya_checked\" 2>/dev/null)\n",
            "  case \"$mriya_checked_type\" in\n",
            "    disk|part) ;;\n",
            "    *)\n",
            "      echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "      exit 0\n",
            "      ;;\n",
            "  esac\n",
            "  mriya_walk=$(lsblk --nodeps -no PKNAME \"/dev/$mriya_checked\" 2>/dev/null)\n",
            "  mriya_walk_status=$?\n",
            "  if [ \"$mriya_walk_status\" -ne 0 ]; then\n",
            "    echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "    exit 0\n",
            "  fi\n",
            "  mriya_walk_lines=$(printf '%s\\n' \"$mriya_walk\" | awk 'NF {{ n++ }} END {{ print n + 0 }}')\n",
            "  if [ \"$mriya_walk_lines\" -gt 1 ]; then\n",
            "    echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "    exit 0\n",
            "  fi\n",
            "  mriya_walk=$(printf '%s\\n' \"$mriya_walk\" | awk 'NF {{ print; exit }}')\n",
            // An empty parent query does not prove the chain ended: a layered
            // device such as a RAID or mapper volume can report no PKNAME while
            // other devices still back the root filesystem. Only a whole disk
            // is a trustworthy end.
            "  if [ -z \"$mriya_walk\" ] && [ \"$mriya_checked_type\" != \"disk\" ]; then\n",
            // A partition with no parent does not establish the chain, and the
            // only other accepted type, `disk`, ends it here.
            "    echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "    exit 0\n",
            "  fi\n",
            "  mriya_depth=$((mriya_depth + 1))\n",
            "done\n",
            // A chain deeper than the limit leaves a parent unexamined, so the
            // guard refuses rather than assuming the candidate is unrelated.
            "if [ -n \"$mriya_walk\" ]; then\n",
            "  echo \"{prefix}root-unknown DEVICE=$mriya_device\"\n",
            "  exit 0\n",
            "fi\n",
        ),
        prefix = STATUS_PREFIX,
    )
}

/// Builds the resolver and root guard shared by the format and mount scripts.
pub(super) fn shared_prelude(volume_id: &str) -> String {
    format!("{}{}", resolver_prelude(volume_id), root_guard())
}

/// Builds the `blkid` probe used by the mount script.
///
/// `mriya_probe <tag>` leaves the value in `mriya_probe_value` and the exit
/// status in `mriya_probe_code`. Only a completed probe is interpretable, so
/// every other status is treated as a failure rather than as an absent
/// signature: a signal death or wrapper failure can otherwise look like a
/// clean negative. `blkid` reports 2 when the tag is absent, which is the
/// documented "no such value" result and is not a failure.
pub(super) fn probe_helpers() -> String {
    concat!(
        "mriya_probe() {\n",
        "  mriya_probe_value=$(sudo blkid -p -o value -s \"$1\" \"$mriya_device\" 2>/dev/null)\n",
        "  mriya_probe_code=$?\n",
        "}\n",
        "mriya_probe_failed() {\n",
        "  case \"$1\" in\n",
        "    0|2) return 1 ;;\n",
        "  esac\n",
        "  return 0\n",
        "}\n",
    )
    .to_owned()
}

/// Builds the signature probe used before formatting.
///
/// An empty `wipefs --no-act` listing alone does not prove the disk is empty:
/// a read failure during its scan can also exit zero with no output. The
/// formatter therefore requires three independent negatives, any failure of
/// which refuses the format:
///
/// - `wipefs` reports no signature and exits zero;
/// - a full `blkid -p` probe finds nothing (exit 2);
/// - the first and last mebibytes can be read, which is where superblocks, LVM labels and primary
///   and backup GPT entries live.
pub(super) fn signature_probe() -> String {
    format!(
        concat!(
            "mriya_signatures=$(sudo wipefs --no-act \"$mriya_device\" 2>/dev/null)\n",
            "mriya_signatures_code=$?\n",
            "if [ \"$mriya_signatures_code\" -ne 0 ]; then\n",
            "  echo \"{prefix}probe-failed DEVICE=$mriya_device CODE=$mriya_signatures_code\"\n",
            "  exit 0\n",
            "fi\n",
            "if [ -n \"$mriya_signatures\" ]; then\n",
            "  echo \"{prefix}signature-present DEVICE=$mriya_device\"\n",
            "  exit 0\n",
            "fi\n",
            "sudo blkid -p \"$mriya_device\" >/dev/null 2>&1\n",
            "mriya_blkid_code=$?\n",
            "if [ \"$mriya_blkid_code\" -ne 2 ]; then\n",
            "  echo \"{prefix}probe-failed DEVICE=$mriya_device CODE=$mriya_blkid_code\"\n",
            "  exit 0\n",
            "fi\n",
            "mriya_device_size=$(sudo blockdev --getsize64 \"$mriya_device\" 2>/dev/null) || mriya_device_size=''\n",
            "case \"$mriya_device_size\" in\n",
            "  ''|*[!0-9]*) mriya_device_size=0 ;;\n",
            "esac\n",
            "if [ \"$mriya_device_size\" -le 0 ]; then\n",
            "  echo \"{prefix}probe-failed DEVICE=$mriya_device CODE=size\"\n",
            "  exit 0\n",
            "fi\n",
            "if ! sudo dd if=\"$mriya_device\" of=/dev/null bs=1048576 count=1 >/dev/null 2>&1; then\n",
            "  echo \"{prefix}probe-failed DEVICE=$mriya_device CODE=read\"\n",
            "  exit 0\n",
            "fi\n",
            "mriya_last_mib=$((mriya_device_size / 1048576 - 1))\n",
            "if [ \"$mriya_last_mib\" -lt 0 ]; then mriya_last_mib=0; fi\n",
            // Two blocks so the final partial mebibyte is read too; dd stops
            // cleanly at the end of the device.
            "if ! sudo dd if=\"$mriya_device\" of=/dev/null bs=1048576 skip=\"$mriya_last_mib\" count=2 >/dev/null 2>&1; then\n",
            "  echo \"{prefix}probe-failed DEVICE=$mriya_device CODE=tail-read\"\n",
            "  exit 0\n",
            "fi\n",
        ),
        prefix = STATUS_PREFIX
    )
}

/// Builds the mount-source query helpers shared by the mount and unmount
/// scripts.
///
/// `findmnt --mountpoint` returns 1 when the path is not a mount point but
/// also when the query itself fails, so `mountpoint -q` is consulted before a
/// failed query is read as "nothing mounted".
pub(super) fn mount_source_helpers() -> String {
    concat!(
        "mriya_mount_source() {\n",
        "  mriya_source=$(findmnt -no SOURCE --mountpoint \"$1\" 2>/dev/null)\n",
        "  mriya_source_code=$?\n",
        "}\n",
        "mriya_source_failed() {\n",
        "  if [ \"$mriya_source_code\" -gt 1 ]; then return 0; fi\n",
        "  if [ \"$mriya_source_code\" -eq 0 ] && [ -z \"$mriya_source\" ]; then return 0; fi\n",
        "  return 1\n",
        "}\n",
        // `mountpoint -q` reports 32 for an existing path that is not a mount
        // point, and 1 for a missing path or a failed stat. `test -e` is also
        // false when a parent directory cannot be traversed, so an unreadable
        // path would otherwise look absent and let the volume be detached
        // under a live filesystem. Only a confirmed absence counts as "not
        // mounted"; every other outcome stays a failed query.
        "mriya_not_mounted() {\n",
        "  mountpoint -q \"$1\" 2>/dev/null\n",
        "  case \"$?\" in\n",
        "    32) return 0 ;;\n",
        "    1)\n",
        "      mriya_absent \"$1\"\n",
        "      if [ \"$?\" -eq 0 ]; then return 0; fi\n",
        "      ;;\n",
        "  esac\n",
        "  return 1\n",
        "}\n",
        "mriya_absent() {\n",
        // Run the probe as root: the SSH user may be unable to traverse the
        // parent, and `test -e` is false on that error just as it is on a
        // missing path. A diagnostic on standard error means sudo or the probe
        // itself failed, so it cannot confirm absence; and a status above 1 is
        // the test command reporting an error rather than a plain false.
        "  mriya_absent_error=$(sudo test -e \"$1\" 2>&1 >/dev/null)\n",
        "  mriya_absent_code=$?\n",
        "  if [ -n \"$mriya_absent_error\" ] || [ \"$mriya_absent_code\" -gt 1 ]; then return 2; fi\n",
        "  if [ \"$mriya_absent_code\" -eq 0 ]; then return 1; fi\n",
        // `test -e` is also false for a symlink loop; a symlink at the mount
        // path is not an absent directory. Only a plain false result from this
        // second check confirms absence.
        "  mriya_absent_error=$(sudo test -L \"$1\" 2>&1 >/dev/null)\n",
        "  mriya_absent_code=$?\n",
        "  if [ -n \"$mriya_absent_error\" ] || [ \"$mriya_absent_code\" -gt 1 ]; then return 2; fi\n",
        "  if [ \"$mriya_absent_code\" -eq 0 ]; then return 1; fi\n",
        "  return 0\n",
        "}\n",
        "mriya_list_absent() {\n",
        "  while IFS= read -r mriya_entry; do\n",
        "    if [ \"$mriya_entry\" = \"$1\" ]; then return 1; fi\n",
        "  done\n",
        "  return 0\n",
        "}\n",
    )
    .to_owned()
}
