# Make the Scaleway boot volume type and size explicit

This ExecPlan is a living document. The sections `Progress`,
`Surprises & Discoveries`, `Decision Log`, and `Outcomes & Retrospective` must
be kept up to date as work proceeds.

This document must be maintained in accordance with `AGENTS.md` and the
ExecPlan rules in the `execplans` skill.

## Purpose / Big Picture

Mriya resolves a Scaleway image label to an image UUID and then creates a
server without saying anything about the boot volume. Scaleway fills the gap
with a default that depends on how the image was named, on whether the instance
type offers local storage, and on the marketplace image's own type. A run that
names a CPU/RAM shape therefore does not fully specify what it buys, nor how
much workspace the remote command gets.

After this change a profile can state the boot volume type and capacity
explicitly, Mriya validates that combination against the zone's product
catalogue and the chosen image *before* a run creates anything billable — and
before `mriya init` creates the cache, though `create` re-reads the catalogue
and image afterwards — sends the resolved plan as an explicit `volumes["0"]`
entry, reads the actual root volume back, records it on the handle, and prints
the boot and cache allocations on separate lines. When a profile omits the
settings, Mriya picks a documented deterministic default and says on stderr
that it did so.

Observable success:

- `SCW_BOOT_VOLUME_TYPE=l_ssd` plus `SCW_BOOT_VOLUME_SIZE_GB=20` sends
  `"volumes": {"0": {"boot": true, "size": 20000000000, "volume_type": "l_ssd"}}`
  in the create POST.
- A request whose size is below the instance type's minimum, above its
  maximum, below the image's own root size, or in a storage type the type or
  image cannot back, fails before the POST with an error naming the rule.
- With both settings unset, stderr says which default was chosen and why.
- `mriya run` prints one `boot volume:` line and one `cache volume:` line.

## Constraints

- Boot storage is separate from the retained cache volume
  (`default_volume_id` / `InstanceRequest::volume_id`). A field, a variable or
  a report line must never stand in for both.
- Every size is a decimal gigabyte (10^9 bytes) on the configuration and
  provider path. The cache volume's existing binary GiB conversion stays as it
  is. Provider payloads and reports state their units.
- Provider HTTP contracts live in `src/scaleway/`; orchestrators depend on the
  `Backend` port. `src/boot_volume/` holds the provider-neutral domain model
  and must not import Scaleway types.
- No single code file may exceed 400 lines.
- All comments and documentation use en-GB-oxendict spelling.
- Lints are not silenced except as a last resort, with a written reason.

## Tolerances (Exception Triggers)

- If the change exceeds 3,500 net lines of code across production and test
  sources, stop and reassess decomposition. ExecPlan files do not count.
- If a provider contract cannot be verified from Scaleway's published OpenAPI
  schema or documentation, stop and record the uncertainty rather than guessing.
- If a gate fails twice for the same root cause, stop and record the diagnosis
  before changing the design.

## Risks

- The `volumes["0"]` template for an `sbs_volume` boot disk created from an
  image may require `base_snapshot` rather than being derivable from `image`.
  The documented "Create a volume from a snapshot of an image" row leaves both
  `name` and `base_snapshot` optional, so the plan sends only `volume_type`,
  `size` and `boot`, and the live check is what proves it.
- Reading an SBS root volume's size needs the Block Storage API; the Instances
  API reports the size and type of an attached SBS volume inconsistently. The
  plan reads local size from the server entry and SBS size from
  `GET /block/v1/zones/{zone}/volumes/{id}`, and treats a failure there as a
  post-POST failure that destroys the server.
- The `sbs_snapshot`/`sbs_volume`/`unified` image-root vocabulary is only
  partly documented. Anything unrecognized is refused by name rather than
  guessed at.
- Attachment PATCHes for cache volumes must carry `volume_type: "sbs_volume"`
  only for SBS volumes; sending it for a local volume would be wrong.

## Conformance basis

Upstream: GitHub issue `leynos/mriya#155`, "Make Scaleway boot-volume type and
size explicit", including its Coding Plan (26 November 2026). Related: `#153`
(SBS cache volumes) and `#154` (ownership-aware boot-volume cleanup).

Governing contracts, reviewed 26 November 2026:

- Scaleway Instances API v1 schema,
  <https://www.scaleway.com/en/developers/api/instance/v1/schema.yml>:
  `POST /instance/v1/zones/{zone}/servers` with a `volumes` object of
  `VolumeServerTemplate`; `GET /instance/v1/zones/{zone}/products/servers`
  returning `ServerType` with `volumes_constraint.min_size`,
  `volumes_constraint.max_size`, and `per_volume_constraint.l_ssd`; the
  `Volume.VolumeType` enum
  `l_ssd | b_ssd | unified | scratch | sbs_volume | sbs_snapshot`.
- Scaleway Instances API "Creating an Instance: the volumes object":
  an image *label* defaults to an `sbs_volume` the size of the OS; a
  marketplace image *ID* on a type with local storage defaults to an `l_ssd` at
  the instance's maximum local capacity.
- Scaleway Block Storage API v1 schema,
  <https://www.scaleway.com/en/developers/api/block/v1/schema.yml>:
  `GET /block/v1/zones/{zone}/volumes/{volume_id}` returning an unwrapped
  `Volume` with `size` in bytes and `type`.

Trace chain: `#155-AC-config` -> `EP-M1` -> config and builder tests;
`#155-AC-validate` -> `EP-M2` -> resolver rule table; `#155-AC-request` ->
`EP-M3` -> create payload loopback tests; `#155-AC-record` -> `EP-M3` ->
root-capture tests; `#155-AC-docs` -> `EP-M5` -> users guide and design doc;
`#155-AC-live` -> `EP-M5` -> `make scaleway-boot-test`.

## Verification plan

Invariants:

1. No create POST is sent unless the resolved plan satisfies the instance
   type's size bounds, the image's root size, the storage type's availability
   on that instance type, and 512-byte size alignment.
2. A request that names a boot type and size is never silently replaced by a
   default; a default is used only where the corresponding setting is unset,
   and each defaulted setting is recorded on the plan.
3. The `volumes["0"]` entry carries exactly the plan's type and size, with
   `boot: true`, and never carries a cache volume ID.
4. A captured root volume that disagrees with the plan in type or size fails
   the create, and the created server is destroyed best-effort first.

Lemmas:

- `parse_volume_type` and `provider_id` in the Scaleway adapter round-trip
  every supported provider identifier and reject unknown ones; the domain enum
  carries neutral variants and no provider parser.
- Decimal-GB conversion is exact and overflow-checked for every `u32` input.

Axioms (external interfaces, taken as given): the published OpenAPI schemas
above; that `products/servers` lists every type the zone will accept; that a
server created with `stopped: true` reports its root volume in the create
response.

Verification methods:

- Parameterized `rstest` tables for the resolver rules, the conversion
  boundaries, and the type parse/display round trip, because these are finite
  partitions with named cases.
- Loopback HTTP stubs for the create payload, the SBS root read, and the
  attachment PATCH, because the contract is the exact request body.
- BDD scenarios for the orchestration orderings (init preflight before cache
  allocation).
- An opt-in live check that compares request and actual, and fails rather than
  skips when enabled.

Non-vacuity: each resolver rule table includes at least one row that must be
accepted and one that must be refused for that rule's own reason, so a rule
that never fires, or fires always, fails a row. The live check asserts a
non-empty case list when enabled.

## Context and orientation

`src/backend.rs` owns `InstanceRequest` and `InstanceHandle`, the provider
neutral request and result types. `src/config.rs` maps `ScalewayConfig` to an
`InstanceRequest` in `as_request_with_env`. `src/scaleway/mod.rs` implements
`Backend`; its `create` resolves an image (`lifecycle/image.rs`), posts a server
(`lifecycle/create.rs`), attaches a cache volume
(`lifecycle/volume_attach.rs`), and powers the server on. `src/init/mod.rs`
orchestrates cache-volume creation. `src/run/mod.rs` orchestrates a remote run.
`src/test_backdoors.rs` (test-only) renders `dump-request` output.

## Milestones

### EP-M1: boot-storage domain model and configuration

Create `src/boot_volume/` with `BootVolumeType`, `BootVolumeRequest`,
`BootVolumePlan` and `BootVolumeSource`, `RootVolume`, and
`BootVolumeAllocation`. Carry optional profile settings through
`ScalewayConfig` into `InstanceRequest`, and record the allocation on
`InstanceHandle`. End state: the settings parse, validate, and appear on the
request; `dump-request` prints them.

### EP-M2: preflight and deterministic plan resolution

Add a paginated zone `products/servers` lookup, return the image root type and
size from the resolver, and implement the pure resolver. Add
`Backend::preflight` and use the same resolution in `create`.

### EP-M3: explicit create payload, root capture, and post-POST cleanup

Send `volumes["0"]`, read the actual root (local from the server, SBS from the
Block API), verify it against the plan, record it on the handle, and destroy
the server best-effort when a post-POST step fails.

### EP-M4: init preflight and allocation reporting

Preflight in `InitOrchestrator` before cache allocation, and add optional
reporters to both orchestrators, wired to stderr in `src/main.rs`.

### EP-M5: documentation and the opt-in live check

Update `docs/users-guide.md` and `docs/mriya-technical-design.md`, add
`tests/scaleway_boot_volume.rs` and the `make scaleway-boot-test` target.

## Progress

- [x] Read the repository, the Scaleway OpenAPI schemas, and the issue.
- [x] EP-M1: domain model and configuration. `src/boot_volume/` holds
  `BootVolumeType`, `BootVolumeRequest`, `BootVolumePlan`,
  `CompatibilityDefault`, `ImageStorage`, `RootVolume`, and
  `BootVolumeAllocation`. `ScalewayConfig` carries `boot_volume_type` and
  `boot_volume_size_gb`, `InstanceRequest` carries `boot_volume`,
  `InstanceHandle` carries the optional allocation, and `dump-request` prints
  both settings. Committed as `779819c`.
- [x] EP-M2: preflight and resolver. `products.rs` reads the paginated zone
  catalogue; `boot_plan.rs` is the pure resolver with the documented rule order;
  `Backend::preflight` is required and Scaleway implements it; image selection
  filters by architecture, availability, then storage compatibility, and
  reports the observed root types when nothing matches. Committed as `779819c`.
- [x] EP-M3: create payload, root capture, cleanup. `volumes["0"]` carries the
  plan; the create response uses a local minimal model because the SDK type
  drops the `boot` flag; SBS root size is read from the Block Storage API; a
  mismatch fails the create; a post-POST failure destroys the server
  best-effort. Attach and detach label an SBS root. Committed as `64c132a`.
- [x] EP-M4: init preflight and reporting. Init calls `preflight` before
  `create_volume`; both orchestrators accept an optional reporter; the binary
  wires a stderr reporter. Committed as `64c132a`.
- [x] EP-M5: documentation and live check. Users guide, technical design, the
  opt-in `tests/scaleway_boot_volume.rs`, and the `scaleway-boot-test` target.
- [x] Keep every touched code file under the 400-line budget by splitting the
  domain model, the capture follow-up, the run error, and the larger test
  modules. Committed as `3825bb4` and `406fcef`.
- [x] Keep Whitaker's macro-aware cognitive complexity at or below 9 by
  extracting `report_created` in the run orchestrator and splitting the live
  check's case execution. Committed as `3fcb528`.
- [x] Decode only the requested catalogue entry, so one unfamiliar sibling
  entry cannot fail a valid lookup. Committed as `433f5fd`.
- [x] Commit gates and CodeRabbit review, then push and open the draft PR.
  Four CodeRabbit rounds ran with the deterministic gates green before each;
  the material findings are fixed and the two declined suggestions have reasons
  in the Decision Log. CodeScene's new-code gate, CI, and the release dry run
  pass. Draft PR: <https://github.com/leynos/mriya/pull/281>.

## Surprises & Discoveries

- Observation: `clippy::result_large_err` is denied, and the new error variants
  pushed `ScalewayBackendError` past the 128-byte threshold, which then made
  `CliError` too large through `RunError`/`InitError`. Evidence: the first full
  lint run reported "the `Err`-variant returned from this function is very
  large" at `src/cli_args.rs` and `src/test_backdoors.rs`. Consequence:
  `ImageStorageIncompatible` and `BootVolumeMismatch` carry boxed payloads, and
  `ScalewayBackendError` is back to 80 bytes.
- Observation: the SDK's `ScalewayInstance` requires a non-optional `size` on
  every volume entry, but the provider reports `"size": null` for an attached
  Block Storage volume. Evidence: `scaleway-rs-0.1.9/src/data/image.rs` declares
  `size: u64` on `ScalewayImageExtraVolume`, while the Instances API schema
  types the same field as nullable. Consequence: creation, the single-instance
  read, and the readiness list all decode through the local minimal model. The
  SBS fixture keeps `size: null` so the regression is caught locally.
- Observation: the repository's pinned en-GB-oxendict dictionary uses Oxford
  `-ize` and `-able` forms, and two British-looking variants I first wrote were
  corrected to `unrecognized` and `unparsable`. Evidence: `make spelling`
  reported both as corrections. Consequence: prose uses the Oxford forms
  throughout.

- Observation: this branch is based on `200563a`, which predates the `#153`
  Block Storage migration. The cache volume here is still created through the
  Instances API with `b_ssd`, and the SBS migration lands separately. Evidence:
  `git merge-base HEAD main` is `4a3ceda`; `git branch --contains` shows
  `5c2a8c2` only on the `#153` branch. Consequence: this work uses the
  Instances volume API as it exists on this base and does not depend on
  `#153`'s new module layout. Where a boot-storage decision overlaps `#153`
  (SBS volume types), the identifier chosen here is the one both branches must
  agree on: `sbs_volume`.

## Decision Log

- Decision: hold the provider-neutral domain model in `src/boot_volume/`
  rather than in `src/scaleway/`. Rationale: the `Backend` port must be able to
  name a boot plan without importing Scaleway types, and a future backend
  should reuse it.
- Decision: replace the SDK's `ScalewayInstance` with a local minimal model for
  the create response, the single-instance read, and the list readiness polling
  uses. Rationale: the SDK type drops the `boot` flag that identifies the root
  volume, and it requires a non-optional `size` on every volume entry while the
  provider reports `null` for an attached Block Storage volume. Both make it
  unusable for a boot-volume feature. One model serves all three reads so they
  cannot disagree.
- Decision: on a power-on failure after the cache volume is attached, detach
  the cache before destroying the server, and leave the server running if the
  detach fails. Rationale: deleting a server through the API deletes attached
  volumes, so destroying with a cache attached would destroy the user's cache.
  The plan says to destroy best-effort and not to delete volumes; this keeps
  that intent. The trade-off — a billing server left behind, named in the error
  — is the safer one, and ownership-aware cleanup remains #154's scope.
- Decision: `clean_up_after_failed_create` returns the original error unchanged
  when the delete succeeds, and wraps it in `CreateCleanupFailed` only when the
  delete also failed, preserving the original as the source. Rationale: matches
  `src/run/mod.rs`'s `destroy_with_note`, so callers can still classify the
  failure in the common case.
- Decision: stop catalogue pagination when a page adds no key an earlier page
  had not already shown. Rationale: the catalogue is a map rather than a list,
  so counting pages alone cannot detect the end; an endpoint that ignored the
  page parameter would otherwise loop forever.
- Decision: keep catalogue entries undecoded and decode only the requested
  type. Rationale: the page describes every type in the zone, including shapes
  this backend does not model, so decoding all of them would let one unfamiliar
  entry fail a perfectly ordinary lookup. A decoding failure is reported
  against the requested type by name, which distinguishes a changed payload
  from an absent type.
- Decision: drop images whose root type this backend does not model, even when
  the profile named no storage type. Rationale: such an image cannot back any
  plan, so selecting it and failing would lose to an older usable image.
- Decision: record on `CreateFailure` whether the server must be kept, and have
  `clean_up_after_failed_create` honour it. Rationale: the power-on path
  already refuses to delete a server whose cache attachment could not be
  undone, and a cleanup that ignored that decision would delete the cache
  anyway.
- Decision: treat a catalogue `l_ssd` range with no positive capacity as absent
  local storage. Rationale: selecting it by default would fail a request that
  could have fallen back to Block Storage.
- Decision: refuse an empty size range as a typed error rather than clamping
  into it. Rationale: `clamp` panics on an inverted range, and a catalogue
  entry can produce one; an explicit size already fails cleanly, so the default
  path now matches.
- Decision: remove the unused public `align_up_to_size_increment` helper rather
  than make it overflow-aware. Rationale: nothing outside tests called it, and
  the resolver enforces alignment itself, so the smallest public surface is the
  honest fix.
- Decision: keep `size_bytes: u64` rather than introduce byte-size and
  volume-identifier newtypes. Rationale: the field names already carry the
  unit, the plan fixed these shapes, and a newtype migration would ripple
  through the provider payloads. Recorded as a possible follow-up rather than
  done here.
- Decision: do not add user-guide `tested-example` markers in this change.
  Rationale: the style guide's loader does not exist in this repository yet, so
  marking six new fences would not make them exercised and would diverge from
  every existing example; it is a repository-wide follow-up.
- Decision: keep classification of a failed cache attach on the HTTP status
  alone, rather than confirming with a read-back. Rationale: a 4xx is a
  definitive rejection, while a read-back cannot prove a timed-out request will
  not commit afterwards; two review rounds proposed opposite rules, and the
  status rule is the one that cannot destroy data. A non-4xx keeps the server
  and names it.
- Decision: keep the delete-without-stop cleanup for a failed create.
  Rationale: the create request sends `stopped: true`, every cleanup path runs
  before a successful power-on, and the provider's delete endpoint accepts a
  running server; a stop-then-wait would add a failure mode without improving
  the guarantee.
- Decision: keep the `"0"` fallback in root selection. Rationale: the provider
  may omit the boot flag, and `CreatedVolume`'s boolean default cannot tell an
  omitted flag from an explicit `false`, so tightening only the live check
  would reject a valid response shape.
- Decision: boot-volume configuration diagnostics name only the working
  `SCW_*` variables, while the remaining configuration errors keep their
  existing `[scaleway]` mention. Rationale: the boot fields are new, so their
  guidance can be correct from the start; changing every other message is issue
  #195's scope, and the field docs record the gap.
- Decision: apply the general `volumes_constraint` to local roots by
  intersecting it with the per-volume `l_ssd` range, and bound Block Storage
  roots by the provider-wide 5 GB–15 TB range alone. Rationale: Scaleway's
  first-party CLI sums only `l_ssd` volumes against `volumes_constraint` and
  treats SBS independently, so applying the general range to SBS would refuse
  disks that client would otherwise send, while omitting it from local roots
  would accept a local disk above the type's total-local maximum. The published
  API schema calls this the server type's volume range without spelling out the
  SBS case; the CLI is the first-party evidence, and that uncertainty is
  recorded here.
- Decision: page the image list to its empty end marker instead of selecting
  from one SDK response. Rationale: the Instances API paginates, so a
  compatible image on a later page could otherwise be missed and preflight
  would refuse a valid request. The pinned SDK exposes `page`/`per_page` but
  not a total, so an empty page is the end marker; one extra request per source
  is the cost.
- Decision: the opt-in live check reads configuration with
  `load_without_cli_args`. Rationale: `cargo test` passes the harness's own
  arguments (`--test-threads=1`), which the configuration parser does not
  define; parsing process arguments would fail the check before provisioning.
- Reassessment: at `4038db0`, the change measures 5,253 net lines of code
  across `src/` and `tests/` (comments and blank lines excluded), above the
  3,500 trigger. The policy/domain, create path, reporting, and live check are
  separable in principle, but the issue's acceptance criteria and the create
  path require the domain and preflight in one change; an intermediate branch
  could not create a boot disk. The decomposition is therefore applied at file
  level (`boot_volume/{offer,refusal,resolve}`, `create_response`, `run/`,
  split test modules), every file stays under 400 lines, and this exceedance is
  recorded rather than silently accepted.
- Decision: move the pure resolution policy into `src/boot_volume/resolve.rs`,
  with `InstanceStorageOffer`, `ImageFacts`, and `BootVolumeRefusal` as domain
  inputs and outcomes; `src/scaleway/lifecycle/boot_plan.rs` becomes a
  translator. Rationale: CodeRabbit's Domain Architecture check found the
  policy in the adapter; the move follows the existing decision to keep the
  provider-neutral model in `src/boot_volume/`, lets the rule table be tested
  without catalogue fixtures, and adds property tests over the invariants. The
  adapter still owns catalogue and image translation and the provider's error
  wording, so no operator-facing message changes.

## Outcomes & Retrospective

Delivered: explicit boot-volume selection end to end.

- A profile can name `l_ssd` or `sbs_volume` and a decimal-GB capacity, or
  accept a documented compatibility default that is recorded and printed.
- The plan is validated against the zone catalogue and the image, and the
  create request sends it explicitly. `mriya run` validates before the create;
  `mriya init` validates before creating the cache, but `create` re-reads the
  catalogue and image afterwards, so a provider change between the reads can
  still fail after the cache exists.
- The reported root volume is read back and compared with the plan; the handle
  records the real identifier, type, and size.
- Boot and cache allocations are reported on separate lines.
- A failed create attempts to delete the server and says so when cleanup also
  fails. It keeps the server when the cache might still be attached (an
  ambiguous attachment failure or a failed detach), and a 2xx response whose
  identifier cannot be recovered can leave one behind.
- Documentation states the units, the policy, the validation rules, and the
  values that remain unverified.
- `make scaleway-boot-test` runs the opt-in live check.

Lessons:

- The SDK's instance model was unusable for this feature twice over (no `boot`
  flag, non-optional volume size); a local minimal model was less code, not
  more.
- CodeScene's duplication biomarker scores a *file*, so repeated test shapes
  are worth folding into parameterized tables even when each test reads well
  alone.
- Review rounds kept finding failure paths around billable resources. Ordering
  verification before attachment, and classifying attachment failures by HTTP
  status rather than by a racy read-back, removed the whole class.

Not done here, by design: ownership-aware boot-volume and cache-volume cleanup
(issue #154), the Block Storage cache migration (#153), and the repository-wide
document-example loader the style guide describes.

## Revision note

- Initial draft, 26 November 2026.
- 27 November 2026: rebased from `200563a` onto `origin/main` `c903234` after
  the branch was complete. The target's two commits only bumped the pinned
  toolchain to `nightly-2026-11-26` and the shared workflow pins, so no source
  file overlapped; `git range-diff` shows all 21 commits replaying as identical
  patches. The toolchain bump changes the compiler, rustfmt, and Clippy, so
  every gate was re-run against the rebased candidate rather than relying on
  the pre-rebase evidence.
- 28 November 2026: rebased again, from `c903234` onto `origin/main` `6e6f036`,
  because the target gained the split lint gate (#231), the workspace lint
  baseline (#230), the estate YAML baseline, and a Clap bump. Two files
  overlapped. The `Makefile` `.PHONY` line keeps both sides: the target's
  `lint-clippy`/`lint-whitaker` targets and this branch's `scaleway-boot-test`.
  `src/scaleway/lifecycle/http.rs` keeps this branch's `CreatedServer` model for
  `GetInstanceResponse` while adopting the target's field documentation. Every
  other commit replayed identically. The new lint gate adds `yamllint` and
  `actionlint` and builds rustdoc with `--cfg docsrs`, so all four gates were
  re-run against the rebased candidate. The user-wide Weave merge driver
  participated in the overlapping files: it auto-resolved `http.rs` and left a
  conflict in it that was resolved by hand. That is ambient enrolment rather
  than repository consent, and the estate guidance prefers a command-scoped
  driver override for an unattended replay. The semantic audit stands in its
  place: all 18 target-only paths are byte-identical, every deletion against
  the target in an overlapping file is the intended change, and the
  repeated-block scan found only ordinary feature repetition. `weave check`
  reports `NOTHING WAS CHECKED` after a completed rebase, which is recorded as
  unchecked rather than clean.
- 29 November 2026: reconciled CodeRabbit's automatic pre-merge checks. The
  two errors are repaired: the power-on failure path now has tests with a cache
  volume for both a successful and a failed detach, and `decode_created_server`
  is pure, returning a typed `DecodedCreate`, with the cleanup delete moved to
  `clean_up_unreadable_create` and unit tests for every decode outcome. The
  four warnings are also actioned: the resolution policy moved into the domain
  (above), property tests assert plan coverage, alignment, bounds, both default
  sizes, and explicit-size handling, the migration note and developer guide
  document the new behaviour and surfaces, and the users guide no longer claims
  the `[scaleway]` keys are read while issue #195 is open. This plan revision
  changes after the previous assessment round, so completeness and
  original-issue assessments must be re-run for the new head.
- 29 November 2026, second review round: the assessment replies found three
  further defects, all repaired. Image selection now follows every page to its
  empty end marker, so a compatible image on a later page is not missed; the
  live check reads configuration without parsing the test harness's arguments;
  and the catalogue constraints now follow the first-party CLI: a local root
  satisfies the intersection of the per-volume and total-local ranges, Block
  Storage is bounded by the provider-wide range, and each defaulted setting
  reports its own reason. A loader-level test sets both environment variables
  through the real `ortho_config` loader. Error messages now name the setting
  to change, the run report states why the default applies, and the preflight
  comment no longer overclaims agreement when the provider data itself can
  change between reads. A parameterized test joins each image kind to the POST
  payload. The plan's 3,500-line tolerance was measured at 5,253 net code lines
  and the decomposition reassessment recorded in the Decision Log. The
  `[scaleway]` file-loader gap remains issue #195's scope, as the plan already
  recorded.
- 29 November 2026, documentation reconciliation after the rebase: main's
  #279 documentation described boot storage as implicit and a pre-handle
  failure as always leaving a server behind. Those sections now describe the
  explicit plan and the failed-create cleanup, including the retention cases.
  The stale decision to settle an ambiguous attachment by reading the instance
  back was removed; the implementation classifies by HTTP status and keeps the
  server for anything that is not a client error.
- 29 November 2026, outcome qualifications: the outcomes now record the init
  preflight/create re-read exception and the unreadable-response and
  cleanup-failure cases that can leave a server behind, matching the qualified
  user guide and the implementation.
- 29 November 2026, SBS wording qualified: statements that the general range
  would refuse "valid" or provider-accepted SBS disks now say the first-party
  CLI would send them, because the API's SBS contract remains unverified.
- 29 November 2026, documentation consistency: the design now classifies
  attachment failures by HTTP status, the validation-before-billing claims
  carry the init/create re-read exception, and the cache section treats the
  #177 parse failure as historical with live verification outstanding.
- 29 November 2026, domain-boundary review: the formal review required the
  domain to carry only typed facts. Provider identifiers moved to
  `src/scaleway/volume_type.rs`; the Block Storage bounds and default floor
  moved into the adapter and reached the resolver through
  `InstanceStorageOffer`; `format_size`, the compatibility-default label, and
  image-storage wording moved to the reporting or adapter edge;
  `BootVolumeMismatch::Differs` and `BootVolumeTypeUnavailable` carry
  structured values; the configuration wording left `BootVolumeError` for
  `config.rs`; the default rounding is overflow-safe; and a loopback test proves
  `preflight` sends only GET requests. The domain now parses no provider
  identifier, derives no wire format, applies no provider bounds, and emits no
  vendor wording; the adapter owns all four, so the module's provider-neutral
  claim is literal.
