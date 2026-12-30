//! Tests for the independent production expiry sweep.
//!
//! Each scenario drives the real sweep orchestration against the stateful
//! loopback Scaleway API, proving discovery, fresh re-reads, shared cleanup,
//! and idempotence without provider credentials.

use std::collections::BTreeMap;

use anyhow::Result;
use rstest::rstest;

use super::{
    expiry_sweep_support::{
        Harness,
        NOW,
        SeedRun,
        VolumeSpec,
        address,
        identity_at,
        scope,
        seed_run,
        volume,
    },
    fake_api::FakeServer,
};
use crate::{ownership::ResourceRef, scaleway::sweep_expired_runs};

#[rstest]
#[tokio::test]
async fn an_expired_run_is_removed_and_preserves_the_cache() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = identity_at(1, 100)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-1",
            project: "proj",
            state: "stopped",
            tags: identity.tags(),
            with_cache: true,
        },
    );

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert_eq!(report.swept_runs, vec![identity.run_tag().to_owned()]);
    assert!(
        report
            .removed
            .contains(&ResourceRef::server("srv-1", "zone"))
    );
    assert!(
        report
            .removed
            .contains(&ResourceRef::instance_volume("srv-1-root", "zone"))
    );
    assert!(
        report
            .removed
            .contains(&ResourceRef::public_ip("srv-1-ip", "zone", true))
    );
    assert_eq!(
        report.preserved,
        vec![ResourceRef::instance_volume("srv-1-cache", "zone")]
    );
    assert_eq!(harness.api.server_ids(), Vec::<String>::new());
    assert_eq!(harness.api.volume_ids(), vec![String::from("srv-1-cache")]);
    assert_eq!(harness.api.ip_ids(), Vec::<String>::new());
    assert!(!harness.api.is_attached("srv-1-cache"));

    // The root and dynamic address received PATCHes carrying the run's
    // ownership tags before the server was deleted, proving the sweep
    // establishes ownership through the verified server relationship.
    {
        let locked = harness.api.lock();
        let requests = locked.requests.clone();
        let updates = locked.tag_updates.clone();
        drop(locked);
        assert!(
            updates.iter().any(|update| {
                update.method == "PATCH"
                    && update.path.ends_with("/volumes/srv-1-root")
                    && update.tags == identity.tags()
            }),
            "root volume must be tagged: {updates:?}"
        );
        assert!(
            updates.iter().any(|update| {
                update.method == "PATCH"
                    && update.path.ends_with("/ips/srv-1-ip")
                    && update.tags == identity.tags()
            }),
            "dynamic address must be tagged: {updates:?}"
        );
        let delete = requests
            .iter()
            .position(|line| line.starts_with("DELETE ") && line.ends_with("/servers/srv-1"))
            .expect("the server must be deleted");
        let root_patch_line = requests
            .iter()
            .position(|line| line.starts_with("PATCH ") && line.ends_with("/volumes/srv-1-root"))
            .expect("root tag PATCH must be requested");
        let ip_patch_line = requests
            .iter()
            .position(|line| line.starts_with("PATCH ") && line.ends_with("/ips/srv-1-ip"))
            .expect("IP tag PATCH must be requested");
        assert!(
            root_patch_line < delete,
            "root tagging must precede deletion: {requests:?}"
        );
        assert!(
            ip_patch_line < delete,
            "IP tagging must precede deletion: {requests:?}"
        );
    }

    let again = sweep_expired_runs(&harness.backend, &scope(), NOW).await;
    assert!(again.is_clean(), "{again:?}");
    assert!(again.removed.is_empty(), "{again:?}");
    assert_eq!(harness.api.volume_ids(), vec![String::from("srv-1-cache")]);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn inactive_malformed_untagged_test_and_foreign_resources_are_ignored() -> Result<()> {
    let harness = Harness::new().await?;
    let active = identity_at(2, 5_000)?;
    let expired = identity_at(3, 100)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-active",
            project: "proj",
            state: "stopped",
            tags: active.tags(),
            with_cache: false,
        },
    );
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-malformed",
            project: "proj",
            state: "stopped",
            tags: vec![String::from("mriya-run-short")],
            with_cache: false,
        },
    );
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-untagged",
            project: "proj",
            state: "stopped",
            tags: Vec::new(),
            with_cache: false,
        },
    );
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-test",
            project: "proj",
            state: "stopped",
            tags: vec![
                String::from("mriya"),
                String::from("ephemeral"),
                String::from("mriya-test-run-abc"),
            ],
            with_cache: false,
        },
    );
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-foreign",
            project: "other",
            state: "stopped",
            tags: expired.tags(),
            with_cache: false,
        },
    );
    {
        let mut locked = harness.api.lock();
        let mut foreign_volume = volume(
            VolumeSpec {
                id: "vol-foreign",
                volume_type: "l_ssd",
                server: "srv-untagged",
                project: "other",
            },
            expired.tags(),
        );
        foreign_volume.attached_to = None;
        locked
            .instance_volumes
            .insert(foreign_volume.id.clone(), foreign_volume);
        let mut foreign_ip = address("ip-foreign", "other", expired.tags());
        foreign_ip.project = String::from("other");
        locked.ips.insert(foreign_ip.id.clone(), foreign_ip);
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(report.swept_runs.is_empty(), "{report:?}");
    assert!(report.removed.is_empty(), "{report:?}");
    assert_eq!(harness.api.server_ids().len(), 5);
    assert!(harness.api.ip_ids().contains(&String::from("ip-foreign")));
    assert!(
        harness
            .api
            .volume_ids()
            .contains(&String::from("vol-foreign"))
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_sbs_root_surviving_server_delete_is_removed() -> Result<()> {
    let harness = Harness::new().await?;
    harness
        .api
        .configure(|knobs| knobs.block_volume_survives_server_delete = true);
    let identity = identity_at(4, 100)?;
    let root = volume(
        VolumeSpec {
            id: "vol-root",
            volume_type: "sbs_volume",
            server: "srv-1",
            project: "proj",
        },
        Vec::new(),
    );
    let cache = volume(
        VolumeSpec {
            id: "vol-cache",
            volume_type: "sbs_volume",
            server: "srv-1",
            project: "proj",
        },
        Vec::new(),
    );
    {
        let mut locked = harness.api.lock();
        locked.block_volumes.insert(root.id.clone(), root.clone());
        locked.block_volumes.insert(cache.id.clone(), cache.clone());
        locked.servers.insert(
            String::from("srv-1"),
            FakeServer {
                id: String::from("srv-1"),
                zone: String::from("zone"),
                project: String::from("proj"),
                state: String::from("stopped"),
                tags: identity.tags(),
                volumes: BTreeMap::from([(String::from("0"), root), (String::from("1"), cache)]),
                ips: Vec::new(),
            },
        );
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert_eq!(harness.api.server_ids(), Vec::<String>::new());
    assert_eq!(
        harness.api.block_volume_ids(),
        vec![String::from("vol-cache")]
    );
    assert!(!harness.api.is_attached("vol-cache"));
    assert!(
        report
            .removed
            .contains(&ResourceRef::block_volume("vol-root", "zone"))
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn failed_detach_stops_the_server_and_continues_other_runs() -> Result<()> {
    let harness = Harness::new().await?;
    harness
        .api
        .configure(|knobs| knobs.deny_volume_attach = true);
    let failed = identity_at(5, 100)?;
    let healthy = identity_at(6, 100)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-blocked",
            project: "proj",
            state: "running",
            tags: failed.tags(),
            with_cache: true,
        },
    );
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-healthy",
            project: "proj",
            state: "stopped",
            tags: healthy.tags(),
            with_cache: false,
        },
    );

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.has_residual(), "{report:?}");
    assert!(!report.is_clean(), "{report:?}");
    assert!(
        report
            .failures
            .iter()
            .any(|residual| residual.resource == ResourceRef::server("srv-blocked", "zone")),
        "{:?}",
        report.failures
    );
    assert_eq!(harness.api.server_ids(), vec![String::from("srv-blocked")]);
    let state = harness
        .api
        .lock()
        .servers
        .get("srv-blocked")
        .map(|server| server.state.clone());
    assert_eq!(state.as_deref(), Some("stopped"));
    assert!(harness.api.is_attached("srv-blocked-cache"));
    assert!(
        harness
            .api
            .volume_ids()
            .contains(&String::from("srv-blocked-cache"))
    );
    assert!(
        !harness
            .api
            .server_ids()
            .contains(&String::from("srv-healthy")),
        "the healthy run must still be swept"
    );
    Ok(())
}
