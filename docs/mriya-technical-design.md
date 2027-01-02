# Technical Design for the Mriya Remote Execution Tool

## Introduction

`mriya` is a command-line tool for offloading heavyweight builds and test
suites to short-lived cloud machines, without forcing you to change how you
work locally.

The core idea is deliberately simple:

> Take the current working directory (minus anything gitignored), “teleport” it
> to a clean remote machine, run a command there, stream the output back, and
> then tear the machine down.

From the user’s perspective this looks like:

```bash
mriya run -- cargo test --workspace --all-features
```

Under the hood, `mriya`:

1. Provisions a new VM on a configured cloud provider.
2. Waits for SSH to become available.
3. Syncs the project tree, respecting `.gitignore`.
4. Executes the given command over SSH.
5. Tears down the VM and returns the remote exit code.

This design targets a couple of concrete pain points:

- **GPU work from non-GPU machines**
  Running CUDA / rust-cuda / rust-gpu workloads from machines like a Mac Studio
  or an ultrabook, by transparently hopping to a remote GPU box for the test
  phase.

- **Large Rust (and friends) test suites in constrained CI/dev environments**
  Offloading builds, tests, and lints for projects like Wildside, mxd, or Lille
  to a beefier ephemeral runner when local or CI runners fall over or thrash.

Rather than building a general-purpose environment manager like Vagrant, or a
clustered hermetic test system like Maelstrom, `mriya` is intentionally
constrained:

- exactly **one VM per run**,
- **ephemeral by default** (the VM is torn down after each resolved run, though
  a cleanup failure can leave an allocation behind with a failing exit status),
- a **Git-aware rsync** of the current working tree,
- a single remote command whose exit status becomes `mriya`’s exit status when
  teardown succeeds; a teardown failure exits 1 and reports the teardown error.

Everything else is layered on top of that core:

- persistent volumes for toolchains and caches,
- optional baked images for fast provisioning,
- multiple cloud backends behind a small `Backend` trait,
- a progressive refinement from shelling out to `ssh` to using a native Rust
  SSH client.

This document is written for implementers. It describes:

- the MVP (`v0`) focusing solely on Scaleway, using `scaleway_api_rs`, `git2`,
  rsync, and the system `ssh` client;
- the `Backend` abstraction that will later support Hetzner (`hcloud`),
  DigitalOcean, and AWS;
- the planned evolution through volume support, cloud-init provisioning,
  `mriya init` and `mriya bake-image`, and a `v1.0` with integrated SSH
  (`russh`);
- how toolchain and build performance are optimized using persistent volumes
  and (optionally) `sccache`;
- security and failure-handling concerns around SSH keys, credentials,
  timeouts, and clean teardown.

Each stage is deliberately incremental: every version is a working tool, and
every new feature is justified by what we learned in the previous step.

## MVP (v0) – Scaleway-Only Implementation

The **Minimal Viable Product** of **Mriya** focuses on a single cloud
(Scaleway) and basic functionality. The tool will spin up an ephemeral VM,
synchronize the current project directory (excluding ignored files) to it, run
a user-specified test command, then tear everything down. Key characteristics
of the MVP include:

- **Scaleway VM Lifecycle:** Use the `scaleway_api_rs` crate to create a new
  compute instance (using a base image like Ubuntu), wait for it to become
  SSH-accessible, and destroy it after use. No custom images or attached
  volumes are handled in v0 (the instance’s root disk is ephemeral).

- **Directory Sync (excluding gitignored files):** Leverage `git2` to respect
  the repository’s `.gitignore` rules when selecting files to transfer. For
  efficiency, use the `rsync` CLI with a Git-aware filter to copy files to the
  remote VM. For example, using
  `rsync -az --delete --filter=":- .gitignore" <SRC> <DEST>` will **copy all
  non-ignored files and omit anything listed in
  .gitignore**([1](https://stackoverflow.com/questions/13713101/rsync-exclude-according-to-gitignore-hgignore-svnignore-like-filter-c#:~:text=%60rsync%20,DEST%3E)).
  This approach ensures that build artefacts like `target/` or `node_modules/`
  (which are usually gitignored) are not needlessly uploaded. The `git2`
  library’s ignore functionality (e.g. `Repository::is_path_ignored`) can be
  used to double-check patterns for complex
  cases([2](https://docs.rs/git2/latest/git2/struct.Repository.html#:~:text=,Result%3Cbool%2C%20Error)),
  but the rsync filter is expected to handle most ignore rules.

- **SSH Command Execution:** Once files are synced, Mriya invokes the test
  command on the remote VM via an SSH call. In v0, we use the system `ssh` CLI
  for simplicity. The tool will spawn `ssh user@host "<test_command>"` and
  stream the output back to the user. The remote command’s exit code is
  propagated to Mriya’s own exit code, so that success/failure is transparent
  to whatever invoked Mriya. We will likely enable SSH’s
  `-o StrictHostKeyChecking=no` option for MVP to avoid host key prompts, since
  these VMs are ephemeral (see **Security** below for caveats).

- **VM Teardown:** After command execution, the tool uses the Scaleway API to
  delete the instance. All state on that VM (aside from what was sent back via
  output) is lost. This means subsequent runs start fresh, which simplifies
  cleanup. The workflow is akin to other ephemeral CI systems that **spin up a
  fresh VM with the repo, run tests, then shut it down leaving no
  state**([3](https://docs.charlielabs.ai/how-it-works#:~:text=,devbox%20when%20edits%20are%20needed))([3](https://docs.charlielabs.ai/how-it-works#:~:text=,from%20the%20run%20is%20kept)).

- **Minimal Configuration (`mriya.toml`):** The MVP supports a minimal config
  file to hold settings like cloud credentials and defaults. For example, a
  `mriya.toml` might define a profile for Scaleway:

```toml
[profile.scaleway]
api_token      = "<SCW_API_TOKEN>"
project_id     = "<SCW_PROJECT_ID>"      # Project to bill the VM
default_zone   = "fr-par-1"              # e.g. Paris zone
default_type   = "DEV1-S"                # Instance type (small dev instance)
default_image  = "ubuntu_focal"          # Base image name or ID
ssh_public_key = "~/.ssh/id_rsa.pub"     # Path to SSH pub key to use on VM
```

In MVP, the **Scaleway API token** and a **project ID** are required to
authenticate and scope API calls. The optional organization ID is used only to
filter the project-scoped image lookup: the Instances API accepts precisely one
of `project` and `organization` on create, marks `organization` deprecated, and
rejects a body containing both, so Mriya sends `project` alone and never the
organization ID in a create request. We also allow configuration of the default
instance type and image to use for the test VM. The `ssh_public_key` is the key
that will be injected into the VM for SSH access – on Scaleway this can be done
by referencing an SSH key that’s been added to the account or by using
cloud-init user-data (though in v0 we might simply rely on the key being
pre-registered in the Scaleway console). Mriya will read this config to know
how to start the VM. The config format is designed to be extensible for other
providers in future versions (each under its own profile section).

**Rationale:** Focusing on Scaleway and a basic end-to-end flow keeps the
initial implementation manageable. At this stage we validate that we can
programmatically create a cloud instance, copy project files, run a command,
and destroy the instance – essentially **proving the concept of “teleporting” a
working directory to the cloud and executing tests remotely**. We expect to
learn about baseline performance (e.g. how long setup and teardown take) and
identify any pain points (like large file transfer overhead or slow
provisioning) that will guide subsequent optimizations.

### Directory sync decision (December 2025)

- Adopt `rsync -az --delete --filter=":- .gitignore" --exclude .git` so Git
  ignore rules apply to both transfer and deletion. The pattern matches both a
  `.git` directory and a linked worktree's `.git` file, so neither is
  transferred or deleted at the destination. Ignored caches (for example
  `target/`) are left intact on the remote to enable incremental builds.
- Wrap rsync and SSH execution in a `Syncer` orchestration layer that returns
  the remote command’s exit code unchanged, allowing the CLI to mirror the
  remote status.
- Centralize SSH flags (port, batch mode, host-key checking, known hosts path)
  in `SyncConfig` so environments with stricter host verification can enable it
  without code changes.
- Encode rsync's `--rsh` value token by token with rsync's own quoting rules:
  double-quote each executable and argument and double every embedded double
  quote. rsync parses that string itself, splitting on single spaces and
  treating doubled quotes as literals, with no backslash escapes, so a raw
  space-joined value could split a configured path or option into extra SSH
  arguments (CWE-88). The direct SSH path already passes each option as its own
  argument, and both paths deliver the same argv. The encoder and its reference
  decoder live in `src/sync/util/rsh.rs`.
- Always execute remote commands from the configured `remote_path` by
  wrapping the SSH invocation with `cd {remote_path} && …`, so callers do not
  need to prepend a directory change manually after syncing.
- Keep sync configuration under the `MRIYA_SYNC_` prefix via `ortho-config` so
  users can override the rsync/ssh binaries, SSH user, and remote path without
  changing code.

### Volume attachment decision (December 2025)

- Implement volume attachment as an optional configuration
  (`SCW_DEFAULT_VOLUME_ID` or `default_volume_id` in `mriya.toml`) that
  attaches a pre-existing Block Storage volume to the instance before power-on.
- Use the shared Scaleway lifecycle HTTP boundary for volume attachment. The
  request updates the server's volumes map, preserving the root volume at index
  "0" and adding the cache volume at index "1".
- Mount the volume after authenticated SSH is available, using a payload that
  reports the final mount-state result: it exits 0 when the path is a mount
  point afterwards (including when it already was), otherwise it creates the
  mount point and runs `sudo mount /dev/vdb /mriya`, then checks the path
  again. A mount that fails and leaves the path unmounted reports its own
  failure status, while a mount that reports success but leaves the path
  unmounted reports 1. A remote 255 is mapped to 1 so SSH's reserved status
  stays unambiguous. Mount stderr is not suppressed. An ordinary non-zero mount
  status degrades gracefully; a 255 or missing status is a transport failure
  that aborts the run. Every resolved exit runs ownership-aware cleanup, which
  detaches preserved volumes before deleting owned resources and reports a
  detach it cannot confirm as residual rather than destroying the instance. Any
  cleanup failure is reported beside the primary failure.
- Device path `/dev/vdb` is used because Scaleway assigns block devices
  sequentially: root at `/dev/vda`, first additional volume at `/dev/vdb`.
- Add `volume_mount_path` to `SyncConfig` (default `/mriya`) to allow
  customization of where the cache volume is mounted.
- Reject an exact-transfer destination that equals or nests inside the cache
  mount before the cache is mounted or any tree is transferred. The configured
  destination and mount are normalized lexically before provisioning, resolved
  on the guest with `realpath -m` after readiness and before the mount, and
  revalidated after the mount before any exact transfer, because mounting the
  volume can change how a guest symlink resolves. Comparison arm directories
  are resolved the same way even without a cache volume, and two arms that
  resolve to the same or nested directories are rejected before any transfer,
  because the second exact transfer would otherwise overwrite the first arm's
  files. A guest path resolution stopped at the declared lifetime is classified
  `expired` and tears the instance down, rather than being recorded as an
  invalid destination. A rejected destination leaves the retained cache and any
  existing arm data intact. An exact rsync transfer deletes entries the staged
  tree does not contain, so this check is what keeps a recorded run or a
  comparison from pruning the cache or corrupting an arm.
- Classify the SSH and wrapper result of per-arm target preparation rather
  than discarding it. A non-zero SSH exit or wrapper failure stops the
  comparison as a failure, and a wrapper deadline stop is classified as
  `expired`; both tear the instance down before any arm transfer or workload.
  The guest command keeps its best-effort policy for directory creation inside
  the guest shell.
- Volume ID flows through the configuration layer (`ScalewayConfig`) to
  `InstanceRequest` and is processed during the create flow, before the
  instance is powered on.

### Boot volume decision (26 November 2026)

- Model boot storage in a provider-neutral `src/boot_volume/`: the storage
  type (`l_ssd` or `sbs_volume`), the profile's request, the resolved plan with
  its compatibility-default provenance, the reported root volume, and the
  allocation pairing the plan with what was bought. The `Backend` port names
  the plan without importing Scaleway types.
- Keep the boot disk and the retained cache volume on separate fields and
  separate report lines. `default_volume_id` is the cache; it never selects the
  boot disk.
- Units: boot sizes are decimal gigabytes (10^9 bytes) on the configuration
  surface, bytes in provider payloads, and both in reports. The cache volume's
  `volume_init_size_gb` keeps its binary GiB conversion because it is a
  different setting with a different unit.
- Validate against the zone product catalogue
  (`GET /instance/v1/zones/{zone}/products/servers`, paginated) and the image's
  own root volume. The rule order is architecture, storage availability, size
  bounds, then 512-byte alignment. `volumes_constraint` bounds the total size
  of the type's local volumes, `per_volume_constraint.l_ssd` bounds one local
  volume, so a local root must satisfy both (the intersection);
  `capabilities.block_storage` reports Block Storage support.
- Resolve image storage compatibility by exact provider identifier: `l_ssd` is
  local, `sbs_snapshot` and `sbs_volume` are Block Storage, `unified` is both.
  Every other value, including the deprecated `b_ssd` and `scratch`, is refused
  by name rather than assumed compatible. The image list is followed page by
  page to its empty end marker, so a compatible image on a later page is not
  mistaken for an absent one.
- Compatibility default: local at the largest capacity both the type's local
  range and its total-local range allow when the type offers local storage and
  the image can back it, mirroring the documented behaviour for a marketplace
  image ID; otherwise Block Storage at the larger of the image root and 10 GB,
  rounded up to a whole gigabyte and kept inside the provider-wide Block
  Storage range. Block Storage is bounded by that range alone: the first-party
  CLI does not count SBS disks against `volumes_constraint`, so applying the
  type's general range to SBS could refuse disks that client would otherwise
  send. The API's own SBS contract remains unverified. Each defaulted setting
  is recorded on the plan and printed with its own reason.
- Named constants and their sources (defined in the Scaleway adapter and
  supplied to the resolver through `InstanceStorageOffer`):
  - `SBS_MIN_SIZE_BYTES = 5 GB` and `SBS_MAX_SIZE_BYTES = 15 TB`: Scaleway
    Block Storage FAQ, <https://www.scaleway.com/en/docs/block-storage/faq/>.
  - `SBS_DEFAULT_FLOOR_BYTES = 10 GB`: Scaleway Instances API, "Creating an
    Instance: the volumes object", which states an image label defaults to an
    `sbs_volume` "the size of the OS (typically 10GB in most cases)".
  - `SIZE_ALIGNMENT_BYTES = 512`: the `VolumeServerTemplate.size` field
    documents "must be a multiple of 512". A whole decimal gigabyte is
    512 * 1_953_125, so every size derived from whole gigabytes is aligned by
    construction; the check exists for catalogue-derived sizes.
- Send the plan as an explicit `volumes["0"]` entry carrying `volume_type`,
  `size`, and `boot: true`, and omit `name` and `base_snapshot`: the documented
  "create a volume from a snapshot of an image" case leaves both optional and
  derives the snapshot from `image`.
- Read the reported root back. A local root's size and type come from the
  create response; a Block Storage root's size comes from
  `GET /block/v1/zones/{zone}/volumes/{id}`, because the Instances API does not
  report it reliably. A reported type or size that differs from the plan fails
  the create.
- Decode the create response with a local minimal model. The provider's full
  server response type can drop the `boot` flag on volume entries, which is the
  field that identifies the root volume, so it cannot answer the question
  capture asks.
- Record the server, every public address the create response reports in
  either its singular or list field, and the root identifier it reported in the
  run's ownership ledger as soon as the create response names them, before any
  storage-family lookup awaits and before user-data, attachment, or power-on
  can fail. Only a body decoded from the create response supplies create-time
  root evidence. If a decoded success response reports no usable root, or
  records a server without a reported root identifier, the server and the
  unproven-root marker are written in one durable snapshot and the create fails
  with an unknown allocation outcome; a later attachment map, whether empty or
  naming a replacement volume, is not create-time evidence. The root's resolved
  family is recorded in a second durable write; if the lookup is cancelled or
  fails, the original identifier stays durable and the allocation remains
  unresolved, so cleanup and journal replay keep the original evidence and do
  not settle while its removal is unverified. A server recovered by tag
  reconciliation or a later re-read is a later observation: it may record its
  server and addresses, but not a slot-zero volume or a replacement root
  identifier; with no already-recorded reported root identifier, it is marked
  unproven in the same snapshot. The original `reported_root_id` is preserved
  against later observations. Before deleting any owned server, cleanup
  resolves and verifies that reported root through identity- and scope-checked
  presence reads of both volume APIs even when the server no longer reports it.
  A Block Storage GET 404 is never treated as proof of the Instances family;
  two confirmed absences settle without a family guess, overlapping
  representations must agree, and either failed read keeps the allocation
  unknown and leaves the server undeleted. A post-POST failure then returns the
  original error, and the run's single top-level exit cleans up from the ledger
  through the shared provisioned scope; nothing deletes a server from inside
  the create path except two guarded rollbacks: the user-data failure, which
  runs while nothing persistent is attached, and the recovered identifier from
  an unreadable create, which records the server first and verifies its absence
  only when the create response itself reported its root volume and every
  reported public-address entry could be accounted for. An unreadable create
  recovers public-address entries independently: a well-formed entry or one
  with a usable identifier is recorded before rollback, while an entry with no
  usable identifier keeps the server and leaves the allocation unresolved with
  no DELETE. The decoded path applies the same guard: every reported entry with
  a missing, null, or blank identifier, or an allocation type that cannot be
  verified, is recorded in `unaccounted_public_addresses` and sets
  `public_addresses_unaccounted` in the same durable snapshot as the server and
  reported root before any await, and an unverified type is recorded as
  borrowed rather than owned. Repeated reports of one identifier across the
  list and legacy single field are reconciled before ownership is assigned: the
  address is owned only when every report agrees it is dynamic, so a missing or
  contradicting type keeps it borrowed and unaccounted, independent of field
  order, and cleanup retains an address listed as unaccounted even when an
  older journal also recorded it as owned; an older guard-only journal with no
  per-address entries retains every owned address because any of them could be
  the unaccounted allocation. An owned address is released only when the
  provider reports it dynamic and the journal does not record it static: an
  earlier build could keep one report of a contradictory address and record it
  owned with no guard, and journal version 1 cannot tell that writer from the
  current one, so a static provider report or recorded static entry is retained
  as residual without a delete request. The create returns an unknown
  allocation outcome before its root lookup or rollback, and cleanup and replay
  keep an owned server undeleted, powering it off and reporting it as residual,
  until every entry is resolved. An unresolved entry stays borrowed, so cleanup
  preserves it. An unreadable create with no usable create-time root, a decoded
  response that omitted its root, and a tag-reconciled server with no recorded
  root all write the server and the unproven-root marker into one durable
  ledger snapshot before any teardown read awaits, leaving the allocation
  unresolved instead of deleting the only route to it; immediate cleanup and
  `mriya recover` replay both keep the server undeleted while that marker is
  set, power a retained server off without deleting it, and report its
  identifier and zone as residual. An operator may resolve the guard with
  `mriya recover --resolve-unproven-root TAG=VOLUME_ID|TAG=removed`: the first
  form records operator-verified root evidence for identity-checked resolution,
  while the second records that the unproven root was removed and still treats
  every unrecorded attachment as borrowed. Both clear the marker and, when no
  public-address guard remains, the unknown-outcome flag in one durable
  snapshot without inferring ownership from a replacement volume in slot `"0"`.
- An unaccounted public-address guard is resolved only by operator evidence:
  `mriya recover --resolve-unaccounted-address TAG=IP_ID|TAG=removed`. The
  first form records one owned dynamic address and may be repeated once per
  recorded unaccounted address for the same tag; the guard and, when no
  unproven-root marker remains, the unknown-outcome flag clear in one durable
  snapshot only after the last entry is resolved. It cannot resolve an
  unknown-count entry, which records a guard-only journal or a malformed create
  field whose address count cannot be established. The second form confirms all
  the unaccounted addresses for that tag and their server were removed without
  inventing an identifier, and clears every entry and, when no unproven-root
  marker remains, both flags. Neither form infers ownership from a later
  attachment map. Resolving one guard therefore never clears the shared
  unknown-outcome flag while the other still blocks cleanup and journal
  clearance.
- A cache volume is recorded as retained before its attach PATCH, and the
  ledger durably marks the attachment uncertain before the PATCH is sent. An
  attachment failure is classified by HTTP status: a 4xx response is a
  definitive rejection and clears the marker, while a transport error or a 5xx
  status proves neither that the PATCH applied nor that it did not, so the
  marker, cache record, and server are retained for cleanup. Cleanup refuses to
  delete a server while an uncertain cache is not observed in its attachments,
  and clears the marker only after a verified detach. On a power-on failure
  after attachment, the cache is detached and a fresh server read confirms it
  is gone before the failed-create delete proceeds; a rejected or
  still-attached read-back leaves the server running.
- Declare `volume_type` on both entries of attach and detach PATCH bodies, from
  each volume's storage family: the provider requires it for Block Storage and
  rejects it for local volumes. A server accepts only volumes from its own
  family, so the root's type also names the cache's.

Unverified values, recorded rather than assumed:

- The image-root vocabulary is only partly documented. `unified` is marked
  deprecated in the schema yet still mapped to both storage kinds; a live image
  reporting it must be checked before that mapping is relied on.
- The Block Storage bounds are read from the FAQ rather than the schema; the
  schema does not publish a size range.
- Deleting a server through the Instances API is documented in the Block
  Storage FAQ as deleting all attached local and Block Storage volumes, while
  the Instances API notes say an `sbs_volume` is only detached. Cleanup does
  not rely on either: it records the root by family and deletes it through the
  API that owns it, confirming absence with a listing.
- The `sbs_volume` boot template is documented as optional
  `volume_type`/`size`/`boot` derived from `image`, but creating a Block
  Storage boot disk this way is not exercised by any example in the public
  documentation. The live check is what proves it.

### Cache routing decision (December 2025)

- Route build caches to the attached volume by exporting language-specific
  environment variables in the remote session, gated by a `mountpoint -q` check
  to avoid polluting runs when the volume is not mounted.
- Default Rust routing sets `CARGO_HOME`, `RUSTUP_HOME`, and `CARGO_TARGET_DIR`
  under the configured `volume_mount_path` so repeated `cargo test` runs reuse
  compiled artefacts with unchanged source.
- Provide a `SyncConfig` toggle `route_build_caches` (default `true`) so users
  can opt out when debugging cache behaviour or when the mount point is shared
  with other tooling.

### Test janitor decision (December 2025)

- Integration tests may be interrupted (panic, Ctrl+C, CI cancellation),
  leaving cloud resources behind. To mitigate this, introduce a janitor binary
  that sweeps resources tagged for a specific test run and verifies the set is
  empty afterwards.
- The test harness generates a unique run ID via `uuidgen` and exports it as
  `MRIYA_TEST_RUN_ID`. Instances created during the run are tagged with
  `mriya-test-run-<id>`.
- The janitor uses the Scaleway CLI (`scw`) to list candidate servers (scoped
  to the configured project) and deletes only those that include the test run
  tag. In the default test-run mode, server deletion is performed with
  `with-volumes=none` to avoid deleting user-managed persistent cache volumes;
  tagged volumes (if any are created in future phases) are deleted separately.
- The Makefile target `make scaleway-test` runs a pre-sweep, executes the
  Scaleway integration suite, and ensures a post-sweep runs via a shell `trap`
  so cleanup executes even when tests fail.

### Volume-configuration lock decision (December 2026)

- `mriya init` can record the cache volume in `mriya.toml` while
  `mriya recover` is deleting the volumes an interrupted run owned. Deleting
  the volume the operator just configured would destroy the cache, so both
  paths take an exclusive advisory lock on a `.<file>.lock` file beside the
  selected configuration before their check-and-act.
- The lock is an OS advisory lock taken on a `cap_std` capability handle
  through `rustix::fs::flock`. `std::fs::File::lock` would escape the handle to
  a raw descriptor and bypass the capability-based filesystem policy the
  Whitaker suite enforces, so `rustix` is a direct dependency for this one use.
  The lock file is never unlinked, because removing a locked file would let a
  third process lock a new inode beside it and acquire a second lock.
- `rustix::fs::flock` is Unix-only, so each target takes an equivalent
  cross-process exclusive lock behind a `#[cfg]` function and the guard API
  stays the same. Windows clones the capability handle, converts the clone to a
  standard handle, and takes the standard library's exclusive lock, which is
  `LockFileEx` there. There is no no-op and no in-process mutex fallback: an
  in-process mutex cannot serialize separate `mriya init` and `mriya recover`
  processes, so a fallback would leave the check-and-act race this lock exists
  to close. Only a clone is converted, so the guard's capability handle keeps
  the lock alive.

### Remote execution flow decision (December 2025)

- Keep the system `ssh` client for MVP and stream stdout/stderr via a
  streaming command runner so local output mirrors the remote console.
- Preserve remote exit codes verbatim in `mriya run`; when the local `ssh`
  process ends without a status (for example, because a signal terminates it),
  exit with code 1 and surface the missing status to the user. A remote command
  killed by a signal is reported as 128 plus the signal number when the remote
  shell forks (as it does with the default cache-routing preamble), and as 255
  when the shell replaces itself with the command; both are returned unchanged.
- Load Scaleway and sync configuration via `ortho-config` defaults, config
  files, and environment variables without consuming unrelated CLI flags from
  `mriya run` itself.
- Execute remote commands from the configured `remote_path` so callers do not
  need to prefix `cd` manually.

### SSH readiness decision (30 November 2026)

The backend's readiness wait proves only that TCP port 22 accepts a connection.
A first-boot script can install the configured account's key several seconds
later; a measured scratch build found authentication unavailable for about five
seconds after the port opened. Treating TCP reachability as readiness let a run
proceed into rsync and fail with `Permission denied (publickey)`.

- Keep `Backend::wait_for_ready` as a TCP pre-gate with an unchanged signature.
  Its documentation now says explicitly that it proves reachability only.
- Add one authenticated gate at the orchestrator layer, after backend readiness
  and before any remote work. It runs `true` as the configured user and treats
  only exit status 0 as ready.
- Start one absolute 300-second bootstrap deadline before the backend's
  public-IP and TCP waits and cap the backend wait with it. A backend wait that
  outlives the deadline fails the run and attempts to destroy the instance
  after detaching a configured cache volume; a failed detach retains the
  instance. Authentication receives only what remains of the deadline, probes
  every five seconds, and stops when it expires, so a host cannot spend a full
  TCP budget and then a second full budget on authentication. A probe is
  bounded by the remaining budget when the runner honours per-call deadlines; a
  runner that ignores them can outlive the deadline, and the gate rejects that
  late result. No probe starts after the deadline.
- Retry every completed non-zero probe, including status 255. Report a timeout
  with the user, host, port, identity, attempt count, and last status and
  stderr.
- Run the same gate in `mriya init` before `mkfs.ext4`, so a helper instance is
  not used before its configured user can authenticate.
- Classify the cache mount by its own exit status inside the sync adapter.
  `Syncer::mount_cache` returns a typed `CacheMountOutcome`, and a remote 255
  is mapped to 1 in the remote payload so the SSH client's reserved status
  remains unambiguous. Ordinary non-zero mount statuses are best-effort; 255 or
  a missing status aborts the run. Every resolved exit runs ownership-aware
  cleanup, which detaches preserved volumes before deleting owned resources and
  reports a detach it cannot confirm as residual rather than destroying the
  instance. Any cleanup failure is reported beside the primary failure. The run
  layer observes the typed outcome and never matches a raw SSH status.

The resulting provisioning order is:

```mermaid
sequenceDiagram
    participant O as Orchestrator
    participant B as Backend
    participant H as Instance
    O->>B: create(request)
    B-->>O: handle
    O->>B: wait_for_ready(handle)
    loop TCP accepts or backend TCP limit
        B->>H: connect to ssh_port
    end
    B-->>O: networking
    loop authenticated or remaining budget
        O->>H: ssh user@host true
        H-->>O: exit status
    end
    O->>H: mount cache volume
    break SSH transport failure during mount (255 or no status)
        O->>B: detach cache volume
        alt detach fails
            Note over O,B: instance retained, detachment not confirmed
        else detach succeeds
            O->>B: destroy(handle)
        end
    end
    Note over O,H: ordinary mount failures continue best effort
    O->>H: rsync workspace
    O->>H: optional cloud-init wait
    O->>H: remote command
    O->>B: destroy(handle)
    Note over O,B: failed work detaches first, completed work does not
```

### Implementation status (25 December 2026)

- **Backend API boundary:** Every lifecycle request uses one shared HTTP
  boundary in `src/scaleway/lifecycle/http.rs`, with configurable Instance and
  Block Storage API bases, a 30-second per-request timeout, and status-and-body
  provider errors. That covers catalogue and image lookup, the single-instance
  read used by detachment, instance creation and user-data upload, volume
  creation and attachment or detachment, snapshot listing, power-on, and
  deletion. `scaleway-rs` has been removed; see
  [ADR 003](adrs/adr-0003-scaleway-http-boundary.md).
- **Configuration:** Credentials and defaults are layered via `ortho-config`
  with the `SCW_*` prefix. The loader honours defaults (zone `fr-par-1`, type
  `DEV1-S`, image label `Ubuntu 24.04 Noble Numbat`, arch `x86_64`) and merges
  files, environment, and CLI flags. Missing `SCW_SECRET_KEY` or project IDs
  fail fast during validation.
- **Lifecycle contract:** Creation reads the zone product catalogue, validates
  the boot-volume plan against it and the image, resolves the freshest image ID
  matching the requested label and architecture in the target zone, sends the
  plan as an explicit boot entry, uploads configured cloud-init user-data while
  the server is stopped, reads the root volume back and verifies it, attaches
  the cache volume, and powers the server on with a public routed IP so SSH is
  reachable. Readiness polling runs every 5 seconds, using a 5-minute polling
  deadline, and requires a `running` state with a parseable public IP.
- **Teardown verification:** Destruction calls the Instances API delete
  endpoint then polls until the server stops being listed, failing the
  integration test if the server is still listed at the deadline. Failed work
  detaches a configured cache volume before destroy and retains the instance
  when detachment cannot be confirmed; a completed run destroys without
  detaching. Volumes and IP addresses are not inventoried; see the status notes
  below. Integration coverage provisions the smallest shape (`DEV1-S`) to keep
  cost and blast radius low.
- **Environment boundary:** Process-environment reads go through
  `mockable::Env`, injected at each boundary and defaulting to `DefaultEnv` at
  the entry points. The decision is recorded in
  [ADR 002](adrs/adr-0002-environment-access.md); its guiding rule is that a
  value the program cannot decode is an error naming the file it was needed
  for, not a silent pass-through.

#### Status notes (30 November 2026)

- **Create and user-data follow the provider contract:** the create-server body
  omits `stopped` and `cloud_init`, which a live report on 7 November 2026
  found the Instances API rejecting as extra keys
  ([issue #176](https://github.com/leynos/mriya/issues/176)). A server created
  without `stopped` is returned powered off. Cloud-init user-data is uploaded
  through `PATCH /instance/v1/zones/{zone}/servers/{id}/user_data/cloud-init`
  with `Content-Type: text/plain` after creation and before the cache volume is
  attached or power-on is requested. A create response that is not `stopped` is
  rolled back by powering the server off with an advertised action, confirming
  the `stopped` state, deleting it, and polling until it is gone; a rejected
  upload on an already-stopped server skips the power-off and deletes directly.
  A server that disappears during the shutdown is not deleted, and one with no
  advertised stop action or a timed-out shutdown is left in place. A failed
  rollback reports both errors.
- **SBS-rooted responses decode offline, not live:** the earlier revision
  failed to parse SBS-rooted server responses after creation, because the
  previous response type required a `name` and a numeric `size` on every volume
  entry ([issue #177](https://github.com/leynos/mriya/issues/177)). The current
  local model requires neither: volume entries stay raw until a caller selects
  one, null defaults are tolerated, and root capture decodes only the boot
  entry. Offline coverage uses the fixtures in
  `src/scaleway/lifecycle/tests/fixtures/`, which model the v1 response shape
  and the recorded live failure but were not captured live. With #176 landed,
  live verification needs only a credentialed capture, which this environment
  did not have.
- **Allocation identity survives a parse failure:** a successful create whose
  response cannot be decoded records the recovered server, plus any root volume
  and public address the response reports, durably in the ownership ledger
  before rollback. Public-address entries are recovered individually: a
  well-formed entry or one with a usable identifier is kept so a surviving
  address can be released, while an entry with no usable identifier leaves the
  allocation unresolved with the server retained and no delete. Only the create
  response itself supplies create-time root evidence. When it reported no
  usable root volume, a refreshed teardown attachment map, whether empty or
  naming a replacement volume in slot zero, does not prove the original root:
  the server and the unproven-root marker are written in one durable ledger
  snapshot before that read awaits, and the allocation stays unresolved, with
  no delete, so the route to the root is not lost and later cleanup or recovery
  replay keeps the server undeleted. A proven create-time root with every
  public-address entry accounted for lets rollback delete the server and
  confirm its absence with an identity-checked read. A confirmed absence returns
  `ScalewayBackendError::UnreadableCreateResponse`, carrying the recovered
  server identifier and zone as fields; a recording, address-recovery, or
  verification that cannot settle the outcome marks the ledger unknown and
  returns `ScalewayBackendError::AllocationOutcomeUnknown` instead. A blank or
  unsafe identifier is treated as unrecoverable, so no delete is aimed at a
  value that could name a different server. A case whose response is lost
  entirely is reconciled by the run's allocation tag, and the journal keeps the
  outcome unknown for `mriya recover` when that finds nothing.
- **Deleting a running server is refused by the provider:** a live report found
  the raw `DELETE /servers/{id}` rejected with `precondition_failed` while the
  server was running. Ownership-aware cleanup therefore powers the guest off
  with the advertised action, confirms the `stopped` state (or a confirmed
  absence), and only then detaches preserved volumes and deletes the server.
  The postconditions are asserted against a loopback provider API; no live run
  of this revision has confirmed them.
- **Cache survival through teardown:** cleanup detaches every retained or
  borrowed volume before deleting a server, because an API deletion can delete
  attached volumes. A detach it cannot confirm leaves the server in place and
  is reported as residual; the cache is never traded for a clean report.
- **Volume creation contract:** Cache volumes are still created by posting to
  the Instances API volume endpoint with the hard-coded `b_ssd` type, and the
  format command assumes the `scsi-0SCW_BSSD_` device prefix. Scaleway's
  changelog records the removal of new Block Storage creation through the
  Instances API on 30 April 2025, so this path rests on a retired creation
  contract. Attachment remains at the documented server boundary, but the
  payload carries only the volume identifier and boot flag. The Instances API
  expects a `volume_type` for an existing `sbs_volume`; the attach payload now
  declares it from the server's root family. Creation migration is tracked in
  [issue #153](https://github.com/leynos/mriya/issues/153).
- **Boot storage is explicit:** Mriya resolves a boot-volume plan against the
  zone catalogue and the image, sends it as `volumes["0"]`, reads the created
  root back, and reports it. A historical live inspection on 7 November 2026,
  made with scratch patches for #176 and #177 so that a server could be
  created, found the provider's implicit 10 GB SBS root volume with 5.9 GB free
  after boot; that observation motivated the change recorded in
  [issue #155](https://github.com/leynos/mriya/issues/155).
- **Teardown is ownership-aware:** each run records its allocations in a
  journal-backed ledger, and cleanup deletes only what the ledger marks owned,
  confirming each absence with an identity-checked listing. Servers, both
  volume families, and routed public addresses are covered; retained and
  borrowed volumes are confirmed present and detached. An owned public address
  is released only when the provider reports it dynamic and the journal did not
  record it static; a static report or recorded static entry is retained as
  residual without a delete request, covering unguarded journals an earlier
  build wrote after contradictory address metadata. A root volume is owned only
  when the create response reported that identifier; a volume merely occupying
  slot `"0"` in a later listing is borrowed and preserved, and a server
  recovered by tag reconciliation without a reported root keeps the
  unproven-root marker so cleanup retains the server rather than settling an
  unaccounted root; a retained server is powered off and reported as residual
  with its identifier and zone until an operator supplies
  `--resolve-unproven-root TAG=VOLUME_ID|TAG=removed`. A memory-only cache
  attachment, IP, or volume record is re-planned and persisted before any
  server delete, including on cleanup retries. A create whose response is lost
  is reconciled by its allocation tag, including a volume create whose request
  times out, which stays pending rather than being treated as a refusal; a
  journal left by a crash or an interrupted cleanup is replayed by
  `mriya recover`. A current recovery publishes a migration fence at the legacy
  claim path and migrates a replayable version-1 journal before granting its
  claim: the journal's logical path becomes a migration barrier directory
  holding `record.json` at version 2, published by atomic exchange where
  supported and by rename-aside otherwise. An older reclaimer cannot load the
  barrier, rename a file over it, or list it, so one that already loaded the
  version-1 record cannot rewrite the journal or start cleanup beside the new
  claim. Replayable covers an exited owner and a forced ownerless or
  unidentified-owner journal, since the older build also accepts `--force`; a
  live owner is never migrated. Hidden backup and staging artefacts left by an
  interrupted rename-aside publication are still listed as the logical journal,
  and the next claim promotes the staged barrier or restores the backup before
  replay. Obsolete artefacts are renamed to a retired name that listing and
  repair ignore before deletion, and settlement retires them before removing
  the logical journal, so a failed deletion cannot restore an old record. An
  older recovery already inside cleanup cannot be stopped by the barrier, so
  the user guide documents the operator quiescence procedure required before a
  mixed-version recovery and on hosts without atomic exchange. The live
  inventory scenarios compare provider listings around a run but have no
  recorded executed result.
- **Shared teardown scope:** `src/provisioned/` is the one post-handle scope
  shared by run and init. `RunError::Mount { message, source }` reports a mount
  invocation failure, and `RunError::Teardown { completed, source, warnings }`
  carries the completed run and its notes so the presentation layer reports the
  preserved remote status and the CLI exits 1. The scope's teardown step runs
  the ownership-aware cleanup, so a resolved outcome cleans up exactly once.
  `mriya init` promotes a formatted volume to `Retained` before cleanup, so the
  cache is detached and preserved rather than deleted with the helper. See
  `docs/developers-guide.md` and `docs/migration-0.2.0.md`.
- **Volume size is binary:** root-level `volume_size_gb` is multiplied by 1024³
  in `src/init/helpers.rs`, so the configured number counts gibibytes (GiB),
  not decimal gigabytes. The `_gb` and `_GB` identifiers keep their current
  spelling for compatibility.

#### Run provenance and paired comparisons (30 November 2026)

A run cannot ask the guest which commit it is building: `.git` is never
transferred. Provenance is therefore collected locally, frozen before transfer,
and recorded in a versioned JSON manifest.

- **Staging.** A recorded run copies the working tree into a private (`0700`)
  temporary directory through the configured `rsync` with the same `.gitignore`
  filter and `.git` exclusion an ordinary sync uses. A ref arm is resolved with
  `git rev-parse --verify --end-of-options`, materialized with `git archive` and
  `tar -xf`, and refused when the commit declares submodules through
  `.gitmodules` or a gitlink. Every extracted path is verified against its
  committed blob, so attribute-driven omission (`export-ignore`) or alteration
  (`export-subst`, `ident`, end-of-line conversion) is refused. A staged
  working tree is a copy, not a point-in-time snapshot.
- **Canonical digest.** The staged tree is walked without following symlinks.
  Entries are sorted by raw path bytes and encoded as JSON; the digest is
  SHA-256 over that encoding. Each entry records its kind, Unix mode, size, the
  SHA-256 of a regular file, and a symlink's target. A path that is valid UTF-8
  is recorded as text and any other path as lowercase hex with `path_is_hex`
  set; a symlink target follows the same rule with `target_is_hex`. Present
  top-level lockfiles and toolchain files are recorded separately as pinned
  inputs. The encoding is lossless on Unix. On other platforms,
  `src/provenance/path.rs` falls back to `to_string_lossy()`, so distinct
  invalid-Unicode names can collapse to one text path and share digest input.
- **Exact transfer.** The staged tree is sent with
  `rsync -az --delete --checksum --delete-excluded`, `.git` excluded (matching
  both a `.git` directory and a linked worktree's `.git` file), and **no**
  `.gitignore` filter: the tree is already the filtered result, and
  re-filtering could drop a committed file that `git archive` legitimately
  produced. `--delete-excluded` also removes `.git` metadata already at the
  destination, so the guest sees only the staged tree. The remote command
  exports `MRIYA_SOURCE_COMMIT`, `MRIYA_SOURCE_DIRTY` and `MRIYA_SOURCE_DIGEST`
  before changing directory.
- **Manifest contract.** `RunManifest` is versioned by `schema` (currently
  `1`) and consists of a submitted-request section, one source record per arm,
  and nullable instance, host, cache, cloud-init and teardown sections. It
  records requested, resolved and provider-reported identity, the guest's CPU
  model, CPU count, kernel, architecture, memory and remote UTC clock, the
  created, ready, synced and finished timestamps, every invocation's command
  vector and timestamps, and the final outcome. Each source record names the
  comparison arm it ran as, so an arm label in an invocation resolves to
  exactly one commit and digest. The command vector is stored verbatim, so a
  secret must not be passed as a command argument; configuration values,
  secrets embedded in configuration, and command output are excluded, and
  cloud-init is represented by a digest and length. On Unix the writer sets a
  `0600` temporary file, syncs it, renames it into place and syncs the
  directory entry, so a reader sees a complete document or the previous one; on
  Windows it uses default filesystem permissions and sets no private ACL, so
  the destination directory must be owner-restricted. A directory-sync failure
  is reported unless the platform reports directory syncing as unsupported.
- **One-VM comparison.** `mriya compare` stages two named arms, provisions one
  instance, transfers each arm once to `<remote_path>/<arm>`, and runs an
  alternating schedule (odd rounds A/B, even rounds B/A) for at least five
  pairs. The first non-zero exit stops the schedule; teardown then runs and the
  workload's status becomes the command status. `CARGO_TARGET_DIR` is scoped
  per arm when cache routing is active, while other caches remain shared, and
  the manifest records that fact. A multi-step session mode was considered and
  rejected for this feature: a single process owns the instance from creation
  to teardown, so an abandoned session cannot outlive its bounded lifetime
  without a separate janitor sweep. The design direction is recorded in the
  issue's plan comment.
- **Lifetime model.** `max_lifetime_minutes` (default 120, valid 1–1440) is
  resolved before provisioning. The run identifier and expiry are sent as
  `mriya-run-<id>` and `mriya-expires-<unix-seconds>` tags. The local process
  checks the gate between lifecycle steps, records `expired` or `interrupted`,
  and tears the instance down; each remote invocation is also bounded in the
  guest with `timeout` for the remaining lifetime. The expiry tag is the
  backstop for a process that is killed outright: `mriya-janitor --expired`
  selects past-expiry instances, stops the guest, detaches their non-root
  volumes so retained caches survive, deletes the server, and re-lists servers
  and root volumes, exiting non-zero on any residual resource. A server whose
  root is the configured excluded volume is skipped. The boot volume is tagged
  with the run's ownership tags before the server is deleted, and a later sweep
  reclaims a tagged orphan volume that no surviving server lists as attached,
  even when the original server is gone. A root volume that survives the server
  delete is reclaimed by that sweep from the boot-volume identifier it
  observed; a residual that cannot be reclaimed is reported with the owning
  `mriya-run-<id>` tag. The excluded volume is never selected, and a dry run
  reports the orphan volumes it would delete. The provider expiry tag is the
  local deadline plus a ten-minute grace period, so a scheduled sweep cannot
  race the process's own teardown. `--dry-run` reports without deleting in
  either sweep mode.

### Scaleway HTTP boundary decision (15 October 2026; completed 25 December 2026)

Snapshot listing, the single-instance read, power-on, deletion, server
creation, volume creation, volume attachment and detachment, image and product
catalogue lookups, and the cloud-init user-data upload all use the shared HTTP
client through `src/scaleway/lifecycle/http.rs`; the client is defined in
`src/scaleway/lifecycle/mod.rs`. The private `instance_api_base` and
`block_api_base` fields default to Scaleway's official Instance and Block
Storage APIs and let tests substitute a loopback server. Every request has a
30-second per-request timeout, not a hard lifecycle timeout; `wait_timeout`
remains the polling-loop deadline. Volume detachment re-reads the instance
through that boundary so the caller supplies the root volume it preserves.
Image lookup was moved off the former SDK in
[ADR 003](adrs/adr-0003-scaleway-http-boundary.md), which also removes
`scaleway-rs` and its transitive `reqwest` 0.11 dependency. The readiness
wrapper groups its settings in `PollSettings`, and the production
`poll_for_public_ip` and `poll_until_gone` loops receive an instance-fetch
closure. The boundary preserves the HTTP status and body, or an explicit
unreadable-body detail, while each caller keeps its operation-specific error
variant (`Provider` for generic failures, `Rejected` for a readable 4xx create
refusal, `InstanceTypeUnavailable` for a matching type error,
`BlockVolumeReadFailed` for Block Storage reads, and the attachment and detach
variants with their numeric status), while an ambiguous create or volume-create
response is reconciled by allocation tag. No public error variants changed.

## Backend Abstraction Design

To support multiple cloud providers in the future, Mriya’s core should be
cloud-agnostic. We introduce a `Backend` abstraction – a Rust trait that
defines the minimal interface for a cloud backend driver. For the MVP, only a
**ScalewayBackend** implementation exists (wired to Scaleway’s API), but the
design anticipates others (Hetzner, DigitalOcean, AWS, etc.) in later versions.

### Class diagram

<!-- markdownlint-disable MD013 -->
```mermaid
classDiagram
    class Backend {
        <<trait>>
        +type Error
        +volume_type_name(volume_type BootVolumeType) String
        +preflight(request InstanceRequest) BackendFuture~BootVolumePlan, Error~
        +create(request InstanceRequest) BackendFuture~InstanceHandle, Error~
        +wait_for_ready(handle InstanceHandle) BackendFuture~InstanceNetworking, Error~
        +destroy(handle InstanceHandle) BackendFuture~(), Error~
    }

    class BackendFuture {
        <<type alias>>
        Pin~Box~dyn Future~Output = Result~T, E~~ + Send + 'a~~
    }

    class InstanceRequest {
        +String image_label
        +String instance_type
        +String zone
        +String project_id
        +Option~String~ organisation_id
        +String architecture
        +Option~String~ volume_id
        +BootVolumeRequest boot_volume
        +Option~String~ cloud_init_user_data
        +Option~String~ run_id
        +Option~u64~ expires_at_unix_seconds
        +validate() Result~(), BackendError~
        +builder() InstanceRequestBuilder
    }

    class InstanceRequestBuilder {
        +String image_label
        +String instance_type
        +String zone
        +String project_id
        +Option~String~ organisation_id
        +String architecture
        +new() InstanceRequestBuilder
        +image_label(value String) InstanceRequestBuilder
        +instance_type(value String) InstanceRequestBuilder
        +zone(value String) InstanceRequestBuilder
        +project_id(value String) InstanceRequestBuilder
        +organisation_id(value Option~String~) InstanceRequestBuilder
        +architecture(value String) InstanceRequestBuilder
        +volume_id(value Option~String~) InstanceRequestBuilder
        +boot_volume(value BootVolumeRequest) InstanceRequestBuilder
        +cloud_init_user_data(value Option~String~) InstanceRequestBuilder
        +run_id(value Option~String~) InstanceRequestBuilder
        +expires_at_unix_seconds(value Option~u64~) InstanceRequestBuilder
        +build() Result~InstanceRequest, BackendError~
    }

    class InstanceHandle {
        +String id
        +String zone
        +Option~BootVolumeAllocation~ boot_volume
        +Option~ProvisionedDetails~ provisioned
    }

    class InstanceNetworking {
        +IpAddr public_ip
        +u16 ssh_port
    }

    class BootVolumeRequest {
        +Option~BootVolumeType~ volume_type
        +Option~u32~ size_gb
        +validate() Result~(), BootVolumeError~
    }

    class BootVolumePlan {
        +BootVolumeType volume_type
        +u64 size_bytes
        +CompatibilityDefault compatibility
    }

    class BootVolumeAllocation {
        +String id
        +BootVolumeType volume_type
        +Option~u64~ size_bytes
    }

    class ProvisionedDetails {
        +Option~String~ submitted_image_id
        +Option~String~ provider_image_id
        +Option~String~ provider_image_name
        +Option~String~ reported_commercial_type
    }

    class BackendError {
        <<enum>>
        +Validation(String)
        +InvalidValue(String)
    }

    class ScalewayConfig {
        +Option~String~ access_key
        +String secret_key
        +Option~String~ default_organization_id
        +String default_project_id
        +String default_zone
        +String default_instance_type
        +String default_image
        +String default_architecture
        +load_from_sources() Result~ScalewayConfig, ConfigError~
        +load_without_cli_args() Result~ScalewayConfig, ConfigError~
        +as_request() Result~InstanceRequest, ConfigError~
        +validate() Result~(), ConfigError~
    }

    class ConfigError {
        <<enum>>
        +MissingField(String)
        +Parse(String)
    }

    class ScalewayBackend {
        -String instance_api_base
        -String block_api_base
        -ScalewayConfig config
        -Option~String~ test_run_id
        -u16 ssh_port
        -Duration poll_interval
        -Duration wait_timeout
        +new(config ScalewayConfig) Result~ScalewayBackend, ScalewayBackendError~
        +default_request() Result~InstanceRequest, ScalewayBackendError~
        -resolve_image_id(request InstanceRequest) Result~String, ScalewayBackendError~
        -list_instance(handle InstanceHandle) Result~Option~CreatedServer~, ScalewayBackendError~
        -power_on_if_needed(zone Zone, instance InstanceSnapshot) Result~(), ScalewayBackendError~
        -power_on_instance(zone Zone, instance_id String) Result~(), ScalewayBackendError~
        -fetch_instance(handle InstanceHandle) Result~Option~InstanceSnapshot~, ScalewayBackendError~
        -wait_for_public_ip(handle InstanceHandle) Result~InstanceNetworking, ScalewayBackendError~
        -wait_until_gone(handle InstanceHandle) Result~(), ScalewayBackendError~
        -delete_instance(handle InstanceHandle) Result~(), ScalewayBackendError~
    }

    class ScalewayBackendError {
        <<enum>>
        +Config(String)
        +Validation(String)
        +ImageNotFound label String arch String zone String
        +InstanceTypeUnavailable instance_type String zone String
        +Timeout action String instance_id String
        +MissingPublicIp instance_id String
        +ResidualResource instance_id String
        +Provider message String
    }

    class ReqwestClient {
        <<external>>
    }

    Backend <|.. ScalewayBackend
    Backend ..> BackendFuture : returns
    Backend ..> BootVolumePlan : preflight
    Backend ..> InstanceHandle : create
    Backend ..> InstanceNetworking : wait_for_ready
    InstanceRequest --> BootVolumeRequest : holds
    InstanceRequestBuilder --> InstanceRequest : builds
    InstanceHandle --> BootVolumeAllocation : holds
    InstanceHandle --> ProvisionedDetails : holds
    BackendError <.. InstanceRequest : returns
    ConfigError <.. ScalewayConfig : returns
    ScalewayConfig --> InstanceRequest : builds
    ScalewayConfig --> ConfigError : uses
    ScalewayBackend --> ScalewayConfig : holds
    ScalewayBackend --> ReqwestClient : shared lifecycle HTTP boundary
    ScalewayBackend ..> ScalewayBackendError : returns
    ScalewayBackend ..> InstanceRequest : consumes
    ScalewayBackend ..> InstanceHandle : returns
    ScalewayBackend ..> InstanceNetworking : returns
    ScalewayBackendError <-- BackendError : From
    ScalewayBackendError <-- ConfigError : From
```
<!-- markdownlint-enable MD013 -->

**`Backend` Trait – Minimal Interface:** The trait covers the VM lifecycle and
the boot-volume plan a manifest records. Every operation returns a boxed,
`Send` future (`BackendFuture`) so one trait can be implemented by an HTTP
adapter without leaking its client type:

```rust
pub trait Backend {
    type Error: std::error::Error + Send + Sync + 'static;

    fn volume_type_name(&self, volume_type: BootVolumeType) -> String {
        volume_type.label().to_owned()
    }

    fn preflight<'a>(
        &'a self,
        request: &'a InstanceRequest,
    ) -> BackendFuture<'a, BootVolumePlan, Self::Error>;

    fn create<'a>(
        &'a self,
        request: &'a InstanceRequest,
    ) -> BackendFuture<'a, InstanceHandle, Self::Error>;

    fn wait_for_ready<'a>(
        &'a self,
        handle: &'a InstanceHandle,
    ) -> BackendFuture<'a, InstanceNetworking, Self::Error>;

    fn destroy(&self, handle: InstanceHandle) -> BackendFuture<'_, (), Self::Error>;
}
```

- `volume_type_name` names a boot-volume kind in the provider's vocabulary so
  a manifest records the provider's own identifier (`l_ssd` for Scaleway)
  without the run layer depending on a specific backend.

- `preflight` resolves and validates the boot-volume plan without creating a
  billable resource. It is advisory: `create` applies the same rules again on
  its own inputs, and a standalone `create` never depends on a prior
  `preflight`. The resolved plan is what a manifest records.

- `create` provisions a new instance and returns an `InstanceHandle` carrying
  the instance ID, zone, the reported `boot_volume` and the `provisioned`
  provider details observed at create time.

- `wait_for_ready` blocks until the instance accepts TCP connections on its SSH
  port. It is a reachability pre-gate, not proof of SSH authentication: the
  orchestrator follows it with an authenticated probe as the configured user.

- `destroy` tears down the instance and verifies that the server has
  disappeared from the provider's listing. It does not inventory attached
  storage or public IP addresses; broader ownership-aware cleanup is tracked in
  #154.

Each backend implementation (Scaleway, Hetzner, etc.) will encapsulate the
provider-specific logic for these steps. For example, Scaleway’s `create_vm`
will call into `scaleway_api_rs` to create a server in a specific zone.
Hetzner’s might call the `hcloud` crate to create a server, DigitalOcean’s
would call their API (via a Rust SDK like the `digitalocean` crate), and AWS
could use the AWS SDK or `rusoto` to launch an EC2 instance. The trait method
signatures can be async (using `tokio`) if needed, since API calls are
network-bound.

**Handling Provider Differences:** While all cloud providers offer similar
primitives (instances, images, volumes, networks), there are important
differences:

- **Authentication & Initialization:** Scaleway requires an API token and
  project ID; AWS uses access keys and requires specifying region, etc. The
  config file’s profile sections will supply the necessary credentials for each
  backend. The `Backend` implementor can handle reading its credentials from
  the profile.

- **Instance Creation Options:** The parameters to create a VM vary. For
  Scaleway, we specify a commercial type (instance size) and an image ID or
  label([4](https://www.scaleway.com/en/developers/api/instances/#:~:text=Scaleway%20Project%20ID%20,Instance%20types%20and%20their%20IDs)).
  For Hetzner, a server type and an image (like an Ubuntu version) must be
  provided. DigitalOcean needs a droplet size, region, and an image slug (e.g.
  "ubuntu-20-04-x64"). AWS’s EC2 requires an AMI ID, instance type,
  subnet/security group, and an SSH key name. Our `CreateOpts` can abstract
  these (e.g. having fields for image, instance_type, region/zone, and an SSH
  key or user-data for keys). The Backend trait may not expose every parameter
  at first; instead it can use sane defaults from config. For example, the
  Scaleway backend might default to using the `default_type` and
  `default_image` from the profile if not overridden.

- **SSH Key Injection:** Each provider has a way to ensure the VM is accessible
  via SSH. Scaleway allows specifying an SSH key that’s already uploaded to the
  account, or one can add an **AUTHORIZED_KEY** tag on the instance with the
  public
  key([5](https://www.scaleway.com/en/docs/instances/reference-content/add-instance-specific-ssh-keys-using-tags/#:~:text=Using%20tags%20to%20add%20Instance,tags%20for%20each%20SSH%20key)).
  DigitalOcean requires specifying the *ID of an SSH key* that’s been added to
  your DO account when creating the droplet. AWS requires a key pair name (the
  key must be pre-created or uploaded in that region). We plan for the profile
  config to include an identifier or name for the SSH key to use per provider,
  and the backend implementations will inject that into the creation request.
  If a provider doesn’t support direct key injection, we could fall back to
  cloud-init user-data to install the key (see v0.2). The `Backend` trait might
  thus accept a prepared user-data script (which could contain the public key)
  as part of `CreateOpts`.

- **Instance Identification & Networking:** After creating an instance, we need
  its IP address for SSH. Some APIs (like AWS) may return the IP only once the
  instance is fully started, others might require an additional call to fetch
  the assigned IP. Our Scaleway implementation will retrieve the public IPv4
  from the create response or by a follow-up API call once the instance status
  is “running”. We ensure the trait returns the IP (or the whole handle
  contains it) so that the core Mriya logic can use it to SSH.

- **Teardown semantics:** Destroying an instance is straightforward on all
  providers, but we must also consider any ancillary resources. For example,
  Scaleway and AWS allocate elastic IPs or volumes that might need cleaning up
  if not automatically removed with the VM. The MVP simply deletes the VM and
  assumes the provider cleans attached resources (Scaleway by default deletes
  the attached root volume with the instance). That assumption did not hold in
  a later live inspection, which found an SBS root volume surviving server
  deletion. The backend port therefore exposes an ownership-aware
  `cleanup(ledger)` operation, and each allocation a run makes — server, root
  volume, created cache volume, routed address — is recorded in the run's
  ledger so cleanup can delete and verify it without assuming the provider
  cascades.

**Evolving the Trait:** We anticipate adding more capabilities to the Backend
trait as Mriya gains features (volumes, snapshots, etc.). Initially, we keep it
minimal (create/wait/destroy). As we add volume support (v0.1), we might extend
`CreateOpts` to include an optional volume to attach. We might also add
separate methods for creating/destroying volumes or images, or extend
`InstanceHandle` to include them. For example, a `Backend` might later gain:

```rust
fn attach_volume(
    &self,
    volume_id: &str,
    handle: &InstanceHandle,
    mount_point: &str,
) -> Result<()>;
fn create_volume(&self, size_gb: u32) -> Result<VolumeId>;
fn snapshot_instance(
    &self,
    handle: &InstanceHandle,
    image_name: &str,
) -> Result<ImageId>;
```

However, rather than bloating the core trait and breaking implementers for each
addition, we could use a modular approach:

- Extend `CreateOpts` to carry optional fields (like volume attachments,
  user-data scripts) so that the `create_vm` implementation can handle new
  features without changing the method signature.

- Use **feature-specific helper traits or structs**. For example, a separate
  trait `ImageBaker` could be implemented by backends that support creating
  custom images, or we can have the Backend trait provide a default noop
  implementation for image baking, which ScalewayBackend overrides in v0.4.

- Use enum or struct wrappers for backend-specific parameters. The config might
  include fields not used by all backends (e.g., AWS’s security_group). The
  Backend trait can simply take a generic `backend_config` object, or each
  backend can downcast from a common trait object.

For now, **only ScalewayBackend is implemented** (v0), and the trait serves to
delineate a clear boundary. This exercise will teach us how uniform (or not)
the cloud APIs are and will inform how we generalize further. By the time we
implement additional backends (v1.x), we may refine this abstraction to cover
common patterns while allowing custom handling of provider quirks.

**Planning for Other Providers:** We already envision adding:

- **Hetzner Cloud**: likely via the unofficial `hcloud` Rust crate (Hetzner’s
  API). Hetzner’s model is similar to Scaleway (specify server type, image, SSH
  key). We need to handle its token auth and region (Hetzner has data centres
  like fsn1, etc.). We’ll validate that our Backend trait covers Hetzner. One
  difference is that Hetzner might not provide an image snapshot API as easily
  (though it does allow creating images from servers).

- **DigitalOcean**: using a crate like `digitalocean` or custom API calls. DO
  droplet creation needs a region slug, size slug, and image (by name or ID).
  DO also has the concept of *user-data for cloud-init* and volume attachments
  similarly. We’ll ensure our abstraction can pass user-data and attach
  volumes. Also DO assigns a public IP by default, which we can use for SSH.

- **AWS EC2**: potentially using the official AWS SDK (or `rusoto` as a simpler
  interface). EC2 is more complex (need AMI ID, instance type, key name,
  security group, and possibly subnet/VPC). Our abstraction will treat AWS like
  any other, but in practice the user’s config for AWS will be more detailed
  (we may require the user to specify the AMI to use for their environment,
  since AWS doesn’t have simple “Ubuntu latest” labels – the user might supply
  an AMI ID for e.g. Ubuntu 22.04 in their region). The Backend impl will call
  `RunInstances`, wait for instance running and SSH reachable (possibly also
  needing to handle EC2’s slightly longer init times).

- **Others**: The design can later include GCP or Azure if needed, by
  implementing the trait. But we’ll focus on the above three after Scaleway.

By deferring other backends to v1.x, the MVP and early versions can solidify
the interface. We plan to **test the Backend trait’s flexibility** by
implementing at least one additional provider (e.g., adding Hetzner support in
v1.1) and adjust as necessary. The goal is a stable interface where adding a
new backend is straightforward (just implement the trait, plug it into the
config/profile mechanism, and we’re done).

## Progressive Feature Expansion Roadmap

After the MVP (v0) is functional, we will iteratively add features to improve
Mriya’s usefulness, performance, and portability. Each version increment adds a
specific capability, allowing us to validate that feature in isolation before
moving on. Below is the roadmap with design details for each stage:

### v0.1 – Persistent Volume for Caching (`/home` attachment)

**Feature:** Attach a persistent block storage volume to the ephemeral VM,
mounting it at a known location (such as `/home` or a subdirectory) to preserve
files between runs.

**Implementation:** Scaleway’s API allows attaching additional volumes when
creating an instance. We will enhance the ScalewayBackend `create_vm` to accept
an optional volume ID (configured in `mriya.toml`). If provided, the instance
creation request will include this volume in the `volumes`
object([4](https://www.scaleway.com/en/developers/api/instances/#:~:text=,is%20possible%20to%20attach%20existing)).
For example, a volume could be attached and mounted at `/home` (if the VM
image has a default user home there, e.g., on an Ubuntu image the default user
might be `root` with home `/root`, but we can adjust by perhaps using a
cloud-init script to mount and symlink it, or by creating a regular user that
uses /home). In this version, we assume the volume already exists in Scaleway
(created out-of-band or via a prior `mriya init` – which comes in v0.3). The
config can specify the volume’s ID or name to attach.

On the remote VM, the volume will appear as a secondary disk. We will rely on
Scaleway to auto-mount it if the image supports that (some cloud images
auto-mount volumes with cloud-init fstab entries). If not, as a quick solution,
we can have cloud-init user-data mount it (or run an `ssh mount` command at
startup). For consistency, we might mount it at `/mriya_home` and then use that
path for caching (or bind-mount to `/root` or `/home/ubuntu` depending on
user). The simplest approach: use the volume as `/home` for an **ubuntu** user.
Scaleway Ubuntu images allow root login by default; we could instead create an
`ubuntu` user with home on the new volume. However, to minimize steps in v0.1,
we could mount the volume to `/root/mriya` and treat that as persistent storage
location for caches.

**Use Case:** This volume will store things like the project’s build artefacts
and toolchains so that subsequent runs don’t start from scratch. For example,
the first run might download Rust dependencies, NPM packages, etc., which we
place on the volume. On the next run, since the same volume is attached, those
dependencies are already present, greatly speeding up the test run. This design
addresses the fact that ephemeral VMs normally lose all state – by using a
persistent volume, we retain *selected* state across runs (without baking it
into the base image yet).

**Rationale:** The motivation comes from experience with cloud CI: building
everything from scratch on each ephemeral VM is slow, whereas caching can save
significant time. Mozilla encountered this with build machines and found that
reusing compiled outputs or a shared cache drastically improved
performance([6](https://blog.mozilla.org/ted/2016/11/21/sccache-mozillas-distributed-compiler-cache-now-written-in-rust/#:~:text=if%20we%20could%20deploy%20a,was)).
In our case, a persistent volume acts as that cache store. We expect **faster
builds/tests on subsequent runs** since tools like Cargo, pip, npm, etc., will
find their caches intact on the attached volume.

**Considerations & Learning:** In v0.1, we’ll learn how to manage volumes via
the API:

- We need to ensure the volume is properly detached and remains available after
  the VM is destroyed. (On Scaleway, deleting an instance does not delete
  attached *additional* volumes; they become detached and can be re-attached
  later.)

- Mounting: verifying that our approach (fstab or manual mount) is reliable. We
  might decide that using cloud-init to mount the volume at boot is cleaner.
  For now, we can mount via an SSH command right after creation (before syncing
  files or running tests).

- Permissions: If we store build artefacts under `/home` or `/root`, we must
  ensure the user running the test can read/write there. For simplicity,
  running everything as root on the VM is easiest (root’s home could even be
  the volume if we mount it to `/root`). Security-wise that’s fine for an
  ephemeral test box, but later we might prefer a non-root user environment.

- We also confirm that using one persistent volume per project is feasible and
  cost-effective. This volume’s lifetime is independent of any single run, so
  users will incur storage costs but benefit from speed.

### v0.2 – Configurable Instances & Cloud-Init Provisioning

**Features:** This release adds two improvements: (1) allow the user to
customize the VM’s characteristics (CPU/RAM size, possibly OS image) via config
or CLI flags, and (2) support passing a **cloud-init user-data** script to
configure the VM on boot (for installing packages or other setup).

**Configurable Instance Types/Images:** We extend `mriya.toml` to let users
override the instance type and image on a per-run or per-profile basis. For
example, the user can specify `instance_type = "PRO2-M"` to get a more powerful
VM if needed for resource-intensive tests, or switch the image to one with a
different OS. The Backend trait’s `CreateOpts` now includes these parameters,
and the ScalewayBackend uses them directly in the API call. Because we support
multiple providers, we will map generic options to provider-specific ones; if a
user selects an instance type that doesn’t exist on a given cloud, we’ll throw
a clear error. Providers like AWS have many instance types – we might allow
specifying an abstract notion (like “2cpu,8GB” and pick the closest match) or
require the exact type name. Initially, we’ll keep it literal (the user
provides the exact type string as known in that cloud, e.g., Scaleway’s
“DEV1-M” or DO’s “s-2vcpu-4gb”).

#### Instance override decision (December 2025)

- Add `mriya run --instance-type <TYPE>` and `mriya run --image <LABEL>` to
  override `SCW_DEFAULT_INSTANCE_TYPE` and `SCW_DEFAULT_IMAGE` for a single run.
- Reject empty/whitespace overrides as CLI errors before provisioning starts.
- Keep provider-specific validation in the backend:
  - Scaleway rejects unknown instance types during create.
  - Scaleway rejects unknown image labels when resolving the image identifier.
- Superseded: an earlier version of this decision avoided preflight
  enumeration, listing every instance type or image, to keep API calls minimal.
  The boot-volume decision below replaces it for one endpoint only: the zone
  product catalogue at `GET /instance/v1/zones/{zone}/products/servers`. A
  CPU/RAM choice does not specify the disk, and the disk must be validated
  before it is billed, so that single catalogue read is now required. Image
  lookup still selects from the label's candidates rather than enumerating the
  marketplace.

**Cloud-Init User Data:** We introduce support for a `user_data` field in the
config or a separate file reference. This allows the user to provide a
cloud-init script (either cloud-config YAML or shell script) that the VM will
execute on first
boot([7](https://cloudinit.readthedocs.io/en/latest/explanation/format.html#:~:text=User,configuration%20which%20modifies%20an%20instance))([7](https://cloudinit.readthedocs.io/en/latest/explanation/format.html#:~:text=,first%20boot)).
Through cloud-init, the user can tailor the environment automatically. For
example, the `user_data` could be a **YAML cloud-config** that installs system
packages and sets up a user:

```yaml
#cloud-config
packages:
  - build-essential
  - libssl-dev
  - pkg-config
runcmd:
  - [ "npm", "install" ]
```

This would ensure certain base packages are installed and maybe pre-run an
`npm install` so that dependencies are ready before tests. Cloud-init is
extremely flexible; it can handle tasks like *installing apt packages, adding
users, configuring environment variables, and importing SSH
keys*([7](https://cloudinit.readthedocs.io/en/latest/explanation/format.html#:~:text=,first%20boot)).
We will especially use it to ensure our SSH key is authorized on the instance
if not using the provider’s built-in key mechanism. For example, the user-data
might contain an `ssh_authorized_keys:` section with the key from config, or
simply rely on the provider’s key injection.

**Backend Changes:** Our `Backend::create_vm` will take an optional user_data
string. Scaleway accepts user data through its separate user-data endpoint, so
the blob is applied after creation and before power-on rather than in the
create request. For other providers:

- DO allows a `user_data` in droplet create.

- AWS EC2 has `UserData` (base64-encoded) in RunInstances.

- Hetzner has a `user_data` field in server create as well.

This is a fairly universal concept in cloud APIs, so our abstraction handles it
well. We just ensure to properly format or encode it as required by each API
(some expect base64).

**Rationale:** This feature is about **environment customization**. In v0.1, we
introduced caching, but if the base image lacks required software, users might
spend time installing dependencies on every run. Cloud-init lets us automate
that on boot. For example, if the tests need a database or a particular
service, we could start it via user-data. Also, some users might want to run as
a non-root user for security; cloud-init can create that user and set up the
authorized
key([7](https://cloudinit.readthedocs.io/en/latest/explanation/format.html#:~:text=,setup)).
By exposing this in config, we give advanced control without complicating the
Mriya code path.

**Learning Goals:**

- Evaluate how cloud-init affects boot time and reliability. We will likely
  need to still “wait for SSH” as before, but now SSH might not be available
  until cloud-init finishes critical parts (though typically SSH comes up
  early, with cloud-config modules running in parallel). We need to confirm
  that our `wait_for_ssh` doesn’t proceed too early if user-data is still
  applying necessary changes. In practice, if the command we run over SSH
  depends on the cloud-init tasks (like installed packages), we might need to
  insert a slight delay or check a cloud-init completion file. However, a
  simpler approach is to assume by the time the SSH is reachable and the user’s
  test command runs, the packages are installed (cloud-init’s package module
  runs early in boot).

- We’ll also refine the config format by adding these new options and ensuring
  they are documented clearly in `mriya.toml`. Possibly we add a
  `[profile.scaleway.defaults]` subsection for instance configuration (to keep
  credentials separate from instance settings).

- This is the point where we also handle **SSH user differences**: e.g., on
  Ubuntu cloud images, the default user might be `ubuntu` rather than `root`.
  If we’re mounting a volume at `/home`, we probably want to use the default
  user so the home directory is persistent. We may adjust Mriya to SSH as a
  different user depending on image (for Scaleway’s official Ubuntu, I believe
  user is root by default with key auth; for others, we’ll confirm). In config,
  we might allow specifying the username for SSH if needed.

#### Cloud-init provisioning decision (December 2025)

- Accept cloud-init user-data either inline or file-based, using
  `ortho-config` layering under the `SCW_` prefix:
  - `SCW_CLOUD_INIT_USER_DATA` / the root-level `cloud_init_user_data` key in
    `mriya.toml`
  - `SCW_CLOUD_INIT_USER_DATA_FILE` / the root-level
    `cloud_init_user_data_file` key in `mriya.toml`
  - CLI flags `mriya run --cloud-init` and `--cloud-init-file` override the
    configured defaults.
- Pass the payload through the abstraction as
  `InstanceRequest.cloud_init_user_data`.
- For Scaleway, upload the payload after the server is created and before it
  is attached to a cache volume or powered on. The create endpoint rejects
  `cloud_init`, so the payload is sent as raw text to
  `PATCH /instance/v1/zones/{zone}/servers/{id}/user_data/cloud-init`. The
  provider returns a newly created server stopped, so cloud-init consumes the
  payload on the very first boot.
- Treat “SSH readiness” as two gates: the backend probes the TCP socket after
  the instance reaches `running` and exposes a public IP, and the orchestrator
  then authenticates as the configured user. See
  [SSH readiness decision (30 November 2026)](#ssh-readiness-decision-30-november-2026).
- Ensure remote commands do not start until cloud-init finishes by checking for
  `/var/lib/cloud/instance/boot-finished` over SSH, with a fixed timeout (10
  minutes).

### v0.3 – `mriya init`: Project Volume Initialization

**Feature:** Introduce a command `mriya init` that prepares a persistent volume
for a project and stores its details in config. This automates the one-time
setup required for caching.

**Behaviour:** When a user runs `mriya init` in a project directory, Mriya will:

- **Create a new volume** via the cloud API (using the profile configured). For
  example, on Scaleway call the Volume API to allocate (say) a 20 GB volume in
  the same zone as the instances. The volume name could default to the project
  name or something identifiable.

- **Format the volume with a filesystem** (e.g., ext4). New cloud volumes are
  raw block devices, so we need to create a filesystem. To do this, we may
  create a temporary VM (a very small instance, perhaps) and attach the volume
  to it, run a `mkfs` command, then detach. A more streamlined approach: some
  cloud APIs allow creating a volume from a snapshot of an already formatted
  volume, but we won’t have that here. So Mriya will likely provision a micro
  VM behind the scenes for a minute, attach the volume, format it, then
  terminate the VM. (We will reuse the user’s SSH key for that VM or use
  cloud-init to run the format command automatically).

- **Update `mriya.toml`:** Record the new volume’s ID in the config so that
  subsequent `mriya run` (test runs) know to attach this volume. The ID is
  written as the root-level `default_volume_id = "<uuid>"` key, because the
  loader reads root-level keys rather than section tables. This ties the volume
  to the project.

#### Volume init decisions (December 2025)

- Document `mriya init` as a once-per-project step; rerunning is reserved for
  replacing the cache volume with `--force`.
- Use OrthoConfig discovery with `mriya.toml` (overridable via
  `MRIYA_CONFIG_PATH`) so `mriya init` updates the same configuration file
  consumed by `mriya run`.
- A non-empty `MRIYA_CONFIG_PATH` is a required selector: a missing,
  unreadable, malformed, or drive-relative file fails the load, while an unset
  or empty value uses discovery. `ConfigStore` takes its write target from the
  first loaded discovery layer and refuses to write when a failed automatic
  candidate would otherwise be overwritten. See
  [the v0.12.0 migration notes](ortho-config-v0-12-0-migration-notes.md).
- Provision a short-lived formatter instance and run
  `mkfs.ext4 -F /dev/disk/by-id/scsi-0SCW_BSSD_<volume-id>` over SSH. User
  cloud-init is not passed through to avoid unintended side effects during
  formatting.
- Default the volume size to 20 GB, configurable via
  `MRIYA_INIT_VOLUME_SIZE_GB` or the root-level `volume_size_gb` key in
  `mriya.toml`.
- If a volume ID is already configured, `mriya init` fails unless `--force` is
  supplied to overwrite the existing file-backed value. An ID supplied by
  `SCW_DEFAULT_VOLUME_ID` is refused even with `--force`, because the
  environment overrides the file on every run; a blank variable is rejected.
- The configuration file is TOML written with root-level keys. `mriya init`
  refuses a discovered YAML or JSON5 file rather than editing it as TOML.

**Mounting Convention:** We decide on a standard mount point (like `/mnt/mriya`
or `/home`). For Scaleway, perhaps we mount at `/mnt/mriya` and then in
user-data or in our runtime, we symlink `/home/ubuntu -> /mnt/mriya` for
convenience. This ensures that not only caches but also the working directory
could reside on the volume if we wanted. However, we likely still rsync the
working directory to the instance’s own disk (for faster I/O during the test),
and use the volume purely for caches (like toolchains and build outputs).
Another approach: mount volume at `/mnt/mriya`, and configure tools to use that
for cache (e.g., set `$CARGO_TARGET_DIR=/mnt/mriya/target` so that Cargo builds
go to the volume). The design decision here is how tightly to integrate the
volume:

- **Option A:** Make the volume the working directory (i.e., rsync project
  files into the volume mount). This way even the source code is persistent.
  But that might not be desirable; we usually treat source as ephemeral (coming
  from local each time), and caches as persistent. Also, syncing into a volume
  might be slightly slower than into local SSD, depending on cloud.

- **Option B:** Mount the volume at a fixed path and use it for caches only.
  For instance, after running tests, copy build artefacts or test results to
  the volume if needed. Simpler: rely on the fact that by excluding `target/`
  (Rust) or `node_modules/` from rsync, any such directories on the remote
  won’t be overwritten or deleted (unless we use `--delete` carefully with
  filters). This means on first run, those folders are created on the
  instance’s local disk and would be lost on teardown unless they’re on the
  volume. So maybe we actually **should** have those cache directories
  symlinked to the volume from the get-go. We can, via cloud-init, create
  symlinks: e.g., `/home/ubuntu/.cargo` -> `/mnt/mriya/.cargo` and similarly
  for other caches. The design doc can propose that we store common cache paths
  on the volume.

Given complexity, for v0.3 we might implement a simpler scheme:

- Mount volume at `/mriya` and *manually configure key tools to use it*. For
  Rust, set environment variable `CARGO_HOME=/mriya/cargo` and
  `RUSTUP_HOME=/mriya/rustup` before running tests, so Rust will install
  toolchains there. Also set `CARGO_TARGET_DIR=/mriya/target` for build
  artefacts. For Node, one could set a cache folder. We might not handle every
  language, but Rust is a primary target as Mriya is written in Rust and likely
  aimed at Rust projects.

- Alternatively, mount volume at `/home` for the default user, which implicitly
  puts all that user’s data on the volume. If we create an `ubuntu` user with
  home `/home/ubuntu`, and mount volume to `/home/ubuntu`, then everything that
  user does (Cargo config, etc.) is on the volume automatically. This is
  elegant but requires user creation and maybe adjusting permissions.
  Cloud-init can help here by creating the user and mounting the volume to that
  home. We can attempt this since by v0.3 we have cloud-init support.

**Rationale:** This command improves user experience by automating a tedious
setup. Without `mriya init`, a user would have to manually create a volume via
the cloud console or CLI, format it, and then configure Mriya to use it. We
want caching to be easy to opt into. By learning to manage volumes
programmatically, we also prepare for multi-cloud support (since all providers
have similar volume APIs). For example, implementing `mriya init` for
DigitalOcean would involve creating a volume via DO’s API and formatting it
(which might similarly require attaching to a droplet to format).

**Expected Learnings:**

- The process of scripting cloud volume attachment and formatting. We’ll
  confirm if a full VM is needed to format or if the cloud API has any snapshot
  or preformat option (likely not, so we’ll implement the VM approach). We’ll
  handle error cases (e.g., volume create succeeds but format fails – ensure we
  don’t leave a VM hanging).

- Validate performance: using a persistent volume might slightly impact I/O
  speed vs local SSD (especially on cloud block storage). We should watch if
  test runs slow down significantly when writing to the volume. If so, we might
  adjust to use volume only for specific paths and keep critical I/O (like
  maybe the actual source code) on the faster local disk.

- We’ll refine config structure: now that profiles may have a volume, perhaps
  create a subsection
  `[profile.scaleway.volume] id = "...", mount_path = "/home/ubuntu"`. This
  organizes config logically. The design will consider how to generalize volume
  config for other backends (e.g., AWS: maybe an EBS volume ARN; DigitalOcean:
  volume name or ID, etc.).

### v0.4 – `mriya bake-image`: Custom Base Image Snapshots

**Feature:** Provide a way to snapshot a configured VM into a reusable custom
image. This allows users to “pre-bake” an image with their project’s
environment (dependencies, tools, etc.) so that future test runs start from
this image and require less provisioning.

**Command:** `mriya bake-image [image-name]`. When invoked, this will create a
new image in the cloud provider that includes all current state of the VM
(except the mounted persistent volume, which is separate). The image can then
be specified in config as the default image for runs, avoiding repeated
cloud-init or setup each time.

**Implementation Approach:** There are two possible approaches to baking an
image:

- **Snapshot after a test run:** We could allow a normal `mriya` run to
  optionally persist the instance as an image instead of destroying it. For
  example, a flag `--snapshot-after` could turn the ephemeral run into an image
  bake. Internally, we would run the test on a new instance, and if it succeeds
  (or regardless of outcome), we then call the provider’s API to create an
  image from that instance’s root volume. Scaleway’s API has a call to snapshot
  an instance (or create an image from a volume). We would use that, giving the
  image a name (like the `[image-name]` provided by user). The instance itself
  can then be deleted or possibly automatically turned off by the snapshot
  process. We must check Scaleway’s specifics: some clouds require powering off
  an instance to snapshot it. We can orchestrate: stop VM, snapshot root disk
  to a new image, then destroy VM (keeping the new image in the account).

- **Dedicated bake command (no tests run):** Alternatively, `mriya bake-image`
  might boot an instance specifically to set it up and snapshot, without
  running the project’s tests. It could reuse the cloud-init and volume etc.
  For instance, it might:

- Create a VM using current config (with volume attached if applicable, and
  running the usual cloud-init provisioning).

- Wait for cloud-init to finish and maybe ensure all packages are installed
  (for example, if the user’s config includes installing build tools, they’ll
  be installed now).

- Power off the VM (or take snapshot while powered on if supported).

- Snapshot to image as above, then destroy the VM.

- The resulting image contains all software that was installed via cloud-init
  and any modifications made during the short run. It likely does **not**
  include the data on the attached persistent volume (since that is separate
  storage), but that’s fine because the image should contain the OS and any
  global packages or configurations. Cache data is on the volume, which will
  still be attached on future runs.

We might allow the user to optionally run some additional provisioning commands
during bake (like an interactive mode or a script to e.g. populate certain
caches into the image). But in general, we intend the image to contain
system-level deps (like apt packages, language runtimes) and perhaps
project-specific global installs, while the heavy build caches remain on the
volume.

**Config Changes:** After baking, we’ll want to update `mriya.toml` to use the
new image as default. For example, set
`default_image = "mriya-myproject-20251201"` (whatever name or ID was created).
The next `mriya run` will then create instances from this custom image. If the
image has the necessary tools preinstalled, cloud-init may no longer need to
install them each time (cloud-init script can become no-op or just handle
dynamic things like mounting volume). We should still be able to use cloud-init
on top of a custom image if needed (for minor tweaks), but ideally the image
has most of what we need.

**Multi-cloud considerations:** All target providers have snapshot capabilities:

- Scaleway: can create an image from an instance or volume snapshot. (We’ll use
  the API accordingly.)

- Hetzner: supports creating images (called snapshots) from servers.

- DO: supports snapshotting a droplet (must be powered off).

- AWS: can create an AMI from an EC2 instance (by creating an image of the
  instance volumes).

We will implement for Scaleway first in v0.4, abstracting via the Backend if
possible. Likely we’ll add a method like
`backend.snapshot_instance(&InstanceHandle, name)` or incorporate this logic in
the ScalewayBackend directly (since at this stage we still might not have other
backends implemented; it could be a method on ScalewayBackend that we call
explicitly).

**Rationale:** This feature further reduces the time to spin up an environment.
If v0.2’s cloud-init took, say, 30 seconds to install packages on each run, a
baked image eliminates that repetition – the VM comes up with those packages
already there. It’s similar to how one might bake a custom CI runner image to
speed up jobs. Moreover, it gives users more control: they could bake multiple
images for different scenarios (perhaps one image with a database
pre-configured, another minimal image, etc., selectable via config). Another
benefit is consistency: by freezing an image at a point in time, you ensure
that all test runs use the same base environment until you choose to bake a new
one. This can prevent surprises from updates (whereas using the latest stock
image each time might suddenly bring a new version of a tool).

**What We’ll Learn:**

- The process of snapshotting in Scaleway. We need to handle the case where an
  instance is not yet stopped; presumably, we should stop it (to ensure
  filesystem integrity) before snapshot. We’ll script that via the API (stop
  server, wait, snapshot volume). We’ll also have to monitor the snapshot
  creation (it might take some seconds to finalize).

- How to manage the naming and identification of custom images in config.
  Possibly images have IDs – we might prefer to store the image ID to avoid
  name ambiguity. Scaleway image IDs are UUIDs, so config might store that.

- Storage costs and cleanup: Custom images consume space. We should advise
  users to clean up outdated images (we could even provide a subcommand to list
  or remove images in future). The design can mention that as a consideration
  but not necessarily implement in v0.4.

- Interplay with volumes: The custom image will not include the persistent
  volume’s content. This is fine, but we should confirm that nothing critical
  is exclusively on the volume that would be nice to bake into image.
  (Generally, caches we want on volume; only base tools in image.)

- At this stage we’ll have a fully realized concept of environment: a base
  image + a persistent volume = the total environment for the test. We will
  validate that our approach yields significant speedups: ideally a v0.4 run
  means just boot VM from image (fast), attach volume, minimal cloud-init, then
  test. We expect warm-start times to be much shorter than in v0 or v0.2.

### v1.0 – Integrated SSH Client and Robust Connectivity

**Features:** By v1.0, the core functionality is all in place. Now we focus on
refining the internal implementation for robustness and security, especially
around the SSH connection:

- **Replace CLI `ssh` with Rust SSH library (`russh`):** Instead of shelling
  out to the system SSH client, we link in an SSH client library to handle the
  connection. This removes the dependency on external binaries and gives us
  programmatic control over the SSH session.

- **SSH Host Key Management:** Implement proper handling of host keys to avoid
  security risks and annoying warnings. Possibly maintain a known_hosts file
  for VMs or use a “trust on first use” strategy.

- **Error Handling and Recovery:** Ensure that if any step fails (SSH
  connection drops, command times out, etc.), we handle it gracefully (cleanup
  the VM, return a useful error). Also support user-initiated cancellation with
  proper cleanup.

**Using `russh`:** We will use the `russh` crate (an async Rust SSH client
library) to open an SSH session to the new
VM([8](https://github.com/Eugeny/russh#:~:text=Examples%3A%20simple%20client%2C%20interactive%20PTY,%E2%9C%A8%20%3D%20added%20in%20Russh)).
After `wait_for_ssh` indicates the port is open, we’ll attempt to authenticate
using the user’s private key. Initially, we can load the key from a file (path
given in config, e.g. `~/.ssh/id_rsa`) and use it for authentication. We must
handle possible passphrase – likely we’ll assume the key is unencrypted or the
user has an ssh-agent. (In the future, integration with ssh-agent or prompting
for passphrase could be added.) Once connected, we will execute the test
command via an SSH channel, streaming stdout and stderr. We ensure to capture
the remote process’s exit status. The russh library allows us to receive an
exit status from the executed command on the channel. Mriya will then exit with
that code.

One benefit of using a library is that we can multiplex or control things more
finely (for instance, easily copy files via SFTP in the future, or run multiple
commands). It also allows native Windows support (no reliance on a local ssh
binary).

**Host Key Verification:** In MVP, we disabled strict host key checking to
avoid dealing with ephemeral hosts. For better security, in v1.0 we’ll
introduce host key handling:

- The first time connecting to a new VM’s host, we can fingerprint the host
  key. Since these are ephemeral and under user’s control, we might auto-trust
  them (similar to how cloud-init can inject keys, we assume no
  man-in-the-middle on the provider’s network). Nonetheless, a savvy approach
  is “trust on first use”: accept the host key but record it in a
  `~/.mriya/known_hosts` file along with the instance ID. If by some chance an
  IP gets reused by a different instance in a short time, we would detect the
  host key mismatch and warn the user, to prevent MITM. However, IP reuse in
  the immediate term is unlikely (IPs usually won’t be reallocated instantly).
  We could also always skip verification but that’s not best practice. So,
  implementing known_hosts is a nice security touch.

- Russh library likely requires us to provide a verifier callback for host
  keys; we can implement that to check against our known set or auto-add.

**SSH Key Management per Backend:** Currently, we rely on the user’s
pre-existing SSH key. We might generate and use ephemeral key pairs in the
future (for ultimate security, a one-time key per run). But per the design,
each backend profile can specify which key to use. By v1.0, we ensure that:

- Mriya either uses the same key across all backends (if user wants simplicity)
  or allow different keys per profile. This is useful if, for example, the user
  has uploaded different keys to different cloud accounts.

- We clearly document how to set up the keys (maybe a `mriya keys` helper
  command to list or generate keys in future). But in design, per-backend key
  config is the approach.

- If a user forgets to configure an SSH key for a backend, Mriya should give an
  actionable error (like “No SSH key specified for DigitalOcean profile; please
  provide one in config or upload one to your cloud account”).

**Timeouts and Cancellation:** We will add an overall timeout for the remote
command execution, configurable in `mriya.toml` (e.g.,
`timeout_seconds = 600`). This prevents runaway costs if the test hangs.
Implementation: use `tokio::time::timeout` around the SSH command future. If it
exceeds the time, we attempt to abort the SSH command (which might be done by
closing channel, though russh might not support force-kill remote process
easily; we might instead send a `SIGINT` if possible or last resort just close
the connection which should terminate the remote shell).

- For VM creation, we also set a timeout (if cloud API is unresponsive or takes
  too long, abort).

- For `wait_for_ssh`, we’ll cap how long we wait (maybe 2 minutes), after which
  we consider the VM initialization failed and destroy it.

**Ctrl+C handling (implemented):** The run gate installs `tokio` listeners for
`SIGINT` and `SIGTERM`. The first signal sets a cancellation flag that the
orchestrator reads between lifecycle steps, so the normal teardown path runs
before the process reports `interrupted`; a second signal exits immediately
with status 130 or 143. The remote command is separately bounded in the guest by
`timeout`, and the bounded wrapper records the workload's own status in a
marker file and reports a sentinel status plus a per-invocation nonce marker
only when its own `timeout` stopped the workload. A workload cannot print that
nonce, so a deadline stop is never mistaken for a workload exit. A `SIGKILL`
cannot be caught; the expiry tag and `mriya-janitor --expired` are the backstop
for that case.

**Logging:** By v1.0, we will refine logging output. The user should see:

- The remote test output (stdout/stderr) in real-time, as if running locally.

- Possibly, a prefix or special line for infrastructure events. For example, we
  might print to stderr messages like “[mriya] Creating VM …” and “[mriya]
  Syncing files …” and “[mriya] Running tests …” so that the user isn’t left
  guessing during the provisioning steps. These logs can be silenced or made
  verbose based on a verbosity flag. But good default is to show at least
  progress since creating a VM can take ~10-30 seconds and we want the user to
  know what’s happening.

- In case of errors, meaningful messages (if SSH fails to connect, we mention
  possible causes like cloud-init issues or wrong key, rather than a cryptic
  stacktrace).

Finally, after the test completes, Mriya ensures the **exit code** is correctly
returned. With the integrated SSH, we’ll explicitly call
`std::process::exit(remote_exit_code)` to set the exit status.

**Rationale:** The move to a Rust SSH client is about reliability and
portability. It eliminates external process coordination and potential platform
issues (e.g., different `ssh` versions/options on Windows). It also allows
richer features later (like file transfer or executing multiple commands in
sequence without reconnecting each time). By v1.0 we consider Mriya stable and
robust for everyday use, so we want minimal points of failure:

- If SSH command fails, we catch it and ensure VM is killed so no cloud
  resources leak.

- If any step fails, we provide clear feedback and do not leave orphaned
  volumes or instances.

- We also incorporate the lessons from earlier versions to handle corner cases
  (for example, what if volume attachment fails? We should destroy the VM and
  perhaps exit with error telling the user to check the volume state).

**Validation:** We will thoroughly test:

- Killing Mriya mid-run (simulate Ctrl+C) and check that the instance is gone
  afterwards.

- Network failures (maybe simulate by blocking network) to see if our timeouts
  kick in properly and we clean up.

- Using the integrated SSH on various platforms.

- Host key behaviour: the first time connecting should work (likely by
  trusting), and if we immediately reuse the same IP for a new VM with a
  different key, what do we do? (This scenario is rare, but if it happens, our
  known_hosts logic should catch it and either warn or require user
  confirmation. For now, we might simply log a warning and continue, since
  these are ephemeral boxes we manage.)

### v1.x – Multi-Cloud Support Rollout

After v1.0, Mriya will gradually add support for additional cloud backends by
implementing the `Backend` trait for each and testing them in real scenarios.
The plan is to tackle them one by one in minor releases (v1.1, v1.2, etc.),
incorporating feedback and any needed abstraction tweaks:

- **v1.1: Hetzner Cloud support.** Implement `HetznerBackend` using the
  `hcloud` crate or direct API calls. We’ll introduce config fields for Hetzner
  (API token, possibly project, default datacenter, etc.). Test the full
  workflow on Hetzner (create server, attach volume equivalent – Hetzner
  volumes –, cloud-init user data, etc.). We might discover differences like
  Hetzner requiring a specific strategy for volume mounting (maybe they don’t
  auto-mount, so definitely need our cloud-init to do it). Also ensure the SSH
  key setup works (Hetzner allows adding an SSH key in the create request by
  key content or ID).

- **v1.2: DigitalOcean support.** Implement `DigitalOceanBackend`. DO is
  relatively straightforward: use API token, droplet creation. We’ll support
  volumes on DO as well (they call them “Volumes” too). Cloud-init user data is
  supported. One thing: DO’s network – we get a public IP by default, so that’s
  fine. We need the user to provide an SSH key fingerprint or ID that’s already
  in their DO account (or we add an API call to upload the key on the fly if
  not present). For MVP of DO, we might require the user to manually ensure
  their public key is added to DO (via their web or `doctl`).

- **v1.3: AWS EC2 support.** AWS is more complex, so we might save it for last.
  Implement `AwsBackend` likely using the official AWS SDK for Rust (since
  rusoto is deprecated). Config will require: AWS access key, secret, region,
  and the AMI ID to use for the base image (since AWS doesn’t have a universal
  image naming scheme we can hide easily – though we could attempt to find an
  Amazon Linux or Ubuntu AMI automatically via AWS SSM parameters, which is a
  neat feature; but initial version likely just takes an `ami_id` from config).
  We also need the name of an SSH key pair that’s in AWS (the user can create
  one or upload their pubkey as an AWS key pair). When creating the EC2
  instance, we include that key name so the instance will allow SSH with the
  corresponding private key. Security groups: We’ll assume a default security
  group that allows SSH (port 22) from the user’s IP or anywhere. We might
  require the user to set this up, or try to create a security group via API.
  To keep it simple, instruct the user to have one and specify its ID in
  config. Because AWS has more prerequisites (VPC, subnet), we assume default
  VPC and subnet are used unless specified. Our `AwsBackend` will call
  `RunInstances` with these parameters. Volume: AWS by default will have an EBS
  root volume. Attaching an extra volume for cache is possible; we’d have to
  create an EBS volume, attach to instance, and mount it. This is similar to
  others but in AWS might need extra steps (volume and instance must be in same
  AZ, etc.). We’ll implement volume creation via AWS SDK and ensure deletion
  logic (when we destroy an instance, we might keep the volume or maybe let
  user decide; likely we’ll treat it like others – persistent volume stays
  unless user deletes it via `mriya init --delete` or something).

- **Future: Other clouds or on-prem:** If there’s interest, we could extend to
  GCP, Azure, or even manage local VMs (via Libvirt or QEMU). The design is
  flexible, but those are not in the immediate roadmap.

For each new backend addition, we will:

- Add a new `[profile.<provider>]` section in `mriya.toml` for its config.

- Implement the trait for that provider and integrate any provider-specific
  logic in the common code (e.g., conditional compilation or at runtime picking
  the right backend based on a `--profile` flag or a `provider` field in
  config).

- Test the end-to-end functionality: volume mounting, cloud-init operation,
  snapshot (if supported on that provider at that time), etc., to ensure parity
  with Scaleway flow.

**Rationale:** Providing multi-cloud support gives users flexibility to run in
different environments (for cost, region, or reliability reasons). It also
avoids vendor lock-in for Mriya. Perhaps a user has credits on a certain
provider or needs a specific region only available on one cloud – they can
still use Mriya. From a design perspective, implementing these will **validate
our abstraction**:

- We might refine the `Backend` trait if we notice patterns that don’t fit one
  provider. For example, if AWS’s model doesn’t gel with how we thought about
  volumes (maybe we need separate `create_volume` call outside `create_vm` due
  to ordering), we’ll adjust accordingly. So the trait might evolve slightly by
  v1.3 to accommodate AWS.

- We’ll likely add more unit tests or simulation for the backends (maybe using
  the providers’ sandbox environments if available). Ensuring that adding a
  backend doesn’t break existing ones will be key – thus the design emphasizes
  each backend being as self-contained as possible, and using config to inject
  differences (as opposed to littering the code with provider-specific
  conditionals).

**Conclusion of Roadmap:** By v1.x, Mriya will be a robust, flexible tool:
supporting multiple clouds, caching, custom images, and providing fast,
ephemeral test environments on demand. Each incremental version taught us
something (v0.1 taught volume usage, v0.2 taught provisioning, v0.4 taught
image management, v1.0 solidified connectivity and safety, v1.x broadened
compatibility), informing the next design decision.

## Cost measurement architecture (November 2026)

Choosing a backend is a purchasing decision, and a published VM-hour rate is
not evidence for it. This section records how Mriya measures the cost of a
completed gate, and why the measurement is shaped the way it is.

The contract is a protocol plus a persisted record format, both defined in
`docs/backend-cost-benchmark-protocol.md` and `src/bench/record/mod.rs`. The
split is deliberate: the protocol states what must be pinned and how phases are
bounded, and the record states what a file must carry. A validator
(`src/bench/validate/mod.rs`) and a billing calculator
(`src/bench/billing/mod.rs`) read the records without a provider, a credential,
or a clock, so a campaign can be checked and priced by a reviewer who cannot
run it.

Three ports connect the harness to the pipeline:

- `RunObserver` receives each phase's start and finish. It is a reporting port:
  the orchestrator never reads anything back from it, so no observer can change
  a run's outcome. The default is a no-op, which is what `mriya run` uses.
- `LifecycleSink` receives the provider identifiers of created resources and
  the outcome of every teardown. It is injected into `ScalewayBackend` rather
  than added to the `Backend` port, because only the benchmark needs it and a
  port returning provider identifiers would force every future adapter to
  invent them.
- `CampaignDriver` and `RecordSink` are the harness's own ports. The harness
  owns the policy — opt-in, limits, one instance at a time, fail-closed
  cleanup, append immediately — and the driver owns the provider calls. That is
  what makes the policy testable without spending money.

The billing model is integer-only and per-provider. A provider declares a list
rate, a billing granularity, a minimum chargeable period, an optional monthly
cap, and an optional plan with included usage. Chargeable lifetime is the
measured lifetime rounded up to the granularity and floored at the minimum, so
a two-minute Scaleway run is correctly priced as an hour. Marginal cost is what
one more identical gate costs; total-account cost is what the campaign adds to
the bill. They differ exactly when a plan includes usage, and both are printed.

Comparison rules are enforced in the `src/bench/report/` modules (merging and
comparison in `merge.rs`): equal command, revision, and architecture; CPU
results never ranked against GPU ones; and a difference in cache class or
storage capability printed as a capability difference rather than averaged into
a cost. A backend adapter may claim a measured advantage only after passing the
protocol's conformance checklist, which for Scaleway depends on issues
[#153][issue-153], [#154][issue-154], and [#155][issue-155].

[issue-153]: https://github.com/leynos/mriya/issues/153
[issue-154]: https://github.com/leynos/mriya/issues/154
[issue-155]: https://github.com/leynos/mriya/issues/155

## Toolchain and Performance Optimization

Performance is critical for Mriya’s use-case (rapidly provisioning and running
tests). This section details how we optimize toolchain management and build
performance, especially for languages like Rust, and how we leverage the
persistent volume and caching tools to minimize redundant work.

**Persistent Toolchains on Volume:** We aim to avoid reinstalling heavy
toolchains on each run. For example:

- **Rust toolchain (`rustup`):** By configuring `RUSTUP_HOME` and `CARGO_HOME`
  to reside on the persistent volume, we ensure that once the Rust compiler and
  dependencies are installed on the VM, subsequent runs find them already
  installed. In practice, the first run might involve `rustup install stable`
  or similar (either via cloud-init or as part of running `cargo test` which
  auto-installs the toolchain). With the volume attached, the `$HOME/.rustup`
  directory (or wherever rustup installs toolchains) can be on the volume, so
  the next VM has the Rust compiler ready immediately. Similarly,
  `$HOME/.cargo/bin` will have `cargo`, and `$HOME/.cargo/registry` will cache
  crates.

- **JavaScript/Node (e.g., npm, bun):** If the project uses Node.js, package
  managers often cache modules. For instance, `npm` caches globally in `~/.npm`
  and project dependencies in `node_modules`. Because `node_modules` is usually
  gitignored, our rsync strategy will skip uploading it, meaning on first run
  the VM will have to do `npm install`. If we put `node_modules` on the
  persistent volume (e.g., by mounting volume and symlinking the project’s
  `node_modules` to a path on the volume), those installed packages remain for
  the next run. Another approach is using newer tools like **Bun** (a fast
  JavaScript runtime) which also caches dependencies globally. If Bun or others
  are used, we store their caches on the volume as well. The mention of “uv” in
  our context could refer to **Ultra** or another tool – whatever the case, any
  heavy dev tool or runtime that can cache data, we direct that cache to the
  persistent volume.

- **System packages:** If certain apt packages are needed for every run (e.g.,
  compilers, libraries), using a custom image (v0.4) is the best solution to
  avoid re-installation. But even in earlier versions, the apt package manager
  cache (in `/var/cache/apt`) could be preserved if we mount a volume to it,
  though that’s complex and not typically done. Instead, we rely on baked
  images for system-level deps.

**Build Artefacts Caching:** Aside from toolchains, the actual build artefacts
can be cached:

- In Rust projects, the `target/` directory contains compiled artefacts. We
  intentionally *do not* sync `target/` from local (it’s in .gitignore). On the
  first run, `cargo test` will produce a `target/` on the VM. If that is on the
  ephemeral disk, it disappears when VM is destroyed. But if we have our
  persistent volume, we can arrange for `target/` to live there. Options:

- Use an environment variable `CARGO_TARGET_DIR=/mriya/target` so that Cargo
  builds to the volume.

- Or, since `target/` is gitignored, an alternative hack: we could rsync in a
  way that doesn’t delete existing `target` on the remote. In fact, using
  `--filter=":- .gitignore"` means rsync will ignore transferring any target
  directory([1](https://stackoverflow.com/questions/13713101/rsync-exclude-according-to-gitignore-hgignore-svnignore-like-filter-c#:~:text=)).
  If we also avoid `--delete` for ignored files, the remote’s `target` (if it
  exists from a previous run on a persistent volume) will remain untouched and
  **available for incremental build**. The Stack Overflow solution suggests
  adding `--delete-after` with the filter to remove files not present locally
  except those
  ignored([1](https://stackoverflow.com/questions/13713101/rsync-exclude-according-to-gitignore-hgignore-svnignore-like-filter-c#:~:text=match%20at%20L320%20%60rsync%20,man%20page))([1](https://stackoverflow.com/questions/13713101/rsync-exclude-according-to-gitignore-hgignore-svnignore-like-filter-c#:~:text=%60rsync%20,DEST%3E)).
  We will adopt a strategy to *not* delete ignored paths on remote, thereby
  treating them as cache. For safety, we might clear it manually via a command
  if needed, but generally this means compiled objects remain on volume.

- Thus, the next run’s `cargo test` will reuse the previous build outputs and
  only compile changed code. This can dramatically reduce test startup time for
  large Rust projects.

- In other languages, similar patterns apply: e.g., for C/C++ with CMake, the
  build directory could be cached; for Python, virtualenv or `~/.cache/pip`
  could be persisted.

- We consider using **sccache** (Rust’s shared compilation cache) to further
  speed up builds. Sccache can function as a compiler wrapper caching build
  outputs either on disk or in a distributed
  cache([9](https://android.googleid.googlesource.com/toolchain/sccache/+/c9f3273a064d474148fd33437a45b322cd75c308/README.md#:~:text=sccache%20,of%20several%20cloud%20storage%20backends)).
  One idea is to run a small sccache server or use an S3 bucket as a backend.
  But an easier win is to use sccache in local disk mode but point it to the
  persistent volume. For example, set `SCCACHE_DIR=/mriya/sccache`. Then even
  if the `target` is gone, sccache might serve cached object files on next run
  as long as the inputs (Rust code, compiler version) are unchanged. However,
  since we *are* preserving `target` between runs with the volume approach,
  sccache might be less critical. The main benefit of sccache would be if you
  want to share cache across different machine instances or developers. We note
  that **sccache is designed for sharing caches across ephemeral machines**, as
  described in reference [6]. This is exactly our scenario, but because we have
  a volume per project, we already achieve a similar effect (the volume is
  effectively the “shared disk” between ephemeral VMs for that project).

[6]: https://blog.mozilla.org/ted/2016/11/21/sccache-mozillas-distributed-compiler-cache-now-written-in-rust/

- Nevertheless, we may integrate sccache support for cases where using a volume
  is not feasible or for multi-VM distributed caching (like sharing with CI
  servers). Perhaps we add a config flag like `use_sccache = true`, then Mriya
  would ensure sccache is installed on the VM (via cloud-init or baked image)
  and set the environment variables so that `cargo build` uses it. The sccache
  cache location could be on the volume or even an external server if
  configured (sccache supports S3, Redis, etc., and can drastically reduce
  compile times by reusing results even across different VM instances). In the
  design, we highlight that using sccache with a remote shared backend (like an
  S3 bucket) would allow cache hits even on a brand new volume (if, say, the
  volume was lost or you’re scaling up multiple ephemeral runners in
  parallel)([10](https://github.com/mozilla/sccache/issues/455#:~:text=run%20rust%20cache%20server%20on,Mozilla)).
  For now, we assume a single-runner usage, so the volume is sufficient.

**Parallelizing Operations:** Performance isn’t only about caching; we consider
if we can parallelize some setup steps:

- Possibly start the file rsync while some remaining cloud-init tasks run, etc.
  However, cloud-init might still be installing packages while we attempt to
  copy files. Ideally, by the time we connect via SSH for rsync, the VM is up
  and mostly configured (though heavy apt tasks could still be ongoing,
  impacting performance if we overload the VM).

- For now, we keep it simple: sequential steps (create VM -> wait SSH -> rsync
  -> run tests). In the future, we could optimize by, for example, copying
  files via the cloud provider’s storage (some providers allow injecting an ISO
  or using an existing snapshot as a data volume – but that’s complex and not
  generic). Rsync over SSH is fine for moderately sized projects. If a project
  is very large, the user might appreciate an initial full upload then only
  diffs – which rsync provides. We may consider keeping an **rsync daemon** on
  the VM for faster delta sync or even using tools like `tar` over netcat for
  large transfers, but these are micro-optimizations likely unnecessary due to
  rsync’s efficiency.

**Benchmarking and Iteration:** We will measure the time each phase takes as we
add optimizations:

- VM boot time (could be 20-30s on Scaleway for a cold start).

- File sync time (depends on project size; on first run maybe 5s for 100MB,
  subsequent runs <1s if few changes).

- Dependency install time (which v0.4 virtually eliminates by using baked
  images).

- Test execution time (that’s the user’s code – our goal is not to add overhead
  here).

We expect v0.4 + caches to make the overhead minimal compared to actual test
runtime. E.g., if tests themselves take 30s, the environment overhead might
also be ~30s on first run, but on later runs perhaps <10s.

**Outcome:** Combining persistent volumes and caching tools means that
ephemeral VMs behave more like persistent agents in terms of speed: after an
initial setup, each new VM picks up where the last left off in terms of
environment state. This fulfils the promise of ephemeral isolation **without**
incurring the full cost of starting from zero every time. Our design
essentially **layers caching (volume, sccache) and imaging** to approach the
performance of a long-lived machine while still being disposable.

## Security and Failure Handling

Mriya must handle security-sensitive operations (like managing SSH keys and
cloud credentials) and be resilient to failures in any part of the workflow.
This section outlines our approach to these concerns.

**Credential Management:** Users’ cloud API keys are stored in `mriya.toml` (or
could be referenced via env vars). We will encourage users to secure this file
(chmod 600). We won’t print secrets in logs. If possible, use the cloud
providers’ least-privilege keys (e.g., a token that can only create/destroy the
specific resources needed). The design does not include a full vault for
credentials – it assumes a trusted local environment running Mriya.

**SSH Key Pairs:** Each backend typically uses SSH for access, requiring a key
pair. We give flexibility:

- The user can provide an existing key path in config. Mriya will use the
  private key for SSH connections. **We do not transmit the private key
  anywhere**; it stays local. Only the public key is ever shared with the VM
  (either via cloud API or cloud-init).

- The user could use different keys for different clouds (set per profile).
  This segmentation can limit impact if one key is compromised (it only affects
  that provider).

- **Key Generation (Future):** Although not in the initial versions, we
  consider adding a command to generate a key pair for the user, stored under
  `~/.mriya/keys/`, and automatically upload the public key to the cloud (via
  API) or inject via cloud-init. This ensures unique keys per project or per
  run. For now, the design expects the user to handle uploading their key to
  the cloud ahead of time (especially for DO and AWS). We will document how to
  do that (like “Add your SSH key in AWS EC2 Console and put its name in
  config”).

- **Ephemeral Key Option:** A possible advanced feature is to generate a
  one-time key per run and pass the pubkey in the VM’s user-data (cloud-init
  can put it into
  `~/.ssh/authorized_keys`([7](https://cloudinit.readthedocs.io/en/latest/explanation/format.html#:~:text=,setup))).
  We mention this as an idea since it means even if someone got hold of the
  ephemeral VM, the key dies with it (and not used elsewhere). However,
  implementing this means we have to manage multiple keys and still need to
  keep the private part temporarily. This might be a future security
  enhancement.

**Cloud Resource Cleanup on Failure:** Failures can happen at any step – we
ensure that we don’t leak resources:

- If VM creation fails (API error or no quota), we propagate that error and
  nothing needs cleanup (no VM was created).

  Status signpost: this holds only when creation is known not to have happened.
  A timed-out create response, or a post-create volume or power-on failure, is
  recorded in the run's ledger and reconciled at cleanup or by `mriya recover`.
  Live provisioning on this head is unverified; the status notes above record
  the create-request and user-data contract.

- If VM created but we fail to SSH (maybe cloud-init misconfigured the key, or
  network issue), Mriya will **attempt teardown**, which normally destroys the
  VM, and report the error. A failed cache detach retains the instance with a
  retention note, so the guarantee is a teardown attempt rather than confirmed
  destruction. We will fetch the instance logs if possible (some clouds allow
  retrieving the console log which might contain cloud-init output or boot
  errors) to help the user debug, but that can be a later addition.

- If the rsync fails (perhaps network issue mid-transfer), similarly, we
  attempt teardown; a failed cache detach retains the instance, and any
  teardown failure is reported with the primary error.

- If the test command fails (non-zero exit), that’s not an “infrastructure
  failure” so we *don’t* destroy the VM immediately in a different way – we
  proceed with normal teardown like a successful run, just forwarding the exit
  code to indicate test failure. A successful teardown still removes the VM
  because it’s ephemeral by design; a failed teardown is reported.

- If something weird happens like our process crashes, we can’t guarantee
  cleanup unless the user runs some recovery. However, we might build a safety
  net: next time Mriya starts, it could check for “orphaned” resources (like a
  tag on instances indicating they were started by Mriya). But implementing
  that requires listing user’s instances/volumes which might be too invasive.
  Instead, we rely on timeouts and catches around critical sections to minimize
  abrupt termination. Proper Ctrl+C handling (as discussed) will cover the
  common user-initiated abort.

**Timeouts:** We will implement sensible default timeouts:

- VM creation+boot: If no SSH connectivity within, say, 90 seconds (which is
  ample for most cases), we assume something’s wrong (maybe cloud-init hung or
  wrong image) and abort.

- Rsync: If file sync stalls or takes excessively long (perhaps network down),
  a timeout could abort it. We can rely on OS TCP timeouts for short hiccups,
  but for a hung transfer we may need manual cancel. Possibly integrate a
  timeout or at least allow user to Ctrl+C.

- Test command execution: Configurable as mentioned. We don’t want to kill user
  tests arbitrarily if they legitimately take long, so default could be “no
  limit” or a very high limit, but user can set one.

**Logging and Feedback:** All phases should log enough info for the user to
understand what’s happening. In case of errors, logs should guide
troubleshooting:

- E.g., if SSH auth fails (“Permission denied”), suggest checking that the
  correct public key is on the VM. Possibly highlight if we tried cloud-init
  key injection or relied on provider key – e.g., “SSH authentication failed.
  Ensure your key is added to Scaleway or cloud-init user-data. (Tried user:
  root, key: ~/.ssh/id_rsa.pub)”.

- If the cloud API returns an error (like out of quota, or region not found),
  present that message clearly.

**Security of Data in Transit:** By using SSH and rsync over SSH, all file
transfer and command execution is encrypted in transit. Cloud API calls are
also encrypted (HTTPS). We should ensure we’re not inadvertently sending
sensitive files that the user didn’t intend: since we exclude gitignored files,
we likely avoid sending secrets in `.env` or similar that are often ignored.
That’s good from a principle of least privilege – only needed code and data go
to the VM. If the user *did* want to send some ignored file, they can always
adjust their .gitignore or force include manually. But default is safer (e.g.,
not sending possibly large or secret files).

**Isolation:** Each run’s VM is isolated from the host and other runs. One
thing to consider: the persistent volume could contain sensitive data (like
compiled binaries or caches that might include secrets if the tests cache
tokens or such). If the volume is compromised (say if someone else could attach
it, or if the cloud provider’s isolation fails), that’s a risk. To mitigate,
users could encrypt the volume. This could be a feature: e.g., use LUKS
encryption on the volume with a passphrase the user provides. This is complex
to automate (especially needing to input passphrase on boot via cloud-init).
Likely out of scope, but worth noting in documentation that volume data is not
encrypted by default. However, many cloud providers offer encryption at rest
for volumes by default (Scaleway does, I believe, as do AWS and others). We
should confirm that and mention it: if by default volumes are encrypted by the
cloud provider (with keys managed by them or the user’s cloud account), then
it’s probably fine.

**CI Integration and Non-Interactive Use:** Mriya might be used in CI pipelines
as well. In those cases, handling failures gracefully (destroying VMs) is even
more crucial, since a CI job might not monitor resources. We’ll ensure that
even if the test command fails, the cleanup still happens (which it will in our
design, because we treat test failure differently from infrastructure failure).
Also, the exit code propagation ensures CI knows the result. If CI times out
and kills the job, we rely on our earlier point about catching kill signals –
we may not catch a forced kill from a CI system, but hopefully CI will allow a
grace period with SIGTERM first.

**Example failure scenario walk-through:** Consider the scenario: a user runs
`mriya test`, nothing happens for a while, and they press Ctrl+C. The signal
listener sets the cancellation flag and the gate triggers:

- If VM was already created, we log “Cancelling… destroying instance” to
  inform user.

- It calls backend.destroy_vm. If that fails (say network issue contacting
  API), we might retry a couple times. If still fails, we warn user: “Instance
  could not be destroyed, please check cloud console.” This is rare but we
  handle it.

- If rsync was in progress, we cancel it (kill the process or drop SSH session).

- Then exit. The user can be confident no stragglers remain except in rare API
  failure.

Now consider if the test is running and the user doesn’t cancel, but the test
itself hangs beyond the timeout we set. We then:

- Drop SSH channel (which should terminate remote process) and destroy VM, and
  report a timeout error.

- The exit code can be a special code (or we might use 124 like Unix
  `timeout(1)` command does) to indicate timeout.

**Monitoring and Observability:** In future, we might add a flag for more
verbose logging or a debug mode to print API calls and such. That would help
diagnose provider-specific issues. Also, as an idea, we could stream the
cloud-init log from the VM (often accessible via serial console or cloud API)
to help debug why a provision failed. This is advanced and maybe outside
initial scope, but the design leaves room for such enhancements (since we have
the instance ID, we could fetch logs if needed).

In summary, by v1.0 Mriya will have a solid security posture for a CLI tool:

- Connections are secure (SSH).

- Does not expose user secrets.

- Cleans up resources to avoid unintended costs.

- Handles error paths gracefully to maintain the ephemeral promise (never
  leaving anything running).

- The user remains in control of their keys and data, with Mriya automating the
  heavy-lifting under the hood in a transparent way.

With these designs and features implemented step by step, Mriya will evolve
from a basic prototype to a robust multi-cloud tool, each stage informing the
next. The approach ensures that we validate core assumptions (e.g., viability
of volume caches, image snapshot speed, etc.) in increments, reducing risk and
learning as we go. The end result will streamline development and testing
workflows by providing on-demand, reproducible environments with minimal
hassle, combining the best of ephemeral CI and persistent development
environments.

**Sources:**

- Scaleway Instance API (volume attachment and instance creation
  parameters)([4](https://www.scaleway.com/en/developers/api/instances/#:~:text=,is%20possible%20to%20attach%20existing))([4](https://www.scaleway.com/en/developers/api/instances/#:~:text=Scaleway%20Project%20ID%20,Instance%20types%20and%20their%20IDs))

- Git2 repository ignore rules (for excluding gitignored
  files)([2](https://docs.rs/git2/latest/git2/struct.Repository.html#:~:text=,Result%3Cbool%2C%20Error))

- Rsync with gitignore filter for syncing only relevant
  files([1](https://stackoverflow.com/questions/13713101/rsync-exclude-according-to-gitignore-hgignore-svnignore-like-filter-c#:~:text=%60rsync%20,DEST%3E))

- Cloud-init user-data capabilities (install packages, add users/keys on first
  boot)([7](https://cloudinit.readthedocs.io/en/latest/explanation/format.html#:~:text=,first%20boot))

- Mozilla’s use of shared caches for ephemeral build VMs (motivating persistent
  cache volume and
  sccache)([6](https://blog.mozilla.org/ted/2016/11/21/sccache-mozillas-distributed-compiler-cache-now-written-in-rust/#:~:text=if%20we%20could%20deploy%20a,was))

- Charlie Labs ephemeral VM (“devbox”) process – similar workflow of checkout,
  run, then teardown with no
  state([3](https://docs.charlielabs.ai/how-it-works#:~:text=,devbox%20when%20edits%20are%20needed))([3](https://docs.charlielabs.ai/how-it-works#:~:text=,from%20the%20run%20is%20kept))
