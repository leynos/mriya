//! Expiry sweep cases for fresh re-reads and failure paths.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    expiry_sweep_support::{
        Harness,
        NOW,
        SeedRun,
        VolumeSpec,
        identity_at,
        scope,
        seed_run,
        volume,
    },
};
use crate::scaleway::{ExpirySweepScope, RunIdentity, sweep_expired_runs};

/// Builds an identity that is past its sweep grace at `NOW`.
pub(super) fn expired(seed: u128) -> Result<RunIdentity> {
    identity_at(seed, 100).map_err(Into::into)
}

#[rstest]
#[tokio::test]
async fn a_blank_scope_project_is_rejected_before_listing() -> Result<()> {
    let harness = Harness::new().await?;
    let report = sweep_expired_runs(
        &harness.backend,
        &ExpirySweepScope {
            project_id: String::from(" "),
            zones: vec![String::from("zone")],
        },
        NOW,
    )
    .await;

    assert!(!report.is_clean(), "{report:?}");
    assert_eq!(
        report.causes,
        vec![String::from("production sweep requires a project id")]
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_empty_scope_zone_list_is_rejected_before_listing() -> Result<()> {
    let harness = Harness::new().await?;
    let report = sweep_expired_runs(
        &harness.backend,
        &ExpirySweepScope {
            project_id: String::from("proj"),
            zones: vec![String::from(" "), String::new()],
        },
        NOW,
    )
    .await;

    assert!(!report.is_clean(), "{report:?}");
    assert_eq!(
        report.causes,
        vec![String::from(
            "production sweep requires at least one configured zone"
        )]
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn listing_failures_are_recorded_as_causes_for_each_family() {
    let backend = backend_fixture();
    let report = sweep_expired_runs(&backend, &scope(), NOW).await;

    assert!(!report.is_clean(), "{report:?}");
    assert_eq!(report.causes.len(), 4, "{report:?}");
    for label in ["servers", "instance volumes", "block volumes", "public IPs"] {
        assert!(
            report
                .causes
                .iter()
                .any(|cause| cause.starts_with(&format!("listing {label} in zone:"))),
            "missing cause for {label}: {:?}",
            report.causes
        );
    }
}

#[rstest]
#[tokio::test]
async fn a_third_conflicting_resource_is_ignored_once_the_run_is_blocked() -> Result<()> {
    let harness = Harness::new().await?;
    let first = expired(21)?;
    let second = identity_at(21, 150)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-conflict",
            project: "proj",
            state: "stopped",
            tags: first.tags(),
            with_cache: false,
        },
    );
    {
        let mut locked = harness.api.lock();
        let mut conflicting_volume = volume(
            VolumeSpec {
                id: "vol-conflict",
                volume_type: "l_ssd",
                server: "srv-conflict",
                project: "proj",
            },
            second.tags(),
        );
        conflicting_volume.attached_to = None;
        locked
            .instance_volumes
            .insert(conflicting_volume.id.clone(), conflicting_volume);
        let mut third_volume = volume(
            VolumeSpec {
                id: "vol-z-blocked",
                volume_type: "l_ssd",
                server: "srv-conflict",
                project: "proj",
            },
            first.tags(),
        );
        third_volume.attached_to = None;
        locked
            .instance_volumes
            .insert(third_volume.id.clone(), third_volume);
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    let conflicts = report
        .warnings
        .iter()
        .filter(|warning| warning.contains("conflicting production expiry tags"))
        .count();
    assert_eq!(conflicts, 1, "{report:?}");
    assert!(report.swept_runs.is_empty(), "{report:?}");
    assert!(
        harness
            .api
            .server_ids()
            .contains(&String::from("srv-conflict"))
    );
    Ok(())
}
