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

The matching `boot_volume_type` and `boot_volume_size_gb` keys in `[scaleway]`
are accepted by the schema but not yet read by the loader (issue #195); use the
environment variables until that gap closes. Both the boot-volume size and the
cache volume's `volume_size_gb` are counts of decimal gigabytes (10^9 bytes),
but they are separate settings: the boot disk belongs to one instance and is
not retained, while `default_volume_id` names a retained cache volume.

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
  (10^9 bytes), not binary gibibytes. The default is 20, the minimum is 5 GB
  and the maximum is 15,000 GB; review any configured size.
- `mriya init --force` replaces a configured volume only after the replacement
  is ready. A legacy effective volume ID blocks replacement until its data is
  migrated, even with `--force`.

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
  not be stopped or detached, or `TeardownAfterDetach` when the formatter was
  detached and only its destruction failed.

`InitError::Volume`, `InitError::Provision` and `InitError::Detach` now box
their backend payload, so a pattern that binds the error must dereference the
box or match with `..`. `ScalewayBackendError` similarly gains a
`VolumeRequest` variant that carries the typed `VolumeRequestError` instead of
a formatted string, and `VolumeAlreadyAttached` gains a `recovery` field.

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
calls `std::env::current_dir`, which has no `Env` equivalent. Library users
keep every existing entry point and gain injectable ones beside them:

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
dependency, and `temp-env` 0.3.6 is a dev-dependency. The decision and its
rationale are recorded in [ADR 002](adrs/adr-0002-environment-access.md).

### Behaviour changes

- A `~/` path with a `HOME` that is not valid UTF-8 is now an error rather than
  a lossily converted path. The message names the file and suggests an absolute
  path: an absolute `--cloud-init-file`, or an absolute `ssh_identity_file`.
  `mriya init` reports the same cause when its format command is reached,
  rather than a bare volume-format failure.
- `expand_tilde`, the compatibility entry point, reports no error by design,
  so for it the undecodable case returns the path unchanged, exactly as an
  absent `HOME` does.
- The test-support `EnvGuard` and `ENV_LOCK` are gone from the public
  `test_support` module. A test that needs the live environment should use
  `temp_env::with_var` for the process, or `Command::env` for a spawned child;
  a test of production logic should inject a `mockable::MockEnv`.
