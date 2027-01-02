//! Expiry sweep fresh re-reads for malformed root tags and owned caches.

use anyhow::Result;
use rstest::rstest;

use super::{
    expiry_sweep_fresh::expired,
    expiry_sweep_support::{Harness, NOW, SeedRun, scope, seed_run},
};
use crate::{ownership::ResourceRef, scaleway::sweep_expired_runs};

#[rstest]
#[tokio::test]
async fn malformed_root_tags_retain_the_server() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(30)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-malformed-root",
            project: "proj",
            state: "stopped",
            tags: identity.tags(),
            with_cache: false,
        },
    );
    {
        let mut locked = harness.api.lock();
        let root = locked
            .instance_volumes
            .get_mut("srv-malformed-root-root")
            .expect("the seeded root must exist");
        root.tags = vec![String::from("mriya-run-short")];
        let server_root = locked
            .servers
            .get_mut("srv-malformed-root")
            .and_then(|server| server.volumes.get_mut("0"))
            .expect("the seeded server root attachment must exist");
        server_root.tags = vec![String::from("mriya-run-short")];
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report
            .failures
            .iter()
            .any(|residual| residual.cause.contains("tags could not be parsed")),
        "{report:?}"
    );
    assert!(
        harness
            .api
            .server_ids()
            .contains(&String::from("srv-malformed-root"))
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_owned_cache_with_matching_tags_is_deleted() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(31)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-owned-cache",
            project: "proj",
            state: "stopped",
            tags: identity.tags(),
            with_cache: true,
        },
    );
    {
        let mut locked = harness.api.lock();
        let cache_id = String::from("srv-owned-cache-cache");
        let cache = locked
            .instance_volumes
            .get_mut(&cache_id)
            .expect("the seeded cache must exist");
        cache.tags = identity.tags();
        let server_cache = locked
            .servers
            .get_mut("srv-owned-cache")
            .and_then(|server| server.volumes.get_mut("1"))
            .expect("the seeded server cache attachment must exist");
        server_cache.tags = identity.tags();
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    let cache = ResourceRef::instance_volume("srv-owned-cache-cache", "zone");
    assert!(report.removed.contains(&cache), "cache kept: {report:?}");
    assert_eq!(report.removed.len(), 4, "{report:?}");
    assert!(
        harness.api.volume_ids().is_empty(),
        "{:?}",
        harness.api.volume_ids()
    );
    Ok(())
}

/// Scenario: the server and root delete cleanly, but the dynamic address
/// deletion fails.
///
/// Invariant: the sweep report still records the removed server and root and
/// the warning list, alongside the residual address and its cause.
#[rstest]
#[tokio::test]
async fn a_partial_cleanup_failure_keeps_removed_resources_and_warnings() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(43)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-partial",
            project: "proj",
            state: "stopped",
            tags: identity.tags(),
            with_cache: false,
        },
    );
    {
        let mut locked = harness.api.lock();
        let root = locked
            .instance_volumes
            .get_mut("srv-partial-root")
            .expect("the seeded root must exist");
        root.tags = identity.tags();
        let ip = locked
            .ips
            .get_mut("srv-partial-ip")
            .expect("the seeded dynamic address must exist");
        ip.tags = identity.tags();
        locked.knobs.deny_ip_delete = true;
        locked.knobs.dynamic_ip_survives_server_delete = true;
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-partial", "zone")),
        "the removed server must stay in the partial report: {report:?}"
    );
    assert!(
        report
            .removed
            .contains(&ResourceRef::instance_volume("srv-partial-root", "zone")),
        "the removed root must stay in the partial report: {report:?}"
    );
    assert!(
        report
            .failures
            .iter()
            .any(|residual| residual.resource.id() == "srv-partial-ip"),
        "the residual address must be reported: {report:?}"
    );
    assert!(
        report.has_residual(),
        "the failed address delete keeps the sweep residual: {report:?}"
    );
    Ok(())
}
