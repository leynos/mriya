# Architectural decision record (ADR) 002: Read the process environment through `mockable::Env`

## Status

Accepted on 11 November 2026. Production code reads environment variables only
through `mockable::Env`. A value the program cannot decode is reported as an
error at the boundaries where it would otherwise act on the wrong path, and
treated as absent only where absence and undecodability mean the same thing.

## Date

2026-11-11.

## Context and problem statement

Several boundaries in Mriya need a value from the environment: tilde expansion
for `--cloud-init-file` and the SSH identity path, the test-run identifier the
Scaleway backend tags resources with, and the `MRIYA_FAKE_*` modes the CLI
behaviour suite uses. Before this decision, each read `std::env` directly.

That had three costs. Tests could only reach the failure branches by mutating
the process environment, which is unsound while other tests run in parallel. An
undecodable non-UTF-8 value was either silently converted lossily, which named
a path the user never asked for, or arrived as the same `Option::None` as an
absent one, so the user saw a file error naming no cause. And a reader of a
call site could not tell which environment variables a function actually
depended on.

## Decision drivers

- A test of production logic must not mutate the process environment.
- An undecodable value must be distinguishable from an absent one at every
  boundary that cares, and the error must name the file the user asked for.
- A missing environment must still fall through to the behaviour a shell
  would give: `ssh` resolves `~` itself when `HOME` is unset.
- Environment dependencies must be visible in a signature.

## Options considered

- Keep `std::env` and guard test mutations with a process-wide lock. This is
  what the removed `ENV_LOCK` and `EnvGuard` did. It serializes tests and
  points an arrow at whichever test forgot the guard.
- Resolve every environment value once at startup into configuration. This
  hides the dependency rather than making it injectable, and a test still
  cannot exercise the failure branches.
- Inject `&impl mockable::Env` at each boundary, with `DefaultEnv` at the
  production entry points. This is the option taken.

## Decision outcome

- `mockable::Env` is a regular and build dependency with default features off;
  only the dev-dependency enables `mock`.
- Each boundary takes `&impl Env`: `Syncer::build_ssh_args`,
  `Syncer::common_ssh_options`, `Syncer::build_remote_shell`,
  `ScalewayBackend::new_with_env`,
  `cloud_init::resolve_cloud_init_user_data_with_env`, and the build-standard
  sandbox's `find_on_path_with`. The public constructors keep their arity and
  supply `DefaultEnv`. The pre-existing `sync::expand_tilde` keeps its name,
  signature and arity, and supplies `DefaultEnv` itself. Its undecodable case
  is a behaviour change: the entry used to convert a non-UTF-8 `HOME` lossily,
  and now returns the path unchanged, which is what it already did for an absent
  `HOME`. It reports no error, because its signature carries none and predates
  this decision; production code takes `home_from_env` instead.
- `Env::raw` is used where absent and undecodable must differ;
  `sync::util::home_from_env` is the reference case. It reports
  `HomeUnavailable` for an undecodable `HOME` and `Ok(None)` for an absent one,
  so only the first is an error.
- A boundary that consumes `home_from_env`'s error names the value the user
  configured and what will work instead. `SyncError::HomeUnavailable` is a new
  variant carrying `path` for that reason, so the SSH diagnostic names the
  `ssh_identity_file` and offers an absolute one as the remedy rather than
  naming only the variable. `CloudInitError::HomeUnavailable` does the same for
  `--cloud-init-file`; neither variant existed before this decision.
- `mriya init` reaches the same expansion, because its format command runs over
  SSH with the configured identity. `FormatFailure` therefore renders the
  `SyncError` into its message rather than only storing it as a source: the
  binary prints the outermost `Display` and no cause chain, so a stored source
  alone would report a bare volume-format failure.
- Rejected: making `expand_tilde` return `Result<_, HomeUnavailable>`. It is a
  published entry point whose signature this ADR exists to leave unchanged, and
  the caller that can act on the error already has `home_from_env`. The pure
  `expand_tilde_with_home` is the alternative the same finding suggests, and it
  already exists; `expand_tilde` is what keeps an existing caller compiling.
- `Env::string` is used where a value that cannot be decoded is genuinely
  equivalent to none, as in the `MRIYA_FAKE_*` gates.
- Tests inject `mockable::MockEnv`, built by `test_helpers::mock_env` (one
  decodable table answered by both accessors) or `mock_env_with_raw` (a
  closure, the only way to express `NotUnicode`).

## Consequences

- A boundary that needs a new variable takes an `Env` parameter, which is a
  visible API change at that call site and a compile error until the caller
  supplies one.
- An undecodable `HOME` makes a `~/` cloud-init path or SSH identity path
  fail with a message naming the path, where the base converted the value
  lossily and acted on whatever the replacement character produced. The users'
  guide records this; the 0.2.0 migration note records it as a behaviour change.
- The build-standard sandbox distinguishes an unset `PATH` from an
  undecodable one for the same reason.
- `test_support`'s `EnvGuard` and `ENV_LOCK` are removed. A test that needs a
  process-level value uses `temp_env::with_var`, which is `unsafe` and
  serialized, or sets it on a spawned child.

## Addendum: 2026-11-26 — the fake run modes are unit-test only

Issue #12 removed the `test-backdoors` Cargo feature and guards
`src/test_backdoors.rs`, its import and its dispatch with `#[cfg(test)]` alone,
so no build flag can compile the fake run modes into a released binary. The
`MRIYA_FAKE_*` gates named above therefore apply only to the binary's unit
tests. `tests/cli_run.rs` drives the ordinary binary and requires it to ignore
those variables.

The decision above that a test needing a process-level value uses
`temp_env::with_var` is also superseded: the `temp-env` dev-dependency was
removed and no test mutates the process environment. `expand_tilde` and
`ScalewayConfig::as_request` delegate to `_with_env` counterparts, and the run
request builder splits into `build_backend_and_request` and
`build_backend_and_request_with`, so tests inject a `MockEnv` or a
`ScalewayConfig` instead. The rest of this record stands.

## Addendum: 2026-11-27 — the volume-ID scan exception

`mriya init` must detect any spelling of `SCW_DEFAULT_VOLUME_ID` that the
loader applies, and the loader's environment provider matches keys
case-insensitively. Detecting that needs enumeration, which `mockable::Env`
does not offer: it exposes named reads only. The decision above therefore gains
one narrow exception, recorded here rather than edited into the accepted text:

- The volume-ID check scans through `ortho_config::process_scan_env_source`,
  the same boundary the loader scans, so detection and loading cannot disagree
  about which keys apply.
- Every named environment read remains on `mockable::Env`; the exception covers
  only this enumeration.
- Tests inject `ortho_config::MapEnv` as the scan source, so the check is still
  exercised without reading the process environment.

The rule that a new variable read takes an `Env` parameter is unchanged for
named reads. A future enumeration need should extend this exception explicitly,
not widen it by assumption.

## Addendum: 2026-12-03 — environment-injected workflow boundaries

The authenticated readiness work added injectable environments at the workflow
boundaries. This addendum records them without editing the accepted decision
text above:

- `RunOrchestrator::with_env` and `InitOrchestrator::with_env` install the
  environment used for `~/` identity expansion; both constructors default to
  `DefaultEnv`.
- `Syncer::sync_with_env`, `run_remote_with_env`, `run_remote_raw_with_env`,
  `run_remote_raw_checked_with_env` and `run_remote_raw_until_with_env` thread
  that environment through rsync's `--rsh` and every SSH call; the plain entry
  points keep using `DefaultEnv`.
- `Syncer::wait_for_authenticated_ssh_with_env` and
  `wait_for_authenticated_ssh_with_policy_and_env` expose the readiness probe's
  environment, so the gate can be tested with `mockable::MockEnv`.

The rule that a named environment read takes an `Env` parameter is unchanged;
these are additional seams on the same boundary.
