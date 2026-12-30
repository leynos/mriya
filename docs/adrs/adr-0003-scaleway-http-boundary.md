# Architectural decision record (ADR) 003: One lifecycle HTTP boundary for the Scaleway backend

## Status

Accepted on 25 December 2026. Every Scaleway lifecycle request uses one
`reqwest` boundary with a configurable Instance or Block API base, a 30-second
per-request timeout, one authentication rule and a common non-2xx failure
model. Local tolerant models replace `scaleway-rs`.

## Date

2026-12-25.

## Context and problem statement

The Scaleway lifecycle made HTTP calls in several different ways. Read-style
requests used `checked_response`, server creation and cache-volume creation
sent requests directly, and the Block Storage read and volume PATCH did the
same. The paths disagreed on per-request timeouts, URL construction and error
detail. `scaleway-rs` was still a dependency for `ScalewayApiError`,
`ScalewayError` and its public `From` conversion, even though the lifecycle
issued its own HTTP requests. That crate supplied a separate `reqwest` 0.11
dependency and its rigid instance schema had already caused the issue #177
outage.

The substitutable HTTP boundary existed, but only some paths used it. A request
sent directly could omit the 30-second timeout, and a rejected request could
lose its HTTP status or replace an unreadable error body with an empty message.
This made the lifecycle paths harder to test against a loopback API and harder
to diagnose in production.

## Decision drivers

- Every lifecycle request must share one timeout, including response body
  reads, even when the shared client falls back to an unconfigured client.
- Every request must build its URL from the configurable Instance or Block
  API base so a loopback stub can substitute either host.
- Provider errors must retain the HTTP status and the response body when
  readable, or an explicit body-read failure when not. An empty message must
  never stand in for an unreadable body.
- Operation-specific response, cleanup and lifecycle-observation policies
  must remain intact: create retains raw bytes for `/server/id` recovery, only
  `Provider` from create emits `AllocationUncertain`, cache-volume body reads
  emit uncertainty, and attachment cleanup permits deletion only for a 4xx
  status.
- The dependency graph must not carry a second `reqwest` version or an SDK
  schema that fails on provider fields the lifecycle does not read.
- The janitor's `scw` subprocess and the live boot-volume probe client are
  separate tools and stay outside this lifecycle boundary.

## Options considered

- Keep the direct requests and add the missing timeout and error fields at
  each site. This leaves several independent send, read and classify blocks
  that can drift again, and every new lifecycle call would have to repeat the
  same rules.
- Route only the existing `checked_response` callers through the boundary.
  This preserves URL and status inconsistencies on create, volume create,
  volume PATCH and Block read, and cannot provide the shared error model for
  those operations.
- Route every lifecycle request site through one boundary, delete the
  duplicated send/read/parse blocks and remove the SDK. This is the option
  taken.

## Decision outcome

- `src/scaleway/lifecycle/http.rs` owns URL construction through
  `instance_url` and `block_url`, which join the configurable base and suffix
  with exactly one `/` and perform no path-segment encoding. The default
  `SCALEWAY_INSTANCE_API_BASE` and `SCALEWAY_BLOCK_API_BASE` constants stay in
  `src/scaleway/lifecycle/mod.rs` and are referenced only by the backend
  constructor.
- A request-builder helper on `ScalewayBackend` applies `X-Auth-Token` and
  `HTTP_TIMEOUT` to every request. `checked_response` sends the request,
  retains transport errors as `Request: {error}`, captures a non-2xx status and
  body once as `ProviderFailure { status, body }`, and returns an unread
  `Response` only for 2xx.
- `ProviderFailure` carries a `u16` status and either lossy UTF-8 body text
  or the body-read error description. Its single rendering is
  `status {status}: {body}` or
  `status {status}: response body unreadable: {detail}`. Grouped provider
  failures map to `Api: {type} - {message} (status {status})` when a readable
  body decodes as `ApiErrorBody`, and to the common rendering otherwise.
- `read_body` returns the success bytes or a body-read failure that keeps the
  status and error text. `decode_json<T>` is a pure helper over bytes.
- `ApiErrorBody` is a local tolerant model with optional `type`, `message`,
  `resource` and `resource_id` fields and ignores unknown fields.
  `identifies_instance_type` keeps the original predicate over
  `resource == "commercial_type"` or `resource_id == requested instance type`.
- Read-style calls (instance get, list, delete, power-on, image pages,
  product pages and the cloud-init user-data upload) use the same gate. Delete
  and power-on accept a 2xx response without reading its body. Image and
  product JSON is decoded through `decode_json`; an undecodable selected
  product entry remains `ProductCatalogueUnavailable`.
- Server creation keeps its payload and success contract. A connect failure
  or timeout maps to `Provider` without reconciliation. A readable 4xx maps
  matching `ApiErrorBody` errors to `InstanceTypeUnavailable` and other errors
  to `Rejected` with the status and body; an unreadable 4xx maps to `Provider`
  with the status and unreadable-body detail. A 3xx, 5xx or unreadable response
  with any other status is reconciled by allocation tag; an unresolved
  reconciliation returns `AllocationOutcomeUnknown` and emits
  `AllocationUncertain`. A failed 2xx body read without a recoverable server
  identifier keeps the warning that a server may exist and was not cleaned up.
  With a recovered identifier, it attempts best-effort deletion and reports
  `UnreadableCreateResponse`, recording any teardown failure. Readable 2xx
  bytes pass unchanged to `finish_create_response`, preserving identifier
  recovery and best-effort deletion.
- Cache-volume creation uses `instance_url` and keeps the Instance endpoint
  and `b_ssd` payload. A connect failure maps to `Provider` without a lifecycle
  event. A timeout may have followed a sent POST, so it is reconciled by
  allocation tag like any other ambiguous send failure. A readable or
  unreadable 4xx maps to `VolumeCreateFailed` with the status and body or
  unreadable-body detail. A 3xx, 5xx, timeout, unreadable success body or
  undecodable success body is reconciled by allocation tag; an unresolved
  reconciliation returns `AllocationOutcomeUnknown` and emits
  `AllocationUncertain`. A decoded success emits `ResourceCreated`.
- `patch_instance_volumes` uses `instance_url` and does not read a 2xx body.
  Rejections map to `VolumeAttachmentFailed` or `VolumeDetachFailed` with the
  numeric status and the body or unreadable-body detail; transport failures
  remain `Provider`. The 400–499 cleanup rule in `boot_capture.rs` is
  unchanged, and the numeric HTTP status is the deciding signal even when the
  error body could not be read: a truncated 4xx still permits cleanup, while a
  truncated 5xx retains the server.
- `read_block_volume` uses `block_url`. Transport or body-read failures map
  to `Provider`; non-2xx responses map to `BlockVolumeReadFailed` with the
  common rendering; malformed 2xx responses map to `BlockVolumeReadFailed` with
  the parse error.
- `scaleway-rs` is removed from `Cargo.toml` and `Cargo.lock`, along with the
  public `From<scaleway_rs::ScalewayError> for ScalewayBackendError` impl. This
  is a source-compatibility break for downstream code that relied on that
  conversion. Removing the crate removes its transitive `reqwest` 0.11
  dependency.
- Behaviour changes deliberately accepted: a final 3xx is now a failure on
  every lifecycle request, including read-style requests; a 5xx message now
  includes the status and the response body; attachment and detach rejections
  carry the numeric status field and either the readable body text or
  `response body unreadable: {detail}` in their message, and no longer silently
  become an empty message when the body cannot be read.
- An unreadable 2xx response maps to `Provider` with the `Request:` prefix, the
  status, and the body-read detail, so the status survives even when the body
  could not be read. A structured provider failure rendered through
  `ProviderFailure::into_provider` keeps the status and the type/message pair;
  its extra diagnostic fields (`resource`, `resource_id`) remain available on
  `ApiErrorBody` for classification but are not repeated in that rendering,
  while `InstanceTypeUnavailable` names the requested type and zone without
  repeating the provider body.
- A create 3xx or 5xx is reconciled by allocation tag instead of being
  reported as a definite `Rejected` failure, because only a 4xx proves the
  provider refused the request. An unresolved reconciliation keeps the
  allocation unknown and emits `AllocationUncertain`.
- The janitor's `scw` subprocess and the live boot-volume probe client
  (`tests/scaleway_boot_volume/api.rs`) are outside the lifecycle HTTP boundary.

## Consequences

- The loopback stub in `src/scaleway/lifecycle/tests/http_stub.rs` can
  exercise every lifecycle path through the injected bases, including
  trailing-slash bases, truncated bodies, withheld responses and observation
  windows that prove no request (such as a cleanup DELETE) was sent.
- A request that hides from the boundary and bypasses the shared timeout or
  base is now a test and review defect. Add new lifecycle calls through the
  request-builder and `checked_response` helpers rather than calling `reqwest`
  directly.
- Error messages for read-style 4xx responses include the HTTP status, and
  5xx responses include both status and body. Tests that compare full provider
  error values must account for that detail.
- Removing the public `From<scaleway_rs::ScalewayError>` impl may require
  downstream callers that constructed a `ScalewayBackendError` from the SDK
  error type to map their own error into a local `ScalewayBackendError` variant.

## Addendum (30 December 2026): per-run budget bounds each request

The accepted 25 December 2026 decision set a fixed 30-second `HTTP_TIMEOUT` per
lifecycle request. PR #350 (issue #181) adds a finite per-run work budget, so
`src/scaleway/work_deadline.rs` `request_timeout` now returns the remaining run
budget clamped to at most `HTTP_TIMEOUT`, with a 1 ms floor, when a run
deadline is installed. The accepted decision text above is unchanged; this
addendum records the tightened bound.

- With no run deadline, or outside a controlled run, `request_timeout` returns
  `HTTP_TIMEOUT` exactly as before.
- With a run deadline, a request is bounded by the lesser of the remaining run
  budget and `HTTP_TIMEOUT`, and by at least 1 ms so an expired deadline still
  allows an already-admitted request to resolve cooperatively rather than
  collapsing to a zero timeout.
- The bound applies to read-only provider requests admitted under the run
  control; teardown runs under its own separate budget.
