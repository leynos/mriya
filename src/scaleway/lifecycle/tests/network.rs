//! Tests through the real lifecycle wrappers and a loopback Scaleway API.

use std::time::Duration;

use anyhow::{Context, Result};
use rstest::rstest;
use tokio::net::TcpListener;

use super::{
    backend_fixture,
    handle,
    http_stub::{Reply, StubApi, request_url},
};
use crate::{
    backend::{Backend, InstanceHandle},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        types::{Action, Zone},
    },
};

/// Represents a successful provider response with no listed instances.
fn empty_list() -> Reply {
    Reply {
        status: 200,
        body: String::from("{\"servers\":[]}"),
    }
}

/// Loads the complete server response fixture expected by the Scaleway SDK.
fn listed_instance() -> Reply {
    Reply {
        status: 200,
        body: include_str!("fixtures/listed-instance.json").to_owned(),
    }
}

/// Loads the recorded SBS-rooted listing.
fn recorded_sbs_listing() -> Reply {
    Reply {
        status: 200,
        body: include_str!("fixtures/list-instance-sbs-recorded.json").to_owned(),
    }
}

/// Rewrites the recorded listing's public address.
///
/// The fixture carries a documentation address so it cannot be mistaken for a
/// live one. Readiness must connect to the loopback listener, so a test that
/// exercises it replaces only that field.
fn recorded_sbs_listing_with_address(address: &str) -> Result<Reply> {
    let mut body: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/list-instance-sbs-recorded.json"))
            .context("recorded list fixture is JSON")?;
    *body
        .pointer_mut("/servers/0/public_ip/address")
        .context("recorded list fixture has no public address")? =
        serde_json::Value::String(address.to_owned());
    Ok(Reply {
        status: 200,
        body: serde_json::to_string(&body)?,
    })
}

/// The handle the recorded listing names.
fn recorded_handle() -> InstanceHandle {
    InstanceHandle {
        id: String::from("srv-sbs-recorded"),
        zone: String::from("zone"),
        boot_volume: None,
    }
}

/// Represents a structured provider denial for error-preservation checks.
fn provider_error() -> Reply {
    Reply {
        status: 403,
        body: String::from("{\"type\":\"denied\",\"message\":\"no access\"}"),
    }
}

/// One listing shape `fetch_instance` must map, with what it must yield.
struct FetchCase {
    /// Provider listing the poll receives.
    listing: Reply,
    /// Handle naming the instance that listing describes.
    handle: InstanceHandle,
    /// Identifier the snapshot must carry.
    id: &'static str,
    /// Action the snapshot must carry.
    action: &'static str,
    /// Public address the snapshot must carry.
    address: &'static str,
}

impl FetchCase {
    /// Builds the synthetic listing case.
    fn synthetic() -> Self {
        Self {
            listing: listed_instance(),
            handle: handle(),
            id: "id",
            action: "reboot",
            address: "127.0.0.1",
        }
    }

    /// Builds the recorded SBS-rooted listing case.
    fn recorded() -> Self {
        Self {
            listing: recorded_sbs_listing(),
            handle: recorded_handle(),
            id: "srv-sbs-recorded",
            action: "poweroff",
            address: "192.0.2.10",
        }
    }
}

/// Scenario: polling maps a listing into the snapshot it consumes, for both the
/// synthetic and the recorded SBS-rooted shape.
///
/// Invariant: each request is an authenticated GET against the substitutable
/// base with the instance filter, a page size of one, and an increasing page
/// number. The recorded shape adds a root entry with no `name` and
/// `size: null`, which must not change the mapped snapshot.
#[rstest]
#[case::synthetic(FetchCase::synthetic())]
#[case::recorded(FetchCase::recorded())]
#[tokio::test]
async fn fetch_instance_maps_the_provider_snapshot(
    mut backend_fixture: ScalewayBackend,
    #[case] case: FetchCase,
) -> Result<()> {
    let FetchCase {
        listing,
        handle,
        id,
        action,
        address,
    } = case;
    let stub = StubApi::start(vec![listing, empty_list()]).await?;
    backend_fixture.instance_api_base.clone_from(&stub.base_url);
    let snapshot = backend_fixture
        .fetch_instance(&handle)
        .await?
        .context("instance missing")?;
    assert_eq!(snapshot.id.as_str(), id);
    assert_eq!(snapshot.state.as_str(), "running");
    assert_eq!(snapshot.allowed_actions, vec![Action::from(action)]);
    assert_eq!(snapshot.public_ip.as_deref(), Some(address));
    let requests = stub.finish().await?;
    assert_eq!(requests.len(), 2);
    for (index, request) in requests.iter().enumerate() {
        assert!(request.starts_with("GET "), "{request}");
        assert!(
            request
                .to_ascii_lowercase()
                .contains("x-auth-token: dummy\r\n")
        );
        let url = request_url(request)?;
        assert_eq!(url.path(), "/instance/v1/zones/zone/servers");
        let query = url
            .query_pairs()
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(query.get("servers").map(AsRef::as_ref), Some(id));
        assert_eq!(query.get("per_page").map(AsRef::as_ref), Some("1"));
        assert_eq!(
            query.get("page").map(AsRef::as_ref),
            Some((index + 1).to_string().as_str())
        );
    }
    Ok(())
}

/// The listing shapes a readiness pass must accept.
#[derive(Clone, Copy)]
enum ReadinessListing {
    /// The synthetic full provider shape.
    Synthetic,
    /// The recorded SBS-rooted shape.
    Recorded,
}

impl ReadinessListing {
    /// Builds the listing and the handle it describes, pointing its address at
    /// the loopback listener.
    ///
    /// # Errors
    ///
    /// Returns the reason when the recorded fixture cannot be read or encoded.
    fn case(self) -> Result<(Reply, InstanceHandle)> {
        match self {
            Self::Synthetic => Ok((listed_instance(), handle())),
            Self::Recorded => Ok((
                recorded_sbs_listing_with_address("127.0.0.1")?,
                recorded_handle(),
            )),
        }
    }
}

/// Scenario: readiness through provider polling and a listening loopback SSH
/// port, for both the synthetic and the recorded listing shape.
///
/// Invariant: the snapshot maps to the loopback address, the SSH probe reaches
/// the listener, and polling stops at the empty page. The recorded shape adds
/// a root entry with no `name` and `size: null`, which must not change the
/// readiness outcome.
#[rstest]
#[case::synthetic(ReadinessListing::Synthetic)]
#[case::recorded(ReadinessListing::Recorded)]
#[tokio::test]
async fn wait_for_ready_fetches_and_checks_ssh(
    mut backend_fixture: ScalewayBackend,
    #[case] listing: ReadinessListing,
) -> Result<()> {
    let (reply, handle) = listing.case()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let stub = StubApi::start(vec![reply, empty_list()]).await?;
    backend_fixture.instance_api_base.clone_from(&stub.base_url);
    backend_fixture.ssh_port = address.port();
    backend_fixture.wait_timeout = Duration::from_secs(2);
    let networking = backend_fixture.wait_for_ready(&handle).await?;
    assert_eq!(networking.public_ip, address.ip());
    assert_eq!(networking.ssh_port, address.port());
    let accepted = tokio::time::timeout(Duration::from_secs(2), listener.accept()).await??;
    drop(accepted);
    assert_eq!(stub.finish().await?.len(), 2);
    Ok(())
}

/// Checks DELETE followed by polling for absence or a residual-resource
/// timeout.
#[rstest]
#[case::gone(false)]
#[case::residual(true)]
#[tokio::test]
async fn destroy_deletes_then_waits_for_disappearance(
    mut backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
    #[case] residual: bool,
) -> Result<()> {
    let mut replies = vec![Reply {
        status: 204,
        body: String::new(),
    }];
    if residual {
        replies.push(listed_instance());
    }
    replies.push(empty_list());
    let stub = StubApi::start(replies).await?;
    backend_fixture.instance_api_base.clone_from(&stub.base_url);
    // One initial fetch completes before the budget; the next tick is beyond
    // it, so a remaining resource must fail instead of skipping polling.
    backend_fixture.wait_timeout = Duration::from_secs(2);
    if residual {
        backend_fixture.poll_interval = Duration::from_secs(3);
    }
    let result = backend_fixture.destroy(handle).await;
    if residual {
        assert!(
            matches!(result, Err(ScalewayBackendError::ResidualResource { ref instance_id }) if instance_id == "id"),
            "{result:?}"
        );
    } else {
        result?;
    }
    let requests = stub.finish().await?;
    let first = requests.first().context("DELETE missing")?;
    assert!(
        first.starts_with("DELETE /instance/v1/zones/zone/servers/id "),
        "{first}"
    );
    assert!(
        requests
            .iter()
            .skip(1)
            .all(|request| request.starts_with("GET "))
    );
    assert_eq!(requests.len(), if residual { 3 } else { 2 });
    Ok(())
}

/// Ensures structured provider errors remain visible to lifecycle callers.
#[rstest]
#[tokio::test]
async fn fetch_instance_preserves_provider_errors(
    mut backend_fixture: ScalewayBackend,
    handle: InstanceHandle,
) -> Result<()> {
    let stub = StubApi::start(vec![provider_error()]).await?;
    backend_fixture.instance_api_base.clone_from(&stub.base_url);
    let result = backend_fixture.fetch_instance(&handle).await;
    assert!(
        matches!(result, Err(ScalewayBackendError::Provider { ref message }) if message == "Api: denied - no access"),
        "{result:?}"
    );
    assert_eq!(stub.finish().await?.len(), 1);
    Ok(())
}

/// Checks that the power-on wrapper sends the expected action request locally.
#[rstest]
#[tokio::test]
async fn power_on_uses_the_stubbed_action_endpoint(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    let stub = StubApi::start(vec![Reply {
        status: 202,
        body: String::from("{}"),
    }])
    .await?;
    backend_fixture.instance_api_base.clone_from(&stub.base_url);
    let snapshot = super::snapshot("id", "stopped", [Action::from("poweron")], None);
    backend_fixture
        .power_on_if_needed(&Zone::from("zone"), &snapshot)
        .await?;
    let requests = stub.finish().await?;
    assert_eq!(requests.len(), 1);
    let request = requests.first().context("action request missing")?;
    assert!(
        request.starts_with("POST /instance/v1/zones/zone/servers/id/action "),
        "{request}"
    );
    assert!(request.ends_with("{\"action\":\"poweron\"}"), "{request}");
    Ok(())
}
