//! Expiry sweep cases for conflicting production tags.
//!
//! Resources that disagree about a run's expiry identity must not be swept
//! merely because one listing happened first, and a root volume owned by
//! another run must never be re-tagged and deleted as this run's root.

use std::time::{Duration, UNIX_EPOCH};

use anyhow::Result;
use rstest::rstest;
use uuid::Uuid;

use super::expiry_sweep_support::{
    Harness,
    NOW,
    SeedRun,
    VolumeSpec,
    identity_at,
    scope,
    seed_run,
    volume,
};
use crate::scaleway::{RunIdentity, sweep_expired_runs};

/// Scenario: two expired resources share a run tag but carry different expiry
/// deadlines.
///
/// Invariant: the whole conflicting group is excluded regardless of listing
/// order, while a consistent run in the same zone is still swept.
#[rstest]
#[tokio::test]
async fn conflicting_expiry_tags_exclude_the_whole_group_and_keep_other_runs() -> Result<()> {
    let harness = Harness::new().await?;
    let run_id = Uuid::from_u128(9);
    let first = RunIdentity::with_run_id(run_id, UNIX_EPOCH + Duration::from_secs(100))
        .expect("the test expiry is representable");
    let other_expiry = UNIX_EPOCH + Duration::from_secs(150);
    let other =
        RunIdentity::with_run_id(run_id, other_expiry).expect("the test expiry is representable");
    let healthy = identity_at(10, 100)?;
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
    {
        let mut locked = harness.api.lock();
        let mut volume = volume(
            VolumeSpec {
                id: "vol-conflict",
                volume_type: "l_ssd",
                server: "srv-conflict",
                project: "proj",
            },
            other.tags(),
        );
        volume.attached_to = None;
        locked.instance_volumes.insert(volume.id.clone(), volume);
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("conflicting production expiry tags")),
        "{report:?}"
    );
    assert!(
        report.swept_runs.iter().any(|run| run == healthy.run_tag()),
        "the consistent run must still be swept: {report:?}"
    );
    assert!(
        !report.swept_runs.iter().any(|run| run == first.run_tag()),
        "the conflicting group must not be swept: {report:?}"
    );
    assert!(
        harness
            .api
            .server_ids()
            .contains(&String::from("srv-conflict")),
        "the conflicting server must remain untouched"
    );
    assert!(
        !harness
            .api
            .server_ids()
            .contains(&String::from("srv-healthy")),
        "the consistent server must be removed"
    );
    Ok(())
}

/// Scenario: an expired server's root carries another run's production tag
/// pair.
///
/// Invariant: the sweep reports a conflict and retains the server instead of
/// re-tagging and deleting a root volume owned by another run.
#[rstest]
#[tokio::test]
async fn a_root_owned_by_another_run_is_not_retagged_or_deleted() -> Result<()> {
    let harness = Harness::new().await?;
    let expired = identity_at(11, 100)?;
    let owner = identity_at(12, 5_000)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-foreign-root",
            project: "proj",
            state: "stopped",
            tags: expired.tags(),
            with_cache: false,
        },
    );
    {
        let mut locked = harness.api.lock();
        let root = locked
            .instance_volumes
            .get_mut("srv-foreign-root-root")
            .expect("the seeded root must exist");
        root.tags = owner.tags();
        let server_root = locked
            .servers
            .get_mut("srv-foreign-root")
            .and_then(|server| server.volumes.get_mut("0"))
            .expect("the seeded server root attachment must exist");
        server_root.tags = owner.tags();
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(
        report.failures.iter().any(|residual| residual
            .cause
            .contains("root volume srv-foreign-root-root carries conflicting production tags")),
        "{report:?}"
    );
    assert!(
        harness
            .api
            .server_ids()
            .contains(&String::from("srv-foreign-root")),
        "the server must be retained"
    );
    let updates = harness.api.lock().tag_updates.clone();
    assert!(
        updates.iter().all(|update| {
            update.path != "/instance/v1/zones/zone/volumes/srv-foreign-root-root"
        }),
        "the foreign root must not be re-tagged: {updates:?}"
    );
    Ok(())
}
