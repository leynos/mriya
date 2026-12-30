//! Expiry sweep behaviour when an owned resource already carries the tags.
//!
//! A root or dynamic address tagged with the exact production pair needs no
//! second PATCH: the sweep recognizes the established ownership, skips the
//! redundant update, and proceeds directly to deletion.

use anyhow::Result;
use rstest::rstest;

use super::expiry_sweep_support::{Harness, NOW, SeedRun, identity_at, scope, seed_run};
use crate::scaleway::sweep_expired_runs;

/// Scenario: an expired server's root and dynamic address already carry the
/// exact production tag pair.
///
/// Invariant: the sweep deletes the server and root without re-tagging either,
/// proving it recognizes ownership already established and does not send
/// redundant PATCH requests.
#[rstest]
#[tokio::test]
async fn an_expired_run_with_already_tagged_root_and_address_is_not_retagged() -> Result<()> {
    let harness = Harness::new().await?;
    let identity = identity_at(31, 100)?;
    seed_run(
        &harness.api,
        SeedRun {
            server_id: "srv-tagged",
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
            .get_mut("srv-tagged-root")
            .expect("the seeded root must exist");
        root.tags = identity.tags();
        let server_root = locked
            .servers
            .get_mut("srv-tagged")
            .and_then(|server| server.volumes.get_mut("0"))
            .expect("the seeded server root attachment must exist");
        server_root.tags = identity.tags();
        let ip = locked
            .ips
            .get_mut("srv-tagged-ip")
            .expect("the seeded address must exist");
        ip.tags = identity.tags();
    }

    let report = sweep_expired_runs(&harness.backend, &scope(), NOW).await;

    assert!(report.is_clean(), "{report:?}");
    assert!(
        harness.api.server_ids().is_empty(),
        "the server must be gone"
    );
    assert!(
        harness.api.ip_ids().is_empty(),
        "the dynamic address must be released"
    );
    let state = harness.api.lock();
    assert!(
        !state.instance_volumes.contains_key("srv-tagged-root"),
        "the pre-tagged root volume must be deleted: {:?}",
        state.instance_volumes.keys().collect::<Vec<_>>()
    );
    drop(state);
    let updates = harness.api.lock().tag_updates.clone();
    assert!(
        updates.is_empty(),
        "a root and address already tagged must not be re-tagged: {updates:?}"
    );
    Ok(())
}
