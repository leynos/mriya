//! Tests for reconciliation of ambiguous creates by allocation tag.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, with_stub},
};
use crate::{
    ownership::{AllocationScope, AllocationTag},
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

fn tagged_server_page(entries: &[(&str, &str)]) -> String {
    let servers = entries
        .iter()
        .map(|(id, tag)| {
            serde_json::json!({
                "id": id,
                "zone": "zone",
                "project": "proj",
                "state": "stopped",
                "tags": [tag],
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({ "servers": servers }).to_string()
}

fn tagged_volume_page(entries: &[(&str, &str)]) -> String {
    let volumes = entries
        .iter()
        .map(|(id, tag)| {
            serde_json::json!({
                "id": id,
                "zone": "zone",
                "volume_type": "b_ssd",
                "tags": [tag],
            })
        })
        .collect::<Vec<_>>();
    serde_json::json!({ "volumes": volumes }).to_string()
}

fn empty_volumes() -> Reply {
    Reply {
        status: 200,
        body: String::from(r#"{"volumes":[]}"#),
    }
}

#[rstest]
#[tokio::test]
async fn a_single_tagged_server_is_found(backend_fixture: ScalewayBackend) -> Result<()> {
    let scope = AllocationScope::new("zone", "proj");
    let tag = AllocationTag::generate();
    let (result, _) = with_stub(
        backend_fixture,
        vec![
            Reply {
                status: 200,
                body: tagged_server_page(&[("srv-1", tag.as_str())]),
            },
            Reply {
                status: 200,
                body: String::from(r#"{"servers":[]}"#),
            },
        ],
        async |backend| backend.find_server_by_tag(&tag, &scope).await,
    )
    .await?;

    assert_eq!(result?.map(|server| server.id), Some(String::from("srv-1")));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn two_tagged_servers_are_ambiguous(backend_fixture: ScalewayBackend) -> Result<()> {
    let scope = AllocationScope::new("zone", "proj");
    let tag = AllocationTag::generate();
    let (result, _) = with_stub(
        backend_fixture,
        vec![
            Reply {
                status: 200,
                body: tagged_server_page(&[("srv-1", tag.as_str()), ("srv-2", tag.as_str())]),
            },
            Reply {
                status: 200,
                body: String::from(r#"{"servers":[]}"#),
            },
        ],
        async |backend| backend.find_server_by_tag(&tag, &scope).await,
    )
    .await?;

    let error = result.expect_err("two matches must be ambiguous");
    assert!(
        matches!(error, ScalewayBackendError::AmbiguousOutcome { .. }),
        "{error:?}"
    );
    Ok(())
}

#[rstest]
#[tokio::test]
async fn reconciliation_polls_until_a_server_appears(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let scope = AllocationScope::new("zone", "proj");
    let tag = AllocationTag::generate();
    let (result, _) = with_stub(
        backend_fixture,
        vec![
            Reply {
                status: 200,
                body: String::from(r#"{"servers":[]}"#),
            },
            Reply {
                status: 200,
                body: tagged_server_page(&[("srv-1", tag.as_str())]),
            },
            Reply {
                status: 200,
                body: String::from(r#"{"servers":[]}"#),
            },
        ],
        async |backend| backend.reconcile_server(&tag, &scope).await,
    )
    .await?;

    assert_eq!(result?.map(|server| server.id), Some(String::from("srv-1")));
    Ok(())
}

#[rstest]
#[tokio::test]
async fn reconciliation_polls_until_a_volume_appears(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let scope = AllocationScope::new("zone", "proj");
    let tag = AllocationTag::generate();
    let (result, _) = with_stub(
        backend_fixture,
        vec![
            empty_volumes(),
            empty_volumes(),
            empty_volumes(),
            Reply {
                status: 200,
                body: tagged_volume_page(&[("vol-1", tag.as_str())]),
            },
            empty_volumes(),
        ],
        async |backend| backend.reconcile_volume(&tag, &scope).await,
    )
    .await?;

    assert_eq!(result?.map(|volume| volume.id), Some(String::from("vol-1")));
    Ok(())
}
