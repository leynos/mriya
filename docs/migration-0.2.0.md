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
`mriya.toml` set the same fields. Both the boot-volume size and the cache
volume's `volume_size_gb` are counts of decimal gigabytes (10^9 bytes), but
they are separate settings: the boot disk belongs to one instance and is not
reused by the next run, while `default_volume_id` names a retained cache
volume. An SBS root volume can outlive server deletion and remain billed, so
its cleanup is not guaranteed.

A profile that names only one setting has the other defaulted, and the run
output records which settings were defaulted. An impossible combination is
refused before anything is created, and `mriya init` runs the same check before
it creates a cache volume, so a bad boot configuration leaves no volume behind.

The boot volume is not the retained cache volume: `default_volume_id` still
names the cache, and a run reports the boot and cache allocations on separate
lines.

## Cache volumes move to Block Storage

Scaleway retired the Instances API volume contract this project used for its
cache. The cache is now created, looked up, waited on and deleted through the
Block Storage v1 API, and attached to the instance with
`volume_type: sbs_volume`.

- A legacy `b_ssd` cache volume is refused. Migrate it before upgrading; see
  [Migrating a legacy cache volume](cache-volume-migration.md).
- The supported classes are `sbs_5k` (the default) and `sbs_15k`. Set
  `MRIYA_INIT_VOLUME_TIER` or `[init].volume_tier`.
- `volume_size_gb` and `MRIYA_INIT_VOLUME_SIZE_GB` count decimal gigabytes
  (10^9 bytes), not binary gibibytes. The default is 20 and the minimum is 5
  GB; the provider enforces any upper bound, so review any configured size.
- `InitConfig` gains `volume_tier`. A struct literal that names only
  `volume_size_gb` must add the tier or take its default:
  `InitConfig { volume_size_gb: 20, ..InitConfig::default() }`. `validate` is
  no longer a `const fn`, so a const caller must validate at runtime.
  `InitConfig::load_without_cli_args` and `InitConfig::with_file_settings`
  moved out of the domain type into `src/init_composition.rs`: call
  `load_init_config_without_cli_args()` and
  `init_config_with_file_settings(config, &store, env)` instead. That overlay
  takes `&dyn ortho_config::ScanEnvSource`; production passes
  `process_scan_env_source`, and the `[init]` override scan no longer panics on
  an unrelated non-UTF-8 variable. `InitConfig` now holds only values and pure
  validation.
- `mriya init --force` replaces a configured volume only after the replacement
  is ready. A legacy effective volume ID blocks replacement until its data is
  migrated, even with `--force`. On a non-Unix platform, `--force` is refused
  before anything is allocated because the checked configuration update needs
  an advisory file lock; the error directs the operator to update
  `default_volume_id` in the configuration file by hand instead.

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

## Init and volume errors are typed

`InitError::Format` and `InitError::Teardown` are removed. A downstream `match`
on either must map to the replacement variants:

- `InitError::Format` becomes `FormatFailed`, `FormatDeviceNotFound`,
  `FormatDeviceAmbiguous`, `FormatRootDisk`, `FormatRootUnknown` or
  `FormatSignaturePresent`, depending on the refusal the cache-device script
  reported.
- `InitError::Teardown` becomes `FormatterTeardown` when the formatter could
  not be stopped or detached, or when it was detached and destroying it failed
  while deleting the detached cache volume succeeded, and `TeardownAfterDetach`
  when the formatter was detached and deleting the detached cache volume also
  failed.

`InitError::Volume`, `InitError::Provision` and `InitError::Detach` now box
their backend payload, so a pattern that binds the error must dereference the
box or match with `..`. `ScalewayBackendError` similarly gains a
`VolumeRequest` variant that carries the typed `VolumeRequestError` instead of
a formatted string, and `VolumeAlreadyAttached` gains a `recovery` field.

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
  candidate that no layer superseded; `NonUtf8Path`, for a selected path the
  store cannot edit as UTF-8; and `ForcedReplacementUnsupported { path }`, for
  a checked replacement where no advisory file lock is available. Add match
  arms to exhaustive matches. `LegacyVolumeConfigured` is removed from
  `ConfigStoreError`; use `InitError::LegacyVolumeConfigured { volume_id }`.
  `ConfigWriter` now lives in the init domain and returns `VolumeConfigOutcome`
  (`Published` or `Unconfirmed`) and `VolumeConfigError` rather than
  `ConfigStoreError`; `NotDurable` maps to `Unconfirmed`, which
  `InitError::ConfigUnconfirmed { path }` surfaces. Its `write_volume_id`
  method takes `ExpectedPrevious` (`Unbound`, `Absent` or `Configured`) instead
  of a nested `Option` to bind a write to the previously checked value.
  Overwrite and migration guidance is rendered by `src/cli_report.rs` rather
  than carried by the configuration error.
- `InitError` gains `EnvironmentVolumeIdSource { variable, value }`,
  `BlankVolumeIdSource { variable }`,
  `FileVolumeAlreadyConfigured { volume_id }`, `FileVolumeIdSourceWithoutId`,
  `ForcedWriteUnsupported` for `--force` on a platform without an advisory file
  lock, whose message directs the operator to update `default_volume_id` in the
  configuration file by hand, `ConfigUnconfirmed { path }`, and
  `VolumeLookup { volume_id, source }` for a configured volume that cannot be
  read before a replacement is considered; add match arms to exhaustive matches.
  `InitError::Config` carries `VolumeConfigError` instead of
  `ConfigStoreError`, and `InitError::FormatFailed` no longer carries a
  `SyncError` source. `InitOrchestrator` takes any `GuestFormatter` instead of
  a concrete `Syncer`; the sync adapter implements that port.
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
  matches and constructors. `SyncError` also gains
  `RemotePathNotAbsolute { remote_path }`, raised by `SyncConfig::validate` for
  a `remote_path` that is not an absolute guest path;
  `MountPathLineBreak { field }` for a `volume_mount_path` containing a newline
  or carriage return; the status protocol escapes line breaks, so this is a
  configuration restriction, not a protocol limitation;
  `CacheSetup { message }` for a cache guard that refuses before the workload
  starts, classified only from the per-invocation
  `MRIYA_CACHE_GUARD=refused:<uuid>` token, so a workload that prints the
  marker itself is not misreported; and
  `WorkspaceInsideCache { remote_path, mount_path }` for a workspace at or
  inside the cache mount, and `RemotePathWildcard { remote_path }` when an
  attached cache is transferred to a destination containing `*`, `?`, `[` or
  `]`, because rsync could let the remote shell expand it; an unprotected
  transfer keeps its original path behaviour. Add match arms for exhaustive
  matches. `validate` now applies the absolute-path and single-line rules, so a
  loaded configuration is refused before a `Syncer` is built.
- `create_cache_directories_command` now takes the mount path and owner as
  separate arguments (`create_cache_directories_command(mount_path, owner)`)
  instead of one argument. The generated command refuses a symlink at any
  managed cache-directory component and no longer masks a directory-creation
  failure; callers must check its exit status. Public callers of the old
  single-argument form must pass `ssh_user` as the owner.
- `RunError` and `InitError` gain `BootstrapTimeout { message }` for a backend
  readiness wait that outlives the shared budget. `RunError::SshReadiness` and
  `InitError::SshReadiness` carry `source: AccessReadinessFailure`.
  `RunError::CacheMount` carries `message: String` and an optional sync
  `source`, because a mount that cannot be verified may also have failed at the
  transport level. Add match arms to exhaustive matches for the new variants.
- `RunError::Teardown` is now a struct variant:
  `Teardown { completed, source, stage }`. A pattern such as
  `RunError::Teardown(error)` must become
  `RunError::Teardown { completed, source, stage }`; see
  [Structural teardown changes `RunError`](#structural-teardown-changes-runerror)
  for the completed-workload contract. `completed` is an
  `Option<Box<ObservedRun>>`, `source` is the `BackendError`, and `stage` is an
  `Option<TeardownStage>` naming the teardown step that failed when the backend
  reported one. `RunError::Provision` boxes its backend payload, and the
  `source` field of `RunError::Wait` is boxed too. `RunError` also gains
  `Unmount { message, source, stage, completed }` for a cache that could not be
  verified as unmounted, where `source` is an optional boxed backend error,
  `stage` is an `Option<TeardownStage>` naming the provider teardown step that
  also failed, and `completed` is an optional boxed `ObservedRun`. The display
  names that stage when it is present. Add a match arm for it.
- `RunOrchestrator::execute_phases` now returns
  `(CleanupToken, ObservedRun)`: the observations are available before cleanup
  starts. Pass the token to `teardown_observed(cleanup)`. The token supplies
  the cache volume ID and mount path that teardown uses. `CleanupToken` binds
  the instance handle, its networking, the cache volume ID taken from the
  request, and the mount path, so teardown cannot detach a different volume,
  unmount a different path, or skip detachment for a cached run. Its `handle()`
  and `volume_id()` accessors expose the values without giving up the token.
- `Syncer::sync_with_env` now takes a `TransferPolicy` naming the environment
  and a `CacheProtection`. `Unprotected` transfers the workspace as-is, so a
  run without an attached volume still copies a project directory below the
  configured mount path; `Attached` protects a verified mounted cache from
  rsync's `--delete`, refuses a workspace at or inside the mount, and checks on
  the guest that neither the supplied destination nor the cache mount resolves
  through a symlink alias (`SyncError::WorkspaceAliased` or
  `SyncError::MountAliased`). `sync` and `sync_and_run` take the no-cache path,
  so a run with an attached volume calls `sync_with_env` with a policy naming
  `CacheProtection::Attached` itself. The former `sync_with_cache`,
  `sync_with_cache_env`, `sync_and_run_with_cache` and `sync_without_cache`
  entry points are removed.

### Boot-volume size errors are nested

`ScalewayBackendError` groups the three boot-volume size refusals under
`BootVolumeSize(BootVolumeSizeError)`, so a downstream match on a former
top-level variant no longer compiles. Map each arm to the nested variant of the
same name:

```rust
ScalewayBackendError::BootVolumeBelowImageSize { .. }
// becomes
ScalewayBackendError::BootVolumeSize(
    BootVolumeSizeError::BootVolumeBelowImageSize { .. },
);

ScalewayBackendError::BootVolumeSizeOutOfBounds { .. }
// becomes
ScalewayBackendError::BootVolumeSize(
    BootVolumeSizeError::BootVolumeSizeOutOfBounds { .. },
);

ScalewayBackendError::BootVolumeSizeUnaligned { .. }
// becomes
ScalewayBackendError::BootVolumeSize(
    BootVolumeSizeError::BootVolumeSizeUnaligned { .. },
);
```

`BootVolumeSizeError` is re-exported from `mriya::scaleway`, so the nested
variants are reachable without importing a private module.

### Structural teardown changes `RunError`

`mriya run` and `mriya init` now share one teardown point, so every resolved
work outcome attempts cleanup. The public error contract changes:

- `RunError::Teardown` is now a struct variant:
  `Teardown { completed, source, stage }`. Update exhaustive matches and
  constructors. `completed` preserves the workload when only teardown failed;
  it is `None` on the benchmark's split lifecycle, where no workload value is
  available. The value is boxed because the workload output is large and the
  error travels by value through the CLI. `stage` records the failed teardown
  step so a caller can distinguish a stop failure, which may leave the cache
  attached, from a destroy failure, which follows confirmed detachment.
- `RunError::CacheMount { message, source }` is the single mount-failure
  variant. `source: Some(_)` reports an SSH call that could not be started or
  did not complete; no source reports a completed guest refusal or an
  unverified mount. Match `CacheMount` for both failure shapes.
- `RunError::completed_run()` and `RunError::exit_code()` expose the completed
  workload and its remote status through a teardown or unmount failure. The CLI
  still exits 1 when cleanup fails; the status is reported in the error text as
  `(remote command exited with status <n>)` or
  `(remote command terminated without an exit status)`.
- `run` unmounts the cache, detaches a configured volume, and only then
  destroys the server on every resolved outcome, including a completed
  workload. The guest unmount is bounded at 300 seconds; an expiry is reported
  as unverified and the detach still runs, while provider teardown has no
  overall bound. A failed detach retains the instance rather than risking the
  volume.
- `mriya init` deletes only the volume it created, and only after the cache is
  confirmed detached. A stop or detach failure leaves the cache possibly
  attached, so confirm detachment before removing the formatter: deleting the
  formatter first could delete the cache too. That failure retains the helper
  and the volume and reports both IDs with a recovery command. A destroy
  failure whose detached-volume deletion succeeded leaves only the server, so
  removing the formatter recovers it. The configuration is written only after
  teardown resolves successfully.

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
`ortho_config::MapEnv` for that check. The `[init]` overlay uses the same
`ScanEnvSource` boundary for its `MRIYA_INIT_` overrides, and that scan is
non-panicking, so an unrelated non-UTF-8 variable cannot abort init. Every
named read stays on `mockable::Env`. Library users keep every existing entry
point and gain injectable ones beside them:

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
