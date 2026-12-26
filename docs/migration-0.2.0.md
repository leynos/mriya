# Migrating to 0.2.0

0.2.0 makes the development build standard a checked precondition instead of a
link-time surprise. This note lists what an existing checkout must change; a
fresh clone needs only the install step.

## Boot volume is explicit

Mriya now sends the boot volume in every create request as `volumes["0"]`, with
an explicit storage type and capacity, instead of leaving both to the
provider's per-image default. An existing profile that names neither setting
keeps working and receives the documented compatibility default: `l_ssd` at the
largest local capacity the type allows when the type and image can both use
local storage, otherwise `sbs_volume` at the larger of the image's root size
and 10 GB, rounded up to a whole gigabyte and kept inside the provider-wide
Block Storage range.

Set the environment variables:

- `SCW_BOOT_VOLUME_TYPE` — `l_ssd` (local SSD) or `sbs_volume` (Block
  Storage);
- `SCW_BOOT_VOLUME_SIZE_GB` — capacity in decimal gigabytes (10^9 bytes).

The matching root-level `boot_volume_type` and `boot_volume_size_gb` keys in
`mriya.toml` set the same fields. The size unit is decimal gigabytes, not the
binary gibibytes used by the cache volume's `volume_size_gb` setting; the two
are not interchangeable.

A profile that names only one setting has the other defaulted, and the run
output records which settings were defaulted. An impossible combination is
refused before anything is created, and `mriya init` runs the same check before
it creates a cache volume, so a bad boot configuration leaves no volume behind.

The boot volume is not the retained cache volume: `default_volume_id` still
names the cache, and a run reports the boot and cache allocations on separate
lines.

## Install the pinned tools

`make build`, `make test`, `make lint`, `make typecheck`, `make scaleway-test`,
and `make scaleway-janitor` now run `scripts/check-build-tools.sh` before any
compilation. The preflight requires:

- `mold` at exactly the version in `tools/mold/VERSION` (currently `2.41.0`);
- a C compiler that links with `-fuse-ld=mold` (GCC 12.1 or newer, or clang);
- the toolchain that `rust-toolchain.toml` pins, with its listed components.

Run `make install-build-tools` once. It downloads the pinned `mold` release,
verifies it against `tools/mold/SHA256SUMS`, unpacks it under
`$(BUILD_TOOLS_PREFIX)` (default `~/.local`), and installs the pinned toolchain.
`make check-build-tools` reports every missing prerequisite in one pass.

## Put the prefix on `PATH` for bare Cargo

The Makefile puts `$(BUILD_TOOLS_PREFIX)/bin` first on `PATH` for every recipe,
so `make` targets find the pinned release even when a distribution `mold`
appears earlier in the shell's `PATH`. A bare `cargo build` outside Make does
not: add that same directory to the shell profile. `BUILD_TOOLS_PREFIX`
defaults to `~/.local`, and the Makefile permits overriding it, so the example
names the variable rather than assuming the default:

```bash
export PATH="${BUILD_TOOLS_PREFIX:-$HOME/.local}/bin:$PATH"
```

## Configuration files use root-level keys

Mriya's configuration loader reads `mriya.toml` as a flat document. Section
tables were never read, so a file written in the old shape silently supplied
nothing. Write the keys at the root instead:

```toml
# Before: these tables were ignored
[scaleway]
secret_key = "scw-secret"
default_project_id = "11111111-2222-3333-4444-555555555555"
default_volume_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"

[sync]
ssh_identity_file = "~/.ssh/id_ed25519"

[init]
volume_size_gb = 20
```

```toml
# After: root-level keys
secret_key = "scw-secret"
default_project_id = "11111111-2222-3333-4444-555555555555"
default_volume_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
ssh_identity_file = "~/.ssh/id_ed25519"
volume_size_gb = 20
```

`mriya init` now writes `default_volume_id` at the root. To migrate a legacy
`[scaleway] default_volume_id`, move the value to the root key, or rerun
`mriya init --force` to replace it with a new volume in the selected TOML
configuration file.

The store edits TOML only. If discovery selects a YAML or JSON5 file,
`mriya init` refuses it with an error naming the format rather than parsing it
as TOML. Supply a `mriya.toml`. If `MRIYA_CONFIG_PATH` points at the rejected
file, update or unset that override as well: while it stays in place, discovery
keeps selecting the non-TOML file and the command refuses again.

`mriya init` refuses to replace a volume ID supplied by
`SCW_DEFAULT_VOLUME_ID`, even with `--force`, because the environment overrides
the file on every run. A variable that is set but blank is rejected too. To
replace such a volume, unset `SCW_DEFAULT_VOLUME_ID` and rerun
`mriya init --force`; the new ID is then recorded in the selected TOML
configuration file, which discovery may place at an explicit path, a home
dotfile, or `mriya.toml`.

## Required configuration selectors and diagnostics

A non-empty `MRIYA_CONFIG_PATH` is now a required selector. A missing,
unreadable, malformed, or relative-to-missing file fails the load, even when a
valid `mriya.toml` exists. Unset the variable, or set it to an empty value, to
restore automatic discovery. A drive-relative selector also fails closed.

`mriya init` refuses to write a selected path that is not valid UTF-8, reports
the error, and leaves the project file untouched.

Absent required keys are reported by the loader as
`OrthoError::MissingRequiredValues`, listing `secret_key` and
`default_project_id` with their environment and file routes. Update any script
that matches the old message text.

`ssh_identity_file` is optional. When it is absent, SSH uses its default key
locations; blank values remain rejected.

## SSH access gate and identity checks

The default SSH access mode is now `project-key`, and both `mriya run` and
`mriya init` check it before any billable operation. `mriya` asks the Scaleway
IAM API to list the project's enabled SSH keys. A project with no enabled key
is refused before allocation. A listing that cannot be read, including one
refused with `permissions_denied`, is also refused before allocation with a
distinct "cannot confirm" message; it is never reported as an empty list.

**Restricted API keys are affected.** A key that previously worked with a
registered project SSH key now needs `SSHKeysReadOnly` to pass the default
gate. The alternatives are:

- grant the API key the `SSHKeysReadOnly` permission set;
- set `MRIYA_SYNC_SSH_ACCESS=ephemeral` (or `ssh_access = "ephemeral"` in
  `mriya.toml`) to generate and install a per-invocation key with no
  project-key IAM permission; or
- set `MRIYA_SYNC_SSH_ACCESS=external` when keys are installed another way,
  which skips the listing.

The `ephemeral` mode cannot be combined with `ssh_identity_file`; such a
configuration is rejected before allocation. The new `ssh_identities_only`
setting (environment `MRIYA_SYNC_SSH_IDENTITIES_ONLY`) adds
`-o IdentitiesOnly=yes` when true and defaults to false; `ephemeral` enables it
for the generated key and also passes `-F none` so OpenSSH configuration files
cannot add another identity. When an operator payload is combined with the key
script, each accepted prefix gets the MIME type cloud-init routes to its
handler; a payload that is already a MIME document is refused with guidance to
use `external` with a matching local identity.

A configured `ssh_identity_file` is now expanded through `HOME` and checked for
readability before allocation as well, for both commands. A missing or
unreadable file is refused with a message naming it and suggesting
`MRIYA_SYNC_SSH_ACCESS=ephemeral`.

The readiness timeout now distinguishes a publickey denial from a connection
failure and includes the last stderr line and actionable guidance, including
the restricted-API-key note. See [SSH access](users-guide.md#ssh-access) for
the modes, gate messages, IAM permission table, project-ID discovery, and user
recommendation.

## Library API changes

- `mriya::init::InitRequest` can no longer be built with a struct literal
  outside the crate: its provenance fields are private, so the earlier public
  field list is no longer enough. `volume`, `instance_request`, and
  `overwrite_existing_volume_id` remain public. The private state is
  `configured_volume_id`, read through `configured_volume_id()`, and
  `volume_id_source`, read through `volume_id_source()`. Build the request with
  `InitRequest::new(volume, instance_request, overwrite, source)` when the
  parts are already known, or with
  `InitRequest::from_config_with_source(inputs, source)`, where `inputs` is an
  `InitRequestInputs` carrying `scaleway`, `init_config`, `project_name`, and
  `overwrite_existing_volume_id`. Every public constructor takes an explicit
  `VolumeIdSource`; no public path guesses provenance after construction.
  `from_config_with_source` turns `VolumeIdSource::None` into `File` when the
  resolved configuration carries a usable ID, because an absent environment
  scan means the value came from the configuration layer. Code that has not
  scanned the environment, and so cannot rule out an environment-merged ID,
  must call `request_from_loaded_config(...)`, which scans it and passes the
  result into the constructor; `main.rs` does this.
- `InitRequest::new` accepts every source. A `File` source with no configured
  ID is malformed, and the orchestrator refuses it with
  `InitError::FileVolumeIdSourceWithoutId` before allocating anything, even with
  `--force`.
- `VolumeIdSource` is new: `None`, `File`, or
  `Environment { variable, value }`, where an empty `value` means the variable
  was present but blank.
- `ConfigStoreError` gains `UnsupportedFormat { path, format }`;
  `Selection { message }`, for a failed explicit selector or a broken automatic
  candidate that no layer superseded; and `NonUtf8Path`, for a selected path
  the store cannot edit as UTF-8. Add match arms to exhaustive matches.
- `InitError` gains `EnvironmentVolumeIdSource { variable, value }`,
  `BlankVolumeIdSource { variable }`,
  `FileVolumeAlreadyConfigured { volume_id }`, and
  `FileVolumeIdSourceWithoutId`; add match arms to exhaustive matches.
- `InitCompositionError` is new, wraps `InitRequestError`, and adds
  `NonUtf8VolumeId { variable }`; the composition helpers return it.
- New public re-exports: `VolumeIdSource`, `InitRequestInputs`,
  `InitCompositionError`, `VOLUME_ID_ENV_VAR`, `environment_volume_id`, and
  `request_from_loaded_config`.
- `CommandRunner` gains `run_until(program, args, deadline)`. Its provided
  default delegates to `run` and ignores the deadline, so existing
  implementations compile unchanged; a runner that can bound its children
  overrides it. `Syncer::run_remote_raw_until` exposes the same bound for one
  raw SSH command.
- `mriya::readiness` is new and is also re-exported at the crate root.
  `AccessReadiness` carries the budget a workflow waits for authentication,
  `AccessReadinessFailure` reports the attempt count, elapsed time and a
  reason, and `DEFAULT_READINESS_BUDGET` is 300 seconds.
  `Syncer::wait_for_authenticated_ssh` takes an `AccessReadiness` and returns
  `AccessReadinessFailure`.
- `SshReadinessPolicy`, `SshReadinessError`, and `SshReadinessTimeout` remain
  in `mriya::sync` for callers that control the probe interval.
  `Syncer::wait_for_authenticated_ssh_with_policy` exposes that adapter-level
  policy, and `DEFAULT_SSH_READINESS_INTERVAL` and
  `DEFAULT_SSH_READINESS_TIMEOUT` remain. `SshReadinessError::Command` gains
  `attempts` and `elapsed` fields; add them to exhaustive matches.
- `InitOrchestrator::new` is no longer a `const fn`. Both orchestrators gain
  `with_ssh_readiness_policy(readiness)`, which takes an `AccessReadiness` and
  replaces the default 300-second budget. The adapter supplies the five-second
  probe interval. Both also gain `with_env(env)`, which injects the environment
  used for `~/` identity expansion across every SSH and rsync call; the
  constructors use `DefaultEnv`. `Syncer` gains `sync_with_env`,
  `run_remote_with_env` and `run_remote_raw_with_env` beside the existing entry
  points, which keep using `DefaultEnv`.
- `SyncError::DeadlineExceeded` gains a `stop_note` field. Add it to exhaustive
  matches and constructors.
- `RunError` and `InitError` gain `BootstrapTimeout { message }` for a backend
  readiness wait that outlives the shared budget. `RunError::SshReadiness` and
  `InitError::SshReadiness` carry `source: AccessReadinessFailure`.
  `RunError::CacheMount` keeps its `message` field only; the SSH status and
  identity details stay inside the sync adapter and are rendered into that
  message. Add match arms to exhaustive matches for the new variants.
- The public `From<scaleway_rs::ScalewayError> for ScalewayBackendError` impl is
  removed, and `scaleway-rs` is no longer a dependency. Downstream callers that
  relied on that conversion should map their provider error into a local
  `ScalewayBackendError` variant, such as `Provider { message }`.
  `ScalewayBackendError::Provider` messages now include the HTTP status (for
  example, `status 400: ...`) and the response text, or an explicit
  unreadable-body detail, when the provider answered. A structured provider
  error renders its type and message as
  `Api: {type} - {message} (status {status})`, not the full body. A JSON decode
  failure after a 2xx response carries `Request: {detail}` without a status. A
  server create receiving a 3xx, 5xx or unreadable response is now reconciled
  by allocation tag instead of being returned as a definite rejection; an
  unresolved reconciliation returns `AllocationOutcomeUnknown` and emits
  `AllocationUncertain`. Tests comparing full message values must update their
  expected text.
- `RunError` and `InitError` gain `SshAccess { error: SshAccessError }` for a
  pre-allocation SSH access prerequisite or gate failure. Add match arms to
  exhaustive matches.
- `Backend` gains `project_ssh_key_status(&self, project_id: &str)`,
  returning the new `ProjectKeyStatus` (`Present { count }`, `Empty`, or
  `Unknown { cause, detail }`) for the project the request targets, where
  `cause` is a `ProjectKeyUnknownCause` (`Forbidden`, `Unavailable`,
  `Undecodable`, `Inconsistent`, or `Unsupported`). The provided implementation
  returns `Unknown` with the `Unsupported` cause and the detail "not supported
  by this backend", so an implementation that does not override it is treated
  as unconfirmed by the gate. `mriya::ProjectKeyStatus` and
  `mriya::ProjectKeyUnknownCause` are re-exported at the crate root.
- `mriya::ssh_access` is new. It exposes `SshAccessError`, `SshAccessRefusal`,
  `SshAccessCause`, `UserDataCompositionCause`, `classify_project_key_status`,
  `EphemeralKey`, `KeyAccounts`, `PreparedAccess`, `SshAccessMode`, `prepare`,
  `prepare_with`, `AccessContext`, `prepare_access`, `prepare_run_request`,
  `prepare_init_request`, `prepare_gated_run_request`,
  `prepare_gated_init_request`, `render_install_script`, `compose_user_data`,
  `check_identity_file`, and `check_project_keys`. The gated preparation
  functions check the local identity file before the project-key query and map
  a gate refusal to `SshAccessError::Refused`; `RunOrchestrator` and
  `InitOrchestrator` gain `with_ssh_access_checked` for callers that already
  ran that gate, so the provider is not queried twice. `SshAccessMode` moved
  from `mriya::sync` to the domain module and is re-exported at the crate root;
  `sync::SshAccessSetting` now owns the serialized `ssh_access` configuration
  spelling and maps onto `SshAccessMode` at the boundary.
  `prepare(config, workspace)` and `EphemeralKey::generate(comment, workspace)`
  take the synchronized workspace path so the generated private key directory
  is created outside it, even when `TMPDIR` or a symbolic link resolves inside.
  `prepare_with` keeps its two-argument shape and receives an injected
  generator. `SshAccessError::UserDataComposition` now carries `cause` and
  `detail`, and `SshAccessRefusal::AccessUnconfirmed` carries `cause` and
  `detail`; operator remedies for SSH access failures render through
  `mriya::presentation::ssh_access`.
- `SyncConfig` gains `ssh_access: SshAccessSetting` and
  `ssh_identities_only: bool`; `SyncError` gains `SshAccessConflict`. `Syncer`
  gains `from_prepared(config, runner)` and `ssh_access()`. `InitRequest` gains
  the `helper_user_data: Option<String>` field.
- `ProbeFailureKind` and `classify_probe` are exported from `mriya::sync`.
  `SshReadinessTimeout` gains `last_stderr_line` and `kind` fields, and its
  message adds the classification and guidance. Add fields to exhaustive
  destructuring of the struct.

### Structural teardown changes `RunError`

`mriya run` and `mriya init` now share one teardown point, so every resolved
work outcome attempts cleanup. The public error contract changes:

- `RunError::Teardown` is now a struct variant whose fields are
  `completed: Option<Box<ObservedRun>>`,
  `source: Box<dyn Error + Send + Sync>`, and `warnings: Vec<String>`. Update
  exhaustive matches and constructors. `completed` preserves the workload when
  only teardown failed; it is `None` on the benchmark's split lifecycle, where
  no workload value is available. The workload is boxed because its output is
  large and the error travels by value through the CLI. The source is boxed
  because teardown can fail either in the provider's destroy call or in
  ownership-aware cleanup, which reports a typed `CleanupFailure`. `warnings`
  carries the notes gathered before teardown, such as a cache volume that could
  not be unmounted.
- `RunError::Mount { message, source }` is new, for a cache mount call that
  could not be invoked. That failure previously appeared as `RunError::Sync`.
  `RunError::CacheMount` remains for a call that completed over SSH but did not
  settle the mount's state.
- `RunError::completed_run()` and `RunError::exit_code()` expose the completed
  workload and its remote status through a teardown failure. The CLI still
  exits 1 when teardown fails; the status is reported in the error text as
  `(remote command exited with status <n>)` or
  `(remote command terminated without an exit status)`.
- When work fails, `run` now runs ownership-aware cleanup on every failure
  path, not only readiness and mount failures. Cleanup detaches every retained
  or borrowed volume before deleting an owned resource, and reports a detach it
  cannot confirm as residual instead of destroying the instance. A completed
  run also cleans up from the ledger, which destroys the instance and its owned
  resources while preserving the cache volume.
- `mriya init` promotes a formatted volume to `Retained` before cleanup runs,
  so the cache is detached and preserved even though the helper is destroyed.
  The configuration is written only after cleanup verifies its postconditions.
  If that write fails, the formatted volume is kept and the command prints the
  exact `default_volume_id` setting to add. A failure before formatting leaves
  the volume `Owned`, so cleanup deletes it rather than leaking an unformatted
  volume. `init` sends no explicit volume-delete request; ownership-aware
  cleanup only deletes a volume the ledger records as owned.

## Recover interrupted allocations

`mriya run` and `mriya init` now record an ownership ledger to a recovery
journal before the provider can create anything, and rewrite it after every
allocation. Each command removes its journal only after cleanup verified every
postcondition, so a journal that remains marks an allocation that may not have
been settled: the process was interrupted, the provider's answer to a create
was lost, or cleanup could not verify the state. Replay every remaining journal
with `mriya recover`. It claims each journal, cleans up the resources it names
with the same ownership-aware cleanup a run uses, and removes the journal only
when every postcondition is verified.

A journal whose recorded owner is demonstrably alive is skipped, even with
`--force`: that run still owns the resources and may be rewriting the journal.
A journal that records no owner, which happens on a host without `/proc`, may
belong to a live run. It is kept by default; confirm that no `mriya run` or
`mriya init` owns the allocation, then replay it with `mriya recover --force`.

Recovery never deletes a retained cache volume. It verifies the volume is
present and detached, then keeps the journal until the volume identifier is
recorded in configuration, either as the root-level `default_volume_id` or in
`SCW_DEFAULT_VOLUME_ID`. Recording the identifier makes the volume reusable by
the next run and lets the journal be cleared.

When a current `mriya recover` meets a leftover version-1 journal it can
replay, it publishes a migration fence at the older `.<journal>.lock` path and
replaces the journal's path with a migration barrier directory holding
`record.json` at schema version 2. An older build cannot read that directory,
cannot rename a file over it, and skips it when listing journals, so an older
reclaimer that loaded the version-1 record before the migration cannot rewrite
the journal or start cleanup beside the new claim. The barrier is published by
an atomic exchange where the platform supports one, or by renaming the old file
aside and moving the barrier into place otherwise. An older recovery that had
already begun cleanup before the migration is not stopped by the barrier, and
the fallback publication is not atomic. Before running a current recovery on a
host that may still run an older build, confirm that no older `mriya recover`
process is running for the journals, stop any older recovery and wait for it to
exit, and on a platform or filesystem without atomic exchange keep older
recoveries stopped throughout. If the fallback publication is interrupted
between renaming the old file aside and moving the barrier into place, the next
journal listing still reports the logical journal, and the next recovery
promotes the staged barrier or restores the backup before replaying. Leftover
backup and staging artefacts are renamed to a retired name that listings and
repair ignore before deletion, and settlement retires them before removing the
logical journal, so a failed deletion cannot restore an old record later. A
current recovery also verifies the legacy fence before cleanup; if it reports a
missing or replaced fence, or refuses a legacy or malformed claim file, confirm
no older or current recovery is running, remove the named file, and retry.

Cancellation uses the same path: `SIGINT` (Ctrl+C) and `SIGTERM` run
ownership-aware cleanup and exit with status 130 or 143. A second signal stops
cleanup early and leaves the journal for `mriya recover`.

The user guide's
[recovery section](users-guide.md#cleanup-recovery-and-cancellation) has the
full command reference, including replay diagnostics and the retained-volume
setting.

## What did not change

- macOS and Windows keep their platform linker; the preflight skips the linker
  checks there and says so.
- `make release` and the release workflow still need none of these tools. They
  assign their own `RUSTFLAGS`, so a shipped artefact keeps the platform linker.
- Coverage builds still run without the fast flags.

## Environment access goes through `mockable`

Production code no longer reads environment variables through `std::env`: it
reads them through `mockable::Env`, and `DefaultEnv` is injected at each entry
point. Reads that are not environment variables are unaffected; `main.rs` still
calls `std::env::current_dir`, which has no `Env` equivalent. `mriya init` also
scans for any spelling of `SCW_DEFAULT_VOLUME_ID` through
`ortho_config::process_scan_env_source`, the boundary the loader itself scans,
because `mockable` cannot enumerate variables; tests inject an
`ortho_config::MapEnv` for that check. Every named read stays on
`mockable::Env`. Library users keep every existing entry point and gain
injectable ones beside them:

- `mriya::sync::expand_tilde(path)` is unchanged in name, signature and
  arity, and still returns the path unchanged when `HOME` is absent. Its one
  behaviour change is the undecodable case described below;
- `mriya::sync::expand_tilde_with_home(path, home)` — the pure expansion, with
  `home_from_env` supplying the value and reporting why it could not;
- `mriya::cloud_init::resolve_cloud_init_user_data_with_env`;
- `ScalewayBackend::new_with_env`.

`SyncError` and `CloudInitError` each gain a `HomeUnavailable` variant, because
the environment can no longer be read silently at the point of expansion:

```rust
SyncError::HomeUnavailable { path: String, source: sync::HomeUnavailable }
CloudInitError::HomeUnavailable { path: String }
```

Neither variant existed in 0.1.0, so no released variant changes shape. A
downstream exhaustive `match` over either enum needs a new arm; code that only
formats the error is unaffected, and the message names the file.

`mockable` 3.0.0 with default features off is now a regular and build
dependency. `temp-env` was removed: no test mutates the process environment.
The decision and its rationale are recorded in
[ADR 002](adrs/adr-0002-environment-access.md), including the later addendum
that records the volume-ID scan exception.

### Behaviour changes

- `mriya run` and `mriya init` now require authentication, not just a listening
  SSH port. After the TCP readiness wait they run `true` as the configured
  `ssh_user`, presenting `ssh_identity_file` or SSH's default identities, and
  retry every five seconds inside the remainder of a 300-second bootstrap
  budget that starts before the backend readiness wait and caps that wait. A
  readiness or mount failure attempts to detach a configured cache volume
  before teardown; when the detach fails both `mriya run` and `mriya init`
  retain the instance because detachment could not be confirmed. A host that
  accepts TCP before its key is installed therefore no longer proceeds into
  rsync and fails with `Permission denied (publickey)`. A timeout names the
  user, host, port, identity, attempt count, and last status and stderr, and
  attempts to destroy the instance or helper, including any teardown failure in
  the returned error.
- A cache mount that completes with a non-zero status below 255 remains
  best-effort: the run continues without the cache and reports the
  cache-restore phase as unverified with the status and stderr. Status 255 or a
  missing status means the SSH call itself failed, so the run is aborted and
  the orchestrator attempts to destroy the instance, including any teardown
  failure in the error, rather than syncing over a broken connection.
- A `~/` path with a `HOME` that is not valid UTF-8 is now an error rather than
  a lossily converted path. The message names the file and suggests an absolute
  path: an absolute `--cloud-init-file`, or an absolute `ssh_identity_file`.
  `mriya init` reports the same cause when its format command is reached,
  rather than a bare volume-format failure.
- `expand_tilde`, the compatibility entry point, reports no error by design,
  so for it the undecodable case returns the path unchanged, exactly as an
  absent `HOME` does.
- The test-support `EnvGuard` and `ENV_LOCK` are gone from the public
  `test_support` module. A test of production logic injects a
  `mockable::MockEnv`, a `Command::env` for a spawned child, or an
  `ortho_config::MapEnv` where the loader's own boundary is being exercised. No
  test mutates the process environment.

## Scaleway create-response decoding and cleanup

SBS-rooted create and list responses no longer require a volume `name`, and a
missing name or null size is tolerated. Volume entries stay raw until a
consumer selects one, so an unknown or malformed non-root entry cannot fail a
response. Root capture decodes only the selected boot entry, and detachment
decodes only index `"0"`.

### Decoding and cleanup changes

- `ScalewayBackendError` gains the variant
  `UnreadableCreateResponse(Box<UnreadableCreateResponseDetails>)`. A
  downstream exhaustive `match` over the enum needs a new arm; code that only
  formats the error is unaffected. The variant is `#[error(transparent)]`, so
  its message comes from the details type.
- `UnreadableCreateResponseDetails` is newly re-exported from the crate root.
  It carries `server_id`, `zone`, `message`, `teardown_failure` and the
  decoding failure as its `source`.
- A successful create response that cannot be decoded but still names a usable
  server now returns `UnreadableCreateResponse` after a best-effort DELETE,
  instead of `CreateCleanupFailed`. A response with no usable identifier, or
  one whose body cannot be read at all, still returns a provider error and
  reports that the server was not cleaned up.
- A stopped server without an advertised `poweron` action is still refused
  with `PowerOnNotAllowed`. A null, absent or empty action list does not
  authorize power-on.
