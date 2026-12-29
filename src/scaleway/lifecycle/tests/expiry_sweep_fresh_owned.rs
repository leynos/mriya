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
    let identity = expired(30);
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
    let identity = expired(31);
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
