# Developers' guide

This guide records development practices specific to maintaining mriya. Follow
the project-wide guidance in `AGENTS.md` first.

## Workspace layout

The [repository layout](repository-layout.md) documents the tree and the
responsibility of each path; this section records only what the workspace
membership itself requires of a contributor.

The root `Cargo.toml` is both the `mriya` package and a Cargo workspace root.
The other members are `crates/mriya-test-macros`, a private (`publish = false`)
proc-macro crate, and `crates/mriya-process-group`, the private crate that owns
process-group signalling (see the process module notes below). The lint tables
live in `[workspace.lints.*]` and every member inherits them with
`[lints] workspace = true`, so a new member must do the same. `make` passes
`--workspace` to Cargo because, with a root package, Cargo otherwise selects
only that package and a member escapes every gate.

The crate exists for one reason: `#[allow_fixture_expansion_lints]`. When the
formatting layer enables rustfmt's `fn_single_line`, rstest's expansion of a
one-line `#[fixture]` function trips rustc's `unused_braces`, a known rstest
false positive that cannot be fixed at source. This attribute is the only
sanctioned workaround: do not hand-write `#[allow]` or `#[expect]` for it.
Place it immediately above `#[fixture]`, and only on a fixture that triggers
the diagnostic. `crates/mriya-test-macros/src/lib.rs` is copied verbatim from
`leynos/weaver` (its `crates/weaver-test-macros` crate, last changed in commit
`cc9397eec1921dbfef951bcf4c9f650915c7f4b9`); do not edit it.

The root crate lists the macro crate as a path-only dev-dependency, which
`cargo package` removes from the packaged manifest, so no distributed manifest
needs the private crate.

## Spelling policy

Run `make spelling` to enforce en-GB-oxendict spelling across every tracked
file. The gate regenerates `typos.toml` from the live shared dictionary,
refreshing its untracked local cache only when the authority is newer, applies
the narrow repository policy in `typos.local.toml`, runs the pinned `typos`
binary, and enforces the shared phrase corrections `typos` cannot express.

Because `typos.toml` is rewritten on every run, never edit its entries by hand
and never check it for drift in continuous integration. Add narrow
repository-specific terminology, identifiers, and deliberate fixtures to
`typos.local.toml`; the shared dictionary carries everything else. The shared
base masks fenced code blocks, but not inline code: backticks do not exempt a
word, so spell identifiers in en-GB-oxendict unless an external system fixes
the spelling. Where one does, add an exact pattern to `typos.local.toml` for
that name, never a blanket word or a mask over all inline code. The current
exemptions are the Cargo JSON message kind `compiler-artifact` and the `mold`
linker, matched as `` `mold` ``, "mold linker", the `install-mold` input of
`setup-rust`, and the `-fuse-ld=mold` argument. The build-tools scripts and
contracts add its command line and output (`command -v mold`, `mold --version`,
its version banner), release archive names (`mold-2.41.0-x86_64-linux.tar.gz`),
the `bin/mold` and `ld.mold` paths, and the one declaration per language of the
quoted tool name the contract tests pass as an argument. Test each new
exemption in both directions: the exact name passes and the same misspelling in
ordinary prose fails.

`tests/spelling_contract.rs` runs that rule as an ordinary test, in two halves
that answer different questions. The first half reads the generated
`typos.toml`, compiles every `extend-ignore-re` entry with the `regex` crate
and removes the matches before looking for the spelling, which names a lost or
widened exemption directly. That is a model of the gate rather than the gate:
Typos masks by span and drops a finding whose span starts or ends inside a
match, so the two rules can differ for a spelling that only partly overlaps a
mask. The second half closes that gap. It loads the same generated
configuration into `typos-cli` — the crate the gate's pinned console script is
built from, pinned to the version `typos-config-builder` names — and runs the
same `FileChecker` the binary runs over isolated fixture files. It covers the
exempt forms a fixture exercises: the backticked name, the `mold linker`
phrase, the `install-mold` input, the `-fuse-ld=mold` argument and the
`.contains("mold")` probe. It does not cover every entry in `typos.local.toml`:
`CARGO_TERM_COLOR`, `organisation_id` and the workflow lines have no probe in
either half, so nothing here judges their behaviour, and the configuration test
only confirms each pattern reaches the generated file. It also covers the
negative direction — the bare name, and the same spelling in prose or in a code
span — together with the anchored declarations in their LF, CRLF and indented
forms and the Tokio attribute fixtures. When adding an exemption, add it to
both halves: a form with no probe is covered by neither. Neither half needs the
network, a fixed toolchain, or the `typos` binary.

A property test covers the shared base's Tokio grammar beyond the arrangements
the probes pin: a spacing run of up to four characters drawn from spaces, tabs
and newlines, any argument order, either quote form, a `main` runtime with a
worker pool, and a malformed attribute as the opposite edge. It asserts two
things about the text it generates — the runtime key survives the masks exactly
when the attribute is malformed, and a spelling placed beside the attribute
survives either way. That is a check on the key and on the surroundings, not on
every character of the attribute: an arrangement that masked the key while
leaving another part of the attribute visible would pass it. The probes and the
real-engine half cover the rest, keeping `local` on `main` and rejecting
runtime kinds the base does not name. The contract checks the reach of the
exemptions, not the shared dictionary, so it does not prove that a spelling the
dictionary accepts today is still accepted tomorrow.

The test files must carry the misspellings they judge, so each reported
spelling is written once, on a `const` declaration line, and every probe and
fixture body interpolates that constant; `typos.local.toml` exempts exactly
those three declaration lines, anchored with `(?m)^…$` so a differently named
or indented declaration is still reported. Keep that shape when adding a probe:
put the spelling in a constant and let the pattern anchor its declaration,
rather than loosening the mask or excluding the file.

The gate ships as the `typos-config-builder` command, pinned by the Makefile's
`TYPOS_CONFIG_BUILDER_VERSION` variable and run in an isolated Python 3.14
environment. Bump that variable to adopt a newer release.

The dev-dependency `typos-cli` carries an exact `=` requirement, which is a
recorded exception to this workspace's caret-requirement rule. The exception is
narrow and deliberate: `typos-config-builder` pins its own `typos` engine
version (currently `typos==1.50.2`), and the contract test must compile the
same engine the gate runs. The pin keeps the two engines aligned without an
inference: an ordinary `cargo update` leaves `typos-cli` at `1.50.2` rather
than drifting it, and so cannot fail the build. Nothing ties the two versions
together, though, and the builder's pin can move on its own, so check them
against each other when you bump either. Move the pin in `Cargo.toml` and this
paragraph together, and only when the builder's pin moves.

## Running Python tools with uv

Every uv route in the Makefile except `spelling` goes through `$(UV_GATE)`,
which is `python3 scripts/uv_gate.py`. The helper is vendored byte-for-byte from
`uv_gate/uv_gate.py` in `leynos/shared-actions` (version 0.2.1, commit
`2ddf19b3fd52c0f1089db0d57b015f859b80ab67`, SHA-256
`fe7671d8663ec89ce1076ebb857847802e46c8d6607ab1e012daa443e335e66e`). Do not
edit it: the concordat rule `uv-gate-baseline` compares its digest with the
canonical ones. To adopt a newer helper, replace the file with the published
copy once its digest is listed in the rule.

The helper runs uv from a cleaned environment and the global uv cache, offline
first, with at most one online step when uv proves a cache miss. Consequently
the Makefile must not set `UV_CACHE_DIR` or `UV_TOOL_DIR`, call `uv run`,
`uv sync` or `uvx` directly, or pass `--refresh` or `--upgrade`. This
repository has no `pyproject.toml`, so the helper's `tool` subcommand runs each
tool at an exact pin: `interrogate==$(INTERROGATE_VERSION)`, pytest and PyYAML
for the workflow contract tests, and `cv005-contracts` at a full commit. The
`prepare` and `run` subcommands are unused until the repository gains a
`pyproject.toml` and `uv.lock`.

`spelling` is the exception. The `spelling-config-baseline` rule requires
`typos-config-builder` at a release tag, and the helper refuses any Git spec
that is not a full commit, so that recipe runs `uv tool run` directly. The
`uv-gate-baseline` rule accepts a release tag for that one tool and no other.

## Fetching dependencies before tests

The CLI tests build the `mriya` binary with their own `cargo`. Cargo resolves
dependencies while it holds the package-cache lock in `$CARGO_HOME`, so a nested
`cargo` that resolves cold can wait on another repository's build for many
minutes. The fix is to fetch once, before any test starts, and to run the
nested build offline:

- `make test` runs `cargo fetch --locked` first. A failed fetch stops the run.
- `make test` then pays for the `trybuild` build before the timed pass. It
  builds the test binaries with `WARM_FLAGS` (`--no-run`) and runs the `ui`
  tests once with `cargo test`, because `--no-run` leaves `trybuild`'s own
  build tree (`target/tests/trybuild`) empty. The warm-up runs outside nextest
  so a cold trybuild build never pays inside a per-test timeout, as AGENTS.md
  requires; the timed nextest pass still runs the `ui` tests warm under their
  own allowance. `WARM_FLAGS` is `CARGO_FLAGS` without `--all-targets`: build
  options belong in `CARGO_FLAGS` and follow into the warm-up, while test
  filters and runner options in `TEST_FLAGS` never reach it. A `TEST_FLAGS`
  override replaces the timed run's flags wholesale, so one that changes the
  build shape needs the same options in `CARGO_FLAGS` or `WARM_FLAGS`. On an
  idle host a cold target pays about 8 s for the `ui` tests and the timed tests
  then take about 1.2 s; when the shared compile-admission queue is busy the
  warm-up waits for slots without a nextest deadline.
- The CLI suites' own build follows the same rule. `tests/common/test_binary.rs`
  runs `cargo build --bin mriya` with no features, no dev-dependencies and the
  inherited `RUSTFLAGS`, and `make test` builds exactly that unit before the
  timed pass with `cargo build --bin mriya`. Keep the two in step: if the
  helper ever needed another flag, the preparation line would have to match it
  or the timed `cli_run` allowance would pay for a cold build.
- `ci.yml` and `coverage-main.yml` run `cargo fetch --locked` as an
  unconditional step before the coverage step, with no `|| true`.
- The test binary build sets `CARGO_NET_OFFLINE=true`. Prepare a direct or
  offline run with `cargo fetch --locked` first; a crate the fetch missed then
  fails at once instead of waiting.

The estate lint rule `nested-cargo-offline-tests` checks all three.

## Coverage ownership

The trunk owns both persistent coverage outputs. On a push to `main`,
`.github/workflows/coverage-main.yml` measures coverage, writes the ratchet
baseline, and uploads the report to CodeScene. Pull-request CI measures the
same selection only to compare it with that baseline: it archives no report,
never calls CodeScene, and never receives `CS_ACCESS_TOKEN`. The call is what
moves to the trunk, not the archive: the uploader pins the `cs-coverage`
archive by digest, but the client refuses to run whenever CodeScene's API
changes shape, and on the trunk such a change no longer fails every pull
request.

The publisher never binds the token in an `env` block, because the uploader is
a composite action that would pass a step's environment on to its nested steps.
A check step writes whether the secret is set, the upload runs only when it is
and only for `refs/heads/main`, and the token reaches the uploader solely as its
`access-token` input. Runs share one concurrency group per ref and are never
cancelled, so they never overlap, and a newer trigger replaces any run still
pending. GitHub does not promise to start runs in trigger order, so no commit
order is promised. A manual re-run keeps its `run_id`, so it republishes that
commit's coverage but replaces no baseline unless the original run saved none.

Two gaps are known and accepted. Merges made by the Dependabot automerge
workflow with `GITHUB_TOKEN` fire no push, so they reach the publisher only
through a dispatch or the next ordinary push. A dispatch that replaces a
pending push uploads the same or a newer commit, but the shared action writes
the baseline only on a push, so the baseline stays one push behind until the
next one.

`make test-workflow-contracts`, which pull-request CI runs, holds this shape by
running `cv005-contracts check`, the shared contract library in
`leynos/shared-actions` (`packages/cv005-contracts`), from a full commit named
by `CV005_CONTRACTS_REF` in the Makefile, and then the mutation-testing pytest
contract in `tests/workflow_contracts/`. A fix to the rules is therefore a pin
bump. The target needs `uv`, which it runs through `$(UV_GATE)`, and which
fetches the Python 3.13 the library runs under. The repository's parameters are
in `.github/cv005.toml`: its `repository` name and the `[selection]` inputs the
baseline measures, which the publisher's generator must carry and every
pull-request lane must match. The library's own suite proves each rule refuses
the shape it exists to refuse, so this repository keeps no copy of the readers
or the refusal cases. It reads every workflow strictly (a repeated key is an
error) and follows local reusable-workflow calls transitively, so a called
workflow cannot reach CodeScene on a pull request's behalf. For the same reason
the release dry run, which runs for every pull request, calls the release
workflow without `secrets: inherit`: the release workflow reads only
`GITHUB_TOKEN`, which a called workflow receives anyway.

## Scaleway lifecycle tests

The production `poll_for_public_ip` and `poll_until_gone` loops, the
reconciliation polling, and the power and volume waits take their clock
readings through `src/scaleway/lifecycle/deadline.rs`: pure `_at` helpers take
the reading, and operational wrappers read `tokio::time::Instant::now()` in one
place, so the query modules carry no direct wall-clock read. Their
`wait_for_public_ip` and `wait_until_gone` wrappers provide settings and an
instance-fetch closure; the readiness wrapper groups its SSH port, poll
interval, and timeout in `PollSettings`. Unit and property tests pause runtime
time using Tokio's `test-util` feature, enabled on the Tokio dev-dependency, so
timeout and polling behaviour can be exercised without wall-clock delays.
Property tests generate histories of up to 16 observations and compare the
loop's first terminal outcome with a small model. Histories cover instance
states, both IPv4 and IPv6 addresses, invalid or missing addresses, absence,
provider errors, and different observation orderings. This is sampled coverage,
not a formal proof.

The private `instance_api_base` and `block_api_base` fields default to
Scaleway's official Instance and Block Storage APIs. Tests replace both with a
loopback HTTP script. Every lifecycle request goes through a shared boundary
using the backend's injected `reqwest::Client`: the single-instance `GET`, the
paginated list and snapshot `GET`, instance `DELETE`, the lifecycle action
`POST` used for power-on and the rollback's power-off, server `POST` during
creation, the user-data `PATCH` to `user_data/cloud-init`, the volume `POST`,
the attachment `PATCH` that both attach and detach send, the Block Storage
volume `GET`, image-page and product-catalogue `GET`s, and the `GET` used by
detachment. The request builders and error-detail capture live in
`src/scaleway/lifecycle/http.rs`, while the ownership-ledger helpers in
`src/scaleway/lifecycle/api.rs` classify direct reads and deletions. The
rollback's stopped-state polling reuses the paginated list `GET`, so it reaches
the same stub. Those tests exercise the backend's `create`, `wait_for_ready`,
`destroy`, and volume paths through local minimal response models: the models
require only the fields the lifecycle reads, keep volume entries as raw JSON
until one is selected, and tolerate a missing volume `name` or a null size.
They also cover the authentication header, query parameters, pagination, and
provider error handling. A loopback SSH listener covers readiness through the
SSH check. Every request carries a 30-second per-request timeout, including
image and catalogue lookups, and `scaleway-rs` has been removed. The HTTP
client can be replaced with `ScalewayBackend::with_http_client`; the base URLs
are internal test seams, not user configuration options.

Configured user-data is uploaded after creation and before cache attachment and
power-on. A rejected upload on a create response that is already `stopped`
skips shutdown and deletes the server directly. If the create response is not
`stopped`, the rollback selects a provider-advertised `poweroff` (preferred) or
`stop` action and polls `wait_until_stopped`: `ShutdownOutcome::Stopped` leads
to the delete and a disappearance poll, while `ShutdownOutcome::Gone` returns
without sending a DELETE. If no stop action is advertised or the wait times
out, no delete is sent and `UserDataRollbackFailed` preserves both the
user-data failure and the cleanup failure. Do not assume every non-stopped
state is `running`; the state and advertised actions come from the create
response.

The loopback stub exposes a `CapturedRequest` newtype with `raw_body` and
`header` accessors. Headers are selected with the typed `RequestHeader` enum
(`AuthToken`, `ContentType`), so a plain-text user-data body is asserted
verbatim instead of being parsed as JSON. `Reply::new` builds an ordinary
scripted response, and `Reply::interrupted(n)` advertises `n` more bytes than
it sends so a case can prove the backend keeps the bytes received before a body
read fails. The fixture directory under
`src/scaleway/lifecycle/tests/fixtures/` holds the synthetic and reconstructed
SBS-shaped responses, with capture provenance and the refresh procedure in its
README.

Image lookup also honours `instance_api_base`: `resolve_image_id` reads every
page of the label-and-architecture query through the shared HTTP boundary, so
the loopback stub covers the request path as well as the pure selection and
filtering cases.

### Lifecycle HTTP boundary internals

`src/scaleway/lifecycle/http.rs` owns the shared boundary. `instance_url` and
`block_url` join the configured base and suffix with exactly one `/`.
`checked_response` sends a request, retains a transport error as
`Request: {error}`, captures any non-2xx status and body once as
`ProviderFailure { status, body }`, and returns an unread `Response` only for
2xx. `read_body` returns the success bytes or a `BodyReadFailure`;
`decode_json` is a pure helper over those bytes. `ProviderFailure` renders as
`status {status}: {body}` or
`status {status}: response body unreadable: {detail}`; generic callers map it to
`Provider` (structured bodies as `Api: {type} - {message} (status {status})`),
while create maps a readable 4xx to `Rejected` or `InstanceTypeUnavailable` and
reconciles a 3xx, 5xx or unreadable response by allocation tag, volume creation
maps a readable or unreadable 4xx to `VolumeCreateFailed` and reconciles a 3xx,
5xx or unreadable response by allocation tag, Block Storage reads map to
`BlockVolumeReadFailed`, user-data upload to `UserDataFailed`, and the PATCH
helpers to `VolumeAttachmentFailed` or `VolumeDetachFailed` with the numeric
status. A create or volume-create reconciliation that finds no match returns
`AllocationOutcomeUnknown` and emits `AllocationUncertain`. A connect failure
is reported as `Provider` without reconciliation because the request never
reached the provider; a timeout after a volume create may have been sent, and
any other send failure, is reconciled by tag so the pending marker survives an
ambiguous POST. A server create timeout is still reported as `Provider` without
reconciliation. Unreadable 2xx bodies map to `Provider` with
`Request: status {status}: response body unreadable: {detail}`. See
[ADR 003](adrs/adr-0003-scaleway-http-boundary.md).

`src/scaleway/api_error.rs` holds the tolerant local `ApiErrorBody`. Its
`error_type`, `message`, `resource` and `resource_id` fields are all optional
and unknown fields are ignored. A body is treated as structured only when both
`type` and `message` are present. `identifies_instance_type` matches
`resource == "commercial_type"` or `resource_id` equal to the requested
instance type, which maps a matching create rejection to
`InstanceTypeUnavailable`.

The loopback stub lives in `src/scaleway/lifecycle/tests/http_stub.rs`.
`Reply::new` scripts an ordinary response, `Reply::interrupted` truncates the
body, and `Reply::withheld` sends no headers until the stub is dropped.
`StubApi::start` and `StubApi::start_with_style` build a stub with plain or
trailing-slash bases; `wait_for_requests` waits for a request count,
`observe_no_further_requests` keeps the listener alive for a bounded window, and
`shutdown` aborts and joins it. `http_runner.rs` supplies `with_stub`,
`with_stub_observed`, `with_stub_trailing_slash`, `with_stub_style` and
`BaseStyle`, which inject both bases and bound the production call.
`http_request.rs` supplies `CapturedRequest`, `RequestHeader`, `only_request`,
`request_url` and `request_body` for inspecting captured requests.

### Behavioural test support

The behavioural suites under `tests/` share support modules rather than each
keeping a private copy. Each test file is its own crate, so a shared module is
compiled once per consumer and must contain only what every consumer uses; an
item only one suite needs belongs in that suite.

- `tests/common/isolated_cli.rs` supplies the binary-driving helper the
  `cli_run`, `cloud_init` and `instance_overrides` suites all need. It clears
  the child's environment, gives it temporary `HOME` and XDG directories, an
  empty configuration file, dummy Scaleway credentials and a fresh working
  directory, appends a tab-bearing remote-command argument that the CLI rejects
  before `backend.create`, and owns the temporary directories for the life of
  the child. It also supplies `DEFAULT_IMAGE_LABEL` — the label the CLI
  resolves when a scenario sets none, which must track
  `ScalewayConfig::default_image`.
- `tests/common/cli_support.rs` supplies what the `cloud_init` and
  `instance_overrides` suites both need beyond that: the step-parameter
  newtypes and `check_run_failed_with`, whose failure message reports both
  streams so a run that fails before writing to stderr still explains itself.
- `src/config_store/test_support.rs` holds the shared store fixtures: a
  temporary `ConfigFixture`, discovery pinned to that directory, and
  `store_selecting`, which injects an explicit selector. The unit suites use
  them so a developer's `MRIYA_CONFIG_PATH` or XDG directories cannot redirect
  a store write.
- `tests/common/operand_source.rs` supplies the option-shaped source fixture
  (`option_shaped_source`, `OptionShapedSource`) and the operand-terminator
  assertions (`assert_operands_follow_terminator` and
  `assert_remote_operands_follow_terminator`) shared by
  `tests/sync/rsync_operands.rs` and `tests/run/rsync_operands.rs`. It creates a
  `-e`-prefixed directory in the process working directory with a marker file,
  and its assertions require `--` immediately before the source and destination
  operands, including the ordering of the remote `--rsh` option.
- `tests/sync/rsync_simulator.rs` derives `RsyncFlags` from the real argument
  vector the sync code built. `--delete` and `--filter=:- .gitignore` are
  matched exactly, so a scenario fails when production stops passing either
  rule rather than when the simulator's copy logic changes. `simulate_rsync`
  then copies under whatever behaviours those flags name.

The run suite classifies each recorded invocation against the command the
scenario requested, carried on `RunContext::requested_command`, so its ordering
assertions fail when the remote command is skipped instead of passing on any
trailing SSH call.

`ScriptedRunner` in `src/test_support.rs` queues one outcome per invocation.
`push_front_exit_code` prepends a probe failure ahead of the fixture's queued
success, `push_error` queues a runner error such as a bounded-call timeout, and
`deadlines()` records the bound each call carried. Both behavioural suites
script an authenticated readiness probe — the SSH payload `true` — before the
cache mount or format command, and the run suite identifies that probe by its
payload, so probe ordering is asserted rather than assumed.

The cache-mount shell payload is executed, not searched.
`src/sync/tests/mount_shell.rs` runs `mount_cache_command` under `/bin/sh` with
stubbed `mountpoint`, `sudo` and `mount` executables on `PATH`. The
already-mounted, failed-mount, SSH-reserved-255, success-without-mount and
concurrent-mount statuses are therefore proven by exit status, including the
order of the mount-point recheck and the 255 rewrite.

Mutation exclusions in `.cargo/mutants.toml` remain limited to three recorded
categories: the test-only fake-run functions, the equivalent instance-request
builder mutant, and the hang-inducing `forward_stream` end-of-file boundary
mutant. The first is noise because no production path reaches it, and the
second cannot change behaviour because the builder is `Self::default()`. The
third is a blocking boundary: flipping `read == 0` to `read != 0` stops the
forwarder breaking at end of file, so a pipe that stays at end of file answers
zero for ever and the spawned thread spins while holding the process stdout
lock. Its join is unbounded, and the real-subprocess tests in
`src/sync/tests/streaming/mod.rs` legitimately reach end of file, so the run
hangs until cargo-mutants records `TIMEOUT` rather than `CAUGHT`. A bounded
wait cannot turn that into `CAUGHT`, because the spinning thread holds the lock
the wait would need to report through. The intended behaviour is covered
directly instead, by the controlled-reader tests in
`src/sync/types/tests/mod.rs`: their read after end of file fails, so a flipped
check reports a `Spawn` error when end of file is immediate, or breaks on the
first non-zero read and returns an empty capture for a payload. Both assertions
fail promptly instead of hanging. Production keeps the plain zero-byte break
and adds no read guard, because a zero-byte read is legitimate end of file, not
a fault to bound.

An exclusion for a blocking boundary is accepted only with both halves: a hang
that no bounded wait can convert into a catch, and direct non-hanging coverage
of the same behaviour elsewhere. A single-mutant exclusion must also record a
before-and-after `cargo mutants --list --json` comparison showing that the
entry removes exactly the intended mutant and nothing else. The end-of-file
entry is pinned in both directions by `tests/mutants_config_contract.rs`.

Scoped mutation counts recorded before these lifecycle tests are historical
results; rerun mutation testing against the current candidate before using
counts as evidence. The loopback tests exercise the network-boundary survivors
reported by the earlier run.

### The environment boundary

Production code reads environment *variables* through `mockable::Env`, never
through `std::env`: `DefaultEnv` is the real process environment, and `MockEnv`
is what the tests use, available only under the dev-dependency's `mock`
feature. The one exception is not a variable: `std::env::current_dir` has no
`Env` equivalent and `main.rs` still calls it. A second exception is a scan
rather than a named read: `mriya init` must detect any spelling of
`SCW_DEFAULT_VOLUME_ID` that the loader would apply, and the loader matches
keys case-insensitively. `mockable` offers no enumeration, so that check uses
`ortho_config::process_scan_env_source`, the same boundary the loader scans,
and tests inject an `ortho_config::MapEnv` instead. Every named variable read
stays on `mockable::Env`. Two accessors matter:

- `string` reports a variable as `None` when it is absent or not valid
  Unicode. Code that only wants a value when one is usable, such as the
  `MRIYA_FAKE_*` gates, uses it.
- `raw` returns `VarError`, so it can tell an absent variable from one that
  is present but undecodable. Code that must not silently fall back, such as
  tilde expansion, uses it.

`src/sync/util/expand.rs` is where the distinction is spent. `home_from_env`
reads `HOME` only when the path it is given starts with `~/`, returns
`Ok(None)` for an absent `HOME` (leaving the caller its own fallback), and
reports `HomeUnavailable` for an undecodable one. `expand_tilde_with_home` then
does the pure string work with no environment access at all. Each caller names
the path in its own error: `Syncer::common_ssh_options` takes the `Env` it is
handed, and `config.rs` and `main.rs` turn the cloud-init `HomeUnavailable`
into a message naming the file the user asked for.

Each boundary therefore has a default and an injected entry point. The default
one supplies `DefaultEnv` and keeps the arity a caller already depends on; the
injected one takes `&impl Env` and is what a test targets:

| Default entry point                                                        | Injected counterpart                                                   | Reads                           |
| -------------------------------------------------------------------------- | ---------------------------------------------------------------------- | ------------------------------- |
| `ScalewayBackend::new(config)`                                             | `ScalewayBackend::new_with_env(config, env)`                           | the test-run identifier         |
| `cloud_init::resolve_cloud_init_user_data(inline, file)`                   | `cloud_init::resolve_cloud_init_user_data_with_env(inline, file, env)` | `HOME` for a `~/` file path     |
| `ScalewayBackend::default_request()`                                       | `ScalewayBackend::default_request_with_env(env)`                       | `HOME` for a `~/` file path     |
| `Syncer::build_ssh_args(..)` / `common_ssh_options` / `build_remote_shell` | the same methods with a trailing `&impl Env`                           | `HOME` for a `~/` identity path |
| `expand_tilde(path)`                                                       | `home_from_env(env, path)` plus `expand_tilde_with_home`               | `HOME`                          |

The recovery journal's location is a named read on the same boundary.
`src/recovery/store.rs` resolves a *base* directory from `MRIYA_STATE_DIR`
first, then `XDG_STATE_HOME`, then `$HOME/.local/state`, reading each through
`mockable::Env`, and places journals under `mriya/runs` beneath that base. So
`MRIYA_STATE_DIR=/srv/state` puts a journal at
`/srv/state/mriya/runs/<tag>.json`. A blank value is treated as absent, so an
empty variable cannot send the journals to the process working directory.

The public `expand_tilde(path)` entry point is kept for compatibility, so an
existing library caller needs no change. It reads the live process environment
through `DefaultEnv`; its undecodable case falls back to the path unchanged
rather than reporting the cause, which is why production code takes
`home_from_env` instead. The build-standard sandbox's non-UTF-8 `PATH` case
cannot inject either: the injected boundary answers with `String`, so that case
re-executes the test binary with the value in its real environment, and the
child asserts the report rather than the parent parsing prose.

`src/test_helpers.rs` builds the `MockEnv` cases from a variable table, so a
test never mutates the process environment. `mock_env` answers both accessors
from one decodable table; `mock_env_with_raw` takes a closure, which is the
only way to express `NotUnicode` and therefore the way the undecodable-`HOME`
cases are written. A test must not change the process environment or working
directory: `clippy.toml` disallows `std::env::set_var`, `remove_var`,
`set_current_dir` and `temp_env`'s four entry points, so a new site fails lint.
No test is an exception: `expand_tilde` and `ScalewayConfig::as_request`
delegate to `expand_tilde_with_env` and `ScalewayConfig::as_request_with_env`,
which take the environment, and their cases inject a `MockEnv`. The run request
builder follows the same split: `build_backend_and_request` loads the
configuration and delegates to `build_backend_and_request_with`, so the cases in
`main_request_tests` pass the documented defaults and read no process
environment either. A CLI behaviour scenario that needs `HOME` sets it on the
child with `Command::env`.

The CLI behaviour suite sets `HOME` on the spawned binary rather than on the
test process, which is why the tilde cloud-init scenario can assert an expanded
path without a guard or a lock. The undecodable-`HOME` scenario goes the same
way, handing the child an `OsString` built from non-UTF-8 bytes; the child
reports the failure, so no test process is ever left with an unusable `HOME`.
That step assembles the value from bytes, which this workspace does only on
Unix, so the scenario carries `@unix` and is filtered out at registration on
other platforms.

The build-standard contract's sandbox reads `PATH` through the same boundary
and with the same rule: `find_on_path` reports an unset `PATH` and an
undecodable one as different failures, because "not set" would send a reader
looking for a variable that is in fact present. `find_on_path_with` takes the
`Env` so `sandbox_cases.rs` can prove both reports, and the partial-`PATH`
case, without touching the process environment.

### Internal module boundaries

Sibling modules keep their parents inside the 400-line budget or separate a
distinct boundary, and each publishes only what its parent needs. The
[repository layout](repository-layout.md) is the canonical map of which module
owns which path; the notes below record the operational rule or the reason a
boundary exists, rather than restating that map.

- `src/cli_args.rs` holds the three pure helpers that prepare a remote command:
  `parse_override` trims a command-line override and rejects a blank one,
  `validate_command_args` rejects arguments containing ASCII control
  characters, and `render_remote_command` quotes each argument with
  `shell_escape` and joins them into one line. None of them holds state or
  performs I/O, which is what makes the boundary clean: each is a function of
  its arguments alone, so the unit tests in `main_tests` exercise them without
  constructing a backend. `main.rs` declares the module and imports the three
  names it calls with a private `use`, rather than reaching into the module by
  path; nothing is re-exported, so the boundary stays one-way. These helpers
  are reachable from the real run path, unlike the test-backdoor scaffolding
  below, so they are **not** listed in `.cargo/mutants.toml`: an exclusion
  there would hide mutants a production path can reach.

- `src/config_diagnostics.rs` renders configuration load errors for the
  binary-facing loaders. `render_without_cli_routes` rebuilds a
  `MissingRequiredValues` report without its command-line routes, because the
  handwritten `run`/`init` parser does not accept the derived flags.
  `ScalewayConfig`, `SyncConfig`, and `InitConfig::load_without_cli_args` call
  it; `load_from_sources` keeps the full report for library callers that parse
  the derived flags. Keeping the filter crate-private leaves the public loading
  surface unchanged.

- `src/scaleway/lifecycle/user_data.rs` owns the separate cloud-init upload.
  It sends the caller's payload verbatim with `Content-Type: text/plain` to the
  v1 `user_data/cloud-init` endpoint through the shared HTTP boundary, accepts
  any 2xx without reading the body, maps a non-2xx response to `UserDataFailed`
  with the instance, HTTP status and response body or unreadable-body detail,
  and maps a transport failure to `Provider`. Keeping the upload out of
  `create.rs` is what lets the create body stay free of the keys the provider
  rejects.

- `src/scaleway/lifecycle/create_request.rs` holds the create-request bodies:
  `CreateServerRequest`, which carries only the fields the provider accepts, and
  `CreateBootVolume::from_plan`. `create.rs` builds them; separating the
  request shape from the response model lets the latter evolve for SBS-rooted
  responses without changing the wire contract.

- `src/scaleway/lifecycle/server_id.rs` owns recovery of `server.id` from a
  create response that cannot be decoded. It streams the document, records the
  identifier as soon as it completes, and returns a value only when exactly one
  `server` object carries exactly one `id` field with one usable path segment.
  `is_usable_server_id` is the shared rule; blank, padded, ambiguous or unsafe
  values are unrecoverable, so no DELETE is aimed at them.

- `src/scaleway/unreadable_create.rs` defines
  `UnreadableCreateResponseDetails`, the boxed payload of the
  `ScalewayBackendError::UnreadableCreateResponse` variant. It carries the
  recovered `server_id`, `zone`, decoding `message`, a `teardown_failure` field
  retained for rendering compatibility, and the decoding error as `source`, and
  is re-exported from the crate root. The recovery path reports an unknown
  allocation outcome when teardown cannot be verified rather than populating
  that field.

- `src/scaleway/boot_volume_mismatch.rs` holds `BootVolumeMismatchDetails` and
  its conversion from the domain's `BootVolumeMismatch`, moved out of
  `error.rs` to keep the error enum inside the module budget. The rendering
  keeps the provider identifiers and report units used in operator messages.

- `src/scaleway/lifecycle/create_response.rs` keeps the two side-effecting
  hand-offs: `finish_create_response` for a body that was read, and
  `finish_interrupted_create_response` for a success response whose body read
  failed part-way. When an unreadable body yields a usable identifier, both
  emit one uncertain allocation and record the recovered server, plus any root
  volume and every public address the response reports in either its singular
  or list field, durably through `persist_recovered_server` before rollback.
  Public-address recovery in `create_recovery.rs` handles each entry
  independently: a well-formed entry decodes, a malformed entry with a usable
  identifier still contributes that identifier, and an entry with no usable
  identifier is recorded as an unidentified unaccounted entry. The same
  accounting applies to the ordinary decoded path:
  `CreatedServer::unaccounted_public_addresses` returns every reported entry
  with a missing, null, or blank identifier or an absent allocation type, and
  `persist_server_entries` writes that list and the guard into the same durable
  snapshot as the server and reported root before any await. An unknown type is
  recorded as borrowed, never owned, and the guard clears only after every
  entry is resolved. `CreatedServer::reconciled_public_ips`, in
  `create_public_ips.rs`, reconciles repeated reports of one identifier across
  the list and legacy single field before ownership is assigned: `dynamic` is
  proven only when every report agrees on it, so a missing or contradicting
  type leaves the address borrowed and unaccounted in either field order. A
  repeated identifier yields one entry. `create_flow.rs` returns
  `AllocationOutcomeUnknown` before its root lookup or rollback when the guard
  is set, and `clean_up_unreadable_create` keeps the server without a DELETE;
  cleanup and `mriya recover` replay both keep an owned server undeleted while
  `public_addresses_unaccounted` is set. When the recovered response reported a
  usable root volume, that identifier is stored as create-time evidence;
  otherwise the server and the unproven-root marker are written in the same
  durable snapshot before any teardown read awaits, so a cancellation cannot
  leave the server recorded without that protection. Only the create response
  itself supplies create-time root evidence: if it reported no usable root
  volume, a refreshed teardown attachment map, including an empty map or a
  replacement volume in slot zero, is not treated as that evidence.
  `recovered_root.rs` reads the server through the identity- and scope-checked
  teardown endpoint only to confirm its route and then keeps the allocation
  unresolved: the server stays recorded and no DELETE is sent. That marker
  survives into immediate cleanup and `mriya recover` replay, so
  `cleanup/root_evidence.rs` keeps owned servers undeleted while the
  create-time root remains unproven. A proven create-time root with every
  reported address accounted for is deleted and followed by an identity-checked
  `server_presence` read: a confirmed absence returns
  `UnreadableCreateResponse` with the decoding failure as its source, while a
  recording, address-recovery, or verification that cannot settle the outcome
  marks the ledger unknown and returns `AllocationOutcomeUnknown`.

- `null_as_default` in `src/scaleway/lifecycle/mod.rs` is the shared serde
  helper that reads a missing or null field as its default. It is used only for
  fields with a safe default; `id` and `state` stay required.

- `src/scaleway/lifecycle/root_capture.rs` decodes only the selected boot
  entry. A selected entry that cannot be decoded maps to `BootVolumeInvalid`; a
  response with no boot entry maps to `BootVolumeMismatch::Missing`. The
  failure happens after the handle exists, so the create compensation path
  attempts to delete the server. That delete is best-effort: a failed DELETE is
  reported as a cleanup failure and the server can remain.

- `src/scaleway/lifecycle/volume_detach.rs` decodes only index `"0"`. An
  absent entry returns `VolumeNotFound`; a malformed one returns
  `BootVolumeInvalid` with the decoding reason. Both the initial read and the
  read-back must match the expected server identifier, zone, and project, and
  the read-back rejects a blank attachment identifier as well as a volume still
  attached. Every rejection stops before any server delete.

- `CreatedServer` in `src/scaleway/lifecycle/create.rs` holds `volumes` as raw
  `serde_json::Value` entries. `boot_volume()` selects the first entry with
  `boot: true`, otherwise index `"0"`, and returns a `Result`: it decodes only
  the selected entry and reports a malformed one. `CreatedPublicIp.address` is
  an `Option<String>`, so a routed response without an address maps to no
  address.

- The per-path ownership maps that used to sit here — `src/janitor/`,
  `src/provenance/`, `src/commands/`, `src/run/`, and `src/sync/` — now live in
  the [repository layout](repository-layout.md), which is their canonical
  location. The notes below keep only the rule a change must follow and the
  reason for it.

- `src/janitor/scw/mod.rs` holds the `scw` command runner, the JSON list
  decoding and the server operations, with the Block Storage and local volume
  operations in `src/janitor/scw/volume.rs`. The operations are `pub(super)` or
  `pub(in crate::janitor)`, so they publish no further than that module.
  `src/janitor/sweep.rs` owns the tag-scoped sweep and its boot-volume removal,
  and re-exports nothing, so a caller still reaches a sweep only through
  `Janitor`. The delete operations take their zone from the listed resource
  rather than from configuration, which is what lets one sweep remove a server
  and a volume that report different zones.

- The expiry sweep (`src/janitor/expired/`) runs in a fixed order. It lists
  servers and selects those tagged `mriya`, `ephemeral` and
  `mriya-expires-<seconds>` whose expiry second is at or before the clock's
  Unix second. For each matched server it refuses the server when its root is
  the configured excluded volume, stops the guest unless the provider already
  reports `state == "stopped"`, detaches every non-root volume so retained
  caches survive, tags the root with the run's ownership tags, then deletes the
  server with `with-ip=true`, `with-volumes=all` and `force-shutdown=true`. A
  per-server failure skips that server and records the reason without stopping
  the sweep. After the server phase, the sweep re-lists servers, reads every
  survivor's attachments, and reclaims residual recorded roots and tagged
  orphan volumes that no survivor still lists as attached; an unreadable
  survivor inventory protects every volume and fails the sweep. Any surviving
  expired server or reclaimable root is reported as `JanitorError::NotClean`. A
  `--dry-run` sweep reports the matched servers and orphan volumes without
  deleting anything, and a clock failure is `JanitorError::Clock` rather than a
  clean result. See the
  [technical design](mriya-technical-design.md#run-provenance-and-paired-comparisons-30-november-2026)
  for the lifetime model.

- `EXPIRY_TAG_GRACE_SECONDS` (`src/janitor/mod.rs`, 600 seconds) is the gap
  between the local command deadline (`request.expires_at_unix_seconds`) and
  the provider expiry tag. `ScalewayBackend` adds it when writing
  `mriya-expires-<seconds>` (`src/scaleway/mod.rs`), so a scheduled sweep
  cannot race the process's own teardown. The local cancellation deadline and
  the manifest's `expires_at_unix_seconds` do not include the grace period.

- Run orchestration is driven by `RunInputs` (`src/run/execution.rs`):
  `execute_inputs`, `execute_observed_inputs` and `execute_recorded` take
  `&RunInputs`, while `execute` and `execute_observed` take the request, source
  and remote command separately and wrap them in `RunInputs`.
  `RunInputs.staged` selects exact (checksum) transfer for a staged tree. An
  unstaged working tree keeps the ordinary `.gitignore` filter, so an ignored
  file is never sent.

- `src/init/request.rs` holds `InitRequest`, the value that describes a
  volume preparation, and `VolumeIdSource`, the required statement of where the
  volume ID comes from (`None`, `File`, or `Environment(value)`). The module
  reads no environment. `from_config_with_source` takes the source the caller
  established and records `File` when that source is `None` and a usable
  resolved ID exists. The composition adapter passes the scan result into that
  constructor; `request_from_loaded_config` is the public path that scans for
  it, so no source is applied after construction. The orchestrator matches on
  the source and applies the guards before `create_volume`: an environment
  value is refused even with `--force`, a file value is refused without it, and
  a `File` source with no recorded ID is refused as malformed either way.

- `src/init_composition.rs` is the adapter between that domain type and
  `ortho_config`. It scans through `ScanEnvSource`, translates the result into
  `VolumeIdSource`, and builds the request the binary runs. Production passes
  `process_scan_env_source`; tests pass `ortho_config::MapEnv`. The narrow
  boundary is about environment scanning and volume-ID provenance: the `init`
  module still derives and loads `InitConfig` through `ortho_config`, as it did
  before this change, but it never scans the environment for the volume ID.

- `src/config_store/mod.rs` owns target selection for the configuration store.
  `ConfigStore::resolve_target` asks discovery to compose the first loaded
  layer and uses that layer's path as the target, so a later query cannot
  redirect a write to a different candidate. `src/config_store/selection.rs`
  performs that validation and path selection. It returns
  `ConfigStoreError::Selection { message }` when a required candidate failed or
  when no layer loaded but an automatic candidate recorded an error; the latter
  prevents overwriting a failed file. A non-empty `MRIYA_CONFIG_PATH` is such a
  required candidate in `ortho_config` 0.12.0. A selected path that cannot be
  represented in UTF-8 returns `ConfigStoreError::NonUtf8Path` rather than a
  lossy alias. The target is rejected when its extension identifies a non-TOML
  file, returning `ConfigStoreError::UnsupportedFormat { path, format }`. The
  extensions `json`, `json5`, `yaml`, and `yml` are non-TOML; extensionless
  files and all other extensions are TOML, compared case-insensitively. That
  classification mirrors the format selection `ortho_config` applies, so
  discovery and writing agree on the file format. The store reads no
  environment: discovery inputs come from the injected sources.

- `src/config_store/volume.rs` owns the TOML document shape: reading the
  root-level `default_volume_id` with its legacy `[scaleway]` fallback, and
  writing the root-level key. It publishes those functions to its parent only,
  plus the two key names for tests. It reads no environment.

- `src/config_store/lock.rs` owns the cross-process volume-configuration lock.
  `VolumeConfigLock::acquire` opens a `.<file>.lock` file beside the selected
  configuration and takes an exclusive advisory lock on it; the guard is held
  across both `ConfigStore::write_volume_id` and an owned-volume deletion, so a
  writer and `mriya recover` cannot act on one volume between the other's check
  and change. The lock file is never unlinked, because removing a locked file
  would let a third process lock a new inode beside it. The lock is taken on the
  `cap_std` handle through `rustix::fs::flock`, not on an escaped
  `std::fs::File`, because escaping the descriptor would bypass the
  capability-based filesystem policy the Whitaker suite enforces (see
  [Dependencies and the advisory lock](#dependencies-and-the-advisory-lock)).

- `src/backend/mod.rs` owns the public `Backend` port and splits it from its
  request vocabulary. `mod.rs` holds the `Backend` trait, `InstanceHandle`,
  `InstanceNetworking`, `BackendError` and `BackendFuture`;
  `src/backend/request.rs` holds only `InstanceRequest` and its builder,
  `InstanceRequestBuilder`. `create(request, &ledger)` records every resource
  the provider confirms in `ledger` before it returns, including on the error
  path, so a later `cleanup(&ledger)` can act on a partially provisioned run.
  `cleanup(&ledger)` removes every owned resource and verifies each absence,
  confirms every retained and borrowed volume is present and detached, and
  returns a `CleanupReport` or a `CleanupFailure`; repeated cleanup counts an
  already-absent resource as success, and a provider denial is always a
  failure. A blocked server is recorded as residual with its identifier and
  zone, and cleanup still powers it off without deleting it. `preflight` and
  `wait_for_ready` are the other required methods, and `destroy` is the narrow
  teardown for a caller that holds only a handle and attached no persistent
  storage; a workflow that recorded its allocations must use `cleanup` instead,
  because deleting a server through the provider also deletes the volumes
  attached to it. The split keeps each file reviewable without changing the
  public surface, which re-exports both through `backend` and the crate root.

- `src/scaleway/cleanup/mod.rs`, `src/scaleway/cleanup/addresses.rs` and
  `src/scaleway/cleanup/reconcile.rs` own ownership-aware teardown and
  interrupted-create reconciliation. `cleanup/mod.rs` powers each owned server
  off, detaches preserved volumes, deletes the owned resources, and verifies
  each absence; a server blocked by an unproven root is recorded as residual
  with its identifier and zone and is still powered off without deletion.
  `cleanup/addresses.rs` decides which owned public IPs may be released: an
  owned address whose identifier is still listed in
  `unaccounted_public_addresses` is retained as residual rather than released,
  so a journal written before duplicate metadata was reconciled cannot delete
  an address whose ownership was never proven. A present owned address is
  released only when the provider reports it dynamic and the journal did not
  record it static; `unproven_ownership_cause` retains a static report or a
  recorded static entry as residual with no delete request, covering a legacy
  unguarded journal an earlier build wrote after contradictory create reports.
  When an unaccounted entry has no identifier, or the journal carries only the
  boolean guard, every owned address is retained because no owned address can
  be proven unrelated to it. `cleanup/reconcile.rs` finds a server or volume
  whose create response was lost, records it before acting, and keeps the
  pending marker until every recovered resource is durable.

- `src/sync/types/destination.rs` owns the destination and output values.
  `SyncDestination` names a remote user, host, port and path, or a local path
  for tests. `RemoteCommandOutput` and `CommandOutput` carry an optional exit
  code, stdout and stderr; `CommandOutput::is_success` is true only for
  `Some(0)`, and the conversion to `RemoteCommandOutput` keeps all three fields.

- The `CommandRunner` port includes the `run_until(program, args, deadline)`
  default and its environment-aware variants. The default delegates to `run`
  and ignores the deadline, and `supports_deadlines` reports `false` by default
  so a runner that cannot bound its children still satisfies the port while
  declaring that limit. A bounded transfer (`sync_staged_until`), a bounded SSH
  call, or a comparison that declares a lifetime refuses a runner reporting
  `false` with `SyncError::DeadlineUnsupported` or `RunError::InvalidCompare`
  before starting work, rather than silently dropping the bound.
  `ProcessCommandRunner`, `StreamingCommandRunner` and `DeadlineCommandRunner`
  report `true`; `DeadlineCommandRunner` keeps the earlier of its own bound and
  the caller's, so a benchmark campaign's overall limit is never extended by a
  single call. The [repository layout](repository-layout.md) names the module
  that defines each runner.

- The provenance module's ports point inward in the same way. `ToolRunner`
  (`src/provenance/tool.rs`) runs local Git and tar commands and returns
  `ToolOutput` or `ToolError`; `src/sync/mod.rs` implements it for every
  `CommandRunner`. `SourceSyncer` (`src/provenance/staging.rs`) stages a
  working tree through the sync adapter, and `RunIdSource`
  (`src/provenance/writer.rs`) generates run identifiers with `SYSTEM_RUN_IDS`
  as the production source. Commands inject their own `RunIdSource` where they
  would otherwise read the system source directly, matching the `Clock` seam.
  `src/provenance/` must not depend on `crate::sync`, `crate::scaleway`,
  `crate::janitor` or `crate::cli`; `tests/provenance_boundary.rs` scans
  production provenance sources, including grouped `use` imports, and fails if
  one of those adapter modules appears. There are no public ambient
  `now_rfc3339()` or `run_id()` helpers: the system clock and run-ID source sit
  behind `Clock` and `RunIdSource`, and the writer's internal
  `system_now_rfc3339` is private to the module so a new production call site
  must inject the seam.

- `RunRecorder` (`src/run/record.rs`) is the single path that fills a manifest
  section from facts the orchestrator already holds; it never changes what a
  run does. `PairedArmSchedule` (`src/run/schedule.rs`) generates the
  alternating A/B order as an iterator, so an odd-round advantage stays
  testable and a huge pair count does not allocate the whole schedule.
  `CacheSettings` (`src/provenance/cache.rs`) is the domain description of the
  requested cache that `RunRecorder` accepts, keeping the manifest model free
  of rsync and SSH configuration types. The compare flow uses all three, and the
  [repository layout](repository-layout.md) maps each to its module.

- `src/bootstrap.rs` owns the shared bootstrap sequence used by `run` and
  `init`: one budget, the backend TCP wait capped by it, and the authenticated
  gate with the remainder. Cleanup is deliberately separate: each workflow's
  provisioned scope runs ownership-aware cleanup from its ledger, so a failed
  readiness step and its teardown are reported as different phases.

- `src/readiness.rs` owns the domain readiness vocabulary: `AccessReadiness`
  (a budget), `AccessReadinessFailure` (attempts, elapsed time and a reason),
  and the default budget. The sync adapter translates the budget into its probe
  policy and keeps the retry interval, so `src/run` and `src/init` never import
  the SSH readiness types. The workflow boundary has three seams, all of which
  default to production behaviour:

  - `RunOrchestrator::with_ssh_readiness_policy` and
    `InitOrchestrator::with_ssh_readiness_policy` take an `AccessReadiness`
    budget; the default is `AccessReadiness::default()` (300 seconds), shared
    between the backend TCP wait and the authenticated gate.
  - `RunOrchestrator::with_env` and `InitOrchestrator::with_env` install the
    environment used for `~/` identity expansion; the default is `DefaultEnv`.
    The orchestrators pass it to every SSH and rsync call: the readiness
    probe, the cache mount, rsync's `--rsh`, the workload hooks, the remote
    command and the init format command.
  - `SshReadinessPolicy` carries the adapter timing for callers that need it.
    `DEFAULT_SSH_READINESS_INTERVAL` (five seconds) and
    `DEFAULT_SSH_READINESS_TIMEOUT` (300 seconds) feed its `Default`, and it is
    re-exported from the sync adapter and the crate root.
    `Syncer::wait_for_authenticated_ssh` builds a policy from an
    `AccessReadiness` and the default interval;
    `wait_for_authenticated_ssh_with_policy` consumes an explicit policy.

- `src/sync/ssh/mod.rs` owns every SSH invocation: argument construction,
  environment-injected identity expansion, and the optional deadline through
  `SshCall`. Each remote entry point has an env-accepting variant
  (`sync_with_env`, `run_remote_with_env`, `run_remote_raw_with_env` and
  `run_remote_raw_until_with_env`); the plain forms use `DefaultEnv`. When a
  call carries both the configured lifetime bound and its own deadline, the
  earlier of the two applies. The run phases call `sync_workspace_with_env`,
  which resolves the domain-neutral `WorkspaceSource` at this adapter edge. The
  readiness gate exposes `wait_for_authenticated_ssh_with_policy_and_env`
  beside its policy wrapper. Only the declared attempt lifetime wraps the guest
  command, so a readiness probe stays the plain command it advertises.
  `Syncer::mount_cache` also lives here, so the cache-mount payload, its
  execution and its typed classification stay in the adapter. See the
  [repository layout](repository-layout.md) for which module holds each part.

- The authenticated gate splits by reason to change, and the split is recorded
  in the [repository layout](repository-layout.md). The orchestrator starts one
  bootstrap budget before the backend readiness wait, caps that wait with it,
  and passes what remains to the gate, so the TCP and authentication steps
  share it. A run with a declared lifetime caps the same wait at the run's
  deadline as well as the bootstrap budget: a single run uses the gate's
  deadline and a paired comparison uses the earlier of the gate's deadline and
  the request's expiry. A readiness wait stopped at that lifetime becomes
  `RunError::Expired` after teardown, so the manifest records an expiry rather
  than a bootstrap timeout. A backend wait that outlives the bootstrap budget
  becomes `RunError::BootstrapTimeout` or `InitError::BootstrapTimeout` after
  teardown. The gate resolves the configured identity once, computes one
  absolute deadline from the remaining budget, and runs `true` as the
  configured user until status 0. `next_attempt_deadline_at` and
  `attempt_pause_at` expose the arithmetic to the property tests, and the async
  loop uses tokio's clock so tests can pause it. The typed timeout payload
  reports the user, host, identity, attempt count, elapsed time, last probe,
  and any runner cleanup warning, and is translated into the domain
  `AccessReadinessFailure`. A probe that cannot start keeps the attempts and
  elapsed time it had reached. The modules emit no process output and add no
  logging framework.

- The bounded-runner machinery is split across several small modules, listed
  in the [repository layout](repository-layout.md).
  `src/sync/types/process/mod.rs` owns spawning, bounding and stopping one
  child. The child's leader is kept unreaped until its process group has been
  signalled: the wait path observes exit with `waitid(WNOWAIT)` where the
  platform supports it, so the PID and PGID stay reserved through signal
  delivery and reaping is deferred until the output streams have drained. A
  leader whose identity is lost or released is never signalled with a numeric
  PID or PGID, because another process may already own it.

  Linux spawns streaming children with a pidfd bound at creation
  (`CommandExt::create_pidfd(true)`). Registration accepts the pin only when
  the child has that spawn-time pidfd and keeps a clone of it. No numeric PID
  lookup or pidfd inode comparison is used, so a child reaped externally
  between spawn and registration cannot be redirected to a replacement that
  reused its PID. Group and direct-child signals go through the spawn-time
  pidfd — `ChildExt::send_process_group_signal` with
  `PIDFD_SIGNAL_PROCESS_GROUP` and the pidfd's own kill — and exit observation
  uses the same pidfd with non-reaping `waitid(WNOWAIT)`, so an external reaper
  or automatic child reaping that collects the leader cannot redirect either
  observation or a signal to a replacement process or process group. A pinned
  leader is still stopped through its pidfd when a wait reports a non-transient
  error, while the original wait error is preserved. Without a pin — on
  fallback platforms or when the spawn-time pidfd is unavailable — both the
  group and direct-child signals are refused and the stop note carries
  `LEADER_IDENTITY_LOST_WARNING`; a wait loop failure without a pin refuses
  signalling the same way and keeps the original wait error. A group signal
  whose kernel lacks the process-group pidfd flag reports
  `GROUP_PIN_UNSUPPORTED_WARNING`. A leader released before a pinned stop still
  keeps its more specific `GROUP_UNREAPED_WARNING` where no group signal is
  possible. Library code never changes process-wide `SIGCHLD` behaviour.
  `src/sync/types/process/forwarding.rs` owns the stdout/stderr forwarders and
  their bounded joins. Keeping them apart lets each file stay inside the module
  line limit and keeps the process-group invariant next to the code that relies
  on it.

  Every process-group signal goes through the `crates/mriya-process-group`
  crate. Its `send_group_kill` takes a `SignallableGroup`, which can only be
  built through `SignallableGroup::new` and admits only IDs in `2..=i32::MAX`.
  `/bin/kill` reads `-<pgid>` as a signed 32-bit value, so `0` would signal the
  caller's own group, `1` every process the user owns, and an ID above
  `i32::MAX` wraps around (`u32::MAX` also becomes `-1`). `kill_tree` refuses
  those IDs, records the refusal in the stop note, and still stops the direct
  child through its pinned pidfd, so the deadline holds. The crate also owns
  `PinnedLeader`, the safe wrapper that keeps the spawn-time pidfd and exposes
  the process-group flag through the standard library's pidfd signal methods
  without unsafe code in the workspace. It refuses a child that has no
  spawn-time pidfd.

  Only the waiter thread signals the group. On Unix it observes the leader's
  exit with `waitid` and `WNOWAIT`, leaving the exited leader as a zombie so
  its process-group ID stays reserved until the waiter reaps it. The waiter
  reaps only after the caller asks it to: when both output pipes close in time,
  or when the deadline stops the isolated group first. A stop request that
  arrives after the leader has been reaped therefore cannot signal the group,
  because the thread that owns the child checks the request, stops the group,
  and only then reaps. The caller asks for a stop or a reap through shared
  state and waits a bounded time for the report.

  The bounded pipe wait also differs from a plain join: a descendant can hold
  an output pipe open after the leader exits, so the caller waits for both
  forwarders only until the deadline, then asks the waiter to stop the isolated
  group before reporting `DeadlineExceeded`. The cleanup note says when the
  stop could not be confirmed, and the waiting caller gives up after a short
  confirmation grace while the waiter keeps trying to reap the child.

  Four suites pin the boundary, and none of them runs `/bin/kill` with a
  refused ID:

  - `crates/mriya-process-group/tests/ui.rs` is a `trybuild` suite. Its pass
    case builds a group through `new`; its compile-fail cases hand a raw `u32`
    to `send_group_kill` and build a `SignallableGroup` without the guard, with
    committed `.stderr` snapshots. The guard lives in its own crate so that
    these external cases are in the same position as every other caller,
    without exposing anything from `mriya` itself.
  - `tests/process_group_boundary.rs` scans every file under `src/` for the
    primitives that signal a process (`"/bin/kill"`, `libc::kill` and similar)
    and fails if one appears, so a raw call added beside the guarded path is
    caught without being run. It reads source text only. It is a tripwire, not
    a proof: a program name assembled at run time would pass it. Its allow list
    is empty: the former `kill -0` probe is gone, and
    `src/sync/tests/streaming/mod.rs` now reads `/proc/<pid>/stat` through
    `process_is_alive` instead of sending any signal.
  - `src/sync/types/process/signal_tests.rs` drives `stop_tree`, which
    `kill_tree` delegates to, with a real `sleep` child and a recording
    signaller, and `stop_group` directly. On Linux the child is pinned and the
    suite proves the group is signalled once and the child reaped; an unpinned
    or stale group ID is refused without calling the injected signaller, and a
    fallback-platform test asserts that no pidfd pin exists and signalling is
    refused with a survivor warning. `src/sync/registry/pin_tests.rs` and
    `src/sync/registry/pid_reuse_tests.rs` cover the deterministic reaping
    cases: a leader reaped externally after pin acquisition is still stopped
    through its pidfd; an externally reaped original registered under a
    replacement's reused numeric group ID still signals only the original
    spawn-time pidfd, leaving the replacement and its process group untouched;
    a child spawned without a spawn-time pidfd cannot be pinned; and a pinned
    wait failure stops the child while preserving the original wait error. The
    crate's own unit tests cover `SignallableGroup::new` and the `kill`
    arguments.

  The real signal path is covered by the behavioural tests
  `deadline_runner_kills_the_descendant_it_detaches_from`,
  `deadline_runner_kills_a_descendant_after_the_leader_exits` and
  `deadline_runner_stops_a_descendant_that_holds_the_pipe_after_the_leader_exits`,
  which only ever use the child's own group. Never test a refused ID through
  the real `/bin/kill`: if the guard regressed, that test would itself run
  `kill -KILL -1`.

- `src/cancel/mod.rs` is a public module, re-exported from the crate root as
  `CancelHandle`, `Cancellation`, `Signal` and `until_cancelled`. One `watch`
  channel carries a `CancelState` (`signal` and a saturating `count`).
  `Cancellation` is the cloneable read side: `cancelled()` resolves on the
  first signal, `repeated()` resolves only on a signal that arrives after the
  wait is constructed, and `is_cancelled`, `signal` and `scope` answer without
  waiting. `never()` yields a cancellation that never fires, for library tests
  and a caller with no signal handling. `CancelHandle` is the write side:
  `channel` allocates a process-unique operation scope and returns the handle
  with one read side, `cancellation` subscribes another, `cancel` publishes a
  `Signal`. Installing `SIGINT` and `SIGTERM` handlers belongs to the CLI
  adapter: `src/signal_handlers.rs` owns `install_signal_handlers`, which wires
  the listeners on Unix and returns `Unsupported` elsewhere, so the domain
  `cancel` module carries no `tokio::signal` dependency.
  `until_cancelled(future, cancellation)` races a future against the channel
  and drops it when cancellation wins, so a signal can interrupt an awaited
  provider call between request and response; it checks cancellation first, so
  an already-ready future does not run its side effect after a signal. The
  channel does not own the process registry: `CancelHandle` takes an injected
  `Terminator` (`fn(Option<u64>)`), production passing
  `crate::sync::kill_active_children` so the scope's blocking children are
  stopped after every published signal, and a test passing a recorder. `None`
  names the unscoped runners only, never every runner. Because cleanup begins
  after the first signal, `repeated()` captures its baseline synchronously when
  the wait is constructed: two signals received before cleanup started are
  still one cancellation, and a signal received after construction counts even
  if the returned future has not been polled yet. Only a later signal that
  raises the count above the baseline and reaches at least two aborts the
  cleanup that starts afterwards.

- `src/cleanup.rs` is a public module, re-exported from the crate root, and
  owns the provider-neutral outcome types every backend and workflow shares.
  `CleanupReport` is the success outcome (`removed`, `preserved`, `warnings`)
  and is what `Backend::cleanup` returns; `CleanupFailure` is its error
  counterpart, carrying `ResidualResource` entries plus causes that name no
  single resource, and implements `std::error::Error` so an orchestrator can
  keep it as a typed source. `ResidualResource` pairs a `ResourceRef` with the
  cause that prevented verification. The module itself carries structured data
  and no operator wording: `src/presentation/cleanup.rs` owns the `Display`
  implementations and `render_cleanup_failure`, which renders the residual list
  as `kind id@zone (cause)`. Ownership is layered: the types live here because
  they are shared, the Scaleway backend under `src/scaleway/cleanup/` decides
  which resources are owned, retained or residual, and
  `src/run/error/cleanup_failure.rs` and `src/init/` compose the failure with a
  primary error and the journal path for the CLI.
  `CleanupReport::preserved_ids` deliberately does not consult configuration,
  so a caller that removes the journal must first confirm each retained
  volume's ID is recorded. The deterministic suite exercises these outcomes
  against a loopback provider; the opt-in live inventory scenarios that check
  the same postconditions against the real API are the `scaleway_cleanup`
  binary, gated on `MRIYA_RUN_SCALEWAY_TESTS` and serialized by the
  `live-scaleway-cleanup` nextest group, all described under
  [Test runner policy](#test-runner-policy).

- `src/ownership/` is a public module, re-exported from the crate root, and
  owns the allocation ledger both workflows fill before provisioning.
  `ResourceLedger` records each provider resource with a `Disposition` of
  `Owned`, `Retained`, or `Borrowed`, and cleanup works from those records
  instead of an instance handle. Persistence failure is type-visible:
  `persist_initial` writes the initial snapshot before the provider can create
  anything and stops the caller on failure; `record`, `replace_entries`,
  `restore_snapshot` and `mark_outcome_unknown` return
  `Result<(), LedgerPersistError>`; `record_durable` and `record_all_durable`
  wrap the same failure as `LedgerError::Persist` when a caller's next step is
  unsafe unless the record reached disk; and `promote` reports it as an error.
  A caller that deliberately continues despite a failed write — recovery or
  cleanup that keeps the journal for a later attempt, or an error path already
  reporting a primary failure — uses the matching `*_tolerant` variant, which
  keeps the in-memory entry and collects the failure as a warning. `LedgerSink`
  is the durable port, and `RecoveryJournal` in `src/recovery/store.rs` is the
  file-backed adapter. `ledger/root_resolution.rs` owns the two explicit exits
  for an unproven create-time root: `resolve_unproven_root` records
  operator-verified root evidence, and `settle_unproven_root_removed` records
  that the root was removed without inventing an identifier. Both persist the
  cleared `root_unproven` flag in one snapshot and clear `outcome_unknown` only
  when no `public_addresses_unaccounted` guard remains.
  `ledger/public_addresses.rs` owns the parallel exits for unaccounted public
  addresses: `resolve_unaccounted_public_address` records one operator-verified
  owned dynamic address, removes that entry from the recorded unaccounted list,
  and clears `public_addresses_unaccounted` only after the last entry is
  resolved, clearing `outcome_unknown` in the same snapshot only when no
  `root_unproven` marker remains, while
  `settle_unaccounted_public_addresses_removed` clears every entry and clears
  both flags after confirmed removal except `outcome_unknown`, which stays set
  while a root is unproven. An `UnaccountedPublicAddress::UnknownCount` entry
  records a guard-only journal or a malformed create field whose address count
  cannot be established; restoring a snapshot normalizes an empty guarded list
  to one unknown-count entry and maps a restored `Unidentified` entry, which an
  earlier build wrote for a malformed non-array field, to unknown count.
  Identifier resolution refuses an unknown-count entry so only confirmed
  removal clears it. Unresolved entries keep their borrowed disposition.
  `record_creation_with_guards_durable` writes the server entries, the reported
  root, `root_unproven`, `public_addresses_unaccounted`, and the
  `unaccounted_public_addresses` list in one snapshot.

- `src/recovery/` is a public module, re-exported from the crate root, and owns
  the journal format and the concurrency around it. `JournalStore` resolves the
  state directory and lists, reads, and removes journals; `JournalClaim` is an
  exclusive lock file taken before the owner check, so two `mriya recover`
  processes cannot replay one journal; and `ProcessIdentity` records the
  owner's process id and kernel start time, so a reused id does not make an
  abandoned journal look live. Its liveness check returns an
  `IdentityReadError` for an unreadable `/proc` entry, and the replay and
  migration policies map that error to an unidentified owner instead of
  treating it as exited. Creation, confirmation from the locked handle,
  serialized removal, migration fencing, and the barrier layout live in
  `src/recovery/claim/` (`mod.rs`, `confirm.rs`, `lock.rs`, `fence.rs`,
  `migrate.rs`) and `src/recovery/layout.rs`. Current claims live at
  `.<journal>.claim`; a migration fence at the older `.<journal>.lock` path is
  valid JSON with no owner, so older reclaimers leave it in place and cannot
  rename or remove the current claim. Any non-fence legacy file, including an
  exited-owner claim, is refused with `JournalError::UnfencedLegacyClaim`: an
  older reclaimer may have read that owner and paused before replacing it. The
  fence alone cannot stop an older reclaimer that read an exited owner and
  paused before the fence existed, so before granting a claim this build
  migrates a replayable version-1 journal. Replayable means the recorded owner
  provably exited, or the operator's `--force` admits an ownerless or
  unidentified-owner journal to replay; a live owner is never migrated.
  Migration replaces the journal's logical path with a directory barrier holding
  `record.json` at the migrated schema version 2. The barrier and the original
  file are exchanged atomically with `rustix::fs::renameat_with` or the Apple
  equivalent where available; elsewhere the old file is renamed aside, the
  barrier is moved into place, and the old file removed. Older builds reject
  any version other than 1, open the logical path as a regular file, and rename
  a temporary file over it when restoring a ledger, so an older recovery that
  already loaded the version-1 record cannot rewrite the journal or start
  cleanup beside the new claim, and older listings skip the barrier directory.
  New builds read both versions, resolve the inner record for load, open,
  rewrite, and removal, and preserve the migrated version.
  `src/recovery/migration.rs` recognizes the hidden backup and staging names
  left by an interrupted fallback publication: journal listing reports the
  logical `.json` path for them, and a claim promotes the staged barrier or
  restores the backup before replay. Obsolete artefacts are renamed to a
  `.retired-` name that listing and repair ignore before deletion; a failed
  deletion after retirement is harmless, while a failed retirement refuses the
  claim or settlement. Settlement and journal removal retire leftovers before
  removing the logical journal so a stale backup cannot be restored later. An
  older recovery that had already started cleanup before the barrier was
  published cannot be stopped by it, and the fallback publication lacks atomic
  exchange; the user guide requires the operator to confirm no older recovery
  is running before starting a current recovery, and to keep older recoveries
  stopped throughout migration on hosts without atomic exchange. Claim creation
  writes and syncs a private staging file, locks it, and publishes the claim
  path atomically with a hard link, all under a per-directory `.claims.lock`.
  An empty, malformed, or unreadable claim is refused with
  `JournalError::MalformedClaim`, never reclaimed by age; an ownerless `.claim`
  is refused as unfenced.

- `src/cli_state/` is split by reason to change. `src/cli_state/ledger/` owns
  the storage-facing setup both workflows use: it opens the journal-backed
  ledger `run` and `init` fill before provisioning, and reports when earlier
  runs left journals behind as a typed `PendingJournals` notice;
  `warn_about_pending_journals_with` is the read-only seam that inspects a
  store it is given, and the binary renders and writes the notice through
  `presentation::recovery`. `src/cli_state/recovery/` owns the `mriya recover`
  workflow and is itself split. Its `command` module reads a store through an
  injected environment and configuration loader, replays every journal, and
  returns a typed `RecoveryReport` of `RecoveryEvent`s and `ReplayStep`
  outcomes; it renders no operator text and writes no output. The binary entry
  point in `src/main.rs` renders the events through `presentation::recovery`
  and decides the exit status through the pure `recover_exit_code`. Its
  `retention` module holds the policy for which volumes a replay preserves (the
  configured cache, and the format-pending volume) together with the
  effective-value helpers that policy shares. The replay engine claims one
  journal, decides permission from the recorded owner (a live owner is always
  skipped, and `--force` admits only an unidentified one), runs the backend's
  ownership-aware cleanup, and settles the journal only once every retained
  volume is recorded in configuration. Cleanup, configuration and process
  identity are ports, so a test drives the whole command without a provider, a
  real configuration file or `/proc`; the binary entry point in `src/main.rs`
  is the only place that constructs `mockable::DefaultEnv`,
  `ScalewayConfig::load_without_cli_args` and `io::stdout()`, renders the typed
  report, and writes it. The configuration reader is a fresh load behind a
  function pointer, so settlement sees a cache the operator recorded while
  cleanup ran rather than a value captured at command start. Its
  `root_resolution` module validates that each `--resolve-unproven-root` tag
  appears at most once and applies the matching resolution inside the claimed
  replay before cleanup. Its `address_resolution` module validates
  `--resolve-unaccounted-address`, accepting several `TAG=IP_ID` values for one
  tag but rejecting a `TAG=removed` that conflicts with or repeats another
  value for that tag, and applies the matching resolutions before cleanup until
  the guard clears.

- `src/scaleway/cleanup_volumes.rs` deletes owned volumes and protects the
  cache. Its `VolumeProtection` port supplies the configuration guard and the
  current cache identifier, and `AmbientProtection` is the production
  implementation over `ConfigStore::new()` and `mockable::DefaultEnv`. The port
  is what lets the protection tests drive the guarded-deletion branches: a
  configured, owned, detached volume is promoted to `Retained` with no
  `DELETE`, and a guard or cache lookup that fails records a residual with no
  `DELETE`, all measured on the loopback provider's captured requests.

- `src/provisioned/` is crate-private and owns the one post-handle teardown
  point shared by `run` and `init`; both workflows run ownership-aware cleanup
  through it. Work receives a borrow of the `InstanceHandle`; the teardown
  closure consumes it and is told whether the work failed or succeeded, because
  the two paths can differ. `run_or_destroy` hands the handle back on success
  for the benchmark's split deadlines, `release` tears down an
  already-completed attempt, and `with_provisioned` composes both for `init`
  and the owned run path. Every resolved work outcome passes through teardown;
  a cancelled future, a panic, a signal and provider-side deletion are outside
  that guarantee. The rule for a new phase is that it belongs inside the work
  closure, after readiness, and returns its error rather than tearing down
  itself.

- `src/janitor/sweep.rs` owns the tag-scoped sweep and its boot-volume removal.
  Servers are listed once and deleted first; each tagged server's untagged root
  is recorded and removed next, through the API family that owns it, so an SBS
  root goes through Block Storage and a local root through the Instances API;
  tagged volumes are deleted last. A failed server delete still attempts every
  recorded root, because the untagged volume has no other path back into a
  later sweep. The module adds no crate-root surface beyond `Janitor::sweep`;
  its helpers stay `pub(super)`.

- `src/sync/registry/mod.rs` holds the process-wide registry of streaming
  children; `kill_active_children` is re-exported through `sync`, while
  registration and polling stay `pub(super)`. `src/sync/registry/wait.rs` owns
  the wait loop and its exit classification. The registry is process-wide
  because signal delivery goes through the cancellation listener, which must
  reach every child registered for the cancelled operation, whichever layer
  started it; registration and the cancellation check share one lock, so a
  sweep cannot run between them and leave a child running.

- `src/run/error/mod.rs` holds `RunError` so the orchestrator and its phases
  share one failure vocabulary without any file growing past the line limit.
  `src/run/error/cleanup_failure.rs` holds `RunCleanupFailure`, which keeps the
  primary error, the completed remote output, the typed `CleanupFailure`, the
  journal path and any signal together so the CLI can print them as one message.
  `src/run/mount/mod.rs` owns mounting and the `CacheRestore` observation, and
  `src/run/mount/classification.rs` translates the adapter's typed outcome: a
  tolerated failure is recorded on the phase with its status and stderr, while
  a transport failure is `RunError::CacheMount`. A mount call that could not be
  invoked is `RunError::Mount`, not a sync failure, so a cache mount is
  classified by the sync adapter and never by the run layer, which never
  matches a raw status. `src/run/flow/mod.rs` composes the run's provisioned
  lifetime: its teardown step runs ownership-aware cleanup, which detaches
  preserved volumes before deleting owned resources. A teardown failure after
  completed work carries the workload and warnings in `RunError::Teardown`; the
  presentation layer adds the preserved remote status and notes when rendering
  the failure. The SSH status contract belongs to the sync adapter:
  `src/sync/remote_command/mod.rs` builds the payload and its 255-to-1 rewrite,
  and `src/sync/mount_outcome.rs` classifies the completed call into
  `CacheMountOutcome`. The modules that hold each rule are listed in the
  [repository layout](repository-layout.md).

- The guest wrapper protocol lives in `src/sync/remote_command/mod.rs`:
  `WrapperChannel` builds a bounded command and carries the two per-call nonce
  markers, and `classify` maps the exit status and captured stderr to
  `WrapperOutcome`. A guest path resolution stopped at the declared lifetime
  keeps its expiry classification: `validate_resolved_destination` and
  `validate_resolved_arm_destinations` return `RunError::Expired` and tear the
  instance down, while any other resolution failure is an `InvalidDestination`.
  Arm destinations are resolved even without a cache volume and compared with
  each other as well as the mount, so aliased arms are refused before either
  transfer. Arm-target preparation classifies its SSH and wrapper result the
  same way; only directory creation inside the guest command stays best-effort.
  A marker counts only as an exact whole line matching the nonce this call
  generated; a workload that echoes its arguments cannot impersonate a stop.
  Each marker also needs its own sentinel: the failure marker counts only at
  `WRAPPER_FAILURE_EXIT_STATUS` (252), and the deadline marker only at
  `WRAPPER_TIMEOUT_EXIT_STATUS` (251), because the wrapper exits with `252`
  when it could not run the workload and `251` when the timer stopped it. A
  workload that prints the text but exits with another status still runs
  normally. The rule for a new bounded call is to classify through
  `WrapperChannel`, never by matching a status or marker text itself. The
  reason is that exit statuses are workload-chosen, so only the nonce is
  trustworthy. See the [repository layout](repository-layout.md) for the
  modules that own the builders and the runner.

- The stop gate and the clock are seams. `Cancellation` is a shared flag the
  orchestrator reads through `RunGate` (`src/run/gate.rs`); `RunGate::stop`
  reports `Expired` or `Interrupted` once and every phase checks it between
  steps, so a stop cannot be mistaken for a failure or be lost between steps.
  Manifest timestamps and expiry decisions come from the injected `Clock` trait
  (`src/provenance/clock.rs`); new timestamped records and deadline conversions
  take a `&dyn Clock` rather than reading the system clock, so tests can fix
  time and expiry classification stays deterministic. A clock that cannot be
  read fails closed rather than removing the bound:
  `RunError::DeadlineUnresolved` is reported and recorded as a failed run, not
  as an expiry, and the manifest keeps the fixed category while the operator
  diagnostic carries the clock's detail, because a clock error can quote
  arbitrary text. The request's absolute expiry is converted to a monotonic
  deadline in one place, `request_deadline` (`src/run/deadline.rs`), which the
  CLI and the comparison both call. `Clock::now_instant` supplies the monotonic
  base that conversion measures from, defaulting to `Instant::now`; a test
  clock can override it so a deadline is deterministic. `RunGate` compares its
  deadline against an injected `MonotonicClock` (`src/run/gate.rs`), defaulting
  to `SystemMonotonicClock`; `RunGate::stop_at` checks a supplied instant and
  the gate tests use a fixed source so no test sleeps or reads real time.

- The CLI command workflows take their dependencies through `CliSeams`
  (`src/commands/seams.rs`): the environment, wall and monotonic clocks,
  run-identifier source, signal flag and a `ConfigLoader` port. `exec_run` and
  `exec_compare` are the composition roots that install the signal listener and
  supply the production seams; the preparation and dispatch functions they call
  read nothing ambient, and `tests/feature_gate_contract.rs` fails if either
  workflow names `SYSTEM_CLOCK`, `SYSTEM_RUN_IDS`, `DefaultEnv` or
  `load_without_cli_args`.

- `ManifestWriter` (`src/provenance/writer.rs`) is the only boundary that
  writes a manifest: on Unix it writes the document to a private temporary file
  (`0600`) and renames it into place, syncing the directory. On Windows the
  writer uses default filesystem permissions and does not set a private ACL, so
  the destination directory must itself be restricted to the owner. Callers own
  the path and the manifest value but never write the file directly, so a crash
  cannot leave a partial or world-readable provenance record on Unix. The
  writer also defines `RunIdSource`; production code reads `SYSTEM_RUN_IDS`
  through that seam, while command tests inject a fixed source.

- The developer guide defers per-file ownership to the
  [repository layout](repository-layout.md); the rules above say what a change
  must preserve.

- `src/init/format.rs` owns the `mkfs.ext4` failure messages, including the
  `HOME` remedy that `write_error` would otherwise omit because it prints only
  the outermost `Display` and no cause chain, leaving `src/init/mod.rs` focused
  on ordering and configuration writes. `src/init/teardown.rs` applies the
  helper's cause-dependent policy through the shared provisioned scope: a
  successful format promotes the volume to `Retained` before ownership-aware
  cleanup runs, so the cache is detached and preserved; a failed work closure
  leaves the volume `Owned`, so cleanup deletes it, unless the format-pending
  marker is set, in which case the volume is promoted to `Retained` too,
  matching what `mriya recover` does with the same marker. `src/init/guards.rs`
  refuses an unhonourable volume-ID source before any provider call, so an
  invalid source leaves no volume behind, and `src/init/debug.rs` renders
  `InitOrchestrator` without requiring the injected environment to implement
  `Debug`. See the [repository layout](repository-layout.md) for the module
  that owns each rule.

- `tests/config_support/mod.rs` holds the hermetic integration fixtures: a
  temporary `Workspace` with a home directory and target config path, a
  `shared_env` helper that pins a map's working directory and coerces one `Arc`
  into both a discovery source and a merge scanner, and small path helpers.
  Tests inject these instead of mutating the process environment.

- `src/test_backdoors.rs` separates deciding from doing. `select_fake_outcome`
  reads the injected environment and returns a `FakeOutcome` value; it has no
  side effects, so the precedence rules and the `MRIYA_FAKE_RUN_ENABLE` gate
  are testable on their own. `run_fake_outcome` is the command that performs
  the selection, and it takes its stdout and stderr as arguments rather than
  reaching for the process streams, so a unit test asserts exactly what a fake
  run emits. `run_command` is the only caller that supplies the real streams.
  `select_fake_outcome` takes `&impl Env` rather than reading `std::env`
  directly; `run_fake_outcome` takes the selected outcome and the two streams
  it writes to, and reads no environment at all. The `MRIYA_FAKE_*` variables
  are read only after `enable_fake_modes` gates them, so a stray variable
  cannot divert a run in a unit-test build.

  The module and its two call sites in `src/main.rs` are guarded by
  `#[cfg(test)]` alone. No Cargo feature enables them: a release binary, and a
  `cargo build --all-features` binary, contain no fake dispatch at all, so an
  attacker or a misconfigured environment cannot set `MRIYA_FAKE_RUN_ENABLE` and
  `MRIYA_FAKE_RUN_MODE` to bypass provisioning, sync or the remote command.
  `cargo build --features test-backdoors` fails with an unknown-feature error
  rather than producing a backdoored binary. `tests/cli_run.rs` drives the
  ordinary binary with every retired control and requires it to ignore them.
  `.cargo/mutants.toml` excludes this scaffolding from mutation testing by
  function name, not by module: `exclude_re` lists each function whose mutants
  are noise because no production path reaches it. Adding or renaming one of
  these functions therefore means editing that list too, or its mutants start
  surviving as unrecorded gaps rather than recorded exceptions.

- `src/sync/util/rsh.rs` owns rsync `--rsh` quoting. `encode_remote_shell`,
  re-exported `pub(super)` through `sync::util`, is the only sanctioned way to
  build a remote-shell value; every new `--rsh` construction must use it, so
  the encoding rules cannot drift back into a space join. The test-only
  `decode_remote_shell` and `DecodeError` mirror rsync's `main.c` `do_cmd`
  parser and serve as the reference decoder for the parity checks. The
  `decoded_remote_shell` fixture in `src/sync/tests/fixtures.rs` panics when
  `--rsh` is missing or cannot be decoded, because either is a broken test
  arrangement rather than a production verdict. See
  [the technical design](mriya-technical-design.md) for the design rationale.

- `src/init/work/` owns the init work closure: helper creation, formatting and
  its cleanup composition. It sits beside the shared provisioned scope so every
  resolved init outcome runs ownership-aware cleanup once; outcome composition
  itself stays in `src/init/finish/mod.rs`, and ledger/recovery decisions stay
  in `src/init/outcome/`.

- `src/init/retain/` owns retaining a formatted volume and recording its
  identifier in configuration. It promotes the volume to `Retained` before
  cleanup, decides when the journal can be removed safely after retention, and
  composes a cancellation that arrives during retention cleanup. Journal
  removal helpers live in `src/init/outcome/mod.rs`; the ledger owns recorded
  state, and no cleanup deletion policy lives here.

- `src/init/outcome/` holds the typed init outcome vocabulary:
  `InitRecovery` in `recovery.rs` and `InitNote`, `InitWarning`,
  `InitCancellation` and `InitCancelState` in `note.rs`. It re-exports those
  types through `init` and the crate root and exposes only internal helpers
  that decide journal removal and build typed reasons. It carries no operator
  wording; `src/presentation/init/` renders the types, and `src/cli_state/`
  remains the configuration adapter.

- `src/init/failure.rs` constructs the `AfterVolume` error wrapper for failures
  after a volume exists. Both constructors share one shape so a caller walking
  the source chain finds the provider or configuration cause; it re-exports no
  names and leaves cleanup and retention decisions to `src/init/outcome/` and
  `src/init/retain/`.

- `src/run/finish/mod.rs` owns cleanup invocation and outcome composition for
  the run orchestrator: it runs ownership-aware cleanup once through the
  provisioned scope, clears or keeps the journal, and composes success,
  step-failure, teardown-failure and cancellation results with typed warnings.
  Warnings and error types live in `src/run/error/`; presentation wording lives
  in `src/presentation/run.rs`.

- `src/run/flow/scratch.rs` owns the in-memory ledger and cancellation view
  used by run entry points without a durable journal. It creates the scope and
  returns the ledger to the caller, leaving cleanup and composition to
  `src/run/finish/`.

- `src/scaleway/create_flow.rs` owns the create half of the Scaleway adapter:
  server creation, user-data upload, attachment, power-on, rollback and the
  cheap teardown used when a create fails. The trait surface stays in
  `src/scaleway/backend_impl.rs`, and allocation recording stays in
  `src/scaleway/lifecycle/records/`.

- `src/scaleway/lifecycle/records/` owns recording provider allocations and
  classifying unrecorded attachments. Its `persist.rs` submodule writes a
  create-time allocation in two phases with no provider calls. The first write,
  `persist_created_server`, durably records the server, every public address
  the response reports in either its singular or list field, and the
  create-reported root identifier before any storage-family lookup awaits, so a
  cancellation or failed lookup cannot discard the original root evidence.
  Every reported address without a usable identifier or verified allocation
  type is recorded in `unaccounted_public_addresses` in that same snapshot and
  sets `public_addresses_unaccounted`; an unverified type is recorded as
  borrowed, and the guard clears only after every entry is resolved. Repeated
  reports of one identifier across the list and legacy single field are
  reconciled first, so a missing or contradicting type keeps the address
  borrowed and unaccounted regardless of field order. Cleanup also retains an
  owned address whose identifier is listed as unaccounted, covering journals
  written before that reconciliation, retains every owned address for a
  guard-only journal whose unaccounted entry is an unknown count, and retains a
  present owned address whose provider report or recorded entry is static,
  covering an unguarded legacy journal written after contradictory reports. For
  an unreadable create response, `persist_recovered_server` records the server,
  every reported address, and any usable root identifier; when none was
  reported, it writes the server and the unproven-root marker in one snapshot,
  and it writes the address guard there too, before the teardown read awaits.
  The second write, `record_created_root`, records the resolved root under its
  family or leaves it unresolved; an unresolved root keeps its identifier
  durable, returns `RecordCreateError::UnresolvedRootFamily`, and leaves the
  allocation unknown so cleanup and journal replay cannot settle while its
  removal is unverified. A server observed through a later listing or
  reconciliation path is `CreatedRoot::Unverified`, so it records no root
  volume and no create-time root identifier; its current attachment map is
  never treated as create-time root evidence. `record_creation_durable` fills
  `reported_root_id` only when none is recorded, preserving the original
  create-time evidence against later observations or replacements.
  `unrecorded.rs` separates the read-only classifier `classify_unrecorded`,
  which plans unrecorded volumes and IPs through the provider-neutral policy in
  `src/ownership/policy.rs`, from the explicit `record_unrecorded` command that
  persists the plan through the ledger. Cleanup's
  `src/scaleway/cleanup/root_evidence.rs` runs before any owned server is
  deleted and first refuses server deletion when the ledger's durable
  `root_unproven` marker records a create-time root that could not be proven.
  Otherwise it resolves a reported root whose family or entry is missing
  through identity- and scope-checked presence reads of both volume APIs. A
  Block Storage GET 404 alone never proves the Instances family; overlapping
  representations are handled conservatively, two confirmed absences need no
  family guess, and either failed read keeps the outcome unknown and blocks
  server deletion. The Scaleway adapter translates provider responses, while
  `src/ownership/` owns the ledger and classification policy.

- `src/scaleway/lifecycle/cache_family.rs` resolves and checks a configured
  cache volume's storage family before anything is recorded or attached,
  rejecting an unprovable or contradictory family. It leaves ledger recording to
  `src/scaleway/lifecycle/records/persist.rs` and cleanup deletion policy to
  `src/scaleway/cleanup_volumes.rs`.

- `src/scaleway/lifecycle/reconcile_create.rs` reconciles an ambiguous server
  create by allocation tag: it lists by tag, re-reads the matched server, and
  records the recovered resources through `src/scaleway/lifecycle/records/`. It
  leaves journal persistence to `LedgerSink` and cleanup to
  `src/scaleway/cleanup/`.

- `src/ownership/policy.rs` owns provider-neutral ownership policy for
  resources a run did not record. It exports the pure classifiers
  `classify_unrecorded_volume`, `is_proven_allocation_root` and
  `classify_unrecorded_ip` (plus `VolumeRole`) through `src/ownership/mod.rs`,
  returns only `Disposition` values, and performs no I/O. An unrecorded volume
  requires create-time root identifier evidence; the server allocation tag
  alone does not prove which volume occupies slot zero. The ledger and recovery
  decisions remain in `src/ownership/` and `src/recovery/`; adapters reduce
  provider responses to the facts these classifiers take.

- `src/recovery/journal_dto/` owns the on-disk journal schema in `mod.rs` and
  `leaves.rs`, with explicit conversion to and from the ownership domain types.
  `src/recovery/journal_file.rs` owns one journal file's handle, owner identity
  and atomic write/removal; `src/recovery/store.rs` resolves where journals
  live. The domain types in `src/ownership/` carry no serde attributes, and
  recovery decisions stay in `src/recovery/`. `src/recovery/report.rs` holds
  the typed `RecoveryReport`, `RecoveryEvent`, `ReplayStep`, `Settlement`,
  `KeptReason`, `PromotionWarning`, `OverrideConflict`, and `PendingJournals`
  values the workflow returns and the presentation layer renders.

- `src/presentation/` owns operator-facing wording for typed domain outcomes:
  `cleanup.rs` renders `CleanupFailure` and `ResidualResource`,
  `init/recovery.rs` renders `InitRecovery`, `init/mod.rs` renders init notes,
  warnings and cancellations, `recovery/` renders the typed `RecoveryReport`
  events and `ReplayStep` outcomes, settlement hints, kept-reason clauses,
  promotion warnings, and command diagnostics, and `run.rs` renders run cleanup
  failures, cancellations, warnings and the preserved teardown status plus the
  `Display` implementations the CLI prints. Domain modules never build these
  sentences; the CLI adapter calls the types or uses their `Display`
  implementations.

- `src/scaleway/ports.rs` declares the purpose-shaped Scaleway provider ports:
  `ProviderReads` for reads, presence checks and bounded waits,
  `ProviderWrites` for mutations used by cleanup, and `ProviderEvents` for
  uncertain-allocation notifications. Cleanup, allocation recording and create
  reconciliation take these ports as generic parameters, so their logic is
  testable without HTTP; `ScalewayBackend` implements the ports by delegating
  to its provider operations. The backend also carries an injected
  `reqwest::Client` at this boundary (`ScalewayBackend::with_http_client`).

### Boot-volume domain and adapter boundary

`src/boot_volume/` holds the provider-neutral boot-storage model and the policy
that chooses a disk. `resolve.rs` is the rule table: it takes a
`BootVolumeRequest`, an `InstanceStorageOffer`, and `ImageFacts`, and returns a
`BootVolumePlan` or a `BootVolumeRefusal`. It performs no I/O, parses no
provider identifier, and carries no presentation or configuration text; the
offer supplies the provider's local and Block Storage bounds, its default
floor, and its architecture. The rule order, defaults, bounds, and alignment
checks are tested directly and by feasible and property tests.
`src/scaleway/lifecycle/boot_plan.rs` is the adapter: it translates one zone
catalogue entry and one image's root facts into the domain inputs, maps the
provider's `l_ssd`/`sbs_volume` identifiers, and maps a refusal into
`ScalewayBackendError`, adding the commercial type an operator needs. A new
backend implements the same translation rather than copying the policy.

`Backend::preflight` is proven read-only at the adapter boundary:
`preflight_reads_only_the_catalogue_and_images` runs it against the loopback
stub and asserts that only the catalogue and image-list GETs are sent, while a
locally rejected request sends nothing.

`Backend::volume_type_name` (`src/backend/mod.rs`) is a provided port method
that maps a `BootVolumeType` to the name a provenance manifest records. The
default returns the provider-neutral label; `ScalewayBackend` overrides it in
`src/scaleway/backend_impl.rs` to return the provider identifier, so a new
backend implements the same mapping rather than letting the run layer import
one adapter's vocabulary. The manifest's `boot_volume_type` comes from this
method, not from the request's spelling.

`InstanceHandle::provisioned` carries `Option<ProvisionedDetails>`: the
submitted image identifier this client resolved and sent is kept apart from the
provider-reported image identifier, image name and commercial type. The
manifest records both sets of facts, so a reader can tell what was requested
from what the provider says it supplied. A backend that cannot read provider
fields sets `ProvisionedDetails::from_submitted_image`, which leaves the
provider-reported fields `None` rather than guessing them; an absent
`provisioned` leaves the whole section unknown.

`Backend::preflight` is a required port method. `ScalewayBackend` applies the
same resolution rules `create` will apply; both read the catalogue and image
separately, so a provider change between the reads can still alter the outcome,
but the policy cannot. `InitOrchestrator` calls the preflight before allocating
the cache volume. `RunOrchestrator` and `InitOrchestrator` accept an optional
`ProvisioningReporter` through `with_reporter`; `main.rs` wires
`StderrReporter`, and `test_support::RecordingReporter` records the plan and
allocation events in call order for assertions. `NoopReporter` is the default
when no reporter is supplied.

`make scaleway-boot-test` is the opt-in live check for the provider contract.
It requires `scw` and `uuidgen`, takes
`MRIYA_TEST_BOOT_CASES=instance_type:volume_type:size_gb` with cases separated
by semicolons, tags every resource with a generated `MRIYA_TEST_RUN_ID`, runs
the janitor before and after, and is not part of `make test`. The final janitor
sweep propagates its own failure, so a case that leaves a resource behind fails
the target rather than passing quietly.

## Lint baseline

The authoritative lint configuration lives in two files; this section does not
copy their inventory.

- `Cargo.toml` holds the `[workspace.lints.clippy]`, `[workspace.lints.rust]`
  and `[workspace.lints.rustdoc]` tables. Every member opts in with
  `[lints] workspace = true`, and a new crate must do the same. That
  inheritance table is the only permitted `[lints]` content: member-level lint
  settings beside it are rejected by Cargo and duplicated by the workspace
  tables anyway.
- `clippy.toml` holds the thresholds (at most 4 arguments, 70 lines per
  function, nesting depth 4), `allow-expect-in-tests` and the
  `disallowed-methods` list.

The rust table denies `unknown_lints`, `renamed_and_removed_lints` and
`missing_docs`, and forbids `unsafe_code`, so no member may contain `unsafe`
and it cannot be re-allowed. The rustdoc table denies `broken_intra_doc_links`,
`private_intra_doc_links`, `bare_urls`, `invalid_html_tags`,
`invalid_codeblock_attributes` and `unescaped_backticks`; `make lint` builds
the documentation under `RUSTDOC_FLAGS = --cfg docsrs -D warnings`, while the
`doc` and `doctest` recipes keep the standard rustflags.

The Clippy table denies `missing_assert_message`,
`missing_docs_in_private_items` and `disallowed_methods`, among others. The
last is fed by the `disallowed-methods` list in `clippy.toml`, which has a
reason per entry: tests must not mutate the process environment or working
directory, because that forces the runner to serialize them. Sites that cannot
yet migrate carry `#[expect(clippy::disallowed_methods, reason = "...")]`,
which reports itself once the site is gone.

`make lint` runs, in order: the docstring gate,
`cargo doc --workspace --no-deps`, Clippy over every target, and then the
Whitaker suite. Cognitive complexity is not gated by Clippy, which would score
code after macro expansion; Whitaker's `macro_aware_cognitive_complexity` gates
it at 9 instead. `make test` selects `--workspace`, so the members under
`crates/` are covered.

Two of the denials are written for production code and do not apply to test
code: `missing_assert_message` and `missing_docs_in_private_items` are not
reported inside `#[cfg(test)]` modules or `tests/*.rs`. That is a blind spot
worth knowing: an assertion without a message in a test passes `make lint`.
Write the message anyway.

Fix findings at the source. The only sanctioned suppressions are
`#[mriya_test_macros::allow_fixture_expansion_lints]` on fixtures and
`#[expect(..., reason = "...")]` for a macro-expansion artefact or a documented
reasoned exception. Never add a bare `#[allow]`.

### The lint gate: Clippy first, Whitaker last

`make lint` is `lint: lint-clippy lint-whitaker`, and each half runs alone:

- `make lint-clippy` runs the preflight, then the YAML and workflow lint, the
  docstring gate (the `interrogate` prerequisite), `cargo doc` and Clippy.
- `make lint-whitaker` runs `whitaker --all -- $(CARGO_FLAGS)`, which covers
  every workspace package, every target and every feature. It needs the
  Whitaker installer-managed toolchain, which CI provisions through the
  `install-whitaker` action. Override the executable with `WHITAKER=<path>`.

Whitaker stops at the first failing crate, so it runs last. A bare prerequisite
list does not order a build under `make -j`. With GNU Make 4.4 or later,
`.NOTPARALLEL` with a target adds an implicit `.WAIT` between that target's own
prerequisites, in listed order; it does not reach their prerequisites. The
Makefile therefore declares `.NOTPARALLEL: lint` to keep Clippy ahead of
Whitaker, and `.NOTPARALLEL: lint-clippy` to keep the preflight, the YAML and
workflow lint and the docstring gate in their listed order. Do not replace them
with a prerequisite list that merely names the order. The gate is binding:
every recipe is a plain command with no `-` prefix, `|| true`, existence guard
or pipeline, so a non-zero exit from Whitaker fails the route and the CI `Lint`
step. `tests/build_standard_support/whitaker_gate.rs` runs the real Make routes
against fakes at several `-j` values, fails Whitaker on purpose, and reads the
recipes and the CI step for masking.

## Test helper policy

Fixtures and helper functions are not tests. A test body states the verdict; a
helper only arranges state, and arrangement can fail. The split below is
repository policy, and the remedy is to make the helper fallible rather than to
suppress a lint or to gate the module.

- A helper returns `Result` and propagates with `?`; it does not call
  `expect`, `expect_err`, `unwrap` or `unwrap_err`. `ssh_option_strings` in
  `src/sync/tests/ssh.rs` and `run_remote_with_fake_output` in
  `src/sync/tests/remote.rs` show the shape: each returns `Result` and leaves
  the unwrap to the calling `#[rstest]`.
- Only a `#[test]` or `#[rstest]` body unwraps, because a failure there is the
  verdict and carries the test's own line. `run_streaming_script` in
  `src/sync/tests/streaming/mod.rs` returns the runner's
  `Result<CommandOutput, SyncError>` unchanged, and each test body unwraps it.
- An assertion helper is the exception to the shape above. It returns `()` and
  reports a wrong outcome with `panic!`, because there is no error to
  propagate: an unexpected `Ok` is exactly the failure. It still avoids the
  four unwrapping methods. `assert_ssh_identity_validation_fails` and
  `assert_validation_rejects_field` in `src/sync/tests/config.rs` are the two
  examples of an assertion helper, as distinct from a fallible arrangement
  helper such as `run_remote_with_fake_output`.
- Keep values that are test data inside a successful result. A non-zero exit
  status is the runner's report, not a runner error, so a helper returns it as
  `Ok` and the test asserts on it.
- A shared query-plus-assertion shape that must still point at the calling test
  uses a macro rather than a helper, so the panic line numbers stay in the test.

Whitaker's `no_expect_outside_tests` checks one part of this policy: an
`expect` call on an `Option` or a `Result` outside recognized test code. It
matches neither `expect_err` nor `unwrap` nor `unwrap_err`, and it treats a
file-backed `#[cfg(test)]` module's ancestry as test-only, so a helper inside
the test tree is not always reported even when it panics on fallible
arrangement. Treat the lint as a backstop, not as the definition: an unreported
site is still debt, and the next helper added there should propagate.

## The cost benchmark

`src/bench/` implements the protocol in
`docs/backend-cost-benchmark-protocol.md`. It is split so that the parts which
must be trustworthy are the parts which are easiest to test:

- `record.rs` and `record/pins.rs` define the persisted JSON Lines records.
  Every quantity is an integer. Record construction never copies a credential:
  the only free-text fields are the failure summaries the harness writes from
  fixed text and the repository URL, whose HTTP(S) userinfo is stripped before
  it is stored. A field named `remote` is still free text in a hand-authored
  file, so the validator treats unknown fields as malformed rather than
  trusting them.
- `validate.rs` reads a campaign and reports every defect by name. It never
  stops at the first, because an operator fixing a campaign should see the
  whole list once.
- `billing.rs` prices a record with integer ceiling arithmetic. It applies the
  provider's own granularity and minimum, converts a provider's currency
  through a declared rate, and never uses a float. A price sheet is a dated,
  cited observation, not a permanent fact. A sheet that cannot model a charge a
  provider bills names it in `unpriced_extras`, and the report prints it beside
  the totals so an incomplete figure is labelled rather than silently
  understated. A component the rules can only overstate is named in
  `upper_bound_notes`, and the totals are labelled accordingly.
- `report.rs` enforces the comparison rules: equal work only, cache and storage
  capability differences stated rather than assumed away, and CPU results never
  ranked against GPU ones.
- `campaign.rs` is the paid harness. It is gated, fail-closed, and driven
  entirely through injected collaborators. Every remote command of an attempt
  shares one absolute deadline, enforced by `DeadlineCommandRunner`, which
  kills a stalled `ssh` or `rsync`; only teardown may use the grace period. An
  attempt that outlives its deadline is reconciled with a campaign-tagged sweep
  before the campaign stops.

Three observation seams connect the harness to the existing pipeline, and all
three default to doing nothing:

- `observe::RunObserver`, set with `RunOrchestrator::with_observer`, receives
  each phase's start and finish. `mriya run` passes no observer, so its
  behaviour, return values and phase order are unchanged.
- `lifecycle::LifecycleSink`, set with `ScalewayBackend::with_lifecycle_sink`,
  receives the identifier of every resource the adapter creates and the outcome
  of every teardown. It is constructor-injected rather than added to the
  `Backend` port, because only a benchmark needs it and a port returning
  provider identifiers would force every future adapter to invent them.
- `RunOrchestrator::with_pre_workload_command` and
  `with_post_workload_command` run optional probe commands around the workload.
  When neither is set, no extra remote call is made.

The paid path is `ScalewayDriver` plus `mriya-bench run`. It is absent from
every aggregate Make goal and every CI job. `make bench-validate` and
`make bench-report` are offline and safe to run anywhere; only
`make bench-campaign` allocates, and it refuses without the operator's opt-in
and declared limits.

A driver added for another provider must satisfy section 11 of the protocol
before claiming a measured advantage. In particular it must expose provider
resource identifiers, report whether teardown was verified by a listing, and
carry a cited price-sheet entry for every rate, granularity, minimum, and cap.

## Compiler floor

`Cargo.toml` declares no `rust-version`: the package is unpublished
(`publish = false`) and no job tests a declared floor. Measured once, the
highest `rust-version` in the locked non-development graph is 1.89.0
(`ortho_config` 0.12.0, `ortho_config_macros`, `ortho_l10n`, and `uuid`). That
covers the library, the `mriya` binary, and the build script:
`RUSTFLAGS="" cargo +1.89.0 check --lib --bins` succeeds against the committed
`Cargo.lock`.

The full test suite has a higher floor. The exact-pinned
`typos-cli = "=1.52.2"` dev-dependency requires Rust 1.95, so `cargo test` and
`make test` need 1.95 or newer. The development build standard additionally
uses the nightly pinned in `rust-toolchain.toml`, because `.cargo/config.toml`
passes nightly-only flags (`-Zthreads=8` and `[unstable] embed-metadata`). The
pin moves with the target branch and is not part of this repository's migration
surface; when last validated it was `nightly-2026-11-26`
(`rustc 1.102.0-nightly (6c709eb42 2026-11-25)`). A contributor building only
the application with stable Rust must assign an empty `RUSTFLAGS` to leave the
development flags, as the users' guide describes.

## The build standard

Development, test, lint, and typecheck builds use the parallel `rustc` frontend
(`-Zthreads=8`) and, on Linux, the `mold` linker (`-Clink-arg=-fuse-ld=mold`).
Four mechanisms deliver and protect that standard. They are separate, and a
change to one does not stand in for the others.

### Bare Cargo

`.cargo/config.toml` carries the flags, and Cargo discovers it on its own, so a
bare `cargo build` gets them with no Make involved. `mold` ships for Linux
only, so the linker flag lives in a Linux-only table and macOS and Windows keep
their platform linker. Cargo selects one `rustflags` source rather than merging
them, so every source repeats the same flags apart from the linker. A direct
`cargo build --release` takes the configuration's flags too, because Cargo has
no per-profile `rustflags`; assign `RUSTFLAGS` to leave them (even an empty
value displaces the configuration).

### Make's restatement

An assigned `RUSTFLAGS` replaces the configuration's flags, so each Makefile
recipe that compiles composes the standard's flags (`STANDARD_RUSTFLAGS`) and
the warning policy onto any inherited value (CI's `setup-rust` exports one). A
recipe that assigned only `-D warnings` would pass while quietly using the
platform linker and the single-threaded frontend, which is why
`tests/build_standard_contract.rs` reads what `make -n` prints for every
development target on a Linux and a macOS host. Every Cargo command uses
`$(CARGO)`, so the executable stays injectable; the contract evaluates the
recipes with `CARGO=probe-cargo` to prove it.

### Explicit non-development routes

Three builds are deliberately off the standard, each by assigning `RUSTFLAGS`
without the fast flags:

- Coverage. The `generate-coverage` steps in `ci.yml` and `coverage-main.yml`
  set `RUSTFLAGS: -D warnings`, because a measurement should not depend on the
  fast flags.
- Release. `make release` assigns the caller's `RUSTFLAGS` and nothing else.
  In `release.yml` the `rust-build-release` step passes
  `rustflags: '-D warnings'`. That input is exported as `RUSTFLAGS` before the
  action's toolchain setup, so the exclusion is written down at the step
  instead of resting on the nested `setup-rust` default.
  `tests/workflow_contracts/release_flags_test.py` holds it.
- Whitaker. The Whitaker half of `make lint` runs on its installer-managed
  toolchain, which must not inherit the development flags. Its command assigns
  `RUSTFLAGS` the warning policy alone (`$(RUST_FLAGS)`), never expands the
  caller's value, clears `CARGO_ENCODED_RUSTFLAGS` with `unset ... &&` (Cargo
  reads it in preference to `RUSTFLAGS`; `env -u` would hide the gate from the
  `rust-makefile-baseline` rule), and names neither `-Zthreads=8` nor the
  `mold` flag. The Concordat rule checks its isolation.

Cognitive complexity is not gated by Clippy. Clippy's `cognitive_complexity`
scores code after macro expansion, so it counts branching a macro generated,
and neither `Cargo.toml` nor `clippy.toml` enables it. Whitaker's experimental
`macro_aware_cognitive_complexity` gates it at `max_complexity = 9`,
CodeScene's ceiling. `dylint.toml` opts in with
`[whitaker] experimental = ["macro_aware_cognitive_complexity"]`. Fix a finding
by extracting named helpers, never by raising the threshold.

### Dependencies and the advisory lock

`rustix` (feature `fs`) is a direct dependency for the cross-process advisory
locks: the volume-configuration lock in `src/config_store/lock.rs` and the
claim serialization in `src/recovery/claim/mod.rs` and its lock helpers in
`src/recovery/claim/lock.rs`. An advisory lock must be taken on a `cap_std`
capability handle; `std::fs::File::lock` would escape that handle to a raw
descriptor and bypass the capability-based filesystem policy the Whitaker suite
enforces. `rustix::fs::flock` takes the lock through the handle instead, so the
lock stays inside the same policy as every other read and write.

`rustix::fs::flock` is Unix-only, so each lock is taken through a
`#[cfg(unix)]` function. Windows clones the capability handle, converts the
clone to a `std` handle, and takes the standard library's exclusive lock, which
is `LockFileEx` there; the guard keeps that converted handle alive because
closing it would release the lock, and there is no no-op fallback, because an
unguarded write could race a deletion on that target too. The guard API stays
the same either way. The decision and its rationale are mirrored in
[`docs/mriya-technical-design.md`](mriya-technical-design.md).

### Release identity

The release workflow resolves the Linux package maintainer and the macOS
package identifier once, in the `metadata` job, and passes the results to the
packaging steps. Each value follows the same precedence: the optional
`workflow_call` input (`maintainer` or `macos-identifier`), then the repository
variable (`RELEASE_MAINTAINER` or `RELEASE_MACOS_IDENTIFIER`), then a default.
A tag push has no `inputs` context, so it reads the variable or the default.

The defaults reproduce the values the workflow used before these inputs existed:
`Payton McIntosh <pmcintosh@df12.net>` for the maintainer, and
`net.df12.<bin_name>` for the identifier, which is `net.df12.mriya` here. The
identifier names the macOS installer package, and Installer matches upgrades by
it. Keep it stable across releases: a changed identifier makes Installer treat
the new package as a different product, so an upgrade no longer replaces the
installed version. `tests/workflow_contracts/release_identity_test.py` holds
the wiring and runs the resolver script.

### Installed tooling and the preflight

On Linux the configuration names `mold`, and rustc reaches it through
`cc -fuse-ld=mold`. A build without it fails at link time, deep inside Cargo. So
`build`, `test`, `lint`, `typecheck`, `scaleway-test`, `scaleway-boot-test`,
and `scaleway-janitor` depend on `check-build-tools`, which runs
`scripts/check-build-tools.sh` before any compilation. It checks, and reports
every gap in one pass:

- `mold` is on `PATH` at the version pinned in `tools/mold/VERSION`;
- `cc` links a trivial program with `-fuse-ld=mold` (GCC 12.1 or newer, or
  clang; `clang` itself is not required);
- the toolchain pinned in `rust-toolchain.toml` is installed.

A missing tool stops the route with an installation hint. There is no fallback
to another linker. `release` has no preflight, because it needs none of these
tools. The platform is read once, by `detect_platform`, and a `uname -s` that
cannot answer stops both scripts instead of reading as "not Linux": treating it
that way would skip every linker check and report success, which is the silent
pass the preflight exists to prevent.

`make install-build-tools` provides them: it downloads the pinned `mold`
release, verifies it against `tools/mold/SHA256SUMS`, unpacks it under
`$(BUILD_TOOLS_PREFIX)` (default `~/.local`), and installs the pinned nightly
with the components `rust-toolchain.toml` lists (`rustfmt`, `clippy`, and
`rust-analyzer`). A `mold` already on `PATH` at the pinned version is left
alone. The Makefile puts `$(BUILD_TOOLS_PREFIX)/bin` first on `PATH`, so the
pinned release outranks a distribution one for every recipe; a bare `cargo`
outside Make needs the same directory on `PATH`. These are shell scripts, not
the Python of `docs/scripting-standards.md`, because the preflight must run
before anything else is installed.

Installed tooling need not be active in every job. The coverage build never
links with `mold`, but the suite it runs starts Cargo, so every Linux job that
runs the suite runs `make install-build-tools` in its own step, with no `if:`
and no `continue-on-error`, before the suite. Those jobs get `mold` from
`setup-rust` first, so their install sees the pinned version and returns early.
The `install-build-tools` job in `ci.yml` is the end-to-end counterpart: it
starts with nothing but the runner's own `rustup`, no linker on `PATH` and an
empty prefix, then asserts that the download, checksum check, unpack and
toolchain install happened and that `make check-build-tools` accepts what the
installer produced.

### The contracts

- `tests/build_standard_contract.rs` reads the configuration sources and
  the commands `make -n` prints for each development target on a Linux and a
  macOS host (each keeping the caller's own `RUSTFLAGS`) and for the release
  target, plus the `setup-rust` steps of the workflows. It also evaluates every
  route with `CARGO=probe-cargo`: the preflight must be printed before the
  first Cargo command of each development route and absent from `release`, and
  no command may hard-code `cargo`.
- The same crate runs the preflight and installer scripts in a sandbox `PATH`
  (`build_standard_support/sandbox.rs`) holding exactly the tools a case
  chooses, and runs the real Make routes there with a fake Cargo, to prove that
  a missing `mold` stops every development route before Cargo starts and that a
  complete toolset reaches it. The fake `cc` links only when it receives
  `-fuse-ld=mold`, so one case rewrites a copy of the preflight to drop that
  argument and requires the complete toolset to fail: the probe is proved to
  depend on the flag rather than pass whatever the driver does. A `uname -s`
  that fails is a case of its own, for both scripts.
- `tests/workflow_contracts/suite_lane_install_test.py` derives the Linux jobs
  that run the suite (through the coverage action, `cargo nextest run`, or a
  Make goal that reaches it) and requires the installer, unconditionally,
  before the suite. An empty reading is refused.
- `tests/workflow_contracts/release_flags_test.py` holds the release step's
  explicit `rustflags`.
- `tests/workflow_contracts/release_identity_test.py` holds the release
  maintainer and macOS identifier: both inputs, both metadata outputs and both
  packaging-step inputs. Its rules live in `release_identity_rules.py`, which
  also runs the resolver script against valid and unusable candidates.
- `tests/documented_examples.rs` executes the commands and settings the
  documentation shows. It starts `mriya recover` for the recover example and
  loads the configuration block to assert the `default_volume_id` setting, so a
  guide that drifts from the binary fails the suite rather than misleading a
  reader.

The contract runs `make -n`, so a direct `cargo test` needs GNU make on the
`PATH`; it fails when `make` is missing instead of skipping. The decision is
recorded in [ADR 001](adrs/adr-0001-rust-build-standard.md).

### The development footprint

The Concordat `rust-dev-build-footprint` rule keeps default development builds
small. `Cargo.toml` sets `incremental = false` and `debug = 0` in
`[profile.dev]`, which the test profile inherits, and `.cargo/config.toml` sets
`[unstable] embed-metadata = false`, the native Cargo setting for dated
nightlies from 2026-07-31; read the pin from `rust-toolchain.toml`, because
stable Cargo ignores the table. The trade-off is that a debugger sees no
source-level debug information or line tables in a default development build
and every rebuild recompiles whole crates. To debug, run with
`CARGO_PROFILE_DEV_DEBUG=true`; to rebuild incrementally, set
`CARGO_INCREMENTAL=1`.

### CLI integration-test builds

CLI behavioural tests share `tests/common/test_binary.rs`. It invokes Cargo from
`CARGO_MANIFEST_DIR` with no feature flag, so the executable under test is the
ordinary `mriya` binary rather than a test-only variant, and selects it from
Cargo's `compiler-artifact` JSON. Running from the manifest root preserves the
configured target directory and inherited Cargo settings.

The helper uses `std::process::Command::output()` to drain stdout and stderr
concurrently. A nested build can fill stderr while its caller waits for stdout,
blocking compilation. Build errors retain both streams so compiler diagnostics
remain available when a build fails.

`tests/cli_run.rs` is the regression that keeps the retired `MRIYA_FAKE_*`
controls out of that binary. Each case arms one control, runs the isolated
command, and requires exit status 1 with the control-character diagnostic and
none of the output a fake mode used to print. The isolation clears the child's
environment to a temporary `HOME`, temporary XDG directories, an empty
configuration file named by `MRIYA_CONFIG_PATH`, the dummy Scaleway credentials
and a fresh working directory, so a developer's own `mriya.toml` or `SCW_*`
values cannot change the result. Every isolated invocation appends a
remote-command argument containing a tab, which `validate_command_args` rejects
after the request is built and before `backend.create`; the suite therefore
fails closed instead of provisioning a billable instance. The pre-provisioning
success assertions that used to run through the feature-gated request dump now
live in `src/main_request_tests.rs`, where they parse a real command line and
call the real request builder through `build_backend_and_request_with`,
supplying the documented defaults so the cases read no process environment.

### Test runner policy

`make test` and the CI coverage step run the tests under `cargo-nextest`, and
`.config/nextest.toml` sets the policy (install the runner with
`cargo binstall cargo-nextest`):

- A test is warned after 60 s and terminated after five warning periods
  (300 s); the whole run is bounded at 45 minutes, above the largest per-test
  allowance.
- The `cli_commands`, `cli_parse_failures`, `cli_run`, `cli_run_manifest`,
  `cli_smoke`, `cloud_init_behaviour`, `doc_examples`,
  `instance_overrides_behaviour`, `feature_gate_contract` and `ui` binaries
  start a child Cargo, which contends for the package-cache lock and for build
  parallelism, so they run one at a time in the `nested-cargo-builds` group.
  Each gets twenty warning periods (1,200 s), because a cold build looks like a
  hang and a nested build can wait behind a shared compiler-admission queue
  before it starts. Every suite that includes `tests/common/test_binary.rs` or
  otherwise spawns `cargo` belongs in this list; a missing suite runs under the
  300 s default and times out behind a saturated admission queue.
- The `scaleway_cleanup` binary runs the opt-in live inventory scenarios. It is
  the only target that creates real, billable Scaleway resources, and it is
  gated on `MRIYA_RUN_SCALEWAY_TESTS` (`1`, `true`, or `yes`): an unconfigured
  run skips every scenario without provisioning anything. The binary's tests
  compare project-wide inventory before and after each run, so two at once
  would see each other's resources; the `live-scaleway-cleanup` test group runs
  it one test at a time, and each scenario gets thirty warning periods (1,800
  s) because a healthy cloud-init alone can occupy six minutes and the marker
  and failing-run scenarios each run several provisioning cycles. Under
  `cargo test`, which cannot apply a group, a process-wide mutex in
  `tests/scaleway_cleanup/support.rs` serializes the scenarios instead.
  `make scaleway-test` sets the gate and wraps the run in the janitor sweep.
- Documentation tests are outside nextest's limits: `make test` runs them
  separately with `cargo test --doc`, and the coverage action does the same.

A real `rsync` is a local test prerequisite. The `sync_behaviour` target's
`rsh_transport` module runs the installed `rsync` against an argv-capturing
shell shim to verify the `--rsh` encoding against rsync's parser. The test
fails with installation guidance rather than skipping when the binary is
missing, and both CI workflows install `rsync` when the runner image does not
already provide it.

CodeScene's rules are tuned per path in `.codescene/code-health-rules.json`,
which down-weights structural repetition in test files so it does not mask
production findings. The `tests/**`, `**/tests/**`, `**/tests.rs` and
`**/*_tests.rs` path sets set `Code Duplication`, `Large Assertion Blocks`,
`Large Method` and `String Heavy Function Arguments` to weight 0, while
critical rules such as `Bumpy Road Ahead` keep their default weight everywhere.
Inline test modules inside production files are unaffected. Coverage ownership
and the CodeScene upload are described under
[Coverage ownership](#coverage-ownership).

Property coverage uses `proptest` for 256 generated Cargo message histories of
0–31 records, varying matching fields, distractors, repeated matches, and
missing executable paths. An independent record-oriented oracle selects the
last executable on a matching record and retains an earlier path when a later
match has no executable. A spawn regression also uses a guaranteed-missing
absolute executable and checks for `Spawn(NotFound)`. These generated cases are
sampled coverage, not a formal proof.

### Cranelift

Cranelift is not the development backend. This is an exception to the estate
default, and it needs maintainer approval; until that is recorded here, treat
it as proposed, not granted.

Scope: a dev-profile build with `-Zcodegen-backend=cranelift` on
`nightly-2026-11-06`, the pin at the time of measurement, on 2026-11-07 on
x86-64 Linux with the standard's `-Zthreads=8` and `mold` flags. The pin has
since moved, and nothing has re-measured the backend on the current one, so
read this as a statement about the toolchain named, not about today's pin.
Other platforms are unmeasured. The failure is in unwinding: a panic compiled
by Cranelift does not find its handler, so `catch_unwind`, `resume_unwind`,
`Drop` on unwind, and a panic on a spawned thread fail, and the last aborts the
process with `failed to initiate panic, error 5`. `#[should_panic]` still
passes, because libtest's outermost handler catches the panic, so a probe
limited to it reads as a pass. A dependency-free probe crate shows the same
failures without `mold` and without `-Zthreads=8`, so the backend alone causes
them.

Four tests fail, all through `rstest_bdd::skip!`, which unwinds:
`scenario_provision_and_destroy`, `scenario_reject_unknown_image` and
`scenario_reject_unknown_type` in `tests/scaleway_backend.rs`, and
`scenario_cloud_init_install_jq` in `tests/scaleway_cloud_init.rs`. With the
command below, 369 of the 373 tests nextest ran passed when this was measured,
and the four failures were exactly these. `make test` stops there, so the
doctests run apart (`cargo test --doc --all-features` passed under Cranelift in
the earlier measurement). The tests rely on unwinding, and that reliance stays.

Reproduce it on the pin. Cargo needs `CARGO_UNSTABLE_CODEGEN_BACKEND=true` to
accept the profile setting (without it Cargo stops with
``feature `codegen-backend` is required``), the toolchain needs the
`rustc-codegen-cranelift-preview` component, and `--no-fail-fast` reaches all
four failures, because without it nextest stops at the first failing test
binary:

```bash
CARGO_UNSTABLE_CODEGEN_BACKEND=true \
CARGO_PROFILE_DEV_CODEGEN_BACKEND=cranelift \
make test TEST_FLAGS="--all-targets --all-features --no-fail-fast"
```

The `rstest-bdd` 0.6.0 migration rechecked the exception on 2026-11-08, with
the command above and the same pin: the same four tests fail and the other 403
of 407 pass, so 0.6 changes nothing here. `skip!` still unwinds, and the
unwinding reliance stays. Re-measure on every toolchain bump too, and adopt the
backend when the whole suite passes. Adopting a backend also means checking the
exclusion routes: the backend is a profile setting, which assigning `RUSTFLAGS`
need not deselect, so verify the actual `rustc` invocation of the coverage and
release builds.

## YAML lint

`make lint` runs `make yamllint` and `make actionlint` as prerequisites.
`make yamllint` runs `yamllint --strict` over every tracked `.yml` and `.yaml`
file, reading `.yamllint.yml`, which extends the estate base
`.yamllint-estate.yml` (a verbatim copy of the concordat canon; do not edit
it). The base ignores Helm chart templates (`**/charts/**/templates/`), so a
tracked file there is passed to yamllint but not checked, and a local `ignore`
in `.yamllint.yml` replaces that entry rather than adding to it. Run it from
the repository root, because yamllint resolves `extends` against the current
directory. `make actionlint` checks the GitHub Actions workflows, accepting the
runner labels in `.github/actionlint.yaml`, and runs ShellCheck over their Bash
and `sh` `run:` scripts when it is on `PATH` (it skips PowerShell steps).

Install the tools locally at the versions CI uses:
`uv tool install yamllint==1.38.0`, and the `actionlint` 1.7.12 and
`shellcheck` 0.11.0 release binaries (a package manager's builds can differ and
change what the lint reports). CI installs the same pinned versions with the
`install-yaml-lint` action of `leynos/shared-actions` before it runs
`make lint`. The `YAMLLINT` and `ACTIONLINT` variables name the commands when
they are not on `PATH`.

## BDD testing with rstest-bdd

The behavioural suites use `rstest-bdd` and `rstest-bdd-macros` 0.6.0 with
explicit `#[scenario(path = ..., name = ...)]` functions; `scenarios!` is not
used. The imported upstream guides are
[`rstest-bdd-users-guide.md`](rstest-bdd-users-guide.md),
[`rstest-bdd-v0-6-0-migration-guide.md`](rstest-bdd-v0-6-0-migration-guide.md)
and
[`rstest-bdd-v0-5-0-migration-guide.md`](rstest-bdd-v0-5-0-migration-guide.md).
[`rstest-bdd-doc-provenance.md`](rstest-bdd-doc-provenance.md)
records where they came from and the disposition of every breaking change from
0.3 to 0.6. Do not adopt anything beyond 0.6.0. The imported text also mentions
interfaces that 0.6.0 does not provide (`HarnessResult` and
`RustStepIndexResult`) and material from the separate `rstest-bdd-harness-gpui`
crate, including the stateful GPUI playbook and its "published GPUI 0.2.2
stateful step variants"; Mriya uses no GPUI harness. Guard-based `StepContext`
borrowing (`try_borrow`, `try_borrow_mut`, `FixtureRef`, `FixtureRefMut`, and
concurrent mutable guards for distinct fixtures) does exist in 0.6.0, but Mriya
has no custom step-execution plumbing and does not use it. Relative links in
the imports that name upstream documents are mapped by
[`rstest-bdd-link-compatibility.md`](rstest-bdd-link-compatibility.md).

- **Fallible fixtures need a fallible scenario.** The scenario prelude unwraps
  every `Result<T, E>` fixture with `?` and registers `T`. A scenario that
  declares such a fixture must return `Result<(), E>` (spelled out, because the
  return type is not resolved through aliases), or it does not compile. Steps
  then ask for `T`, not the `Result`. A fixture error fails the scenario before
  any step runs.
- **A fixture that is merely switched off is not an error.** The live
  Scaleway suites need `skip!`, which only runs inside a step. A `Result`
  fixture that returned `Err` when `MRIYA_RUN_SCALEWAY_TESTS` is unset would
  fail the scenario instead. Return an `Option` (as `tests/scaleway_backend.rs`
  does) or the `Gated` wrapper in `tests/scaleway_cloud_init.rs`, and skip in
  the step.
- **Step `Result` values propagate.** A step that returns `Result<T, E>`, or a
  local alias of it, fails the scenario on `Err` and injects `T` from `Ok(T)`.
  `Ok(())` injects nothing. The error type must implement `Display`. A `Result`
  wrapped in another type, such as the `Result<InitContextResult, StepError>`
  the init steps return, is a payload and is injected whole, so a later step
  still sees the inner `Result` and must check it. Use `#[when(..., value)]`
  only to carry a `Result` as a payload on purpose, since it suppresses the
  `Err`.
- **Fixtures are per scenario.** Each scenario builds its fixtures afresh;
  `#[once]` is the only opt-in to sharing and nothing here uses it. Do not rely
  on state surviving into the next scenario.
- **Underscore names.** One leading underscore on an implicit fixture
  parameter is dropped, so `_marker` requests the `marker` fixture. Use
  `#[from(_name)]` for a literal underscore key.
- **Guard propagation.** `tests/step_return_propagation.rs` pins the rules
  above. Its feature file is in `tests/regression_features/`, outside
  `tests/features/`, because its first scenario fails by design and the test is
  `#[should_panic(expected = ...)]` on the step's error text. To prove it still
  bites, break one rule and watch it fail: add `, value` to the `Err` step's
  attribute (the scenario then continues and panics with the "neutralized"
  message, which no longer matches), or to the `Ok(Marker)` step (the marker
  keeps its original value). Restore the step afterwards.

### Data table errors

The imported users' guide's "Debugging data table errors" section ends with an
import-only snippet; upstream omits the example body. Row-specific
`DataTableError` variants carry the row number, and the parse variants also
carry the column; `MissingHeader` and `CacheLockFailure` carry neither. The
enum is `#[non_exhaustive]`, so keep a catch-all arm:

```rust,no_run
use rstest_bdd::datatable::DataTableError;

fn describe(error: &DataTableError) -> String {
    match error {
        DataTableError::UnevenRow {
            row_number,
            expected,
            actual,
        } => format!("row {row_number}: {actual} cells, expected {expected}"),
        DataTableError::CellParse {
            row_number,
            column_index,
            column_label,
            source,
        } => format!("row {row_number}, column {column_index}{column_label}: {source}"),
        other => other.to_string(),
    }
}
```
