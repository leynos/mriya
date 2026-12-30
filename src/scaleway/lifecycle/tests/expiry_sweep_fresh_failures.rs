//! Expiry sweep fresh re-reads for resource failure paths.

use anyhow::Result;
use rstest::rstest;

use super::{
    expiry_sweep_fresh::expired,
    expiry_sweep_support::{Harness, NOW, SeedRun, address, scope, seed_run},
    fake_api::FakeVolume,
};
use crate::{ownership::ResourceRef, scaleway::sweep_expired_runs};

#[rstest]
#[tokio::test]
async fn a_hidden_server_get_is_treated_as_gone() -> Result<()> {
    let harness = Harness::new().await?;
    harness.api.configure(|knobs| knobs.hide_server_get = true);
    let identity = expired(33)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-hidden-get",
            project: "proj",
            state: "stopped",
            tags: identity.tags(),
            with_cache: false,
        },
    );

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(report.swept_runs.is_empty(), "{report:?}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn missing_attached_address_read_keeps_the_server_clean() -> Result<()> {
    let harness = Harness::new().await?;
    harness.api.configure(|knobs| knobs.hide_get_ip = true);
    let identity = expired(34)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-ip-hidden",
            project: "proj",
            state: "stopped",
            tags: identity.tags(),
            with_cache: false,
        },
    );

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(
        harness.api.server_ids().is_empty(),
        "{:?}",
        harness.api.server_ids()
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_failed_attached_address_read_retains_the_server() -> Result<()> {
    let harness = Harness::new().await?;
    harness.api.configure(|knobs| knobs.fail_get_ip = true);
    let identity = expired(35)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-ip-fails",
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
            .any(|residual| residual.cause.contains("attached public IP")),
        "{report:?}"
    );
    assert!(
        harness
            .api
            .server_ids()
            .contains(&String::from("srv-ip-fails"))
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_mismatched_attached_address_retains_the_server() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(36)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-ip-stale",
            project: "proj",
            state: "stopped",
            tags: identity.tags(),
            with_cache: false,
        },
    );
    {
        let mut locked = harness.api.lock();
        let ip = locked
            .ips
            .get_mut("srv-ip-stale-ip")
            .expect("the seeded ip must exist");
        ip.dynamic = false;
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report.failures.iter().any(|residual| residual
            .cause
            .contains("no longer matches the server scope")),
        "{report:?}"
    );
    assert!(
        harness
            .api
            .server_ids()
            .contains(&String::from("srv-ip-stale")),
        "the server with a mismatched address must remain: {:?}",
        harness.api.server_ids()
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_blank_attached_volume_type_resolves_its_family() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = expired(37)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-blank-type",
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
            .get_mut("srv-blank-type-root")
            .expect("the seeded root must exist");
        root.volume_type = String::new();
        let server_root = locked
            .servers
            .get_mut("srv-blank-type")
            .and_then(|server| server.volumes.get_mut("0"))
            .expect("the seeded server root attachment must exist");
        server_root.volume_type = String::new();
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(
        report
            .removed
            .contains(&ResourceRef::instance_volume("srv-blank-type-root", "zone")),
        "{report:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_blank_attached_volume_type_that_cannot_be_resolved_retains_the_server() -> Result<()> {
    let harness = Harness::new().await?;
    harness
        .api
        .configure(|knobs| knobs.fail_get_instance_volume = true);
    let identity = expired(38)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-unresolved-type",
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
            .get_mut("srv-unresolved-type-root")
            .expect("the seeded root must exist");
        root.volume_type = String::new();
        let server_root = locked
            .servers
            .get_mut("srv-unresolved-type")
            .and_then(|server| server.volumes.get_mut("0"))
            .expect("the seeded server root attachment must exist");
        server_root.volume_type = String::new();
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report.failures.iter().any(|residual| residual
            .cause
            .contains("storage family could not be resolved")),
        "{report:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_block_volume_read_failure_is_recorded() -> Result<()> {
    let harness = Harness::new().await?;
    harness
        .api
        .configure(|knobs| knobs.fail_get_block_volume = true);
    let identity = expired(39)?;
    {
        let mut locked = harness.api.lock();
        locked.block_volumes.insert(
            String::from("vol-block-fails"),
            FakeVolume {
                id: String::from("vol-block-fails"),
                zone: String::from("zone"),
                volume_type: String::from("sbs_volume"),
                size: 1_000,
                attached_to: None,
                tags: identity.tags(),
                project: String::from("proj"),
            },
        );
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report
            .failures
            .iter()
            .any(|residual| residual.cause.contains("block volume re-read failed")),
        "{report:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_hidden_block_volume_read_is_treated_as_gone() -> Result<()> {
    let harness = Harness::new().await?;
    harness.api.configure(|knobs| knobs.hide_block_get = true);
    let identity = expired(40)?;
    {
        let mut locked = harness.api.lock();
        locked.block_volumes.insert(
            String::from("vol-block-hidden"),
            FakeVolume {
                id: String::from("vol-block-hidden"),
                zone: String::from("zone"),
                volume_type: String::from("sbs_volume"),
                size: 1_000,
                attached_to: None,
                tags: identity.tags(),
                project: String::from("proj"),
            },
        );
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(report.swept_runs.is_empty(), "{report:?}");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_instance_volume_read_failure_is_recorded() -> Result<()> {
    let harness = Harness::new().await?;
    harness
        .api
        .configure(|knobs| knobs.fail_get_instance_volume = true);
    let identity = expired(41)?;
    {
        let mut locked = harness.api.lock();
        locked.instance_volumes.insert(
            String::from("vol-instance-fails"),
            FakeVolume {
                id: String::from("vol-instance-fails"),
                zone: String::from("zone"),
                volume_type: String::from("l_ssd"),
                size: 1_000,
                attached_to: None,
                tags: identity.tags(),
                project: String::from("proj"),
            },
        );
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report
            .failures
            .iter()
            .any(|residual| residual.cause.contains("instance volume re-read failed")),
        "{report:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_public_ip_read_failure_is_recorded() -> Result<()> {
    let harness = Harness::new().await?;
    harness.api.configure(|knobs| knobs.fail_get_ip = true);
    let identity = expired(42)?;
    {
        let mut locked = harness.api.lock();
        let ip = address("ip-read-fails", "proj", identity.tags());
        locked.ips.insert(ip.id.clone(), ip);
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report
            .failures
            .iter()
            .any(|residual| residual.cause.contains("public IP re-read failed")),
        "{report:?}"
    );
    Ok(())
}
