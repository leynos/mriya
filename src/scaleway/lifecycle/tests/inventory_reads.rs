//! Inventory and listing reads with their local filters and identity checks.
//!
//! An inventory is the before-and-after evidence that a run left nothing
//! behind, so it must list every kind unfiltered. A presence check must reject
//! a response that names another resource instead of reporting this one gone.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::{Reply, StubApi},
};
use crate::{
    ownership::ResourceRef,
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{ListQuery, models::Presence},
    },
};

/// Points `backend` at a stub scripting `replies` in order.
async fn stub_backend(
    mut backend: ScalewayBackend,
    replies: Vec<Reply>,
) -> Result<(ScalewayBackend, StubApi)> {
    let stub = StubApi::start(replies).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    Ok((backend, stub))
}

#[rstest]
#[tokio::test]
async fn inventory_lists_every_resource_kind(backend_fixture: ScalewayBackend) -> Result<()> {
    let replies = vec![
        Reply::new(
            200,
            r#"{"servers":[{"id":"srv-1","zone":"zone","project":"proj"}]}"#,
        ),
        Reply::new(200, r#"{"servers":[]}"#),
        Reply::new(
            200,
            r#"{"volumes":[{"id":"vol-a","volume_type":"l_ssd","zone":"zone"}]}"#,
        ),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(
            200,
            r#"{"volumes":[{"id":"vol-b","volume_type":"b_ssd","zone":"zone"}]}"#,
        ),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(
            200,
            r#"{"volumes":[{"id":"vol-c","status":"available","zone":"zone","project_id":"proj"}]}"#,
        ),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, r#"{"ips":[{"id":"ip-1","address":"10.0.0.1"}]}"#),
        Reply::new(200, r#"{"ips":[]}"#),
    ];
    let (backend, stub) = stub_backend(backend_fixture, replies).await?;

    let inventory = backend
        .inventory(&crate::ownership::AllocationScope::new("zone", "proj"))
        .await
        .expect("the inventory reads every kind");

    assert_eq!(
        inventory.servers,
        vec![ResourceRef::server("srv-1", "zone")]
    );
    assert_eq!(
        inventory.instance_volumes,
        vec![
            ResourceRef::instance_volume("vol-a", "zone"),
            ResourceRef::instance_volume("vol-b", "zone"),
        ]
    );
    assert_eq!(
        inventory.block_volumes,
        vec![ResourceRef::block_volume("vol-c", "zone")]
    );
    assert_eq!(
        inventory.public_ips,
        vec![ResourceRef::public_ip("ip-1", "zone", false)]
    );
    assert_eq!(inventory.len(), 5);
    assert!(!inventory.is_empty());
    let kinds = inventory
        .all()
        .into_iter()
        .map(|resource| resource.kind().as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        vec![
            "block-volume",
            "instance-volume",
            "instance-volume",
            "public-ip",
            "server",
        ]
    );
    let requests = stub.finish().await?;
    assert_eq!(requests.len(), 10);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn list_servers_filters_by_zone_project_and_tag(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(
            200,
            concat!(
                r#"{"servers":["#,
                r#"{"id":"wrong-zone","zone":"other","project":"proj","tags":["wanted"]},"#,
                r#"{"id":"wrong-project","zone":"zone","project":"other","tags":["wanted"]},"#,
                r#"{"id":"wrong-tag","zone":"zone","project":"proj","tags":["other"]},"#,
                r#"{"id":"match","zone":"zone","project":"proj","tags":["wanted"]}]}"#,
            ),
        ),
        Reply::new(200, r#"{"servers":[]}"#),
    ];
    let (backend, stub) = stub_backend(backend_fixture, replies).await?;

    let servers = backend
        .list_servers(ListQuery {
            zone: "zone",
            project_id: "proj",
            tag: Some("wanted"),
        })
        .await
        .expect("the listing succeeds");

    assert_eq!(
        servers
            .iter()
            .map(|server| server.id.as_str())
            .collect::<Vec<_>>(),
        vec!["match"]
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn list_block_volumes_filters_by_zone_project_and_tag(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(
            200,
            concat!(
                r#"{"volumes":["#,
                r#"{"id":"wrong-zone","zone":"other","project_id":"proj","status":"available"},"#,
                r#"{"id":"wrong-project","zone":"zone","project_id":"other","status":"available"},"#,
                r#"{"id":"match","zone":"zone","project_id":"proj","status":"available"}]}"#,
            ),
        ),
        Reply::new(200, r#"{"volumes":[]}"#),
    ];
    let (backend, stub) = stub_backend(backend_fixture, replies).await?;

    let volumes = backend
        .list_block_volumes(ListQuery {
            zone: "zone",
            project_id: "proj",
            tag: None,
        })
        .await
        .expect("the listing succeeds");

    assert_eq!(
        volumes
            .iter()
            .map(|volume| volume.id.as_str())
            .collect::<Vec<_>>(),
        vec!["match"]
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn list_instance_volumes_merges_both_provider_types(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(
            200,
            r#"{"volumes":[{"id":"vol-a","volume_type":"l_ssd","zone":"zone"}]}"#,
        ),
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(
            200,
            r#"{"volumes":[{"id":"vol-a","volume_type":"b_ssd","zone":"zone"},{"id":"vol-b","volume_type":"b_ssd","zone":"zone"}]}"#,
        ),
        Reply::new(200, r#"{"volumes":[]}"#),
    ];
    let (backend, stub) = stub_backend(backend_fixture, replies).await?;

    let volumes = backend
        .list_instance_volumes(ListQuery {
            zone: "zone",
            project_id: "proj",
            tag: None,
        })
        .await
        .expect("the listing succeeds");

    // vol-a is reported by both provider types and must appear once.
    assert_eq!(
        volumes
            .iter()
            .map(|volume| volume.id.as_str())
            .collect::<Vec<_>>(),
        vec!["vol-a", "vol-b"]
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_instance_volume_read_must_name_the_requested_volume(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let reply = vec![Reply::new(200, r#"{"volume":{"id":"other"}}"#)];
    let (backend, stub) = stub_backend(backend_fixture, reply).await?;

    let result = backend
        .instance_volume_presence(&ResourceRef::instance_volume("vol-1", "zone"), "proj")
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message }) if message.contains("returned other")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_instance_volume_read_must_agree_with_the_zone(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let reply = vec![Reply::new(
        200,
        r#"{"volume":{"id":"vol-1","zone":"other"}}"#,
    )];
    let (backend, stub) = stub_backend(backend_fixture, reply).await?;

    let result = backend
        .instance_volume_presence(&ResourceRef::instance_volume("vol-1", "zone"), "proj")
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message }) if message.contains("is in zone other")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_instance_volume_read_must_agree_with_the_project(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let reply = vec![Reply::new(
        200,
        r#"{"volume":{"id":"vol-1","zone":"zone","project":"other"}}"#,
    )];
    let (backend, stub) = stub_backend(backend_fixture, reply).await?;

    let result = backend
        .instance_volume_presence(&ResourceRef::instance_volume("vol-1", "zone"), "proj")
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message })
                if message.contains("is in project other")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn an_instance_volume_listing_must_agree_with_the_project(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(404, "gone"),
        Reply::new(
            200,
            r#"{"volumes":[{"id":"vol-1","volume_type":"l_ssd","zone":"zone","project":"other"}]}"#,
        ),
        // The terminal page of the first provider type, then the second type.
        Reply::new(200, r#"{"volumes":[]}"#),
        Reply::new(200, r#"{"volumes":[]}"#),
    ];
    let (backend, stub) = stub_backend(backend_fixture, replies).await?;

    let result = backend
        .instance_volume_presence(&ResourceRef::instance_volume("vol-1", "zone"), "proj")
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message })
                if message.contains("is in project other")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_block_volume_read_must_agree_with_the_project(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let reply = vec![Reply::new(
        200,
        r#"{"id":"vol-1","status":"available","zone":"zone","project_id":"other"}"#,
    )];
    let (backend, stub) = stub_backend(backend_fixture, reply).await?;

    let result = backend
        .block_volume_presence(&ResourceRef::block_volume("vol-1", "zone"), "proj")
        .await;

    assert!(
        matches!(
            result,
            Err(ScalewayBackendError::Provider { ref message }) if message.contains("project other")
        ),
        "{result:?}"
    );
    drop(stub);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_present_ip_is_reported_and_a_mismatched_one_is_an_error(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let replies = vec![
        Reply::new(200, r#"{"ip":{"id":"ip-1","address":"10.0.0.1"}}"#),
        Reply::new(200, r#"{"ip":{"id":"other"}}"#),
    ];
    let (backend, stub) = stub_backend(backend_fixture, replies).await?;

    let present = backend
        .ip_presence(&ResourceRef::public_ip("ip-1", "zone", true), "proj")
        .await;
    let mismatched = backend
        .ip_presence(&ResourceRef::public_ip("ip-1", "zone", true), "proj")
        .await;

    assert!(matches!(present, Ok(Presence::Present(_))), "{present:?}");
    assert!(
        matches!(
            mismatched,
            Err(ScalewayBackendError::Provider { ref message }) if message.contains("returned other")
        ),
        "{mismatched:?}"
    );
    let requests = stub.finish().await?;
    assert_eq!(requests.len(), 2);
    Ok(())
}
