//! Loopback tests for the dedicated Instances detach endpoint.
//!
//! Detach names one volume and must keep the root entry. The response is
//! verified before the Block Storage status wait, so a still-attached cache
//! cannot look detached.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    handle,
    http_stub::{Reply, request_body, request_url, with_stub},
    provision::{action_ok, attached_instance, deleted},
    volume_attach::{CACHE_ID, available_volume, detached_server, rejected, server_with},
};
use crate::{
    backend::InstanceHandle,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Scenario: detaching the cache.
///
/// Invariant: the POST names only the volume, the returned map keeps the root,
/// and the backend then waits for `available`.
#[rstest]
#[tokio::test]
async fn detach_volume_posts_the_id_and_waits_for_available(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![attached_instance(), detached_server(), available_volume()],
        async |backend| backend.detach_volume(&handle, CACHE_ID).await,
    )
    .await?;
    result?;

    let detach = requests.get(1).expect("detach request missing");
    assert!(detach.starts_with("POST "), "{detach}");
    assert_eq!(
        request_url(detach)?.path(),
        "/instance/v1/zones/zone/servers/id/detach-volume"
    );
    assert_eq!(
        request_body(detach)?,
        serde_json::json!({"volume_id": CACHE_ID})
    );

    let status_read = requests.get(2).expect("status read missing");
    assert_eq!(
        request_url(status_read)?.path(),
        format!("/block/v1/zones/zone/volumes/{CACHE_ID}")
    );
    Ok(())
}

/// Scenario: the provider rejects a detachment.
///
/// Invariant: the error names both resources and carries the provider body.
#[rstest]
#[tokio::test]
async fn detach_volume_reports_a_provider_rejection(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, _) = with_stub(
        backend_fixture,
        vec![attached_instance(), rejected()],
        async |backend| backend.detach_volume(&handle, CACHE_ID).await,
    )
    .await?;

    assert_eq!(
        result.expect_err("a rejected detach must fail"),
        ScalewayBackendError::VolumeDetachFailed {
            volume_id: String::from(CACHE_ID),
            instance_id: String::from("id"),
            status: 400,
            message: rejected().body,
        }
    );
    Ok(())
}

/// Scenario: a detachment response violates the contract.
///
/// Invariant: a surviving cache entry or a missing root fails as
/// `VolumeDetachFailed` with a message naming the violated rule.
#[rstest]
#[case::surviving_cache(
    serde_json::json!({
        "0": {"id": "root-id", "volume_type": "sbs_volume"},
        "1": {"id": CACHE_ID, "volume_type": "sbs_volume"},
    }),
    "still present",
)]
#[case::missing_root(serde_json::json!({}), "root volume")]
#[tokio::test]
async fn detach_volume_rejects_an_invalid_response(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] body: serde_json::Value,
    #[case] needle: &str,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![attached_instance(), server_with(&body)],
        async |backend| backend.detach_volume(&handle, CACHE_ID).await,
    )
    .await?;

    let error = result.expect_err("an invalid detach response must fail");
    let rendered = format!("{error:?}");
    assert!(
        matches!(
            error,
            ScalewayBackendError::VolumeDetachFailed { ref message, .. }
                if message.contains(needle)
        ),
        "{rendered}"
    );
    assert_eq!(requests.len(), 2);
    Ok(())
}

/// Scenario: ordered teardown of a server with a cache volume.
///
/// Invariant: the server is powered off, the cache is detached, the volume is
/// confirmed `available`, and only then is the server deleted. A backend that
/// deleted the server first would destroy the attached volume.
#[rstest]
#[tokio::test]
async fn teardown_instance_stops_detaches_waits_and_then_deletes(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            running_instance(),
            empty_list(),
            action_ok(),
            stopped_instance(),
            empty_list(),
            attached_instance(),
            detached_server(),
            available_volume(),
            deleted(),
            empty_list(),
        ],
        async |backend| {
            backend
                .teardown_instance(&handle, Some(CACHE_ID))
                .await
                .map_err(|failure| failure.source)
        },
    )
    .await?;
    result?;

    let paths = requests
        .iter()
        .map(|request| -> Result<String> {
            let method = request.split_whitespace().next().unwrap_or_default();
            Ok(format!("{method} {}", request_url(request)?.path()))
        })
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(
        paths,
        vec![
            "GET /instance/v1/zones/zone/servers".to_owned(),
            "GET /instance/v1/zones/zone/servers".to_owned(),
            "POST /instance/v1/zones/zone/servers/id/action".to_owned(),
            "GET /instance/v1/zones/zone/servers".to_owned(),
            "GET /instance/v1/zones/zone/servers".to_owned(),
            "GET /instance/v1/zones/zone/servers/id".to_owned(),
            "POST /instance/v1/zones/zone/servers/id/detach-volume".to_owned(),
            format!("GET /block/v1/zones/zone/volumes/{CACHE_ID}"),
            "DELETE /instance/v1/zones/zone/servers/id".to_owned(),
            "GET /instance/v1/zones/zone/servers".to_owned(),
        ]
    );
    Ok(())
}

/// Scenario: a detach response still holding the cache.
///
/// Invariant: teardown fails as `VolumeDetachRetainsServer` and sends no
/// DELETE, so the server protects the attached volume.
#[rstest]
#[tokio::test]
async fn teardown_instance_retains_the_server_when_the_cache_survives(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let survivals = server_with(&serde_json::json!({
        "0": {"id": "root", "volume_type": "sbs_volume"},
        "1": {"id": CACHE_ID, "volume_type": "sbs_volume"},
    }));
    let (result, requests) = with_stub(
        backend_fixture,
        vec![
            running_instance(),
            empty_list(),
            action_ok(),
            stopped_instance(),
            empty_list(),
            attached_instance(),
            survivals,
        ],
        async |backend| {
            backend
                .teardown_instance(&handle, Some(CACHE_ID))
                .await
                .map_err(|failure| failure.source)
        },
    )
    .await?;

    let failure = result.expect_err("a surviving cache must retain the server");
    assert!(matches!(
        failure,
        ScalewayBackendError::VolumeDetachRetainsServer { .. }
    ));
    assert!(
        requests
            .iter()
            .all(|request| !request.starts_with("DELETE ")),
        "no DELETE may follow a failed detach: {requests:?}"
    );
    Ok(())
}

/// A running single-server listing.
fn running_instance() -> Reply {
    Reply::new(
        200,
        include_str!("fixtures/listed-instance.json").to_owned(),
    )
}

/// An empty server listing, reported once the server is gone.
fn empty_list() -> Reply { Reply::new(200, String::from("{\"servers\":[]}")) }

/// A stopped single-server listing.
fn stopped_instance() -> Reply {
    Reply::new(
        200,
        include_str!("fixtures/listed-stopped-instance.json").to_owned(),
    )
}

/// Scenario: the instance report's root entry is absent or malformed.
///
/// Invariant: detach refuses before sending the POST, so the response check
/// cannot accept an unrelated root and a malformed entry is not misreported
/// as absence.
#[rstest]
#[case::absent(serde_json::json!({}), "usable root volume")]
#[case::malformed(
    serde_json::json!({"boot": true}),
    "could not be decoded"
)]
#[tokio::test]
async fn detach_volume_refuses_an_unusable_root_report(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] volumes: serde_json::Value,
    #[case] needle: &str,
) -> Result<()> {
    let (result, requests) = with_stub(
        backend_fixture,
        vec![server_with(&volumes)],
        async |backend| backend.detach_volume(&handle, CACHE_ID).await,
    )
    .await?;

    let error = result.expect_err("an unusable root report must be refused");
    let ScalewayBackendError::VolumeDetachFailed {
        status: 0, message, ..
    } = error
    else {
        panic!("expected a pre-request refusal, got {error:?}");
    };
    assert!(message.contains(needle), "{message}");
    assert_eq!(requests.len(), 1, "no POST may follow the refusal");
    Ok(())
}

/// Scenario: the provider rejects the instance read.
///
/// Invariant: the read's denial is reported as a provider error and no POST
/// follows, so a caller that cannot see the instance never detaches blindly.
#[rstest]
#[tokio::test]
async fn detach_volume_reports_a_rejected_instance_read(
    backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let (result, requests) = with_stub(backend_fixture, vec![rejected()], async |backend| {
        backend.detach_volume(&handle, CACHE_ID).await
    })
    .await?;

    assert!(matches!(
        result.expect_err("a rejected read cannot be detached"),
        ScalewayBackendError::Provider { .. }
    ));
    assert_eq!(requests.len(), 1, "no POST may follow a rejected read");
    Ok(())
}
