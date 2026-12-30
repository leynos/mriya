//! Expiry sweep fresh re-reads for servers, attached resources, and failures.

use std::collections::BTreeMap;

use anyhow::Result;
use rstest::rstest;

use super::{
    expiry_sweep_fresh::expired,
    expiry_sweep_support::{Harness, NOW, SeedRun, VolumeSpec, address, scope, seed_run, volume},
    fake_api::{FakeServer, FakeVolume},
};
use crate::{ownership::ResourceRef, scaleway::sweep_expired_runs};

#[rstest]
#[tokio::test]
async fn a_standalone_block_volume_is_swept() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(23)?;
    {
        let mut locked = harness.api.lock();
        let block = FakeVolume {
            id: String::from("vol-block"),
            zone: String::from("zone"),
            volume_type: String::from("sbs_volume"),
            size: 1_000,
            attached_to: None,
            tags: identity.tags(),
            project: String::from("proj"),
        };
        locked.block_volumes.insert(block.id.clone(), block);
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert_eq!(report.swept_runs, vec![identity.run_tag().to_owned()]);
    assert!(
        report
            .removed
            .contains(&ResourceRef::block_volume("vol-block", "zone")),
        "{report:?}"
    );
    assert!(
        harness.api.block_volume_ids().is_empty(),
        "{:?}",
        harness.api.block_volume_ids()
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_standalone_instance_volume_is_swept() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(24)?;
    {
        let mut locked = harness.api.lock();
        let instance_volume = FakeVolume {
            id: String::from("vol-instance"),
            zone: String::from("zone"),
            volume_type: String::from("l_ssd"),
            size: 1_000,
            attached_to: None,
            tags: identity.tags(),
            project: String::from("proj"),
        };
        locked
            .instance_volumes
            .insert(instance_volume.id.clone(), instance_volume);
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(
        report
            .removed
            .contains(&ResourceRef::instance_volume("vol-instance", "zone")),
        "{report:?}"
    );
    assert!(
        harness.api.volume_ids().is_empty(),
        "{:?}",
        harness.api.volume_ids()
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_standalone_dynamic_ip_is_swept() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(25)?;
    {
        let mut locked = harness.api.lock();
        let ip = address("ip-standalone", "proj", identity.tags());
        locked.ips.insert(ip.id.clone(), ip);
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(
        report
            .removed
            .contains(&ResourceRef::public_ip("ip-standalone", "zone", true)),
        "{report:?}"
    );
    assert!(
        harness.api.ip_ids().is_empty(),
        "{:?}",
        harness.api.ip_ids()
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_server_missing_its_root_volume_is_retained() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(26)?;
    {
        let mut locked = harness.api.lock();
        locked.servers.insert(
            String::from("srv-no-root"),
            FakeServer {
                id: String::from("srv-no-root"),
                zone: String::from("zone"),
                project: String::from("proj"),
                state: String::from("stopped"),
                tags: identity.tags(),
                volumes: BTreeMap::new(),
                ips: Vec::new(),
            },
        );
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(!report.is_clean(), "{report:?}");
    assert!(
        report
            .failures
            .iter()
            .any(|residual| residual.cause.contains("root volume was not reported")),
        "{report:?}"
    );
    assert!(
        harness
            .api
            .server_ids()
            .contains(&String::from("srv-no-root"))
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_non_dynamic_attached_address_is_skipped() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(27)?;
    {
        let mut locked = harness.api.lock();
        let root_id = String::from("srv-static-root");
        let root = volume(
            VolumeSpec {
                id: &root_id,
                volume_type: "l_ssd",
                server: "srv-static",
                project: "proj",
            },
            Vec::new(),
        );
        locked
            .instance_volumes
            .insert(root.id.clone(), root.clone());
        let mut ip = address("ip-static", "proj", Vec::new());
        ip.dynamic = false;
        locked.ips.insert(ip.id.clone(), ip.clone());
        locked.servers.insert(
            String::from("srv-static"),
            FakeServer {
                id: String::from("srv-static"),
                zone: String::from("zone"),
                project: String::from("proj"),
                state: String::from("stopped"),
                tags: identity.tags(),
                volumes: BTreeMap::from([(String::from("0"), root)]),
                ips: vec![ip],
            },
        );
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(
        harness.api.server_ids().is_empty(),
        "{:?}",
        harness.api.server_ids()
    );
    assert_eq!(harness.api.ip_ids(), vec![String::from("ip-static")]);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_attached_address_reporting_another_project_retains_the_server() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(28)?;
    {
        let mut locked = harness.api.lock();
        let root_id = String::from("srv-project-root");
        let root = volume(
            VolumeSpec {
                id: &root_id,
                volume_type: "l_ssd",
                server: "srv-project",
                project: "proj",
            },
            Vec::new(),
        );
        locked
            .instance_volumes
            .insert(root.id.clone(), root.clone());
        let ip = address("ip-other-project", "other", Vec::new());
        locked.ips.insert(ip.id.clone(), ip.clone());
        locked.servers.insert(
            String::from("srv-project"),
            FakeServer {
                id: String::from("srv-project"),
                zone: String::from("zone"),
                project: String::from("proj"),
                state: String::from("stopped"),
                tags: identity.tags(),
                volumes: BTreeMap::from([(String::from("0"), root)]),
                ips: vec![ip],
            },
        );
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(!report.is_clean(), "{report:?}");
    assert!(
        report
            .failures
            .iter()
            .any(|residual| residual.cause.contains("reports a different project")),
        "{report:?}"
    );
    assert!(
        harness
            .api
            .server_ids()
            .contains(&String::from("srv-project"))
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_tag_refusal_is_recorded_as_a_warning() -> Result<()> {
    let harness = Harness::new().await?;
    harness.api.configure(|knobs| {
        knobs.fail_patch_ip = true;
        knobs.fail_patch_instance_volume = true;
    });
    let identity = expired(29)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-tag-refused",
            project: "proj",
            state: "stopped",
            tags: identity.tags(),
            with_cache: false,
        },
    );

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("root volume srv-tag-refused-root could not be tagged")),
        "{report:?}"
    );
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning
                .contains("attached public IP srv-tag-refused-ip could not be tagged")),
        "{report:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_missing_root_read_keeps_the_server_unresolved() -> Result<()> {
    let harness = Harness::new().await?;
    harness.api.configure(|knobs| knobs.fail_get_server = true);
    let identity = expired(32)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-read-fails",
            project: "proj",
            state: "stopped",
            tags: identity.tags(),
            with_cache: false,
        },
    );

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report
            .failures
            .iter()
            .any(|residual| residual.cause.contains("server re-read failed")),
        "{report:?}"
    );
    assert!(
        harness
            .api
            .server_ids()
            .contains(&String::from("srv-read-fails"))
    );
    Ok(())
}
