# Architectural decision record (ADR) 003: Safe replacement of the configuration file

## Status

Accepted on 19 December 2026. The configuration store replaces `mriya.toml`
atomically only after checking ownership, the target mode and the target's
native access controls. Platforms whose ACLs cannot be preserved refuse the
replacement instead of publishing a file with weaker access control.

## Date

2026-12-19.

## Context and problem statement

`mriya init` records the cache volume identifier in the same configuration file
that `mriya run` later reads. The write uses a temporary file in the target
directory and a rename, so a failed write leaves the previous file intact and a
rollback cannot delete a volume the configuration already names. That
replacement creates four safety problems that a plain file write does not have:

- A symbolic-link target would be replaced by a regular file, leaving the
  referent stale while future writes and reads disagree about which file is
  authoritative.
- A privileged replacement would change the owner or group, and restoring the
  old mode across a group change would drop group readers.
- A secret-bearing configuration may rely on access controls outside its mode.
  Linux stores a POSIX access ACL in `system.posix_acl_access`; macOS stores
  native ACL entries; FreeBSD exposes either NFSv4 or POSIX.1e ACLs. A
  replacement starts with restricted permissions and inherited directory ACLs,
  and a later `chmod` rewrites a copied POSIX ACL mask or NFSv4 ACL.
- A write that renames the file but does not flush the parent directory can be
  reverted by a crash after the new volume already exists.

The parent directory may also grant access through a default ACL, so a new
temporary file can inherit entries the target never had.

## Decision drivers

- Publishing the replacement must never widen access or change ownership.
- The check and the access-control copy must refer to the exact objects opened
  through the capability directory, not paths that can be swapped.
- Replacing a file on a platform whose native ACLs cannot be preserved must
  fail closed rather than silently drop entries.
- A write that may already have reached the file must not cause init to roll
  back a volume the file could name.
- The existing capability-oriented filesystem boundary remains free of
  ambient path operations where possible.

## Options considered

- Copy the target mode and stop there. This preserves ordinary Unix modes but
  silently drops POSIX, NFSv4 and macOS ACL entries, and a directory default
  ACL can add entries to the replacement.
- Reimplement native ACL support in safe Rust. The current dependency surface
  has no binding for the macOS or FreeBSD descriptor ACL APIs, and a
  path-based external command cannot bind the read to the opened object.
- Use a narrow FFI binding on macOS and FreeBSD, copy or refuse native ACLs on
  each platform, and refuse targets whose non-mode access cannot be preserved.
  That is the option taken.
- Revert to a path-based macOS ACL check with inode comparison. The comparison
  is subject to a path substitution between the check and the read, so it does
  not bind the check to the open descriptor and was rejected.

## Decision outcome

- **Effective configuration:** `src/config_store/chain.rs` loads the selected
  file's `extends` chain with `ortho_config::load_config_file_as_chain` and
  merges the layers, so `[init]` and the volume identifier are read from the
  effective document. `write_volume_id` checks the effective previous value
  under the advisory lock, so a parent edit after the check is refused with
  `VolumeConfigError::ChangedSinceCheck` instead of replacing an unchecked
  volume. Read-only lookups resolve a selected non-UTF-8 native path through
  `ConfigStore::selected_read_target`; writes still refuse it as `NonUtf8Path`.
- **Symlinks and preflight:** `ConfigStore::preflight_write` detects a
  symlink target and is called by init before any provider call, so a refused
  target creates no volume or formatter. `write_config` repeats the check with
  `symlink_metadata` before creating its temporary file.
- **Step order:** `write_config` verifies ownership and group first, inherits
  the target mode next, and copies or refuses access controls last. The final
  `chmod` therefore cannot rewrite a copied POSIX ACL mask or NFSv4 ACL.
- **Linux:** `src/config_store/acl.rs` copies `system.posix_acl_access` from
  the target descriptor to the replacement descriptor. When the target has no
  ACL, any inherited access ACL is removed from the replacement so a directory
  default ACL is not left enabled. A read, size or write failure removes the
  temporary replacement before returning the error. The copy is tested on
  Linux with a named-user ACL, a directory default ACL and an injected copy
  failure.
- **macOS:** `src/config_store/macos_acl.rs` reads the native ACL of the opened
  descriptor with `acl_get_fd_np` and `acl_get_entry`, treats `ENOENT` and an
  empty entry list as ACL-free, and fails closed for every other error. Because
  native ACLs are not copied, a target or temporary file carrying any ACL is
  refused, as is an existing target whose mode grants group or other access.
  The check runs before credentials are written and again before publication.
- **FreeBSD:** `src/config_store/freebsd_acl.rs` copies a native NFSv4 ACL, or
  a POSIX.1e access ACL when NFSv4 is unsupported, descriptor to descriptor.
  A trivial target ACL clears an inherited replacement ACL; a filesystem
  supporting neither ACL model falls back to the macOS-style mode refusal.
- **Other platforms:** Unix platforms without a native ACL implementation and
  non-Unix platforms refuse an existing target that grants group or other
  access, while leaving owner-only updates working. Non-Unix writes return
  `Unconfirmed` because directory durability cannot be confirmed.
- **Descriptor binding limit:** the native readers use borrowed descriptors
  from files opened through the capability directory. A rename or directory
  swap cannot substitute another object between the check and the operation,
  but the native APIs still read ACLs from an object the writer must already
  have opened; platforms without a descriptor API are covered by the
  mode-only refusal instead.
- **Lint policy:** the workspace lint table denies `unsafe_code`. The macOS
  and FreeBSD ACL modules carry scoped `#[expect(unsafe_code, reason =
  "...")]` annotations on the FFI declarations and wrappers only, with a
  `SAFETY` comment at each call; no file-wide allowance exists.

## Consequences

- `mriya init` can refuse a configuration replacement before allocating cloud
  resources, and can report `Unconfirmed` after a write whose durability is not
  established; in that case the created volume is retained rather than rolled
  back.
- Linux and FreeBSD preserve native ACLs where the filesystem supports them;
  macOS refuses configurations that use native ACLs until a copy
  implementation is added (tracked in issue #305).
- The configuration store now has three platform-specific ACL modules and a
  documented configuration rule that a mount path is single-line, even though
  the cache-device protocol itself can escape line breaks.
- `tests/config_extends.rs` and the Linux ACL tests exercise the chain,
  non-UTF-8, preflight, ownership and ACL decisions; the macOS contract runs in
  the hosted `macos-config-tests` job on `macos-15` because it needs a macOS
  host.
