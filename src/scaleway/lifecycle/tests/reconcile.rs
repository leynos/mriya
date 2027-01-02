//! Tests for reconciliation of ambiguous creates by allocation tag.

use std::time::Duration;

use anyhow::Result;
use rstest::rstest;
use tokio::sync::oneshot;

use super::{
    backend_fixture,
    http_stub::{Reply, StubApi, with_stub},
};
use crate::{
    ownership::{AllocationScope, AllocationTag},
    run_control::RunControl,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// The collection in a reconciliation listing response.
#[derive(Clone, Copy, Debug)]
enum TaggedKind {
    /// Instances API servers.
    Server,
    /// Instances API volumes.
    Volume,
}

impl TaggedKind {
    /// The JSON key for this collection.
    fn collection(self) -> &'static str {
        match self {
            Self::Server => "servers",
            Self::Volume => "volumes",
        }
    }

    /// Adds the provider fields that differ between servers and volumes.
    fn add_fields(self, value: &mut serde_json::Value) {
        match self {
            Self::Server => {
                value["project"] = serde_json::json!("proj");
                value["state"] = serde_json::json!("stopped");
            }
            Self::Volume => value["volume_type"] = serde_json::json!("b_ssd"),
        }
    }
}

/// Builds one listing page from `items`.
fn page(kind: TaggedKind, items: Vec<serde_json::Value>) -> String {
    let mut object = serde_json::Map::new();
    object.insert(
        kind.collection().to_owned(),
        serde_json::Value::Array(items),
    );
    serde_json::Value::Object(object).to_string()
}

/// Builds a listing page for `entries`, each an `(id, allocation tag)` pair.
fn tagged_page(kind: TaggedKind, entries: &[(&str, &str)]) -> String {
    let items = entries
        .iter()
        .map(|(id, tag)| {
            let mut value = serde_json::json!({
                "id": id,
                "zone": "zone",
                "tags": [tag],
            });
            kind.add_fields(&mut value);
            value
        })
        .collect::<Vec<_>>();
    page(kind, items)
}

/// Builds an empty listing page for `kind`.
fn empty_page(kind: TaggedKind) -> String { page(kind, Vec::new()) }

/// Wraps a listing body in a successful reply.
fn ok(body: String) -> Reply { Reply::new(200, body) }

/// The reconciliation paths exercised by the table.
#[derive(Clone, Copy, Debug)]
enum ReconcileCase {
    /// One listing page contains the tagged server.
    ServerFound,
    /// One listing page contains two servers with the same tag.
    ServerAmbiguous,
    /// A later poll of the listing finds the tagged server.
    ServerPolled,
    /// A later poll of the volume listing finds the tagged volume.
    VolumePolled,
}

impl ReconcileCase {
    /// Returns the pages the provider serves for this case.
    fn pages(self, tag: &str) -> Vec<String> {
        match self {
            Self::ServerFound => vec![
                tagged_page(TaggedKind::Server, &[("srv-1", tag)]),
                empty_page(TaggedKind::Server),
            ],
            Self::ServerAmbiguous => vec![
                tagged_page(TaggedKind::Server, &[("srv-1", tag), ("srv-2", tag)]),
                empty_page(TaggedKind::Server),
            ],
            Self::ServerPolled => vec![
                empty_page(TaggedKind::Server),
                tagged_page(TaggedKind::Server, &[("srv-1", tag)]),
                empty_page(TaggedKind::Server),
            ],
            Self::VolumePolled => vec![
                empty_page(TaggedKind::Volume),
                empty_page(TaggedKind::Volume),
                empty_page(TaggedKind::Volume),
                tagged_page(TaggedKind::Volume, &[("vol-1", tag)]),
                empty_page(TaggedKind::Volume),
            ],
        }
    }

    /// Whether this case finds a volume rather than a server.
    fn finds_volume(self) -> bool { matches!(self, Self::VolumePolled) }

    /// Whether this case polls the listing rather than reading it once.
    fn polls(self) -> bool { matches!(self, Self::ServerPolled | Self::VolumePolled) }

    /// The identifier a successful case must return.
    fn expected_id(self) -> Option<&'static str> {
        match self {
            Self::ServerFound | Self::ServerPolled => Some("srv-1"),
            Self::ServerAmbiguous => None,
            Self::VolumePolled => Some("vol-1"),
        }
    }
}

#[rstest]
#[case::server_found(ReconcileCase::ServerFound)]
#[case::server_ambiguous(ReconcileCase::ServerAmbiguous)]
#[case::server_polled(ReconcileCase::ServerPolled)]
#[case::volume_polled(ReconcileCase::VolumePolled)]
#[tokio::test]
async fn reconciliation_finds_or_rejects_tagged_resources(
    backend_fixture: ScalewayBackend,
    #[case] case: ReconcileCase,
) -> Result<()> {
    let scope = AllocationScope::new("zone", "proj");
    let tag = AllocationTag::generate();
    let replies = case.pages(tag.as_str()).into_iter().map(ok).collect();
    let (result, _) = with_stub(backend_fixture, replies, async |backend| {
        if case.finds_volume() {
            backend
                .reconcile_volume(&tag, &scope)
                .await
                .map(|volume| volume.map(|found| found.id))
        } else if case.polls() {
            backend
                .reconcile_server(&tag, &scope)
                .await
                .map(|server| server.map(|found| found.id))
        } else {
            backend
                .find_server_by_tag(&tag, &scope)
                .await
                .map(|server| server.map(|found| found.id))
        }
    })
    .await?;

    match case.expected_id() {
        Some(expected) => assert_eq!(result?, Some(String::from(expected))),
        None => assert!(
            matches!(result, Err(ScalewayBackendError::AmbiguousOutcome { .. })),
            "{result:?}"
        ),
    }
    Ok(())
}

/// Reconciliation reads are pure queries: finding a tagged server or volume
/// must not mutate the run inventory, because recording is the command
/// caller's responsibility.
#[rstest]
#[case::server_polled(ReconcileCase::ServerPolled)]
#[case::server_found(ReconcileCase::ServerFound)]
#[case::volume_polled(ReconcileCase::VolumePolled)]
#[tokio::test]
async fn reconciliation_reads_leave_the_run_inventory_unchanged(
    backend_fixture: ScalewayBackend,
    #[case] case: ReconcileCase,
) -> Result<()> {
    let control = RunControl::new();
    let backend = backend_fixture.with_run_control(control.clone());
    let scope = AllocationScope::new("zone", "proj");
    let tag = AllocationTag::generate();
    let replies = case.pages(tag.as_str()).into_iter().map(ok).collect();
    let (result, _) = with_stub(backend, replies, async |stubbed| {
        if case.finds_volume() {
            stubbed
                .reconcile_volume(&tag, &scope)
                .await
                .map(|volume| volume.map(|found| found.id))
        } else if case.polls() {
            stubbed
                .reconcile_server(&tag, &scope)
                .await
                .map(|server| server.map(|found| found.id))
        } else {
            stubbed
                .find_server_by_tag(&tag, &scope)
                .await
                .map(|server| server.map(|found| found.id))
        }
    })
    .await?;
    assert_eq!(
        result?,
        case.expected_id().map(String::from),
        "the tagged resource must be returned"
    );
    assert!(
        control.known_resources().is_empty(),
        "a reconciliation read must not record resources: {:?}",
        control.known_resources()
    );
    Ok(())
}

/// A listing whose later page arrives after the deadline returns unresolved.
///
/// The delayed reply is gated: the test waits until its request reached the
/// stub, advances a paused clock past the deadline, and asserts the
/// reconciliation finishes before the reply is released.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_delayed_page_cannot_return_a_match_after_the_deadline(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::from_millis(50);
    backend_fixture.poll_interval = Duration::from_millis(5);
    let scope = AllocationScope::new("zone", "proj");
    let tag = AllocationTag::generate();
    let (held_tx, held) = oneshot::channel();
    let (release_tx, release) = oneshot::channel();
    let replies = vec![
        ok(tagged_page(
            TaggedKind::Server,
            &[("unrelated", "other-tag")],
        )),
        ok(tagged_page(TaggedKind::Server, &[("srv-1", tag.as_str())])).gated(held_tx, release),
    ];
    let stub = StubApi::start(replies).await?;
    backend_fixture.instance_api_base.clone_from(&stub.base_url);

    let call = tokio::spawn({
        let backend = backend_fixture.clone();
        let task_tag = tag.clone();
        let task_scope = scope.clone();
        async move { backend.reconcile_server(&task_tag, &task_scope).await }
    });
    held.await.expect("the delayed page request must arrive");
    tokio::time::advance(Duration::from_secs(1)).await;

    let result = tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .expect("reconciliation must finish at its deadline")
        .expect("the reconciliation task must not panic")?;
    assert!(
        result.is_none(),
        "a match arriving after the deadline must stay unresolved"
    );

    release_tx.send(()).ok();
    drop(stub);
    Ok(())
}

/// A volume match on the second provider type arriving late stays unresolved.
#[rstest]
#[tokio::test(start_paused = true)]
async fn a_late_volume_match_after_the_deadline_is_unresolved(
    mut backend_fixture: ScalewayBackend,
) -> Result<()> {
    backend_fixture.wait_timeout = Duration::from_millis(50);
    backend_fixture.poll_interval = Duration::from_millis(5);
    let scope = AllocationScope::new("zone", "proj");
    let tag = AllocationTag::generate();
    let (held_tx, held) = oneshot::channel();
    let (release_tx, release) = oneshot::channel();
    let replies = vec![
        ok(empty_page(TaggedKind::Volume)),
        ok(tagged_page(TaggedKind::Volume, &[("vol-1", tag.as_str())])).gated(held_tx, release),
    ];
    let stub = StubApi::start(replies).await?;
    backend_fixture.instance_api_base.clone_from(&stub.base_url);

    let call = tokio::spawn({
        let backend = backend_fixture.clone();
        let task_tag = tag.clone();
        let task_scope = scope.clone();
        async move { backend.reconcile_volume(&task_tag, &task_scope).await }
    });
    held.await.expect("the delayed volume request must arrive");
    tokio::time::advance(Duration::from_secs(1)).await;

    let result = tokio::time::timeout(Duration::from_secs(5), call)
        .await
        .expect("volume reconciliation must finish at its deadline")
        .expect("the reconciliation task must not panic")?;
    assert!(result.is_none(), "a late volume match must stay unresolved");

    release_tx.send(()).ok();
    drop(stub);
    Ok(())
}
