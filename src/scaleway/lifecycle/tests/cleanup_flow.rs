//! End-to-end cleanup of an owned server through a loopback Scaleway API.
//!
//! Cleanup is driven by the ownership ledger: owned resources are deleted and
//! verified absent, retained ones are detached and verified present. Each case
//! scripts the replies the real client must receive, so the order of reads,
//! the power-off, the detach patch, and the verification probe are all part of
//! the contract rather than an implementation detail.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, StubApi, request_body, request_url},
};
use crate::{
    backend::Backend,
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{AllocationScope, Disposition, ResourceLedger, ResourceRef},
    scaleway::ScalewayBackend,
};

/// The owned server, its owned root volume, and the retained cache volume.
pub(super) const SERVER_WITH_CACHE: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{"#,
    r#""0":{"id":"vol-root","volume_type":"l_ssd","zone":"zone"},"#,
    r#""1":{"id":"vol-cache","volume_type":"l_ssd","zone":"zone"}}}}"#,
);

/// The same server after the cache volume was detached.
pub(super) const SERVER_WITHOUT_CACHE: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"stopped","#,
    r#""tags":[],"allowed_actions":[],"volumes":{"#,
    r#""0":{"id":"vol-root","volume_type":"l_ssd","zone":"zone"}}}}"#,
);

/// The same server still running, before the power-off takes effect.
const SERVER_RUNNING: &str = concat!(
    r#"{"server":{"id":"srv-1","zone":"zone","project":"proj","state":"running","#,
    r#""tags":[],"allowed_actions":["poweroff","stop"],"volumes":{"#,
    r#""0":{"id":"vol-root","volume_type":"l_ssd","zone":"zone"},"#,
    r#""1":{"id":"vol-cache","volume_type":"l_ssd","zone":"zone"}}}}"#,
);

/// The owned root volume, reported detached.
pub(super) const ROOT_VOLUME: &str =
    r#"{"volume":{"id":"vol-root","volume_type":"l_ssd","zone":"zone"}}"#;

/// The retained cache volume, reported detached.
pub(super) const CACHE_VOLUME: &str =
    r#"{"volume":{"id":"vol-cache","volume_type":"l_ssd","zone":"zone"}}"#;

/// An empty page for the Instances API volume listing.
pub(super) const NO_VOLUMES: &str = r#"{"volumes":[]}"#;

/// An empty page for the Instances API server listing.
pub(super) const NO_SERVERS: &str = r#"{"servers":[]}"#;

/// An empty body for a successful delete.
pub(super) const NO_CONTENT: &str = "";

/// Builds an in-memory ledger scoped to `zone`/`proj` with `entries` recorded.
pub(super) fn ledger_with(entries: &[(ResourceRef, Disposition)]) -> ResourceLedger {
    let ledger = ResourceLedger::in_memory(AllocationScope::new("zone", "proj"));
    for (resource, disposition) in entries {
        ledger
            .record(resource.clone(), *disposition)
            .expect("the in-memory ledger persists");
    }
    ledger
}

/// The owned server, its owned root volume, and its retained cache.
pub(super) fn server_ledger() -> ResourceLedger {
    ledger_with(&[
        (ResourceRef::server("srv-1", "zone"), Disposition::Owned),
        (
            ResourceRef::instance_volume("vol-root", "zone"),
            Disposition::Owned,
        ),
        (
            ResourceRef::instance_volume("vol-cache", "zone"),
            Disposition::Retained,
        ),
    ])
}

/// Runs `backend.cleanup` against a stub scripting `replies` in order.
///
/// The captured requests are returned with the outcome so a case can assert
/// both what cleanup decided and what the provider was asked to do.
pub(super) async fn cleanup_with(
    mut backend: ScalewayBackend,
    ledger: &ResourceLedger,
    replies: Vec<Reply>,
) -> Result<(Result<CleanupReport, CleanupFailure>, Vec<String>)> {
    let stub = StubApi::start(replies).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    let result = backend.cleanup(ledger).await;
    Ok((result, stub.finish().await?))
}

/// Runs `backend.cleanup` against a stub without asserting an exact reply
/// count.
///
/// Error paths stop issuing requests at different points depending on timing,
/// so a case that only inspects the outcome must not fail because a scripted
/// reply went unused.
pub(super) async fn cleanup_unchecked(
    mut backend: ScalewayBackend,
    ledger: &ResourceLedger,
    replies: Vec<Reply>,
) -> Result<Result<CleanupReport, CleanupFailure>> {
    let stub = StubApi::start(replies).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    Ok(backend.cleanup(ledger).await)
}

/// The method and target of one captured request.
fn method_and_target(request: &str) -> Result<(&str, String)> {
    let mut parts = request.split_whitespace();
    let method = parts.next().context("request method missing")?;
    let target = parts.next().context("request target missing")?;
    Ok((method, target.to_owned()))
}

#[rstest]
#[tokio::test]
async fn cleanup_removes_owned_resources_and_preserves_the_cache(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = server_ledger();
    let replies = vec![
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, CACHE_VOLUME),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("cleanup must verify every owned resource gone");

    assert_eq!(
        report.removed,
        vec![
            ResourceRef::server("srv-1", "zone"),
            ResourceRef::instance_volume("vol-root", "zone"),
        ]
    );
    assert_eq!(
        report.preserved,
        vec![ResourceRef::instance_volume("vol-cache", "zone")]
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);

    // The detach patch removes only the cache entry and keeps the root
    // bootable at index "0".
    let patch = requests.get(3).context("the detach patch must be sent")?;
    let (patch_method, patch_target) = method_and_target(patch)?;
    assert_eq!(patch_method, "PATCH");
    assert!(
        patch_target.starts_with("/instance/v1/zones/zone/servers/srv-1"),
        "{patch_target}"
    );
    let body = request_body(patch)?;
    assert_eq!(
        body.pointer("/volumes/0/id")
            .and_then(serde_json::Value::as_str),
        Some("vol-root")
    );
    assert!(body.pointer("/volumes/1").is_none(), "{body}");

    let delete_server = requests.get(5).context("the server delete must be sent")?;
    let (server_method, server_target) = method_and_target(delete_server)?;
    assert_eq!(
        (server_method, server_target.as_str()),
        ("DELETE", "/instance/v1/zones/zone/servers/srv-1")
    );
    let delete_volume = requests.get(9).context("the volume delete must be sent")?;
    let (volume_method, volume_target) = method_and_target(delete_volume)?;
    assert_eq!(
        (volume_method, volume_target.as_str()),
        ("DELETE", "/instance/v1/zones/zone/volumes/vol-root")
    );

    // Absence is confirmed by an identity-checked listing, not the 404 alone.
    let listing = requests
        .get(7)
        .context("the absence listing must be sent")?;
    let url = request_url(listing)?;
    assert_eq!(url.path(), "/instance/v1/zones/zone/servers");
    assert_eq!(requests.len(), 14, "every scripted reply must be consumed");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn cleanup_powers_off_a_running_server_first(backend_fixture: ScalewayBackend) -> Result<()> {
    let ledger = server_ledger();
    let replies = vec![
        Reply::new(200, SERVER_RUNNING),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, SERVER_WITH_CACHE),
        Reply::new(200, "{}"),
        Reply::new(200, SERVER_WITHOUT_CACHE),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_SERVERS),
        Reply::new(200, ROOT_VOLUME),
        Reply::new(204, NO_CONTENT),
        Reply::new(404, "gone"),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, NO_VOLUMES),
        Reply::new(200, CACHE_VOLUME),
    ];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("cleanup must succeed once the server stops");

    assert_eq!(
        report.removed.first(),
        Some(&ResourceRef::server("srv-1", "zone"))
    );
    let action = requests
        .get(1)
        .context("the power-off action must be sent")?;
    let (action_method, action_target) = method_and_target(action)?;
    assert_eq!(action_method, "POST");
    assert_eq!(
        action_target,
        "/instance/v1/zones/zone/servers/srv-1/action"
    );
    assert_eq!(
        request_body(action)?,
        serde_json::json!({"action": "poweroff"})
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn cleanup_confirms_an_absent_server_from_the_listing(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(ResourceRef::server("srv-1", "zone"), Disposition::Owned)]);
    let replies = vec![Reply::new(404, "gone"), Reply::new(200, NO_SERVERS)];

    let (result, requests) = cleanup_with(backend_fixture, &ledger, replies).await?;
    let report = result.expect("a server missing from the listing is removed");

    assert_eq!(report.removed, vec![ResourceRef::server("srv-1", "zone")]);
    assert!(report.preserved.is_empty(), "{:?}", report.preserved);
    assert_eq!(requests.len(), 2);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn cleanup_rejects_a_server_recorded_in_another_zone(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let ledger = ledger_with(&[(
        ResourceRef::server("srv-1", "elsewhere"),
        Disposition::Owned,
    )]);

    let (result, requests) = cleanup_with(backend_fixture, &ledger, Vec::new()).await?;
    let failure = result.expect_err("a record from another zone cannot be cleaned");

    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "srv-1" && residual.cause.contains("elsewhere")
        }),
        "{failure:?}"
    );
    assert!(
        requests.is_empty(),
        "no request may leave the ledger's zone"
    );
    Ok(())
}
