# Migrating a legacy cache volume

Scaleway stopped creating new Block Storage volumes through the Instances API
on 30 April 2025. Volumes created before that date with the legacy `b_ssd`
class still exist, but Mriya refuses to use them: it will not format, attach,
or reinterpret one, because the only documented conversion path changes the
volume ID and none of the alternatives preserve the data safely.

This guide moves the data from a legacy `b_ssd` volume to a current Block
Storage (`sbs_5k` or `sbs_15k`) volume using snapshot export and import. The
old volume is left untouched, and Mriya never reformats it.

## Prerequisites

- Before detaching the legacy volume, record a manifest of the files that must
  be kept while it is mounted read-only on a temporary guest, and keep the
  manifest off the volume:

  ```bash
  info=$(sudo dumpe2fs -h /dev/disk/by-id/<legacy-device> 2>/dev/null) || {
    echo "cannot read the legacy filesystem superblock; do not continue" >&2
    exit 1
  }
  state=$(printf '%s\n' "$info" | sed -n 's/^Filesystem state:[[:space:]]*//p')
  case "$state" in
    clean) ;;
    *)
      echo "the legacy filesystem is not clean; recover it, unmount cleanly and re-snapshot" >&2
      exit 1
      ;;
  esac
  features=$(printf '%s\n' "$info" | sed -n 's/^Filesystem features:[[:space:]]*//p')
  test -n "$features" || {
    echo "the legacy filesystem features are missing; do not continue" >&2
    exit 1
  }
  case " $features " in
    *" needs_recovery "*)
      echo "the legacy journal needs recovery; recover it, unmount cleanly and re-snapshot" >&2
      exit 1
      ;;
  esac
  sudo e2fsck -fn /dev/disk/by-id/<legacy-device> || {
    echo "the legacy filesystem needs recovery; recover it, unmount cleanly and re-snapshot" >&2
    exit 1
  }
  sudo mkdir -p /mnt/legacy || {
    echo "cannot create the legacy mount point; do not continue" >&2
    exit 1
  }
  sudo mount -o ro,noload /dev/disk/by-id/<legacy-device> /mnt/legacy || {
    echo "the legacy volume did not mount; do not continue" >&2
    exit 1
  }
  expected=$(readlink -f /dev/disk/by-id/<legacy-device>) || {
    echo "cannot resolve the legacy device; do not continue" >&2
    exit 1
  }
  source=$(findmnt -no SOURCE --mountpoint /mnt/legacy) || {
    echo "cannot identify the mounted source; do not continue" >&2
    exit 1
  }
  source=$(readlink -f "$source")
  if [ "$source" != "$expected" ]; then
    echo "the mounted source is not the intended legacy volume; do not continue" >&2
    exit 1
  fi
  umask 077
  install -d -m 700 "$HOME/mriya-migration"
  sudo bash "$HOME/mriya-migration/cache-manifest.sh" /mnt/legacy \
    > "$HOME/mriya-migration/mriya-cache.manifest" || {
    rm -f "$HOME/mriya-migration/mriya-cache.manifest"
    echo "manifest generation failed; do not migrate or delete anything" >&2
    exit 1
  }
  test -s "$HOME/mriya-migration/mriya-cache.manifest" || {
    echo "source manifest is empty; refusing to treat it as a cache" >&2
    exit 1
  }
  sudo umount /mnt/legacy
  ```

  Copy `scripts/cache-manifest.sh` into a private directory on the temporary
  guest first, for example with
  `ssh user@<guest> 'install -d -m 700 "$HOME/mriya-migration"'` followed by
  `scp scripts/cache-manifest.sh user@<guest>:mriya-migration/`. Do not use a
  predictable shared path such as `/tmp`, because another local user could
  replace a file there before `sudo` runs it. Both mounts use `ro,noload`: the
  legacy volume must be cleanly unmounted before it is snapshotted, so its
  journal is clean and `ro` alone could still replay a journal and write to the
  device. `dumpe2fs -h` checks the offline superblock's state and features
  before each mount: `e2fsck -fn` can skip pending journal recovery and still
  exit zero, and a `clean` state alone does not prove the journal is clean, so
  the `needs_recovery` feature is refused separately. A state other than the
  exact value `clean` stops the procedure. `e2fsck -fn` then checks the clean
  filesystem for other errors, because a dirty filesystem can mount read-only
  with `noload` and expose an inconsistent view. If the check or a mount
  reports that recovery is needed, do not use that copy; recover the filesystem
  read-write, unmount it cleanly, and repeat the snapshot or the replacement
  creation. The mount's exit status is checked, and its resolved source is
  compared with the resolved legacy device before enumeration, so a failed
  mount that leaves a different filesystem at the path is refused. The script
  records regular-file checksums and every non-file entry as a NUL-delimited
  type, path and symlink target, with `xargs -0 -r` so an empty file list
  cannot hash standard input. NUL delimiters make the records unambiguous even
  when a path or target contains the characters another field uses. `pipefail`
  makes a failed `find`, such as one that cannot read a subtree, fail the
  command instead of writing a partial manifest. Step 5 requires this command
  to succeed and compares the manifest with the migrated volume. A size-only
  check can pass for an empty or incomplete cache, so it is not sufficient
  evidence. Keep both manifests in private directories for the whole procedure,
  on the guest and on the operator machine. A predictable shared path such as
  `/tmp` or another user's writable directory can be replaced before the
  comparison, which decides whether the source may be deleted. Copy each
  manifest to a fresh per-attempt destination and stop if the copy fails, so an
  older manifest cannot stand in for the current one.
- The legacy volume must not be attached when it is snapshotted. Unmount the
  filesystem from inside the guest over SSH and verify that the mount point is
  gone before stopping the instance, then detach the volume. Waiting for the
  guest-side unmount avoids snapshotting a filesystem with unflushed writes. Do
  not delete the instance while the volume is still attached: a default
  `scw instance server delete` deletes attached volumes too, which would
  destroy the source before it is snapshotted.
- An Object Storage bucket is required in the same region as the volume. The
  bucket key will hold a temporary QCOW2 image. The bucket must not use SSE-KMS
  encryption: Scaleway does not support exporting a snapshot to an SSE-KMS
  bucket, and the procedure would stop after creating the snapshot.
- The snapshot export/import route accepts snapshots between 1 GB and 1 TB.
  A larger legacy volume cannot use this procedure; migrate the data at the
  application level or contact Scaleway support for a supported transfer.
- Record the legacy volume ID from `mriya.toml` (or `SCW_DEFAULT_VOLUME_ID`)
  and its zone.
- Choose the `/dev/disk/by-id/...` name whose UUID matches that recorded
  volume ID. The by-id name carries the volume ID, so list the by-id entries
  and confirm the UUID before using the device in the commands below.

The commands below use `scw`. Set `SCW_PROFILE`, `SCW_DEFAULT_ZONE`, and
`SCW_DEFAULT_PROJECT_ID` as usual, and replace the placeholder UUIDs.

## 1. Snapshot the legacy volume

Snapshot management moved to the Block Storage API:
`scw instance snapshot create` is deprecated and no longer functional.
Scaleway's Block Storage FAQ documents creating a Block Storage snapshot of a
legacy `b_ssd` volume as the supported starting point for this conversion.

```bash
scw block snapshot create 11111111-1111-1111-1111-111111111111 \
  name=mriya-legacy-cache \
  zone=fr-par-1
```

Record the snapshot ID that the command prints, and wait until
`scw block snapshot get <snapshot-id> zone=fr-par-1` reports
`status: available` before exporting it.

## 2. Export the snapshot to Object Storage

```bash
scw block snapshot export-to-object-storage \
  snapshot-id=22222222-2222-2222-2222-222222222222 \
  bucket=mriya-migration \
  key=mriya-legacy-cache.qcow2 \
  zone=fr-par-1
```

The export writes a QCOW2 image. The snapshot reports `exporting` until the
image is written; wait for that state to clear before continuing, using
`scw block snapshot get` to check it.

## 3. Import the image as a Block Storage snapshot

```bash
scw block snapshot import-from-object-storage \
  bucket=mriya-migration \
  key=mriya-legacy-cache.qcow2 \
  name=mriya-cache-snapshot \
  project-id=33333333-3333-3333-3333-333333333333 \
  zone=fr-par-1
```

The import produces a Block Storage snapshot in the same region. Record its
snapshot ID, then wait until
`scw block snapshot get <snapshot-id> zone=fr-par-1` reports
`status: available`. An imported snapshot stays in `creating` while the image
is being ingested, and creating a volume from it too early fails.

## 4. Create the replacement Block Storage volume

Create the new volume from the snapshot. Use the same tier intended for future
runs; `sbs_5k` matches the legacy 5,000 IOPS class.

```bash
scw block volume create \
  name=mriya-cache \
  perf-iops=5000 \
  from-snapshot.snapshot-id=44444444-4444-4444-4444-444444444444 \
  project-id=33333333-3333-3333-3333-333333333333 \
  zone=fr-par-1
```

Wait until `scw block volume get <new-id> zone=fr-par-1` reports
`status: available`.

The volume ID changes. Conversion never preserves the original ID, so update
every place that names the old one. When the volume is selected through the
environment, replace its value:

```bash
export SCW_DEFAULT_VOLUME_ID=55555555-5555-5555-5555-555555555555
```

In `mriya.toml`, write the replacement at the root, not under `[scaleway]`:

```toml
default_volume_id = "55555555-5555-5555-5555-555555555555"
```

If the file already holds a root-level `default_volume_id`, replace that value:
it takes precedence over a legacy `[scaleway] default_volume_id`, which the
loader still reads as a fallback. When `SCW_DEFAULT_VOLUME_ID` is set, it
overrides the file, so update or unset it as well. The `mriya run` command
accepts no volume-ID flag; only the library loader
`ScalewayConfig::load_from_sources` reads `--default-volume-id`, and that value
overrides every source.

## 5. Verify the data

Copy the source manifest to the machine that will run the comparison if it was
recorded on a temporary guest. Use a private directory and a fresh file name
for this attempt, and stop if the copy fails so a stale manifest cannot be
compared:

```bash
umask 077
install -d -m 700 "$HOME/mriya-migration"
source_new=$(mktemp "$HOME/mriya-migration/source.XXXXXXXX.manifest") || {
  echo "cannot create a private source manifest; do not compare or delete anything" >&2
  exit 1
}
scp user@<guest>:mriya-migration/mriya-cache.manifest "$source_new" || {
  rm -f "$source_new"
  echo "the source manifest could not be copied; do not compare or delete anything" >&2
  exit 1
}
mv -f "$source_new" "$HOME/mriya-migration/source.manifest" || {
  echo "cannot store the source manifest privately; do not compare or delete anything" >&2
  exit 1
}
```

If the source copy fails, do not continue and do not compare an older file.
Repeat the copy into a new temporary file until it succeeds, then publish it
with `mv` as above. A partially copied or stale `source.manifest` is never
evidence, and nothing may be deleted while it is missing or unverified.

Attach the replacement volume to the temporary guest used in step 1 and mount
it read-only, using the same mount and source checks as for the legacy volume,
with `/mnt/migrated` and the replacement's by-id device. If a fresh temporary
instance is used instead, first create the private `$HOME/mriya-migration`
directory and copy `scripts/cache-manifest.sh` there, exactly as for the legacy
guest: a new guest has neither. Do not use `mriya run` for this check: it
creates and changes the ownership of cache directories before the workload, so
it is not a read-only verification and its own status output would be mixed
with the manifest.

On that guest, run the same checks and the manifest script:

```bash
info=$(sudo dumpe2fs -h /dev/disk/by-id/<replacement-device> 2>/dev/null) || {
  echo "cannot read the replacement filesystem superblock; do not continue" >&2
  exit 1
}
state=$(printf '%s\n' "$info" | sed -n 's/^Filesystem state:[[:space:]]*//p')
case "$state" in
  clean) ;;
  *)
    echo "the replacement filesystem is not clean; recover it and repeat the replacement creation" >&2
    exit 1
    ;;
esac
features=$(printf '%s\n' "$info" | sed -n 's/^Filesystem features:[[:space:]]*//p')
test -n "$features" || {
  echo "the replacement filesystem features are missing; do not continue" >&2
  exit 1
}
case " $features " in
  *" needs_recovery "*)
    echo "the replacement journal needs recovery; recover it and repeat the replacement creation" >&2
    exit 1
    ;;
esac
sudo e2fsck -fn /dev/disk/by-id/<replacement-device> || {
  echo "the replacement filesystem needs recovery; recover it and repeat the replacement creation" >&2
  exit 1
}
sudo mkdir -p /mnt/migrated || {
  echo "cannot create the replacement mount point; do not continue" >&2
  exit 1
}
sudo mount -o ro,noload /dev/disk/by-id/<replacement-device> /mnt/migrated || {
  echo "the replacement volume did not mount; do not continue" >&2
  exit 1
}
expected=$(readlink -f /dev/disk/by-id/<replacement-device>) || {
  echo "cannot resolve the replacement device; do not continue" >&2
  exit 1
}
source=$(findmnt -no SOURCE --mountpoint /mnt/migrated) || {
  echo "cannot identify the mounted source; do not continue" >&2
  exit 1
}
source=$(readlink -f "$source")
if [ "$source" != "$expected" ]; then
  echo "the mounted source is not the intended replacement; do not continue" >&2
  exit 1
fi
umask 077
sudo bash "$HOME/mriya-migration/cache-manifest.sh" /mnt/migrated \
  > "$HOME/mriya-migration/mriya-migrated.manifest" || {
  echo "the migrated manifest could not be generated; do not delete the source" >&2
  exit 1
}
sudo umount /mnt/migrated
```

Copy the migrated manifest back into a fresh private file and compare the two
byte for byte:

```bash
migrated_new=$(mktemp "$HOME/mriya-migration/migrated.XXXXXXXX.manifest") || {
  echo "cannot create a private migrated manifest; do not delete the source" >&2
  exit 1
}
scp user@<guest>:mriya-migration/mriya-migrated.manifest "$migrated_new" || {
  rm -f "$migrated_new"
  echo "the migrated manifest could not be copied; do not delete the source" >&2
  exit 1
}
cmp -s "$HOME/mriya-migration/source.manifest" "$migrated_new" || {
  rm -f "$migrated_new"
  echo "the manifests differ; do not delete the source" >&2
  exit 1
}
```

Both manifests stay in the private `$HOME/mriya-migration` directory, and the
comparison reads only the file created by this attempt's successful transfer. A
predictable shared path such as `/tmp/mriya-migrated.manifest` can be replaced
by another local user before `cmp` reads it, and a failed transfer can leave an
older file in place; either would let altered or stale data stand in for the
migrated manifest.

`cmp -s` compares the NUL-delimited records exactly, so a missing empty
directory or a different symlink target fails even when file sizes and names
look unchanged. An empty comparison is the evidence that the files, their
contents, the directories and the symlink targets survived. If it fails, detach
and delete the temporary instance without deleting the legacy volume, and
investigate the difference.

Detach the replacement from the temporary instance and delete that instance
after the comparison, checking that its boot volume and any public IP address
are gone too. Then continue to remove the migration resources.

Mriya resolves the guest disk by its `volume-<uuid>` serial, verifies that the
mount source is that disk, and refuses the run if the mount cannot be verified.
If the old volume was formatted ext4, no further formatting is needed; if it
carried another filesystem, Mriya refuses to mount it because the cache path
requires ext4.

## 6. Remove the leftover resources

Once the manifest comparison succeeds, delete the temporary snapshot, the
exported object, and then the legacy volume. Deleting the legacy volume is
destructive and is not reversible, so keep it until the new volume has been
used successfully at least once.

```bash
scw block snapshot delete 44444444-4444-4444-4444-444444444444 zone=fr-par-1
scw block snapshot delete 22222222-2222-2222-2222-222222222222 zone=fr-par-1
scw block volume delete 11111111-1111-1111-1111-111111111111 zone=fr-par-1
```

The Block Storage API manages legacy `b_ssd` volumes as well, so the legacy
volume is deleted through `scw block volume delete`, not the deprecated
Instances volume commands.

The exported QCOW2 object is not covered by those commands. Remove it from the
bucket once the new volume is verified, for example with an S3 client:

```bash
aws --endpoint-url https://s3.fr-par.scw.cloud s3 rm \
  s3://mriya-migration/mriya-legacy-cache.qcow2
```

## What Mriya does with a legacy ID

`mriya run` looks the configured volume up in its zone before creating any
server. A volume whose type is `b_ssd`, or whose storage class is `bssd`, is
refused with:

```text
volume <id> uses the legacy b_ssd storage class, which Mriya does not format,
attach or reinterpret; migrate it with the snapshot export/import steps in
docs/cache-volume-migration.md
```

Nothing is created, formatted, or deleted by that refusal.

`mriya init` refuses a legacy ID differently. Without `--force` it stops at the
existing configured ID and never looks the volume up. `SCW_DEFAULT_VOLUME_ID`
is refused outright, even with `--force`: unset the override before forcing a
replacement, because an environment value would keep winning after the file is
rewritten. With `--force` and no environment override, init looks up the
file-backed value and the merged effective ID, and refuses a volume identified
as legacy with guidance to this guide. A lookup failure is surfaced rather than
read as safe to replace, because a legacy volume may be invisible through the
Block Storage API. Move the data with steps 1 to 4 in this guide. Step 4
records the migrated volume ID directly; do not run `mriya init --force`
afterwards, because it would create and format another empty volume and replace
the migrated ID.

## Compatibility and price are different questions

API compatibility is about which contract works today. Scaleway creates and
manages Block Storage volumes through the Block Storage API and refuses new
`b_ssd` creation through the Instances API, so Mriya uses the Block Storage API
and refuses legacy IDs.

Price is a separate question. The list prices published for the Paris region
(`fr-par`) at <https://www.scaleway.com/en/pricing/storage/>, read on
26 November 2026 before tax, were:

| Tier | List price            |
| ---- | --------------------- |
| 5K   | €0.000130 per GB/hour |
| 15K  | €0.000177 per GB/hour |

Billing uses the provisioned size, not the bytes actually stored. At 730 hours
per month that arithmetic gives approximately €0.0949 per GB-month for 5K and
€0.1292 per GB-month for 15K; those monthly figures are derived, not quoted by
Scaleway. The same pricing page publishes no legacy `b_ssd` rate, so a
migration cannot be priced from a current `b_ssd` list price.
