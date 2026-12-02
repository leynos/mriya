# ortho_config v0.12.0 migration notes

The imported guides are the v0.12.0 release's own documents. This document
records their provenance, the dependency and compiler state before and after
the migration, which migration-guide items apply to Mriya, and the validation
evidence. It is the companion to
[the imported migration guide](ortho-config-v0-12-0-migration-guide.md) and
[the imported users' guide](ortho-config-users-guide.md). Earlier imported
guides and notes remain as historical records.

## Imported documentation provenance

Both files were fetched from the immutable commit that the annotated `v0.12.0`
tag peels to, not from `main`, `HEAD`, or a "latest" URL.

| Field               | Value                                           |
| ------------------- | ----------------------------------------------- |
| Upstream repository | `https://github.com/leynos/ortho-config`        |
| Tag                 | `v0.12.0`                                       |
| Tag object          | `33317381aeab22b4639aa1733658b1c23e2baa2a`      |
| Peeled commit       | `00d273c3bf3fa0b8009195c67be354df907c4a41`      |
| Tag type            | annotated tag (`git cat-file -t` reports `tag`) |

| Source path                       | Destination path                               | Bytes  | SHA-256                                                            |
| --------------------------------- | ---------------------------------------------- | ------ | ------------------------------------------------------------------ |
| `docs/users-guide.md`             | `docs/ortho-config-users-guide.md`             | 145880 | `cf9bfb6f8d1b51a6153cca43d1c3b11d1ce9078a62e1163e7d889772bd5e7eaf` |
| `docs/v0-12-0-migration-guide.md` | `docs/ortho-config-v0-12-0-migration-guide.md` | 20688  | `1df1d8a62835f0208af65ea88121fb4c6a8a2c174bfe1e8a679077a9d77447e1` |

The imported text is byte-for-byte identical to the upstream files. The
destination names differ from the source names so the repository can keep more
than one imported guide without collisions. The previous
`docs/ortho-config-users-guide.md` was replaced by the v0.12.0 copy. The
v0.10.0 migration guide and its local notes are retained as historical records.

Navigable editions are published at `docs/v0-12-0-migration-guide.md` and
`docs/ortho-config-users-guide-navigable.md`. They rewrite only the upstream
relative links to local files or the imported commit, so local navigation
works; the byte-identical snapshots above remain the provenance records.

Verification:

```console
$ sha256sum docs/ortho-config-users-guide.md docs/ortho-config-v0-12-0-migration-guide.md
cf9bfb6f8d1b51a6153cca43d1c3b11d1ce9078a62e1163e7d889772bd5e7eaf  docs/ortho-config-users-guide.md
1df1d8a62835f0208af65ea88121fb4c6a8a2c174bfe1e8a679077a9d77447e1  docs/ortho-config-v0-12-0-migration-guide.md
```

The tag resolution was checked directly against the upstream repository:

```console
$ git ls-remote git@github.com:leynos/ortho-config.git 'refs/tags/v0.12.0*'
33317381aeab22b4639aa1733658b1c23e2baa2a	refs/tags/v0.12.0
00d273c3bf3fa0b8009195c67be354df907c4a41	refs/tags/v0.12.0^{}
```

## Relative-link mapping

The imported prose is unedited, so its relative links still name upstream
paths. This table maps each one to the local destination where an equivalent
file exists, or to the upstream location at the imported commit.

| Link in imported text                                                  | Resolves to                                                                                                                                                      |
| ---------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `../CHANGELOG.md`                                                      | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/CHANGELOG.md`                                                              |
| `../README.md#install-the-documentation-generator`                     | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/README.md#install-the-documentation-generator`                             |
| `../examples/hello_world/`                                             | `https://github.com/leynos/ortho-config/tree/00d273c3bf3fa0b8009195c67be354df907c4a41/examples/hello_world`                                                      |
| `../ortho_l10n/README.md`                                              | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/ortho_l10n/README.md`                                                      |
| `adrs/adr-0004-cargo-external-subcommand-entry-point.md`               | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/docs/adrs/adr-0004-cargo-external-subcommand-entry-point.md`               |
| `adrs/adr-0029-windows-path-shapes-in-injected-working-directories.md` | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/docs/adrs/adr-0029-windows-path-shapes-in-injected-working-directories.md` |
| `cargo-orthohelp-api-guide.md`                                         | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/docs/cargo-orthohelp-api-guide.md`                                         |
| `cargo-orthohelp-design.md`                                            | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/docs/cargo-orthohelp-design.md`                                            |
| `developers-guide.md#development-build-standard`                       | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/docs/developers-guide.md#development-build-standard`                       |
| `developers-guide.md#the-manual-requirement-schema-contract`           | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/docs/developers-guide.md#the-manual-requirement-schema-contract`           |
| `v0-12-0-migration-guide.md` (from the users' guide)                   | Local: `docs/v0-12-0-migration-guide.md` (navigable edition; snapshot `docs/ortho-config-v0-12-0-migration-guide.md`)                                            |
| `v0-10-0-migration-guide.md`                                           | Local: `docs/ortho-config-v0-10-0-migration-guide.md`                                                                                                            |
| `v0-11-0-migration-guide.md`                                           | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/docs/v0-11-0-migration-guide.md`                                           |
| `v0-9-0-migration-guide.md`                                            | `https://github.com/leynos/ortho-config/blob/00d273c3bf3fa0b8009195c67be354df907c4a41/docs/v0-9-0-migration-guide.md`                                            |
| `users-guide.md#...` (from the migration guide)                        | Local: `docs/ortho-config-users-guide-navigable.md#...` (navigable edition; snapshot `docs/ortho-config-users-guide.md`)                                         |

### Reader navigation

The snapshots keep their upstream relative links, so following one from inside
this repository can open the wrong local file. Use the navigable editions for
local reading; the snapshots are the provenance records:

- [ortho_config v0.12.0 users' guide](ortho-config-users-guide-navigable.md)
  (navigable edition)
- [ortho_config v0.12.0 users' guide snapshot](ortho-config-users-guide.md)
- [ortho_config v0.12.0 migration guide](v0-12-0-migration-guide.md)
  (navigable edition)
- [ortho_config v0.12.0 migration guide snapshot](ortho-config-v0-12-0-migration-guide.md)

## Dependency state

The immediate predecessor is PR #251, which migrated v0.10.0 to v0.11.0 in the
manifest and lockfile with no source changes. This migration starts from that
resolved graph.

| Manifest or lockfile  | Before this migration                                                    | After this migration                                                  |
| --------------------- | ------------------------------------------------------------------------ | --------------------------------------------------------------------- |
| `Cargo.toml` declared | `ortho_config = { version = "0.11.0", features = ["yaml", "json5"] }`    | `ortho_config = { version = "0.12.0", features = ["yaml", "json5"] }` |
| `Cargo.lock` resolved | `ortho_config` 0.11.0, `ortho_config_macros` 0.11.0, `ortho_l10n` 0.11.0 | `ortho_config` 0.12.0 and its same-version siblings                   |
| `Cargo.toml` compiler | `rust-version = "1.89.0"`                                                | Unchanged: 0.12.0 still declares Rust 1.89.0                          |
| `rust-toolchain.toml` | `nightly-2026-12-01`                                                     | Unchanged                                                             |

`cargo tree -i ortho_config` shows `mriya` as the only dependent. The YAML and
JSON5 features and the default features remain enabled;
`default-features = false` is not used, because `ortho_config` does not build
that way.

The crates.io metadata for the published 0.12.0 release reports checksum
`9bcc5c13540e5fb4a505900a4ec100ab90bab22e014ddf9430ac62770124c434` and
`rust_version = "1.89.0"`, matching the resolved lockfile entry. Its declared
features are `default = ["serde_json", "toml"]`, `json5`, `metrics`,
`serde_json`, `toml`, and `yaml`, so the repository's `yaml` and `json5`
selection is supported by the published package.

## Applicability matrix

| Migration-guide item                      | Status                 | Evidence or reason                                                                                                                                                                              |
| ----------------------------------------- | ---------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1. Update dependency versions             | Applicable, done       | `Cargo.toml` and `Cargo.lock` resolve 0.12.0 for all three crates.                                                                                                                              |
| 2. Check nested environment keys          | Not applicable         | Every configuration struct has flat fields; Mriya declares no nested objects, CSV leaves, or vector fields.                                                                                     |
| 3. Review CLI and key precedence          | Applicable, verified   | `tests/config_sources.rs` keeps the default, file, environment, and command-line tiers and the explicit-default case.                                                                           |
| 4. Handle missing required values         | Applicable, adapted    | `tests/config_required_values.rs` asserts the ordered report for `secret_key` and `default_project_id`, and the guide now distinguishes absent from blank.                                      |
| 5. Update subcommand bounds               | Not applicable         | Mriya uses no typed subcommand loader, `SubcmdConfigMerge`, or generic wrapper around one.                                                                                                      |
| 6. Check explicit configuration selectors | Applicable, adapted    | `tests/config_selector_contract.rs` proves a missing non-empty `MRIYA_CONFIG_PATH` fails even when a valid project file exists; unset and empty selectors still discover.                       |
| 7. Review Windows path shapes             | Reviewed, not executed | Production discovery uses the process source, so drive-less rooted values keep their meaning. A drive-relative selector now fails closed. Windows paths cannot be exercised on this Linux host. |
| 8. Check very deep `extends` chains       | Applicable, bounded    | The existing child/parent test loads a shallow chain; `extends_chain_over_the_limit_is_reported` pins the 64-file limit.                                                                        |
| 9. Correct nested `cli(...)` keys         | Not applicable         | No configuration attribute uses a nested `cli(...)` group or a spelling opt-out.                                                                                                                |
| 10. Update metadata construction          | Not applicable         | The repository references no `DocMetadata`, `AgentContext`, `ProfilesDeclaration`, or `ProfileFieldExposure` literal.                                                                           |
| 11. Update roff helper calls              | Not applicable         | The repository does not call `cargo_orthohelp::roff`.                                                                                                                                           |
| 12. Review generated documentation        | Not applicable         | `build.rs` renders a man page with `clap_mangen` from the handwritten parser; it does not ship agent context or `cargo-orthohelp` output.                                                       |
| 13. Adopt new capabilities                | Not adopted            | Per-field environment parsers, structured-output metadata, profile redaction, skill-manifest validation, and the Cargo template are outside this migration.                                     |
| 14. Fluent Unicode isolation              | Not applicable         | The repository has no Fluent catalogues or localizer configuration.                                                                                                                             |

## Behavioural decisions

### Explicit selectors fail closed

`MRIYA_CONFIG_PATH` is an explicit configuration selector. In v0.12.0 a
non-empty selector must load: a missing, unreadable, malformed, or
disabled-format file is an error even when automatic discovery could load a
project file. Mriya adopts that rule unchanged. `ConfigStore` composes the
first discovery layer, takes that layer's path as the write target, and refuses
when a required selector error is present, so `mriya init` can no longer write
a file that `mriya run` would not read.

An unset or empty selector selects nothing and still allows automatic
discovery. Tests cover both outcomes. When no layer loads but an automatic
candidate recorded an error, the store refuses rather than treating that error
as absence and overwriting the failed file; the regression case makes a project
`mriya.toml` extend a missing parent and asserts its bytes are unchanged.

Two tests had used a missing `MRIYA_CONFIG_PATH` only to suppress project
discovery: `tests/config_sources.rs` and
`src/sync/tests/config.rs::volume_mount_path_uses_default_when_unset`. Under
v0.12.0 that spelling is a required failure. Both now set the selector to an
empty value and rely on their injected, empty working directory, which keeps
discovery hermetic without making the selector required.

`ConfigStore` takes the target from the same composed discovery layer that
validated the selector, so a later candidate query cannot redirect a write if
the selected file disappears. It refuses a selected path that cannot be
represented as UTF-8 with `ConfigStoreError::NonUtf8Path`, because the
`cap-std` UTF-8 handle cannot edit that file and a lossy alias could name a
different one. `tests/config_store_paths.rs` covers the broken automatic
candidate, the non-UTF-8 refusal, and the unchanged UTF-8 write path.

### Missing required values

`ScalewayConfig` declares `secret_key` and `default_project_id` as required
strings. In v0.12.0 the derived loader reports both absent paths in declaration
order, with the environment variable and file-key routes, before Mriya's own
blank-value validation runs. Mriya's validation remains responsible for a
present but blank value and keeps its existing message.

The report carries key paths and routes, never configuration values. A test
supplies a canary secret and asserts it does not appear in the report.

The report's command-line section describes the flags the derived loader
accepts. Mriya's binary calls `load_without_cli_args`, so its real command
surface is the handwritten `run`/`init` parser. The binary-facing loaders
remove the command-line routes before rendering the report, so an operator is
shown only the environment and configuration-file routes that work. Library
callers of `load_from_sources` still receive the full report, including the
derived flags, because that entry point parses them.

### Unchanged contracts

The `SCW_`, `MRIYA_SYNC_`, and `MRIYA_INIT_` prefixes, the discovery file
names, root-level TOML keys, the handwritten `run`/`init` parser, the `--`
boundary, exit statuses, and the stdout/stderr split are unchanged. The man
page still comes from `clap_mangen`.

## Compiler floor and toolchain

`Cargo.toml` declares `rust-version = "1.89.0"`. All three `ortho_*` crates in
0.12.0 declare the same floor. The application, its library, and its build
script are checked against that compiler with:

```console
$ RUSTFLAGS="" cargo +1.89.0 check --lib --bins
    Finished `dev` profile [unoptimized] target(s) in 19m 48s
```

The full test suite keeps its higher floor: the exact-pinned
`typos-cli = "=1.52.2"` dev-dependency requires Rust 1.95. The development
build standard keeps the nightly in `rust-toolchain.toml`. Neither pin changed
in this migration.

## Test inventory

The baseline is the successful CI run for PR #304 (`46680840334`) at the base
toolchain, independently confirmed by the main coverage run `46654049399`:

```console
Starting 1149 tests across 31 binaries
Summary [  50.401s] 1149 tests run: 1149 passed, 0 skipped
```

The migrated inventory is 1168 tests across 35 binaries, with no skips:

```console
Starting 1168 tests across 35 binaries
Summary [ 274.837s] 1168 tests run: 1168 passed (2 slow), 0 skipped
```

The main crate's doctests report `60 passed; 0 failed; 57 ignored`; the
`mriya-test-macros` crate has no doctests. The ignored doctests are existing
examples marked `ignore`, not tests skipped by this migration.

The net difference is nineteen tests and four binaries:

- `tests/config_required_values.rs` adds five tests for the ordered and typed
  `MissingRequiredValues` report, secret non-disclosure, a two-key defaults
  load across all three types, and a defaulted-field override.
- `tests/config_selector_contract.rs` adds five tests for the fail-closed
  selector, an empty selector, relative-selector anchoring, and the `extends`
  depth limit.
- `tests/config_store_paths.rs` adds three tests for UTF-8 target identity, the
  explicit refusal of a non-UTF-8 selected path, and refusal of a broken
  automatic candidate whose bytes must remain unchanged.
- `tests/config_discovery.rs` drops the two v0.11 tests that asserted a
  missing selector falls back, and replaces the store/loader agreement case for
  an absent selector with the fail-closed version (net minus two).
- `src/config_diagnostics.rs` adds two unit tests for filtering command-line
  routes, and `tests/config_missing_report.rs` adds one binary regression for
  the missing-credential report.
- `src/config_store/selection_tests.rs` adds four unit tests for the required,
  optional-only, vanished-file, and non-lossy selection branches.
- `tests/cli_run.rs` adds one binary regression for a missing required
  selector.

No test was removed to make the migration pass; the two removed cases asserted
behaviour that v0.12.0 deliberately changes.

## Residual transitive versions

The final lockfile contains exactly one `ortho_config` (0.12.0), one
`ortho_config_macros` (0.12.0), and one `ortho_l10n` (0.12.0). Their recorded
checksums are
`9bcc5c13540e5fb4a505900a4ec100ab90bab22e014ddf9430ac62770124c434`,
`b5e0862ada610b73db490b8b5cc76ae8cd6b33527a0b174a723c679c736f0b80`, and
`703022936d14171abe703734016f052b9401f32f4b5a1b89baf468b8e49c2860`. No residual
older version resolves anywhere in the graph, so there is no owning dependency
chain to record.
