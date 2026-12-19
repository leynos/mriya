# Migrate Scaleway cache volumes to the Block Storage API

This ExecPlan is a living document. The sections `Progress`,
`Surprises & Discoveries`, `Decision Log`, and `Outcomes & Retrospective` must
be kept up to date as work proceeds.

This document must be maintained in accordance with `AGENTS.md` and the
ExecPlan rules in the `execplans` skill.

## Purpose / Big Picture

Scaleway removed new Block Storage volume creation from the Instances API on
30 April 2025. `mriya init` still posts `volume_type = "b_ssd"` to
`/instance/v1/zones/{zone}/volumes`, so the advertised cache-initialization
path fails against the live provider with
`b_ssd volumes are no longer supported. Use Scaleway Block Storage (SBS)
volumes instead.`
The attachment payload also omits `volume_type = "sbs_volume"`, so even an
externally created SBS volume cannot be attached.

After this change a user can run `mriya init` against a current Scaleway
account, receive an SBS volume in the configured zone, and then run
`mriya run -- cargo build` twice. The second run must find the first run's
files on the same volume, and every run must detach the volume before deleting
the VM so the provider does not destroy the cache with the server.

The observable success is:

- `mriya init` creates a volume through `POST /block/v1/zones/{zone}/volumes`,
  waits for `available`, attaches it with `volume_type: sbs_volume`, formats
  only the volume whose guest serial is `volume-<uuid>`, detaches it, and then
  destroys the helper VM.
- A configured cache volume is mounted only when the mount source is verified
  to be that volume; otherwise the run fails and tears the VM down rather than
  silently writing build output to the root disk.
- A configured legacy `b_ssd` volume is refused with migration guidance that
  preserves its data.

## Constraints

- Keep the dependency rule: provider HTTP contracts live in `src/scaleway/`;
  orchestrators in `src/init/` and `src/run.rs` depend on the `VolumeBackend`
  port, not on Scaleway request types.
- Never create, reformat, or reinterpret a legacy `b_ssd` volume. Refuse it and
  point at the snapshot migration guide.
- Never destroy a server that still has the cache volume attached. Scaleway
  deletes every attached volume when a server is deleted through the API.
- Volume sizes are decimal GB (10^9 bytes) with a 5 GB minimum; `sbs_5k` is
  the default tier and `sbs_15k` is accepted.
- Every interpolated shell value is escaped, and volume IDs are validated as
  canonical UUIDs before any shell command is built.
- No single code file may exceed 400 lines. This budget governs the files this
  change authors or grows; unchanged pre-existing files that already exceed it,
  such as `scripts/uv_gate.py`, are outside this change's scope and are not
  brought into compliance here.
- All comments and documentation use en-GB-oxendict spelling.

## Tolerances (Exception Triggers)

- If implementing a milestone would require more than 2,500 net lines of code
  across production and test sources, stop and reassess decomposition.
- If a provider contract cannot be verified from Scaleway's published OpenAPI
  schema or documentation, stop and record the uncertainty rather than guessing.
- If a gate fails twice for the same root cause, stop and record the diagnosis
  before changing the design.
- ExecPlan files do not count towards any size tolerance.

## Risks

- Scaleway's published minimum size is 1 GB in the Block Storage schema but
  5 GB in product documentation. The plan enforces 5 GB and documents why.
- The legacy `b_ssd` volume may not be visible through the Block Storage API.
  The implementation treats a 404 as "not in this zone" and documents that a
  legacy ID is refused by type when the API returns it. The migration guide is
  linked from the typed legacy error.
- Attach and detach require a stopped server. Teardown therefore powers off,
  waits for `stopped`, detaches, waits for `available`, and only then destroys.
- A failed detach must retain the server. This can incur cost, which is safer
  than deleting the cache; the error names both IDs and the recovery command.

## Conformance basis

Upstream: GitHub issue `leynos/mriya#153`, "Migrate Scaleway cache volumes to
the supported Block Storage API", including its Coding Plan (12 November 2026).

Governing contracts, reviewed 26 November 2026:

- Scaleway Block Storage API v1 schema,
  <https://www.scaleway.com/en/developers/api/block/v1/schema.yml>:
  `POST/GET/DELETE /block/v1/zones/{zone}/volumes[/{id}]`, the unwrapped
  `Volume` response, statuses, and the `volume-types` gate.
- Scaleway Instances API v1 schema,
  <https://www.scaleway.com/en/developers/api/instance/v1/schema.yml>:
  `POST /instance/v1/zones/{zone}/servers/{id}/attach-volume` and
  `.../detach-volume`, with `AttachServerVolumeRequest.VolumeType` including
  `sbs_volume`.
- Scaleway device identification guide,
  <https://www.scaleway.com/en/docs/instances/reference-content/identify-devices/>:
  SBS disks report vendor `SCW`, model `sbs`, serial `volume-<uuid>`.
- Scaleway changelog,
  <https://www.scaleway.com/en/docs/changelog/>: Block Storage creation was
  removed from the Instances API on 30 April 2025.
- Scaleway Block Storage FAQ,
  <https://www.scaleway.com/en/docs/block-storage/faq/>: deleting a server via
  the API deletes attached volumes; SBS sizes are 5 GB to 15 TB.

Trace chain: `#153-AC-create` -> `EP-M1` -> loopback create/tier tests;
`#153-AC-attach` -> `EP-M2` -> attach/detach map tests; `#153-AC-device` ->
`EP-M3` -> fake-tool shell tests; `#153-AC-persist` -> `EP-M4` -> BDD teardown
order and live three-VM suite; `#153-AC-legacy` and `#153-AC-docs` -> `EP-M4`
and `EP-M5` -> migration guide and error-message tests.

## Verification plan

Invariants:

1. Every volume create, lookup, readiness and delete request targets
   `/block/v1/zones/{zone}/...` and carries `X-Auth-Token`.
2. A create request never contains `volume_type` and always contains
   `perf_iops` plus decimal `from_empty.size`.
3. Attach and detach target the dedicated Instances endpoints, send
   `sbs_volume` on attach, and leave the root map entry intact.
4. No server is destroyed while the cache is attached. A failed init attempts
   to delete only the volume it created, and keeps that volume whenever a
   detach cannot be confirmed: a backend rollback that retained the server, an
   ambiguous create, or a configuration update that may already be durable. The
   reported recovery steps name the retained resource.
5. The formatting script cannot run `mkfs.ext4` unless the serial matched
   exactly one `SCW`/`sbs` disk, the disk is not the root disk or its ancestor,
   and `blkid` reports no existing signature.
6. A configured cache is reported usable only when `findmnt` confirms the mount
   source is the resolved device.
7. A legacy volume is refused before any server POST.
8. The test janitor checks the attachment state of every volume before it
   deletes a server or a volume, including untagged volumes attached to tagged
   servers. An attachment with a known resource, a reference without an ID, or
   a response with no attachment state fails the sweep and names the volume;
   nothing is deleted first. The live-suite target fails when either sweep
   fails, preserves a test failure in preference to a sweep failure, stops the
   whole test process group (bounded `SIGTERM` then `SIGKILL`, signalling only
   the group, never waiting on an unkillable leader, and keeping the leader
   unreaped until the signal is sent so its group identity cannot be reused)
   before sweeping. An interrupted sweep is retried once against a fresh
   interruption snapshot, and a failed final sweep is reported even when the
   test already failed or was interrupted. The target fails closed with
   manual-cleanup instructions when the group cannot be confirmed gone or a
   replacement sweep is interrupted or fails.

Methods and artefacts:

- Invariants 1-3 and 7: loopback `StubApi` tests in
  `src/scaleway/lifecycle/tests/volumes.rs` and `instances.rs`, asserting exact
  URLs, JSON bodies, headers, and request counts. Negative control: a missing
  tier suppresses the POST, and a changed root entry fails attach.
- Invariants 4: init/run BDD scenarios with a shared ordered event log in
  `tests/init/` and `tests/run/`, plus rollback loopback tests. Negative
  control: detach failure must retain the server and skip DELETE.
- Invariants 5-6: `tests/cache_device_shell.rs` executes the generated scripts
  under a restricted fake-tool `PATH` and inspects call logs. Negative control:
  root-disk, duplicate-serial, existing-signature and wrong-source fixtures
  must show no `mkfs.ext4` call or a refusal status; a layered root source and
  a layered device in the chain are refused before either destructive command.
- Invariant 8: janitor BDD scenarios script an attached tagged volume (with
  and without a tagged server), a tagged server with an attached untagged
  volume, a volume missing its `references` field, and a reference without a
  resource ID, and assert that no server or volume delete is issued. A
  workflow-contract test extracts the `scaleway-test` recipe and runs it
  against fake `uuidgen`, `scw` and `cargo` executables; it asserts that a
  failed pre-test sweep stops before the tests, a failed test still runs the
  final sweep, each failure's status is the one reported, every cargo call
  keeps the standard `RUSTFLAGS`, a test child process (including one that
  ignores `SIGTERM`) is gone before the final sweep, a SIGTERM during the
  pre-sweep or tests still runs a final sweep, a SIGTERM during the final sweep
  retries it once and a successful retry emits no warning, a failed or
  re-interrupted replacement sweep reports manual cleanup, a failed final sweep
  is reported after a failed or interrupted test while the earlier status is
  preserved, the same statuses hold under `/bin/sh` as under `/bin/bash`, and
  each interruption exits 143.
- Live persistence: opt-in `tests/scaleway_cache_volume.rs` writes sentinel A
  on VM 1, reads it and writes B on VM 2, and reads B on VM 3.

Axioms: Scaleway's documented request/response shapes and device attributes are
treated as external contracts; tests exercise the repository-owned request
construction against them. The fake utilities implement the documented output
shapes (`lsblk -P`, `findmnt -no SOURCE`), and the live suite is the only proof
against the real provider. `mkfs.ext4` is assumed to flush its own writes and
report writeback errors through its exit status (the e2fsprogs `unix_io`
contract), so the format script relies on that status instead of a bare `sync`;
a guest with a formatter that does not report such errors is outside the
supported set. The janitor trusts the provider's volume `references` list to
decide whether a volume is attached, and assumes `scw block volume list`
returns every volume in every zone without pagination gaps; the installed CLI
version's pagination contract is not verified here.

## Context and orientation

`src/scaleway/` is the production backend. `ScalewayBackend` uses direct
`reqwest` calls for instance and volume operations and uses the `scaleway-rs`
SDK only for image lookup. `src/scaleway/lifecycle/` holds the HTTP helpers and
their loopback tests. `src/volume.rs` defines the volume port. `src/init/`
orchestrates cache preparation, and `src/run.rs` mounts the cache before
running a remote command. `src/sync/remote_command.rs` builds the cache routing
preamble.

Current behaviour to replace: `volume_create.rs` posts `b_ssd` to the Instances
API; `volume_attach.rs` PATCHes a partial volume map; `volume_detach.rs` GETs
then PATCHes; `init/helpers.rs` formats `/dev/disk/by-id/scsi-0SCW_BSSD_<id>`;
`run.rs` mounts `/dev/vdb` best-effort and destroys the server without
detaching.

## Plan of work

Milestone `EP-M1` (provider volume lifecycle): add `VolumeTier`, decimal size
semantics, SBS models, typed errors, `block_api_base`, Block API create with
tier gating, get, status polling, deletion, and the tier/size configuration.
End state: loopback tests prove every Block API request and error mapping.

Milestone `EP-M2` (server boundary): replace the PATCH payloads with the
dedicated attach and detach endpoints, verify the returned volume map, add
preflight volume validation, the `create_with_image_id` seam, rollback, power
off, and a detach-before-destroy teardown. End state: no server can be created
with an invalid volume and no server is destroyed with the cache attached.

Milestone `EP-M3` (guest device safety): add `src/cache_device/` with escaped
script builders and a status-line parser, serial-based resolution, root
ancestry guard, empty-signature check, labelled formatting, ext4 validation,
occupied-path rejection, mount-source verification, ownership, and verified
cache routing. End state: fake-tool shell tests prove no destructive command
can run on the root disk.

Milestone `EP-M4` (orchestration and ownership): reorder init, track the owned
volume, delete it only on failure, guard the effective configured ID, apply the
ordered teardown to every run path, and update the BDD suites and doubles.

Milestone `EP-M5` (live proof and documentation): add the opt-in three-VM live
suite, the migration guide, the dated price notes, and the documentation
updates.

## Progress

- [x] 2026-11-26: Reconnaissance and provider contract research complete.
- [x] EP-M1 and EP-M2 implemented: the Block Storage lifecycle, dedicated
  attach and detach endpoints, preflight validation, rollback, power-off and
  ordered teardown are in place with loopback tests.
- [x] EP-M3 implemented: `src/cache_device/` builds guarded scripts and the
  fake-tool suite exercises them.
- [x] EP-M4 implemented: init owns and rolls back its volume, the effective-ID
  guard is in place, and run uses the ordered teardown on every path.
- [x] EP-M5 implemented: the live three-VM suite, migration guide and price
  notes are written.
- [x] 2026-11-26: Deterministic gates pass: `make check-fmt`, `make lint`
  (Clippy, rustdoc, Whitaker and interrogate), `make test` (571 nextest tests
  and 18 doctests), `make markdownlint`, `make spelling` and `make nixie`.
  CodeScene's local delta against `origin/main` reports `no-issues-found` over
  75 eligible files.
- [x] 2026-11-26: First CodeRabbit review pass cleared, including its
  provider-safety, documentation and test-harness findings.
- [x] 2026-11-26: Draft pull request #275 opened, linked to Lody session
  `2a050576-8c80-47cd-9e03-8a32fdfc268b`.
- [x] 2026-11-26: Second CodeRabbit review pass raised 21 findings; all were
  remediated: `blkid` and partition-table probe semantics, device readability,
  mount-source query failures, a fail-closed cache preamble carrying the
  verified device, atomic configuration writes, environment-override tracking,
  ambiguous attach status mapping, preserved volume-type comparison, the live
  suite's evidence fixture, the message-freezing test doubles, and a shared
  loader for the marked user-guide examples.
- [x] 2026-11-26: All deterministic gates pass again after the second
  remediation, and CodeScene's local delta reports `no-issues-found` over 95
  eligible files.
- [x] 2026-11-27: Review rounds three through five closed: owner-only
  temporary configuration files with an exclusive lock, a typed
  `VolumeRequestError` variant, exact-name create reconciliation, a
  `wipefs --no-act` authorization probe with first-and-last-MiB readability,
  mount-source rechecks, an explicit named export argument, and module splits
  for the cache scenarios and the script, config-store and volume modules.
- [x] 2026-11-27: Review rounds six through eight closed: `wipefs`-based
  probing, ACL preservation and group-change refusal, the environment override
  reported before the file ID, a paused-clock transition test, whole-command
  recovery assertions, `--one-file-system` for rsync, decimal-device end reads,
  and a typed absent-configuration result.
- [x] 2026-11-28: Review round nine closed: durable `fsync` of the file and
  directory before success, identity-only create reconciliation, status-aware
  terminal recovery hints, a bounded cloud-init SSH call, nested-cache
  exclusion for rsync, propagated mode and ACL failures, and the `sbs_15k`
  formatter bandwidth note.
- [x] 2026-11-28: Review round ten closed: `rustix` moved to a Unix-only
  target dependency with gated call sites, the macOS new-file and owner-only
  write restored, and 5xx create reconciliation ordered before the
  instance-type classifier.
- [x] 2026-11-28: The remaining hardening items were recorded as deferred
  follow-ups rather than implemented: external template assets, native macOS
  ACL support, device-mapper ancestry traversal, single-snapshot access checks,
  a distinct cache-refusal exit status, and an explicit `timeout` prerequisite
  check.
- [x] 2026-11-29: Branch rebased onto `origin/main` (`6e6f036`) from the
  exclusive boundary `06e1802`: 21 commits replayed with `zdiff3` and the Weave
  driver bypassed, because the managed user-wide attributes select it only
  ambiently. Conflicts were confined to conflict-resolution documentation
  comments in `src/sync/mod.rs`, `src/sync/ssh.rs` and
  `src/scaleway/lifecycle/http.rs`, the `Cargo.toml` lint and dependency
  tables, and a new private-field documentation lint; the target's doc comments
  and lint baseline were preserved. Gates pass again on the rebased candidate:
  `make check-fmt`, `make lint`, `make test` (630 nextest tests and 18
  doctests), `make markdownlint`, `make spelling` and `make nixie`, with
  CodeScene's local delta reporting no issues.
- [x] 2026-11-29: A second rebase onto the advanced `origin/main` (`8cf28d5`,
  the #156 documentation rework) replayed 25 commits from `6e6f036`. The first
  attempt used `06e1802` as the boundary and tried to replay already-landed
  commits; it was aborted without reaching a commit boundary and redone from
  the correct base. Conflicts were in `README.md`, `docs/roadmap.md`,
  `docs/users-guide.md` and, on a later replayed commit, `docs/users-guide.md`
  again. Each was resolved by keeping the target's structure and evidence
  framing and folding in this branch's Block Storage facts: the volume is
  created through the Block Storage API, attached and detached with
  `sbs_volume`, verified before routing, detached before the server is deleted,
  and legacy IDs are refused. The target's stale claims that `mriya init`
  fails, that attachment omits `volume_type`, and that the cache is never
  detached were replaced with the current behaviour, and its binary-GiB size
  note was corrected to the implementation's decimal gigabytes. Evidence notes
  state plainly that no live run of the revision is recorded. All gates pass on
  the rebased candidate.
- [x] 2026-11-29: Windows release build fixed: the `LOCK_FILE` constant and the
  non-Linux, non-macOS `preserve_access_controls` fallback were dead code under
  `-D warnings`, so they are now gated on `unix` and on the platforms that can
  reach them.
- [x] 2026-11-29: The ExecPlan and original-issue assessments returned
  substantive findings. Fixed: the loader now reads the documented
  `[scaleway] default_volume_id` and `[init]` values, so the ID written by
  `mriya init` reaches `mriya run`; the root-ancestry walk refuses an
  unfinished chain; cache subdirectories are chowned to the SSH user and a
  creation failure is no longer masked; an unverified unmount is reported as a
  `RunError::Unmount`; an ambiguous volume create is reconciled through a
  unique attempt tag; the worked example uses `capacity_GB`; and the 403-line
  doc-example suite is split into three modules. The remaining assessment
  points are evidential limits: no live provider run exists, the opt-in
  three-VM suite was not run, and #176/#177 still block live server creation.
- [x] 2026-11-29: A second assessment round found four remaining gaps, all
  fixed: an empty `PKNAME` ends the root walk only when the device is a whole
  disk, so a RAID or mapper device with hidden backing devices is refused; a
  tag-filtered listing is not trusted as proof of ownership, so a volume is
  deleted only when its tags, project and zone match the attempt; an empty or
  incomplete reconciliation listing is reported as uncertain with the attempt
  tag and recovery instructions rather than as proof that nothing was created;
  and a root-level `default_volume_id` no longer shadows the `[scaleway]` value
  written by `mriya init --force`, because the section wins unless the
  environment sets the variable. The code-health findings introduced by the
  fixes were resolved by extracting the per-volume reconciliation and the root
  walk, and by deduplicating the reconciliation tests.
- [x] 2026-11-29: A third assessment round found three more defects, all
  fixed: a backend rollback that retains a server can no longer be followed by
  a volume deletion, because `RollbackFailed` carries an attachment flag that
  the init rollback and the live suite honour; the format flush uses
  `blockdev --flushbufs` and the unmount flush uses `sync -f`, both checked and
  covered by fake-tool cases; and the root walk refuses any device that is
  neither a whole disk nor a partition, including a layered device that reports
  a parent. The forced-init round trip also has a child-process test through
  the complete CLI loader with both file locations present. The plan's "no
  volume survives" invariant now names the exceptions where the volume is
  deliberately retained and reported.
- [x] 2026-11-29: A fourth assessment round found two safety gaps and one
  unverified contract, all addressed: the root source itself is type-checked
  before any parent is followed, so a layered root with a partial parent is
  refused for both format and mount; the janitor refuses to delete a tagged
  volume that the provider reports as attached and fails the sweep with the
  attachment named; and the ineffective `blockdev --flushbufs` check was
  removed in favour of `mkfs.ext4`'s documented flush-and-report contract,
  recorded as an axiom. The real loopback rollback error is now asserted to
  reach the trait decision that keeps init from deleting a possibly attached
  volume.
- [x] 2026-11-29: A fifth assessment round found three janitor and live-target
  gaps, all fixed: the sweep now lists tagged volumes and verifies their
  attachment state before deleting any server, so a cache on a tagged server
  cannot be destroyed with it; a missing `references` field is treated as
  unknown and fails closed; and the `scaleway-test` recipe runs the pre-sweep,
  tests and final sweep with each status preserved, covered by a
  workflow-contract test that executes the extracted recipe. The stale `sync`
  description in the format script was also corrected.
- [x] 2026-11-29: A sixth assessment round found three more cleanup paths, all
  fixed: the live backend suite no longer inherits a configured cache ID, so
  its direct `destroy` calls cannot delete a server with a cache attached; the
  janitor checks untagged volumes attached to tagged servers as well as tagged
  volumes, with a scenario for an untagged cache; and the live-suite recipe
  traps `INT` and `TERM`, stops the test process, runs the final sweep, and
  exits with the interruption status, covered by a SIGTERM workflow-contract
  test.
- [x] 2026-11-29: A seventh assessment round found three more cleanup gaps,
  all fixed: each live-suite phase runs in its own process group and the recipe
  kills and reaps the group (including children cargo left behind) before
  sweeping; interruption is checked after every phase so a signal during the
  pre-sweep skips the tests and a signal during the final sweep is reported;
  and a volume reference without a resource ID is treated as unknown, with a
  unit test asserting that no delete follows.
- [x] 2026-11-29: An eighth assessment round found two interruption gaps, both
  fixed: process-group cleanup uses a bounded `SIGTERM`, then `SIGKILL`, then
  verifies the group is gone; if it cannot be confirmed, the recipe prints the
  test-run ID and manual janitor command and exits non-zero instead of sweeping
  under a live process tree. An interrupted pre-sweep or final sweep now runs
  one replacement sweep, with an interruption counter distinguishing a new
  signal from one already recorded. Contract tests cover a `SIGTERM`-resistant
  child and the replacement sweeps.
- [x] 2026-11-29: A ninth assessment round found three more recipe edges, all
  fixed: `stop_phase` no longer waits on an unkillable leader (it signals only
  the group and fails closed on a surviving group); the non-group PID fallback
  was removed so a reused identifier cannot be signalled; and a failed or
  re-interrupted replacement sweep reports the manual janitor command before
  exiting with the interruption status. Contract tests cover a failed
  replacement, a second interruption, and `/bin/sh` parity with `/bin/bash`.
- [x] 2026-11-29: A tenth assessment round found three more recipe edges, all
  fixed: the phase leader stays unreaped until its group has been signalled, so
  the group identity cannot be reused; the replacement sweep compares against a
  snapshot taken immediately before it, so a successful retry emits no false
  warning; and a failed final sweep is reported with the manual recovery
  command even when the test failed or was interrupted, while the earlier
  status is preserved. Contract tests cover a successful retry with no warning
  and a failed final sweep after both a failed and an interrupted test.
- [x] 2026-12-19: The remaining review findings are closed: the macOS ACL
  check is descriptor-bound again with corrected `acl_get_entry` semantics and
  passes the macOS CI contract; create-response identity, environment-key
  spelling, symlinked configuration reads, lenient overridden `[init]` values,
  and `[init]` precedence before typed decoding are covered by loopback and
  child-process tests; deadline handling, guard refusal classification,
  workspace-alias protection, link-safe `stat` absence probes, cache command
  operand and symlink checks, script path encoding and unmount error reporting
  have direct regression tests. The duplicate-heavy tests and volume poller
  were refactored to clear CodeScene health findings. On head `a84b749`,
  `make check-fmt`, `make lint`, `make test-workflow-contracts` (127 cases),
  focused shell tests and CodeScene's local delta pass; hosted `build-test`,
  `macos-config-tests` and the Release dry run also pass. The full local
  `make test` passed on `6afed9e` (1577 tests plus doctests), and the four
  added unmount path cases pass on the current head.

- [x] 2026-12-19: Both assessments on head `8010e22` found the same two
  execution-path defects, so both are repaired. The mount script now resolves
  and rejects aliases on the cache mount path as well as the workspace
  (`mount-aliased`), with regression coverage for an aliased mount beneath a
  non-aliased workspace. The verified-cache guard now prints a started marker
  after mount verification and before the workload, and a refusal is classified
  only for exit status 125 with the refusal token and no started marker; a
  workload that prints the session token and exits 125 keeps its own status.
  The client-side 15 TB upper bound was removed from volume creation and
  preflight so the provider owns the upper bound, matching the coding plan;
  docs and tests now cover larger whole-gigabyte volumes. A macOS regression
  test exercises a complete write through a bare relative `mriya.toml` path. On
  the repaired candidate, `make check-fmt`, `make lint` (rustdoc, Clippy and
  Whitaker), `make test` (1584 nextest tests plus 78 doctests),
  `make test-workflow-contracts` (127 cases), `make markdownlint`, `make nixie`
  and `cs delta origin/main --include-metadata` pass; the hosted macOS contract
  runs on the pushed head.
- [x] 2026-12-19: Both assessments on head `89ed89c` found the same two
  output and test-isolation defects, and the issue assessment additionally
  found that a direct `Syncer::sync_with_env` call with
  `CacheProtection::Attached` skipped guest alias checks. The guarded started
  marker is now removed from captured standard error only once, by line, and
  streaming runners hide only the first protocol line from forwarded standard
  error while retaining raw output for classification and preserving workload
  copies on both streams. The macOS bare-relative configuration write test now
  spawns a child process instead of changing the test process's working
  directory. Attached-cache transfers now verify guest path aliases over SSH
  against the actual destination supplied to the transfer and the configured
  cache mount path, returning `SyncError::WorkspaceAliased` or
  `SyncError::MountAliased` before rsync runs; the mount script shares the same
  guard. New direct-API and streaming child-process regression tests cover
  these paths. On the repaired candidate, `make check-fmt`, `make lint`
  (rustdoc, Clippy and Whitaker), `make test` (1,595 nextest tests and
  doctests), `make test-workflow-contracts` (127 cases), `make markdownlint`,
  `make nixie` and `cs delta origin/main --include-metadata` pass; live
  Scaleway persistence and migration remain unverified against real resources.
- [x] 2026-12-19: Both assessments on head `f69ec53` found one remaining
  guard-classification defect: OpenSSH `LogLevel DEBUG` can log the sent
  command, which contains both guard marker literals, before the guard refuses.
  The classifier now requires a complete protocol line for both the refusal and
  started markers, and the guard prints its refusal marker on a separate line
  from the diagnostic. A regression test places the sent command in stderr
  before the real refusal and confirms it is still a `CacheSetup` failure,
  while workload echoes at statuses 7 and 125 keep their statuses. On the
  repaired candidate, `make check-fmt`, `make lint` (rustdoc, Clippy and
  Whitaker), `make test` (1,596 nextest tests plus doctests),
  `make test-workflow-contracts` (127 cases), `make markdownlint`, `make nixie`
  and `cs delta origin/main --include-metadata` pass; live Scaleway persistence
  and migration remain unverified against real resources.
- [x] 2026-12-19: Both assessments on head `07b70c0` found one remaining
  guard-framing defect: an SSH startup file such as `~/.ssh/rc` can write to
  standard error without a trailing newline, joining the guard's refusal or
  started marker onto a prefixed line so complete-line recognition misses it.
  Both markers now use `printf '\n%s\n'`, placing each protocol record on a
  fresh line even after unterminated startup output while keeping only the
  literal `\n` escape in the sent command, so OpenSSH DEBUG command lines still
  cannot match a complete protocol line. Regression tests cover an unterminated
  stderr prefix before a real refusal (still `SyncError::CacheSetup`) and
  before the started marker with a workload printing the refusal token and
  exiting 125 (still a workload status); the command test requires both markers
  to use fresh-line framing, and the streaming child-process test emits an
  unterminated startup warning before the framed protocol line and still hides
  only the protocol marker. On the repaired candidate, `make check-fmt`,
  `make lint` (rustdoc, Clippy and Whitaker), `make test` (1,598 nextest tests
  plus doctests), `make test-workflow-contracts` (127 cases),
  `make markdownlint`, `make nixie` and
  `cs delta origin/main --include-metadata` pass; live Scaleway persistence and
  migration remain unverified against real resources.
- [x] 2026-12-19: Both assessments on head `3126c47` found one output
  regression from the fresh-line guard framing: the leading framing newline
  remained in captured and forwarded stderr when the marker was removed, so an
  otherwise silent successful command returned `"\n"` and an unterminated
  startup line gained a newline before workload output. Captured stderr now
  strips the framing newline together with the first started marker, and the
  streaming protocol filter holds the newline immediately before a potential
  marker and drops it only when the marker matches. Exact-output tests cover
  empty stderr, terminated and unterminated startup output, a framing newline
  split across chunks, and the streaming child probe; refusal, DEBUG-command
  and workload-marker tests remain. On the repaired candidate, `make check-fmt`,
  `make lint` (rustdoc, Clippy and Whitaker), `make test` (1,605 nextest tests
  plus doctests), `make test-workflow-contracts` (127 cases),
  `make markdownlint`, `make nixie` and
  `cs delta origin/main --include-metadata` pass; live Scaleway persistence and
  migration remain unverified against real resources.

## Surprises & discoveries

- Scaleway's quickstart shows `/block/v1/zone/` (singular), but the OpenAPI
  path is `/block/v1/zones/{zone}/...`; the schema is authoritative.
- Deleting a server through the API deletes every attached volume, so the
  existing run path silently destroys the cache volume it just used.
- The Block Storage create response is the unwrapped `Volume`, unlike the
  Instances API's `{"volume": ...}` wrapper.
- `list_instance` paginates until an empty page, so every instance fetch in a
  loopback test consumes two responses: the page carrying the server and the
  empty page that ends pagination. Tests that power off an already-stopped
  server must script both.
- `power_off_if_needed` returns immediately for an already-stopped server
  rather than entering the separate stopped-state wait, which keeps teardown to
  one fetch in the common case.
- An attach failure after a successful POST may still have attached the
  volume. Rollback therefore treats every attach error except a rejected
  `VolumeAttachmentFailed` request as possibly attached, and detaches before it
  destroys the server.
- The live three-VM suite must format the new volume on the first VM before it
  mounts; a brand-new Block Storage volume has no filesystem signature, and the
  mount script correctly refuses a non-ext4 source.
- The trybuild UI fixture rebuild can exceed nextest's 600-second per-test
  allowance when the host's compile queue is saturated. Running the UI test
  once with plain `cargo test --test ui` pre-warms the fixture tree outside
  that per-test limit; a gate timeout in that fixture is not a code failure.
- Clippy denies `indexing_slicing`, so an `rstest` case table read by index
  must use `.get(index)` and report the out-of-range case as an error.
- `build_remote_command` with `cache_verified = false` is now unreachable from
  the run workflow: a configured cache that does not verify fails the mount
  step before the remote command runs, so the step always passes `true` and the
  guarded historical preamble remains the only run-time behaviour. The
  unverified branch is still covered directly at the sync layer.
- Whitaker's module budget counts test modules, so splitting the BDD steps,
  the init and run doubles and the cache-device state fixtures into directory
  modules is part of keeping the suite inside 400 lines per file rather than a
  stylistic preference.
- `blkid -p -s PTTYPE` exits 0 with empty output on an ext4 filesystem that has
  no partition table: `-s` filters printed tags but does not change the exit
  status. A code-based test therefore rejected every disk the formatter had
  just produced; only a non-empty value proves a partition table exists.
- `blkid -p` also exits 2 when it cannot open or read the device, so an empty
  result authorizes `mkfs.ext4` only after a separate read of the first sector
  succeeds.
- `findmnt --mountpoint` returns 1 both for "not a mount point" and for a
  failed query, so `mountpoint -q` is needed before treating the path as
  unmounted. Detaching a volume under a live filesystem would lose unflushed
  writes.
- rstest's fixture macro re-emits a single-expression body inside braces, which
  trips `unused_braces`; the repository already provides
  `#[mriya_test_macros::allow_fixture_expansion_lints]` for that expansion.
- The rebase onto current `main` surfaced a new `missing_docs_in_private_items`
  lint on this branch's private struct fields, while main had added its own doc
  comments to files the branch rewrote. Both sides are load-bearing: the
  conflict resolutions keep the target's documentation and add the fields'
  docs, rather than taking one side wholesale.
- The #156 documentation rework landed on `main` while this branch was in
  review and rewrote the same user guide with dated evidence notes. Several of
  its statements were accurate for `main` and made false by this branch: that
  `mriya init` fails, that attachment omits `volume_type`, that the cache is
  never detached, and that sizes are binary gibibytes. The rebase resolution
  keeps the target's structure and replaces only those claims, so the merged
  document does not read as two layers of contradictory evidence.
- The hosted release workflow cross-builds every target with `-D warnings`,
  which a Linux-only local gate cannot reproduce. Two helpers that are
  unreachable on Windows were therefore dead code there while the Linux gates
  stayed green; the release build is the gate that catches this class.

## Decision log

- Use the dedicated attach/detach endpoints rather than rebuilding the PATCH
  map: each request names one volume, so the provider owns map preservation,
  and the returned map is verified.
- Refuse legacy `b_ssd` volumes with a migration link rather than keeping a
  legacy attach path: no ID-preserving conversion exists, and refusing avoids
  reformatting or reinterpreting data.
- Treat a configured cache as required: a run that cannot verify the mount
  fails and tears down, because silently writing to the root disk defeats the
  feature.
- Enforce a 5 GB minimum and decimal GB: product documentation states 5 GB,
  and the API uses 10^9-byte granularity.
- Retain the server when detach fails: a visible paid server is safer than
  deleting the cache volume with the server.
- Keep the status-polling loop separate from the HTTP call
  (`poll_for_volume_status`) so the timeout and terminal-error paths are
  unit-testable without scripting an unbounded number of loopback responses.
- Validate the volume use in `Backend::create` rather than only in `mriya run`,
  so `mriya init` gets the same preflight for free.
- Map every init formatting refusal to its own `InitError` variant while
  keeping the BDD failure kind `format`, so operators get a precise message
  without changing the scenario vocabulary.
- Box the backend error carried by `InitError` and `RunError`: the CLI's error
  enum wraps both, and an inline backend error pushed every `Result` over the
  `result_large_err` threshold.
- Split `volume`, `run` and `init` into module directories rather than adding
  lint suppressions. Whitaker's module budget also counts test modules, so the
  loopback and BDD suites are split by scenario family as well.
- Make the instance step context the single source of the cache volume ID.
  `mount_volume_if_needed` rejects a request that disagrees with the context,
  so the mount, sync, unmount and teardown steps cannot act on different volume
  IDs.
- Verify a detach response with three separate checks (cache removed,
  unrelated entries preserved, root present) rather than one nested loop, so
  each refusal is independently named and testable.
- Treat a mount whose `findmnt` source is not the resolved device as
  `wrong-source` even when the mount command itself succeeded: the path could
  have been over-mounted or redirected, and proceeding would write to the wrong
  filesystem.
- Type the shell-test state files instead of writing ad hoc key/value pairs.
  The `StateFile` enum gives every fake a named state, so a case cannot typo a
  state file name or leave the base state half-set.
- Bound every SSH call with `ConnectTimeout` and keepalives, so a dead peer is
  noticed within three keepalive intervals instead of hanging a readiness probe
  past its deadline.
- Carry the verified device in the remote-command preamble and fail closed when
  the mount path's source is not that device, instead of re-running a
  verification step and leaving a window before the user command.
- Track `SCW_DEFAULT_VOLUME_ID` separately from the merged effective ID: the
  merged value cannot say which source supplied it, and an environment override
  keeps winning after the file is rewritten even when the file held the same
  old ID.
- Write the configuration document to a temporary file in the same directory
  and rename it over the target, preserving the existing mode so a file that
  holds a secret key does not become world-readable.
- Attempt to delete the owned volume when the formatter destroy fails after
  detachment, and report the manual command only when that deletion also fails.
- Load the marked user-guide examples from the published document, checking
  TOML against the real config types and shell examples with `bash -n`; the
  recovery template is tied to the error message the implementation prints.

## Outcomes & Retrospective

Shipped: the Block Storage v1 creation, lookup, readiness and deletion path;
Instances v1 attach and detach with `volume_type: sbs_volume`; tier, size, zone
and project validation; legacy `b_ssd` refusal with migration guidance; guest
device resolution by the `volume-<uuid>` serial; root-disk and signature guards
for format and mount; verified mount before cache routing; unmount before
ordered teardown; and an opt-in three-VM live suite.

Deferred: no legacy attach path was kept, because no ID-preserving conversion
exists and reinterpreting or reformatting deployed data is exactly the outcome
the issue forbids. `sbs_1k` is not offered; the issue scopes `sbs_5k` and
`sbs_15k`.

Deferred hardening follow-ups, recorded from the review rounds rather than
implemented:

- Move the guarded shell scripts and the live-suite scripts to external
  template assets instead of the current inline string construction.
- Preserve native macOS ACLs on the configuration file rather than the current
  fail-closed refusal when the target grants group or other access.
- Walk the full device-mapper ancestry when resolving the guest device, instead
  of the current single snapshot of the resolved path.
- Take the access checks for the configuration file from one metadata snapshot
  rather than re-reading the target between checks.
- Distinguish a cache-refusal exit status from other run failures.
- Check for the `timeout` command explicitly before bounding remote calls with
  it.

Assumptions that survived: the provider's published OpenAPI schemas match the
live paths, the create response is the unwrapped `Volume`, every attached
volume is deleted with its server, and readiness must be confirmed on the Block
Storage endpoint before attachment. Assumptions corrected during implementation:
`list_instance` pagination consumes two loopback responses, a powered-off
server still accepts a power-off request, and an attach POST can succeed while
returning a map the client cannot verify.

Residual risk: the live suite needs Scaleway credentials and a test-run id, so
it is not part of the default gate. The loopback suite is the deterministic
substitute and covers every HTTP path named in the acceptance criteria.

- [x] 2026-11-29: Merged `origin/main` at `c58f45e` (the #155 explicit
  boot-volume work, the rstest-bdd 0.6.0 migration, the benchmark campaign and
  the sync changes). The merge kept the Block Storage cache path intact while
  adopting the target's boot-plan resolution and root verification: create now
  resolves and sends an explicit `volumes["0"]`, reads the root back, and only
  then attaches the cache. The dedicated `attach-volume` and `detach-volume`
  endpoints, map verification and `in_use`/`available` waits remain this
  branch's implementation, and the target's PATCH-based volume tests were
  removed with the PATCH helpers they exercised. An ambiguous attachment
  failure or a failed detach retains the server, matching the target's
  separately reviewed cleanup rule, so the earlier `RollbackFailed` assertions
  became `CreateCleanupFailed` assertions. `mriya init` now preflights the boot
  plan and reports it before allocating the cache; `mriya run` keeps the
  verified mount, cache routing and unmount reporting on the target's phase and
  observer structure. The janitor keeps its attachment checks and reuses one
  listing instead of re-listing for each delete. Module splits were needed to
  satisfy Whitaker's 400-line budget: `backend/`, `config/`, `scaleway/error/`,
  `test_support/`, `init/steps.rs`, and `tests/init/bdd_teardown_steps.rs`. All
  deterministic gates pass on the merged candidate.
- [x] 2026-11-30: The first post-merge assessment round raised three
  ExecPlan findings and two further issue findings. Repaired: each live-suite
  phase now runs in its own process group under a sentinel subshell that keeps
  the group identity valid until the group is signalled, exits normally on TERM
  so job-control notices cannot hide failures, and writes the phase status to a
  file; a contract test pins the sentinel and checks that no status file
  remains. `tests/bench_observer.rs` was split into the test file and a
  `bench_observer/support.rs` module to stay inside the 400-line limit. The
  README and user guide now describe the explicit boot-volume plan, the merged
  response model and the current ordered-teardown recipe instead of the earlier
  EXIT-trap behaviour. A forced init checks both the file and effective
  environment IDs and refuses a legacy `b_ssd` volume with migration guidance
  copied from the migration guide; the unforced path keeps its offline refusal.
  An existing cache's reported size is checked against the provider-wide Block
  Storage range in whole decimal gigabytes, and a missing `references` list is
  refused rather than read as detached. New loopback and integration tests
  cover each refusal. All deterministic gates pass: 1117 nextest tests, 73
  doctests, `make lint`, `make check-fmt`, `make markdownlint` (including
  spelling), `make nixie` and `make test-workflow-contracts` (93 tests).
- [x] 2026-11-30: The second post-merge assessment round found the
  interruption path could signal the saved group ID twice, could wait forever
  after an unconfirmed stop, missed a distinct effective volume ID, and treated
  a 404 as safe to replace. Repaired: `stop_phase` records that group ownership
  is released and never signals again, `wait_phase` reaps only a confirmed
  stop, and an unconfirmed stop leaves the phase ID set so `require_cleanup`
  reports manual recovery. A `BASH_ENV` `kill` override in the workflow
  contract tests exercises that unconfirmed-stop boundary without orphaning the
  sentinel. A forced init checks the merged effective ID as well as the file
  and environment IDs, and any lookup failure is surfaced instead of read as
  safe. The legacy guidance points at `docs/cache-volume-migration.md`, whose
  forced-init paragraph now matches the refusal. CodeScene's post-merge
  findings were cleared by extracting the cache attachment from
  `finish_created_server`, merging the JSON fixtures back into
  `src/test_support/mod.rs`, and sharing the volume-reply and scripted-identity
  helpers. All gates pass: 1119 nextest tests, 73 doctests, `make lint`,
  `make check-fmt`, `make markdownlint` (including spelling), `make nixie`,
  `make test-workflow-contracts` (94 tests) and CodeScene's local delta (no
  issues).
- [x] 2026-11-30: The third post-merge assessment round separated "signalling
  is finished" from "the stop is confirmed": `phase_confirmed` is set only when
  the group is observed gone, `wait_phase` reaps only then, and an unconfirmed
  stop keeps the phase ID so `require_cleanup` reports manual recovery. The
  sentinel now closes its standard streams after writing the phase status, so
  an unreleased sentinel cannot hold a caller's captured pipes open, and the
  unconfirmed-stop contract test lets the leader stay alive until the recipe
  has failed and then releases it from the test. The legacy guidance now points
  at the snapshot export/import steps and says that step 4 records the migrated
  ID, so running `mriya init --force` afterwards would overwrite it; the
  migration guide's forced-init paragraph matches. The recipe contract tests
  were split into `scaleway_test_recipe_support.py` and a test module, and the
  three interruption cases were grouped into one parameterized test, keeping
  both files inside the line budget and clearing CodeScene. On this head the
  full suite passed across invocations (1101 tests in the no-CLI run, the
  trybuild UI test alone, and the eight CLI tests directly) after two
  load-induced 600-second timeouts; every test passes when given the queue
  time. Doctests (73), lint, docs gates, workflow contracts (94) and CodeScene
  are clean.
- [x] 2026-11-30: The fourth round asked for direct evidence that the
  unconfirmed-stop leader is alive when the recipe reports, and for safer
  manual recovery and migration verification. The contract test now reads the
  recorded group ID, asserts it is still signalable, and asserts the stderr
  names that group, tells the operator to stop and confirm its processes
  exited, and only then names the janitor. `report_incomplete` distinguishes an
  unconfirmed group from a confirmed stop. The cache migration guide records a
  source manifest (`find` plus `sha256sum`) before detaching the legacy volume
  and replaces the size-only `du -sh` check with a manifest diff before any
  deletion.
- [x] 2026-11-30: The fifth round exposed two portability and evidence gaps.
  Hosted CI runs `/bin/sh` as dash, where `set -m` has no job control, so the
  phase group was never signalled and the recipe hung. Each phase now starts
  under `setsid bash -c` (with a job-control fallback when `setsid` is absent),
  so the saved ID is a real session/group leader under bash and dash; the
  shell-parity contract runs now use dash when installed, matching CI. The
  migration guide's manifest commands now enable `pipefail`, remove a partial
  manifest on failure, require a non-empty source manifest, capture the
  workload output separately, filter only `sha256sum` lines so Mriya's own
  cache status lines cannot pollute the manifest, require the read, filter and
  diff to succeed, and explain copying the source manifest from the temporary
  guest to the machine running `mriya run`. The unconfirmed-stop test also
  checks the leader PID itself with `kill(pid, 0)`.
- [x] 2026-11-30: The sixth round hardened the manifest and launch details.
  The migration guide verifies that the source mount exists and has a readable
  source, uses `xargs -0 -r` so an empty enumeration cannot hash empty standard
  input, and filters the migrated log with `grep -v` on the two known status
  prefixes, which preserves GNU's backslash-prefixed checksum records. A new
  `tests/workflow_contracts/cache_migration_manifest_test.py` checks the
  documented requirements and exercises an empty traversal, an unreadable
  subtree, an escaped filename and the status filter. The phase status path is
  passed to the sentinel as a positional argument, with a contract test using a
  `TMPDIR` containing a space. `setsid` is now required (the job-control
  fallback was removed because it cannot establish a group under dash), the
  missing-tool guards exit the recipe rather than only a subshell and write to
  stderr, and a contract test covers the no-setsid refusal. The
  unconfirmed-stop test also checks the leader is not a zombie.
- [x] 2026-11-30: The seventh round required the source mount itself to be
  verified and the phase status files to fail closed. The migration guide now
  checks the `mount` exit status, resolves both the requested by-id device and
  the mounted source with `readlink -f`, and refuses a mismatch; the manifest
  contract suite extracts those documented checks and runs them against fake
  `mount`, `findmnt` and `readlink` for the mounted, failed-mount,
  unidentifiable-source and wrong-source cases. `run_phase` reports and fails a
  phase when `mktemp` cannot create its status file, and the sentinel exits
  rather than looping if the status write fails; contract tests cover both.
- [x] 2026-11-30: The eighth round closed the remaining identity and
  coverage gaps. `stop_phase` no longer signals a saved group when the leader
  is already gone; it proves the group absent or reports manual cleanup, so a
  failed status write cannot lead to signalling a reused ID. A contract test
  fails the status write after the live suite as well as before it. The
  migration manifests now record file checksums plus every non-file entry as
  its type, path and symlink target, so empty directories and symlinks are
  compared before deletion; contract tests remove a symlink and an empty
  directory and require the manifest to change. The guide also requires the
  operator to choose the by-id device whose UUID matches the recorded legacy
  volume ID, since the by-id name carries that ID.
- [x] 2026-11-30: The ninth round required ownership-safe signalling and
  unambiguous, read-only verification. The live recipe now stops a phase by
  creating a stop file; the sentinel, while still alive in its own session,
  signals its own process group and escalates to `SIGKILL`, so the parent never
  signals a saved numeric group ID. A failed status write therefore cannot lead
  to signalling a reused identity. The migration manifest moved into
  `scripts/cache-manifest.sh`, which emits file checksums plus NUL-delimited
  type/path/target records, removing separator collisions; the guide compares
  the two manifests with `cmp -s`. Verification attaches the replacement
  read-only to a temporary instance instead of using `mriya run`, so the check
  cannot create or chown cache directories, and the contract suite covers the
  collision, empty-directory, unreadable-subtree and mount-identity cases.
- [x] 2026-11-30: The tenth round tightened manifest byte fidelity and the
  read-only mount. `scripts/cache-manifest.sh` now refuses a completely empty
  tree rather than emitting a lone separator, writes symlink targets directly
  to the record stream so trailing newlines survive, and the contract suite
  covers the empty tree and the `target` versus `target\n` collision. Both
  mounts in the migration guide use `ro,noload`: the source is cleanly
  unmounted before snapshotting, so no journal replay is needed, and `ro` alone
  can replay a journal and write; the guide tells the operator to recover and
  re-snapshot if recovery is reported.
- [x] 2026-11-30: The eleventh round added filesystem-state and entry-type
  checks. Both verification paths run `e2fsck -fn` on the offline device before
  mounting, because a dirty filesystem can mount with `ro,noload` and expose an
  inconsistent view; the guide says to recover, unmount cleanly and repeat the
  snapshot or replacement creation when the check fails. The mount-check
  contracts cover a dirty filesystem that would otherwise mount. The manifest
  records each non-file entry's actual `find -printf %y` type instead of a
  generic `o`, so a FIFO and a socket at the same path differ; the contract
  suite creates both and compares their manifests.
- [x] 2026-11-30: Merged the newly landed `origin/main` commit c3a6a2b
  (#190/#291), which places the rsync option terminator before both operands
  and restores the complete-argv tests that the earlier merge had dropped from
  this branch's side. The merged builder keeps this branch's SSH keepalive
  options and main's terminator, and the remote argv expectation now includes
  ConnectTimeout, ServerAliveInterval and ServerAliveCountMax. The merge also
  brought the operand-source integration tests. All gates pass after the merge:
  1125 nextest tests, 73 doctests, `make lint`, `make check-fmt`,
  `make markdownlint`, `make nixie`, 112 workflow contract tests and CodeScene.
- [x] 2026-11-30: The twelfth round added the privilege requirement. Both
  manifest invocations run the script with `sudo`, so a protected subtree
  cannot make the documented migration fail, while the redirection keeps the
  manifest outside the volume and owned by the operator. The guide assertion
  and mount-check extraction were updated to the `sudo bash` form.
- [x] 2026-11-30: The thirteenth round showed that `e2fsck -fn` can skip
  pending journal recovery and still exit zero. Both verification paths now
  read the offline superblock with `dumpe2fs -h` and refuse any state other than
  `clean` before running `e2fsck -fn` and mounting; the mount contract fakes
  an unclean superblock and asserts the refusal. The guide explains why the
  state check, not the fsck exit status, is the reliable signal.
- [x] 2026-11-30: The fourteenth round corrected the `dumpe2fs` parser:
  e2fsprogs prints several spaces after `Filesystem state:`, so the guide now
  strips all of them with `[[:space:]]*`. The fake `dumpe2fs` emits the real
  multi-space form, so the contract exercises the parser rather than a
  single-space simplification.
- [x] 2026-11-30: The fifteenth round required a separate `needs_recovery`
  check and an exact clean state. Both verification paths read the superblock
  features with `dumpe2fs -h` and refuse a `needs_recovery` flag, and accept
  only the exact state `clean`, not `clean with errors`. The contract suite
  fakes both cases, and a new test builds a real ext4 image with `mke2fs`,
  checks the clean image passes the documented parser, marks it
  `needs_recovery` with `debugfs -w -R "feature needs_recovery"`, and checks it
  is refused. `typos.local.toml` now exempts the `mke2fs` tool name.
- [x] 2026-11-30: The sixteenth round made the superblock read fail closed.
  Both paths capture `dumpe2fs -h` output once and require it to succeed, then
  require a non-empty `Filesystem features` field before accepting a clean
  state. The contract suite covers a failed read and a missing field, and the
  real ext4 image test now extracts the checks from both the legacy and
  replacement guide paths and runs each against a clean and a
  `needs_recovery`-marked image.
- [x] 2026-11-30: The seventeenth round moved the privileged manifest script
  and the compared manifest out of predictable shared paths. The guide now
  installs `$HOME/mriya-migration` with mode 700 on the temporary guest, copies
  `scripts/cache-manifest.sh` there, runs it with
  `sudo bash "$HOME/mriya-migration/cache-manifest.sh"`, and copies the
  migrated manifest into `$HOME/mriya-migration` on the operator machine before
  `cmp`. The contract suite extracts both documented paths and asserts every
  refusal case on each: a failed read, a missing features field, an unclean
  state, an exact `clean with errors` and a pending journal must all stop before
  `e2fsck` or `mount`, while a dirty filesystem may reach `e2fsck` and must
  stop there. The guide explains why a predictable path lets another local user
  replace either file before root runs the script or before `cmp` reads the
  manifest.
- [x] 2026-11-30: The eighteenth round kept both manifests private throughout
  the procedure and made every transfer fail closed. Both guest manifests are
  written with `umask 077` to `$HOME/mriya-migration`; the source manifest is
  copied into a fresh `mktemp` file and published as `source.manifest` only
  after `scp` succeeds, and the migrated manifest is copied into a fresh
  `mktemp` file that `cmp` reads directly. Each `scp`, `mktemp` and `mv` checks
  its status and stops the procedure. Contract tests run the extracted source
  and migrated transfer blocks against a fake `scp`, assert that a failed copy
  leaves an existing `source.manifest` untouched and never reaches `cmp`, and
  cover identical and different transfers.
- [x] 2026-11-30: The nineteenth round added the combined sequence test and met
  the 400-line module budget. The mount and source checks moved to
  `tests/workflow_contracts/cache_volume_mount_test.py` with shared locations in
  `cache_volume_mount_support.py`, leaving the manifest-transfer and format
  tests in `cache_migration_manifest_test.py`; both stay under 400 lines. A new
  test runs the documented source and migrated transfer blocks as one script
  with `scp` failing: the procedure stops at the source copy, leaves the older
  `source.manifest` untouched, never reaches the migrated copy, and never calls
  `cmp`.
- [x] 2026-11-30: The twentieth round required an explicit retry and scoped the
  line budget. The guide now says that a failed source copy must be repeated
  into a new temporary file until it succeeds, that a stale or partial
  `source.manifest` is never evidence, and that nothing may be deleted while
  the manifest is missing or unverified. The plan's 400-line constraint now
  states that it governs files this change authors or grows; the pre-existing
  over-budget `scripts/uv_gate.py` is outside this change's scope.

## Revision note

Initial draft created 26 November 2026 from issue #153 and its Coding Plan,
after verifying the Block Storage and Instances v1 schemas, the device
identification guide, the changelog, and the FAQ.

Revision 2 (26 November 2026) records the implemented milestones, the
pagination discovery that affects loopback scripts, the power-off fast path,
and the decision to expose the polling loop and the preflight at the backend
boundary. Remaining work is gate evidence, review remediation and the pull
request.

Revision 3 (26 November 2026) records the first review remediation (typed
refusals, verified detach and mount, ordered teardown, the single cache volume
ID source, the bounded SSH options, the typed shell-test state files and the
module splits), the full gate evidence, the CodeScene result and the draft pull
request.

Revision 4 (29 November 2026) records review rounds three through ten, the
deferred hardening follow-ups, and the rebase onto `origin/main` at `6e6f036`
with its conflict decisions and post-rebase gate evidence. The implementation
is complete; remaining work is publication of the rebased branch and the hosted
review.

Revision 5 (29 November 2026) records the second rebase, onto `origin/main` at
`8cf28d5` and its #156 documentation rework, the reconciliation of that rework
with the migrated behaviour, and the Windows dead-code fix. All deterministic
gates pass on the resulting candidate.

Revision 6 (29 November 2026) records the assessment findings and their fixes:
the configuration round trip, the ancestry refusal, cache-directory ownership
and failure reporting, unverified-unmount reporting, ambiguous-create
reconciliation, the cost-unit correction and the doc-example module split.

Revision 7 (29 November 2026) records the second assessment round: the
untraceable-root refusal, ownership verification before reconciliation deletes
a volume, the uncertain empty listing, the forced-init precedence fix and the
code-health refactors that followed.

Revision 8 (29 November 2026) records the third assessment round: volume
retention when a detach cannot be confirmed, error-reporting flush commands,
the layered-device root refusal, the complete-loader round-trip test and the
exceptions to the failed-init cleanup invariant.

Revision 9 (29 November 2026) records the fourth assessment round: the
type-checked root source, the janitor's attached-volume refusal, the formatter
flush contract as an axiom, and the loopback-to-trait assertion for a retained
rollback.

Revision 10 (29 November 2026) records the fifth assessment round: the
janitor's attachment check before any deletion, the fail-closed missing-state
handling, and the live-target wrapper that preserves test and sweep failures.

Revision 11 (29 November 2026) records the sixth assessment round: the live
backend suite's cache-free request, the janitor's untagged-attachment check,
and the interruption-aware live-suite recipe.

Revision 12 (29 November 2026) records the seventh assessment round: the phase
process groups and child reaping, the per-phase interruption checks, and the
fail-closed incomplete reference.

Revision 13 (29 November 2026) records the eighth assessment round: the bounded
process-group escalation, the fail-closed manual-cleanup path, and the
replacement sweeps after an interrupted phase.

Revision 14 (29 November 2026) records the ninth assessment round: the
group-only signalling without an unbounded wait, the replacement-sweep failure
reporting, and the shell-parity coverage.

Revision 15 (29 November 2026) records the tenth assessment round: the
identity-pinning stop, the fresh replacement snapshot, and the failed
final-sweep reporting after a failed or interrupted test.

Revision 16 (29 November 2026) records the merge of `origin/main` at `c58f45e`:
the #155 boot-volume plan and root verification, rstest-bdd 0.6.0 fixtures,
benchmark observers and hooks, and the sync changes are integrated with the
Block Storage cache path. The merge resolved 30 conflicts, kept the dedicated
attachment endpoints and map verification, adopted the target's
retain-on-uncertainty cleanup rule (so the rollback tests now assert
`CreateCleanupFailed`), and split six modules that the combined code pushed
past Whitaker's 400-line budget. The full test suite (1111 nextest tests and 73
doctests), `make lint` and the documentation gates pass on the merged tree.

Revision 17 (30 November 2026) records the first post-merge assessment round.
It repairs the live-suite process-group identity with a sentinel phase wrapper
and a contract test, splits the oversized benchmark observer test file,
corrects the stale README and user-guide statements, refuses a forced
replacement of a legacy cache with migration guidance (file and environment
IDs), validates an existing cache's size, and fails closed on a missing
attachment list. The full suite (1117 nextest tests and 73 doctests), lint and
the documentation gates pass on the repaired head.

Revision 18 (30 November 2026) records the second post-merge assessment round:
group-ownership tracking and a bounded unconfirmed-stop path with contract
tests, effective-ID and fail-closed lookup checks for forced init,
migration-guide alignment, and the CodeScene refactors. The full suite (1119
nextest tests and 73 doctests), lint, docs gates and CodeScene's local delta
are clean on the repaired head.

Revision 19 (30 November 2026) records the third post-merge assessment round:
confirmed-versus-finished stop tracking with a bounded unconfirmed-stop test,
sentinel stream release, corrected migration sequencing, and the contract test
split and deduplication. Rust tests pass across invocations after two host-load
timeouts; lint, doctests, docs gates, workflow contracts and CodeScene are
clean.

Revision 20 (30 November 2026) records the fourth post-merge assessment round:
the unconfirmed-stop guidance names the surviving process group and the
contract test asserts both the live group and the guidance, while the migration
guide now requires a checksum-manifest comparison before the source volume is
deleted.

Revision 21 (30 November 2026) records the fifth round: a setsid-based phase
launch that works under dash (with the shell-parity contract now run through
dash), fail-closed checksum manifests that exclude internal CLI status lines
and require each step to succeed, and a leader-PID liveness assertion.

Revision 22 (30 November 2026) records the sixth round: fail-closed, escaped-
record-preserving manifests with dedicated contract tests, a positional phase
status path with a spaced-TMPDIR test, a required `setsid` check with a
no-setsid contract, corrected guard exits, and a non-zombie liveness assertion.

Revision 23 (30 November 2026) records the seventh round: verified mount
identity with fake-tool contract tests, and bounded failures for status-file
creation and writing.

Revision 24 (30 November 2026) records the eighth round: no group signal after
the leader is gone, a post-suite status-write failure test, and manifests that
include directories and symlink targets with contract coverage.

Revision 25 (30 November 2026) records the ninth round: self-signalling phase
groups driven by a stop file, a NUL-delimited manifest script shared by the
guide and its tests, and a read-only temporary-instance verification path.

Revision 26 (30 November 2026) records the tenth round: byte-exact symlink
targets, empty-tree rejection, and the clean-unmount `ro,noload` policy for
read-only verification.

Revision 27 (30 November 2026) records the eleventh round: offline `e2fsck -fn`
checks before each read-only mount, and type-distinct manifest records for
special files.

Revision 28 (30 November 2026) records the merge of main c3a6a2b (#190) and the
reconciliation of its rsync terminator tests with this branch's bounded SSH
options.

Revision 29 (30 November 2026) records the privileged manifest read and the
merged main #190 reconciliation.

Revision 30 (30 November 2026) records the superblock-state check that precedes
the read-only mounts and the unclean-state contract test.

Revision 31 (30 November 2026) records the `dumpe2fs` whitespace fix and its
realistic fake.

Revision 32 (30 November 2026) records the separate `needs_recovery` refusal,
the exact `clean` state, and the real ext4 image contract.

Revision 33 (30 November 2026) records the fail-closed superblock read and the
both-path real-image contract.

Revision 34 (30 November 2026) records the private operator-owned manifest
directory on the guest, the private comparison-manifest directory on the
operator machine, and the both-path extraction of every mount-check refusal
case.

Revision 35 (30 November 2026) records the fully private manifest lifecycle:
fresh per-attempt transfer files, checked `scp`/`mktemp`/`mv` steps, and the
failed-transfer contract that prevents a stale manifest reaching `cmp`.

Revision 36 (30 November 2026) records the split of the mount checks into their
own contract module, the combined source-then-migrated sequence test, and the
return of every contract module to within the 400-line budget.

Revision 37 (30 November 2026) records the explicit source-copy retry rule and
the clarified scope of the 400-line module budget.

Revision 38 (30 November 2026) records the first formal CodeRabbit review of
the ready pull request at head `94e6f2f`: 38 inline findings, one outside-diff
documentation finding, and six pre-merge checks reported as failed. The review
is `CHANGES_REQUESTED`; every finding is being verified against the current
source before any repair, and each will receive an individual disposition reply
on the thread.

Review 6115684822, submitted 30 November 2026 16:01 UTC against
`94e6f2f1a04e90a888dd76f4454bd887c132e5d7`, listed 38 actionable inline
comments and one outside-diff comment. Inline findings by file:
`src/cache_device/` (4), `src/config_store/write.rs` (1), `src/config/mod.rs`
(1), `src/init/` (5), `src/run/steps.rs` (1), `src/scaleway/lifecycle/` (8),
`src/scaleway/types.rs` (3), `src/sync/` (3), `tests/` (9), `docs/` (4),
`Makefile` (1), `scripts/cache-manifest.sh` (1). The outside-diff finding asks
for the stale "binary gibibytes" claim about `volume_size_gb` to be removed from
`docs/migration-0.2.0.md` and `docs/users-guide.md`; that claim is confirmed
stale, because the cache setting is decimal GB.

Pre-merge checks reported failed: Testing (Overall), User-Facing Documentation,
Developer Documentation, Testing (Property / Proof), Unit Architecture, and
Domain Architecture. The architecture checks request moving Scaleway
guest-device and shell concerns behind ports; that is a larger restructure than
the issue scopes, so each will be dispositioned on its evidence rather than
applied wholesale.

Revision 39 (30 November 2026) records the repair round for review
`6115684822`. Confirmed source defects fixed: the mount script now treats only
a completed `blkid` probe as interpretable and confirms absence from a
directory listing rather than `test -e`; `mkfs.ext4` diagnostics are preserved
on stderr; status lines no longer carry a space-splittable `PATH=` field; the
attach path rejects an empty baseline map and classifies a 4xx from its status
even when the body is unreadable; detach requires a valid root baseline; the
create path notifies `AllocationUncertain` when headers are lost and the tag
listing sends `include_deleted=false`; the detach hint requires a non-blank
server ID; `volume_types` is no longer defaulted; the cache exclusion is scoped
to the remote destination and escapes rsync wildcards; the timeout budget keeps
its fractional part; an explicit CLI volume ID survives the file lookup; a
forced write is bound to the value that passed the legacy check; the cache
device fake exposes `cat`; round-trip discovery is confined to the temporary
directory; the init teardown double records the cache identifier; the directory
failure scenario queues its unmount response; the phase launcher closes the
interrupt-during-setup window; `.doc_examples` markers require their closing
delimiter and the panicking `unwrap_or_else` closures are explicit matches; the
manifest pins `LC_ALL=C`; the guide creates both mount targets; and the
technical design names the real `mkfs.ext4` flush contract. New tests cover the
volume-size boundaries, the attachment and detachment map invariants as
property tests, the forced-write conflict, symlink refusal, ordered teardown,
and the terminated-probe and unreadable-absence cases.

Dispositioned without code change: the macOS ACL inheritance finding is the
already-recorded deferred follow-up (native ACL support), and the SSH-exit-255
finding is invalid because a `formatted` line can only be printed after
`mkfs.ext4` exits zero. The architecture pre-merge checks propose moving the
guest-device and sync concerns behind ports; that restructure is outside
[issue #153](https://github.com/leynos/mriya/issues/153)'s accepted scope and
is proposed as a follow-up rather than applied here

Revision 40 (1 December 2026) records the verified repair evidence: 1155
nextest tests pass with the trybuild UI contract excluded, and that contract
passes separately through `cargo test -p mriya-test-macros --test ui` in 750
seconds (over nextest's 600-second cap only because compile admission was
saturated); 73 doctests and 123 workflow contract tests pass. The new tests'
first runs exposed an inverted forced-write expectation, an over-strict symlink
fixture, a missing page-two response for `list_instance`, and an over-broad
exclusion lookup in a new argv test; each was corrected before the passing run,
and the corrected expectations are the ones reported here.

Revision 41 (1 December 2026) records the published repair at head `3485ff5`.
All 38 inline findings received an individual disposition reply, and a
reconciliation comment covered the outside-diff decimal-GB finding and the six
pre-merge checks. Architectures proposed by the pre-merge checks are proposed
as follow-ups, not applied. The plan's own revision-40 note is included in the
same commit, so the plan blob at this head is `03bb1aab` before this sentence
and the follow-up commit records the final blob.

Revision 42 (1 December 2026) records the second repair round at head `f4cd34e`
and the order-independent directory-failure scenario that follows it.
CodeRabbit confirmed 24 of the 38 inline findings outright and withdrew two
(the SSH-255 classification and the claim that the test-local panic closures
blocked `make lint`). The remaining points it raised were fixed: index `"0"`
must name the root baseline before attach and detach, a 4xx create body read
failure is not an uncertain allocation, typed formatter refusals keep their
variant when stderr is present, the absence probe runs `test -e` as root,
timeout budgets are truncated to integer milliseconds, a literal backslash is
left unescaped in the rsync filter, a server reference without an ID falls back
to the volume lookup, a forced write may require an absent prior value, the
phase interrupt snapshot precedes status-file creation, the retained-volume
error keeps its source chain, the teardown ID is compared with the created
volume, and the temporary round-trip path refuses a colon. Regression tests
cover the locale pin, the bounded reap, the terminated PTTYPE probe, the
literal-backslash exclusion, and a directory-failure scenario whose Given runs
after the exit-code step. macOS ACL support remains the recorded deferred
follow-up.

Revision 44 (1 December 2026) records the merge of `origin/main` at `7646290`,
which brought the ortho_config 0.10 migration and root-level configuration
keys, the cloud-init user-data upload (#176), dependency bumps and a toolchain
bump. The merge kept this branch's Block Storage cache lifecycle and adopted
the composition root, root-level volume document handling, user-data rollback
helpers and main's create-workflow tests (adapted to the dedicated attach
endpoint). The provider error enum gained a nested boot-volume size error, and
the configuration-store tests split into a submodule, so every module stays
within its 400-line budget. The environment-supplied volume ID is now refused
outright, so the obsolete environment-override warning scenarios were removed.
Evidence at the merge commit: 1256 nextest tests, 17 CLI tests, the trybuild UI
contract, 73 doctests, 126 workflow contracts, `make lint`, `make check-fmt`,
`make markdownlint` and a clean CodeScene delta.

Revision 43 (1 December 2026) records the third repair round. Timeout budgets
now keep sub-millisecond precision in microseconds and a spent budget returns
exit 124 without launching SSH, with unit tests for both; the phase launcher
takes its interrupt baseline before the pre-test guard and the sentinel refuses
to start a stopped command, covered by a recipe contract test; the absence
probe also rejects a symlink at the mount path; a backslash is escaped only
when the rsync pattern contains a wildcard, with a combined
backslash-and-bracket case; a create failure is classified by status through a
tested helper; attach and detach have loopback tests for a rootless report; the
formatter classifier has unit tests; the flow helper keeps the original error's
source when teardown fails; the locale test requires both sorts; and the
reversed-order scenario is registered. The macOS ACL exposure and the
architecture port extraction remain the recorded deferred items.

Revision 45 (1 December 2026) records the second merge of `origin/main`, at
`a158773`, which brought the SBS-rooted create-response parsing work (#177):
raw volume entries on the local response model, streaming recovery of an
allocation identifier from an unreadable or truncated response, recorded SBS
fixtures, and a split create/decode test suite. The merge kept this branch's
dedicated attach and detach endpoints. The verification map now decodes each
raw entry when it is built, so an unfamiliar non-root entry cannot fail the
create response, while an unreadable entry refuses attachment or detachment
rather than being silently dropped; the detach baseline returns the decoded map
so a malformed root and an absent root stay distinguishable. Main's PATCH-based
`volumes` and `volumes_detach` cases were superseded by `volume_attach.rs` and
`volume_detach.rs`; the malformed-root and rejected-instance-read detach cases
were ported to the latter. The stub gained main's interrupted-body support
while keeping this branch's stop channel, and every scripted reply literal
moved to `Reply::new`. One observed flake was hardened: the two-poll shutdown
case now overrides the fixture's five millisecond budget instead of racing it
under load. Evidence at the merge commit `5add681`: 1324 nextest tests plus the
single UI contract, 73 doctests, 126 workflow contracts, `make lint` (Clippy
and Whitaker), `make check-fmt`, `make markdownlint`, `make nixie`, and a
passing CodeScene delta at health 9.38 with one advisory duplication note in
`volume_reconcile.rs`.

Revision 46 (1 December 2026) records the repairs from the review round on head
`7c526c4`, plus the merge at `5add681`. The CLI volume-ID flag is now detected
by a pure helper that stops at the `--` separator and is unit-tested for both
flag spellings, while `with_file_volume_id` documents that an explicit CLI
value is kept above the file. The round-trip fixture encodes `XDG_CONFIG_DIRS`
with `std::env::join_paths`, so a colon on Unix and a semicolon on Windows
cannot introduce a candidate outside the temporary directory; tests cover the
platform separator, a Windows drive path and a Windows semicolon path. Both
directory-failure BDD scenarios now assert that the unmount ran, exited zero
and printed `MRIYA_CACHE_STATUS=unmounted`, without requiring a remote command.
The published `mriya run` override example is parsed from the user guide by a
unit test that builds the request through the real Clap parser and asserts the
documented instance type and image. The reconciliation tests share one failure
helper, removing the CodeScene duplication advisory. Two follow-ups are
recorded as issues #305 (native macOS ACL clearing on configuration rewrites)
and #306 (the janitor must exempt a tagged server's disposable SBS boot volume
from its retained-cache refusal).

Revision 47 (1 December 2026) records the repairs from the c7e4639 assessments.
The create path now requires index `"0"` to name the root that root capture
recorded and shares `has_usable_root` with the attach and detach baselines, so
a boot-flagged root at another index cannot be attached only to make a later
detach retain the server; a create-path loopback test covers it. The ambiguous
Block Storage 404 now names the legacy `b_ssd` possibility and points at the
migration guide alongside the same-zone requirement. The user guide no longer
claims `[init]` and `[scaleway]` are wholly ignored: it names the two legacy
exceptions and the precedence that applies. The Unix-only CLI example test is
platform-guarded. The migration contract tests were split into
`cache_migration_manifest_test.py`, `cache_migration_transfer_test.py` and
`cache_migration_support.py` so each file stays under 400 lines; all 15
contracts pass. The create-failure cleanup methods moved to
`lifecycle/create_cleanup.rs`, and the two create-power server fixtures share
one constructor, restoring both the Whitaker module budget and the CodeScene
delta. The Release dry run failed while downloading cargo-binstall for aarch64
with `curl: (22) ... error: 618`, an external download failure, and the
dependent builds were cancelled; the next head re-runs it. A macOS write now
refuses a parent directory or an existing target that carries a native ACL, and
still refuses an existing target whose mode grants group or other access: the
writer cannot preserve an explicit target grant, and a parent ACL could pass
inherited entries to a new file, so neither state is guessed at. The check
reads the ACL from the exact open descriptor with `acl_get_fd_np`, so a
redirected path cannot substitute another file; this is the crate's single,
tightly scoped `unsafe_code` exception, documented at each call, and the
workspace lint is `deny` rather than `forbid` so that exception can exist.
Tests inject an ACL-read failure after the target check and assert that nothing
is published and no temporary file remains; a new CI job runs the macOS-only
contract on a macOS runner. Issue #305 stays open for native ACL preservation.
The user guide's stale claim that the create request still sends `stopped` and
`cloud_init` was replaced with the separate-upload description, the
configuration comments now state decimal cache units and root-level volume-ID
precedence, and an `[init]` value's precedence over a root-level value is both
documented and covered by a loader test.

Revision 48 (9 December 2026) records the reversion of the descriptor-based
macOS ACL reader at commit `371e38e` and the restored workspace lint at
`ea30fc2`. The `acl_get_fd_np` implementation described in Revision 47 returned
no entries on the macOS 15.8.2 runner, so `has_macos_acl` again reads the ACL
through `exacl::getfacl` on the path the open descriptor reports via
`F_GETPATH`, after comparing the descriptor's `dev` and `ino` with the path
before and after the read. Those checks still do not bind the ACL read to the
descriptor, so a path substitution between the check and the read remains a
limitation. The crate no longer contains the unsafe FFI block, and
`unsafe_code = "forbid"` is restored in the workspace lint table.

Revision 49 (19 December 2026) records the return to the descriptor-bound macOS
ACL reader at commit `aeb8477`, with the macOS contract now passing on the 15.x
runner. `src/config_store/macos_acl.rs` calls `acl_get_fd_np` with
`ACL_TYPE_EXTENDED`, interprets `acl_get_entry` with the macOS contract (`0`
means an entry is present and `-1` means none or an error), treats `ENOENT` as
an ACL-free file, fails closed for every other error, and frees the ACL before
returning. `has_macos_acl` takes the opened `cap_std::fs_utf8::File` and passes
its borrowed descriptor, so `write_private` checks the temporary replacement
before writing credentials and the target check is bound to the exact opened
object; the `exacl` dependency is removed and the scoped `unsafe_code`
exception is the module's only unsafe block.
`src/config_store/tests/macos_acl.rs` covers allow and deny target ACLs,
inherited ACL refusal, an injected ACL-read failure, and a path-swap
regression. A macOS-only CI job runs that module; it passed on heads `54e0e54`
and `a84b749`. Clearing or preserving inherited native ACLs instead of refusing
remains tracked in #305. The same review round also closed the remaining
correctness and style findings: polling deadlines reject late observations,
guard refusals require exit status 125 and the session token, workspace alias
checks run for every attached-cache transfer, absence probes require the
explicit missing-path diagnostic, create responses are identity-checked before
rollback can use them, script paths round-trip without truncation, and the
complete loader applies `[init]` precedence before typed decoding.
Duplicate-heavy helpers were refactored for CodeScene, and the new head passes
`make check-fmt`, `make lint`, `make test-workflow-contracts` (127 cases),
`cs delta origin/main`, hosted `build-test`, hosted `macos-config-tests` and
the Release dry run.

Revision 50 (19 December 2026) records the repairs from the two assessments of
head `8010e22` and base `d2bd6b5`. Both found two correctness defects in the
cache execution path. First, the mount script checked only the configured
workspace for symlink aliasing, while `src/sync/remote_command.rs` compared the
workspace and cache mount paths lexically; an aliased cache mount beneath a
non-aliased workspace could therefore miss every exclusion pattern and expose
cache contents to rsync `--delete`. The mount script now resolves both
configured paths with `readlink -m` (falling back to `-f`) and refuses either
an aliased workspace (the existing `workspace-aliased` status) or an aliased
mount path (the new `mount-aliased` status), comparing each against its
lexically normalized spelling. New tests cover an aliased mount under a
non-aliased workspace and equivalent spellings of both paths. Second, a
workload that echoed the per-invocation guard token from its command line and
exited with the guard's reserved status 125 was misreported as
`SyncError::CacheSetup`. The guard token now supplies two markers from one
random identifier: the guard prints `MRIYA_CACHE_GUARD=refused:<uuid>` only on
refusal, and prints `MRIYA_CACHE_GUARD=started:<uuid>` on standard error after
mount verification and before the workload runs. `guard_refusal` classifies an
exit-125 result as a refusal only when the refusal marker is present and the
started marker is absent; `strip_guard_started_marker` removes the started line
from the returned output. Tests cover a workload that prints the session token
and exits with status 7 or 125, and verify that only required routing embeds
the started marker. The issue assessment also identified an incorporated-plan
discrepancy: the full coding plan leaves the maximum cache volume size to the
provider, but `VolumeRequest::validate` and preflight `check_size` rejected
volumes above 15,000 GB. Both local limits and
`VolumeRequestError::SizeTooLarge` were removed; creation and existing-volume
preflight accept any size at least 5 GB that is a whole number of decimal
gigabytes and leave the upper bound to the provider, with a 20,000 GB preflight
case and updated user and migration guides. Both assessments also asked for a
complete macOS write through a bare relative filename rather than only a
path-normalization check; the macOS-only contract now writes `mriya.toml`
through `write_config` from the fixture as the current directory and asserts
the replacement and absence of temporary files. The developer guide describes
both alias guards and the two-marker guard protocol. On the repaired candidate,
`make check-fmt`, `make lint` (rustdoc, Clippy and Whitaker), `make test` (1584
nextest tests plus 78 doctests), `make test-workflow-contracts` (127 cases),
`make markdownlint`, `make nixie` and `cs delta origin/main --include-metadata`
pass; the macOS contract runs in the hosted `macos-config-tests` job, and live
Scaleway persistence and migration remain unverified against real resources.

Revision 51 (19 December 2026) records the repairs from the assessments of head
`89ed89c` and base `d2bd6b5`. Both assessments found that a workload printing
the guard's started marker could lose its own output: the previous synchronous
removal stripped every line equal to the marker, including lines the workload
printed after the guard protocol line, and streaming runners forwarded the
protocol line to the terminal. The capture now keeps the raw output for
classification and removes only the first complete marker line from captured
standard error; `CommandRunner` gained `run_with_hidden_forwarded_stderr_line`,
which the streaming and deadline runners implement with a `ProtocolLineFilter`
that hides only the first protocol line from forwarded standard error while
preserving raw capture, standard output, and any later workload copy on either
stream. A child-process regression test observes the real forwarded streams of
`StreamingCommandRunner` and the synchronous classifier tests cover workload
copies on both streams at exit status 7 and 125. Both assessments also found
that the macOS bare-relative configuration regression changed the test
process's current directory, which could race with parallel tests; the test now
spawns its own test binary as a child in the temporary directory and performs
the write there without mutating the parent process. The issue assessment found
that direct `Syncer::sync_with_env` callers with `CacheProtection::Attached`
ran rsync after only lexical exclusion checks, without the guest alias checks
used by the run workflow. Attached transfers now run the shared guest alias
guard over SSH against the actual destination supplied to the transfer and the
configured cache mount path before rsync, returning
`SyncError::WorkspaceAliased` or `SyncError::MountAliased`; the mount script
reuses the same guard module. Direct-API tests cover an aliased destination, an
aliased mount, a failed check and the guard script's selected exit status, and
the run integration fixtures account for the extra SSH check. The developer
guide, migration guide and mount documentation describe the transfer-level
check and new error variants. On the repaired candidate, `make check-fmt`,
`make lint` (rustdoc, Clippy and Whitaker), `make test` (1,595 nextest tests
plus doctests), `make test-workflow-contracts` (127 cases), `make markdownlint`,
`make nixie` and `cs delta origin/main --include-metadata` pass; the hosted
macOS contract runs in the `macos-config-tests` job, and live Scaleway
persistence and migration remain unverified against real resources.

Revision 52 (19 December 2026) records the repair from the assessments of head
`f69ec53` and base `d2bd6b5`. Both assessments found that `guard_refusal`
checked for the started marker anywhere in captured output. The remote command
contains both marker literals, and OpenSSH with `LogLevel DEBUG` can log the
command to stderr before it executes. If the cache guard then refused with exit
status 125, the classifier saw the logged started marker and returned a
workload result even though the workload never ran. The guard now prints the
refusal marker and its diagnostic on separate lines, and the classifier accepts
only complete protocol lines for both markers (`has_protocol_line`). SSH
diagnostics that quote the command cannot match a complete line, while a
workload that echoes the session token from its command line keeps its own
status because the guard prints its started protocol line before the workload
runs. A regression test supplies stderr containing the sent command before the
real refusal and requires `SyncError::CacheSetup`; the workload-output tests
for statuses 7 and 125 and the both-streams marker tests remain. The developer
guide describes complete protocol lines and the diagnostics boundary. On the
repaired candidate, `make check-fmt`, `make lint` (rustdoc, Clippy and
Whitaker), `make test` (1,596 nextest tests plus doctests),
`make test-workflow-contracts` (127 cases), `make markdownlint`, `make nixie`
and `cs delta origin/main --include-metadata` pass; the hosted macOS contract
runs in the `macos-config-tests` job, and live Scaleway persistence and
migration remain unverified against real resources.

Revision 53 (19 December 2026) records the repair from the assessments of head
`07b70c0` and base `d2bd6b5`. Both assessments found that guard protocol
markers could be joined to an unterminated stderr record from an SSH startup
file such as `~/.ssh/rc`. The refusal marker was printed without a leading
newline, and `has_protocol_line` recognized only a complete line. If
`~/.ssh/rc` wrote `notice:` without a newline, a real refusal exited 125 but
the classifier returned a workload result even though the workload never ran;
the same prefix could hide the started marker and make a workload that printed
the refusal marker and exited 125 look like a cache setup failure. Both markers
now use `printf '\n%s\n'` (`GUARD_MARKER_PRINTF`), so each protocol record
begins on a fresh line regardless of preceding output. The sent command
contains only the literal two-character `\n` escape, so OpenSSH DEBUG command
lines still cannot match a complete protocol line. The refusal diagnostic
remains on the following line. Regression tests in `src/sync/tests/guard.rs`
supply an unterminated SSH stderr prefix before a real refusal and require
`SyncError::CacheSetup`, and supply the same prefix before the started marker
with a workload printing the refusal token and exiting 125 and require the
workload status; the command test requires both markers to use fresh-line
framing, and the streaming child-process test emits an unterminated startup
warning before the framed protocol line while still hiding only the first
protocol marker. The developer guide describes the fresh-line framing and the
startup-stderr boundary. On the repaired candidate, `make check-fmt`,
`make lint` (rustdoc, Clippy and Whitaker), `make test` (1,598 nextest tests
plus doctests), `make test-workflow-contracts` (127 cases), `make markdownlint`,
`make nixie` and `cs delta origin/main --include-metadata` pass; the hosted
macOS contract runs in the `macos-config-tests` job, and live Scaleway
persistence and migration remain unverified against real resources.

Revision 54 (19 December 2026) records the repair from the assessments of head
`3126c47` and base `d2bd6b5`. Both assessments found that removing only the
marker line left the framing newline in stderr. An otherwise silent successful
cache-routed command therefore returned `"\n"` from captured stderr and
forwarded that newline to the terminal, and an unterminated startup stderr
record gained a newline before workload output. `strip_guard_started_marker` in
`src/sync/ssh.rs` now removes the framing newline together with the first
started marker line, preserving empty stderr and the original startup/workload
boundary. `ProtocolLineFilter` in `src/sync/types/process/forwarding.rs` holds
one line-start newline until the next line decides whether it frames a marker,
and drops it only when the marker matches; ordinary output streaming and later
workload copies remain unchanged. Exact-output tests cover empty stderr,
startup output with and without a trailing newline, a framing newline split
across chunks, and the streaming child probe, while the refusal, DEBUG-command
and workload-marker tests remain. The developer guide describes the framing
newline removal. On the repaired candidate, `make check-fmt`, `make lint`
(rustdoc, Clippy and Whitaker), `make test` (1,605 nextest tests plus doctests),
`make test-workflow-contracts` (127 cases), `make markdownlint`, `make nixie`
and `cs delta origin/main --include-metadata` pass; the hosted macOS contract
runs in the `macos-config-tests` job, and live Scaleway persistence and
migration remain unverified against real resources.
