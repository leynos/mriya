# Mriya development roadmap

This roadmap translates the technical design into phased, measurable work. It
uses phases for strategic milestones, steps for related workstreams, and tasks
for concrete, testable deliverables.

Checkbox states record whether the workstream's code exists; they do not assert
that every clause of a task's acceptance text has been demonstrated. Evidence
notes, dated 26 November 2026, record what the test suite actually establishes,
so a ticked box is not mistaken for live provider verification. Where a task
bundles several clauses, the note names the ones that remain unproven rather
than letting the tick imply them. Checkbox states are preserved as historical
delivery records, so a partial gap is recorded in the note instead of being
turned into a new unticked task or a reversed tick.

## 1. MVP – Scaleway single backend

### 1.1. Instance lifecycle and sync

- [x] Implement `ScalewayBackend` with create/wait/destroy covering token,
  project, image, and instance type inputs, and verify teardown leaves no
  residual resources via an integration check.
  - Evidence: the lifecycle code and its integration check exist, and teardown
    is now ownership-aware: every allocation is recorded in a durable ledger,
    cleanup powers the guest off, detaches preserved volumes, deletes owned
    servers, volumes, and routed addresses through the API that owns each one,
    and confirms each absence with an identity-checked listing. The
    "no residual resources" clause is asserted against a loopback provider API
    and recorded HTTP stubs; the opt-in live inventory scenarios compare
    provider listings before and after a run, but no executed live result is
    recorded. A live report on 7 November 2026 found the raw `DELETE` rejected
    while the server was running, which is why cleanup stops the server first.
    A create whose response is lost is reconciled by its allocation tag, and an
    unverified cleanup leaves a journal for `mriya recover`. Live provisioning
    itself has no recorded success on this revision; the create-request and
    user-data contracts changed for
    [issue #176](https://github.com/leynos/mriya/issues/176), and the SBS-rooted
    response shape from
    [issue #177](https://github.com/leynos/mriya/issues/177) is accepted by the
    local model but was not captured live.
  - The boot-volume type and size are now resolved explicitly, sent as
    `volumes["0"]`, captured from the provider, and reported; the opt-in live
    check for them has not been run. See
    [issue #155](https://github.com/leynos/mriya/issues/155).
  - Status: [issue #154](https://github.com/leynos/mriya/issues/154), which
    tracks the ownership-aware teardown, cancellation, and `mriya recover`
    work, is delivered in code; live provider verification is still
    unrecorded.
- [x] Ship git-aware file sync that uses rsync with `.gitignore` filters and
  avoids deleting ignored cache paths, proven by an end-to-end run where a
  pre-created `target/` on the remote is preserved and the local exit code
  matches the remote command.
  - Evidence: the `.gitignore` filter and `--delete` behaviour run against a
    local copy simulator (`tests/sync/rsync_simulator.rs`), and exit-code
    propagation runs against a scripted command runner. Preservation holds
    when the receiving directory already carries the matching `.gitignore`;
    rsync's default delete mode can remove an ignored path before that filter
    arrives on a fresh remote, which the simulation does not model. No recorded
    live run inspects a remote cache after sync.

### 1.2. Remote execution flow

- [x] Provide `mriya run` that invokes the system `ssh` client to execute a
  user command, streams stdout/stderr, and returns the remote exit status;
  acceptance: CLI run of `cargo test` returns identical codes locally and via
  Mriya.
  - Evidence: exit-code propagation, sync failure, and teardown failure are
    scripted; no recorded live run executes `cargo test` on an instance.
- [x] Define minimal `mriya.toml` profile schema for Scaleway credentials,
  defaults, and SSH key reference; acceptance: config validation rejects
  missing token/project/image/type/key fields with actionable errors.
  - Evidence: unit tests cover required-field validation and the diagnostic for
    each missing value.

## 2. Persistent cache volume

### 2.1. Volume attachment

- [x] Allow an optional volume ID in config and attach it at VM creation,
  mounting to a stable path; acceptance: two consecutive runs reuse the same
  volume and retain files created in the first run.
  - Evidence: attach and detach request bodies are asserted against a loopback
    HTTP stub, and the mount and routing steps are scripted. No test performs
    two consecutive runs, so file retention across runs is unverified. Volume
    creation still uses the Instances API `b_ssd` contract, and the attachment
    payload omits the `volume_type` that API expects for an `sbs_volume`;
    both are tracked in
    [issue #153](https://github.com/leynos/mriya/issues/153). That issue's live
    report on 7 November 2026 observed both rejections, using scratch patches
    for #176 and #177 so the paths could be reached.

### 2.2. Cache routing

- [x] Route build caches to the volume by setting `CARGO_HOME`, `RUSTUP_HOME`,
  and `CARGO_TARGET_DIR` (and equivalents for other languages) in the remote
  session; acceptance: repeated `cargo test` runs compile incrementally with
  unchanged source.
  - Evidence: the exported variables are asserted in the rendered remote
    command, and routing is gated on the mount path being a mount point. No
    test compiles twice or measures incremental reuse.

## 3. Configurable instances and cloud-init

### 3.1. Instance configurability

- [x] Support per-run or per-profile overrides for instance type and image,
  with provider-specific validation; acceptance: unsupported type/image names
  yield clear errors and valid overrides take effect in create requests.
  - Evidence: request construction for a valid non-default type and image is
    unit-tested. The opt-in live scenarios assert an unknown type and an
    unknown image label, but none proves that a valid non-default override is
    accepted by the provider. The unknown-image scenario can resolve to
    `ImageNotFound` before any create request. The unknown-type scenario
    requests `NOT_A_TYPE`, which the zone's product catalogue does not list.
    The catalogue lookup returns `ProductCatalogueUnavailable` before the
    POST, so the create-server response is not reached. The scenario assertion
    does not accept that error. No executed live result is recorded for this
    scenario.

### 3.2. Cloud-init provisioning

- [x] Accept inline or file-based cloud-init user data, pass it through the
  backend, and wait for SSH readiness; acceptance: provisioning script installs
  declared packages before the test command starts, verified by an integration
  run that uses a cloud-config to install a package and then executes it.
  - Evidence: an opt-in live scenario installs `jq` through cloud-config and
    runs `jq --version`; the repository records no executed result for it, only
    that it is skipped without `MRIYA_RUN_SCALEWAY_TESTS`. The create request no
    longer sends the rejected `cloud_init` field
    ([issue #176](https://github.com/leynos/mriya/issues/176)); the payload is
    uploaded separately before power-on, and that upload path is scripted.
    Readiness ordering, timeout, and teardown are scripted.

## 4. `mriya init` for cache volume preparation

### 4.1. Volume lifecycle automation

- [x] Implement `mriya init` to create a provider volume in the configured
  zone, format it (ext4), and detach it cleanly; acceptance: the new volume ID
  is written to `mriya.toml` and can be attached on the next `mriya run`.
  - Evidence: the behavioural scenarios cover success, formatting, readiness,
    cleanup, and configuration-write failures, and `--force` against a fake
    backend and scripted SSH runner. A failed `init` now deletes its owned
    volume when the failure precedes formatting, and promotes a formatted
    volume to retained before cleanup so it survives with its identifier
    reported; a journal left by an interrupted or unverified run is replayed by
    `mriya recover`. No live `mriya init` and no `init`-then-`run` test exists.
    Volume creation still posts to the Instance API, which Scaleway's changelog
    says has been unable to create block volumes since 30 April 2025, so the
    creation step is expected to fail until the migration lands. See
    [issue #153](https://github.com/leynos/mriya/issues/153).

### 4.2. Mount conventions

- [x] Establish a default mount point (for example `/mriya` or `/home`) and
  set symlinks or environment overrides so language toolchains and build
  outputs land on the volume; acceptance: after `mriya init`, caches survive VM
  teardown and are discovered automatically on subsequent runs.
  - Evidence: mounting, cache-directory creation, and environment routing are
    scripted. Cache survival across VM teardown is unverified.

## 5. `mriya bake-image`

### 5.1. Snapshot flow

- [ ] Provide a bake command that stops a VM, snapshots its root disk to a
  named custom image, and updates config to use that image; acceptance: the
  next run boots from the baked image without re-running cloud-init package
  installation.

### 5.2. Image hygiene

- [ ] Apply a naming scheme and retention policy guidance for baked images,
  and surface warnings for stale images; acceptance: documentation plus a CLI
  prompt describing storage implications when baking.

## 6. Integrated SSH and robustness

### 6.1. Native SSH client

- [ ] Replace system `ssh` with `russh`, supporting key loading (file and
  agent) and trust-on-first-use host key storage; acceptance: parity test
  showing identical output and exit codes versus the CLI ssh path.

### 6.2. Timeouts and cancellation

- [ ] Add configurable per-phase timeouts for VM creation, SSH readiness, and
  remote command execution, with `SIGINT`/`SIGTERM` handling that aborts the
  remote job between lifecycle steps and destroys the VM; acceptance: manual
  Ctrl+C leaves no orphaned instances or volumes, and each phase honours its
  configured bound.
  - Evidence: SIGINT and SIGTERM are handled between lifecycle steps, as
    recorded under [§8.3](#83-bounded-lifetimes). They stop the SSH children
    the run started, run the same ownership-aware cleanup as a successful exit,
    and exit 130 or 143; a second signal stops cleanup and leaves the journal
    for `mriya recover`. The remote-job abort and cleanup ordering are scripted,
    including a descendant that outlives its launcher. The configurable
    per-phase timeout clause is **not** met as written: the cloud-init budget,
    readiness interval, and bootstrap budget are settings on the orchestrators
    and environment-driven where they exist, but there is no general per-run
    override for creation, readiness, and remote-command execution. No recorded
    manual Ctrl+C run against live Scaleway exists. The item therefore remains
    open for the per-phase timeouts.

### 6.3. Progress visibility

- [ ] Emit structured progress logs for create, sync, run, and teardown, and
  present actionable errors; acceptance: smoke test shows phase-labelled logs
  and a clear message for a forced SSH authentication failure.

## 7. Multi-cloud rollout

### 7.1. Hetzner Cloud

- [ ] Implement `HetznerBackend` with server create/wait/destroy, volume
  attach/mount, and cloud-init pass-through; acceptance: end-to-end run on
  Hetzner using `mriya run` with caches persisted between two runs.

### 7.2. DigitalOcean

- [ ] Implement `DigitalOceanBackend` with droplet lifecycle, volume
  handling, cloud-init, and SSH key injection; acceptance: end-to-end run on
  DigitalOcean matches Scaleway behaviour, including cache reuse.

### 7.3. AWS EC2

- [ ] Implement `AwsBackend` using the official SDK with AMI, key pair,
  security group, subnet selection, EBS volume attachment, and cloud-init;
  acceptance: end-to-end run on AWS returns remote exit codes, reuses the cache
  volume, and enforces resource cleanup on failure.

### 7.4. Cost evidence before adoption

- [x] Write the opt-in benchmark protocol, the versioned JSON Lines record
  format, the offline validator, the integer billing calculator, and the
  source-cited example price sheet; acceptance: a campaign file validates and
  prices with no network access, and a file with no run records is refused.
- [x] Add the observation seams: phase timing through `RunObserver`, provider
  resource identifiers through `LifecycleSink`, and pre- and post-workload
  probes; acceptance: `mriya run` behaves exactly as before when no seam is
  configured.
- [x] Add the gated `mriya-bench run` harness and the offline equal-work
  report; acceptance: a paid run refuses without the operator opt-in and
  declared limits, and a cleanup doubt writes a residual record and stops.
- [ ] Run the protocol against each proposed backend before adoption, record
  the four pinned workloads with repeated timings, and publish the marginal and
  total-account comparison with any cache or storage capability difference
  stated; acceptance: a backend's cost claim cites a validated campaign file
  and a dated price sheet. This depends on
  [#153](https://github.com/leynos/mriya/issues/153)–[#155](https://github.com/leynos/mriya/issues/155)
  landing for honest Scaleway storage measurements.

## 8. Run provenance and paired comparisons

### 8.1. Provenance manifest

- [x] Stage each source into a private tree, hash it canonically, and record
  the source commit, dirty state, tree digest, pinned inputs, requested and
  provider-reported instance identity, host facts, invocations, outcome and
  teardown in an atomic, owner-only JSON manifest; acceptance: a recorded run
  writes the manifest on success and on failure, and a dirty tree is visible
  from it.

### 8.2. One-VM paired comparison

- [x] Add `mriya compare` with two named ref or working-tree arms, stage each
  arm once, run at least five alternating A/B pairs on one instance, record
  every invocation's round, arm, position and exit code, and stop on the first
  non-zero exit; acceptance: the comparison creates one instance, uses distinct
  arm destinations, and tears the instance down on success and failure.

### 8.3. Bounded lifetimes

- [x] Add a run deadline, `Ctrl-C`/`SIGTERM` checks between lifecycle steps,
  `timeout` bounds on remote invocations, and `mriya-run-<id>` /
  `mriya-expires-<unix-seconds>` tags; acceptance: an expired or interrupted
  run records its status and tears down, and a killed process leaves an
  instance the janitor can find.

### 8.4. Expiry sweep

- [x] Add `mriya-janitor --expired` and `--dry-run`: select past-expiry Mriya
  instances, detach non-root volumes so retained caches survive, delete the
  server, re-list servers and root volumes, and exit non-zero on residual
  resources; acceptance: the sweep preserves cache volumes and reports a server
  whose cache cannot be detached.
