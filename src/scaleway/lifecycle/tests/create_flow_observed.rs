//! Create-flow cases whose ledger is observed at the provider request boundary.
//!
//! These cases assert that a recovered server is already durable when the
//! rollback DELETE reaches the provider, not merely when `create` returns.

use std::sync::{Arc, atomic::Ordering};

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    backend_fixture,
    create_flow::{
        REQUEST_ZONE,
        catalogue_reply,
        delete_reply,
        empty_image_page,
        image_page,
        request_ledger,
    },
    create_flow_probe::{
        ObservedCreate,
        run_create_with_ledger_observed,
        server_recorded_at_delete,
    },
    create_flow_recovery::{unreadable_create_response, verified_absent},
    http_stub::request_url,
};
use crate::{
    bench::lifecycle::{LifecycleEvent, RecordingSink},
    ownership::ResourceKind,
    scaleway::{ScalewayBackend, ScalewayBackendError},
};

/// Scenario: the provider creates a server but answers with a body that does
/// not decode.
///
/// Invariant: the recovered identifier is recorded durably before the delete,
/// the DELETE targets that zone and server, and the result depends on whether
/// the rollback could be verified. An accepted delete is followed by an
/// identity-checked read that confirms absence; a rejected delete leaves the
/// outcome unknown rather than claiming the server gone.
#[rstest]
#[case::delete_accepted(204, false)]
#[case::delete_rejected(500, true)]
#[tokio::test]
async fn a_parse_failure_records_before_rolling_back(
    backend_fixture: ScalewayBackend,
    #[case] delete_status: u16,
    #[case] expect_unknown: bool,
) -> Result<()> {
    let sink = Arc::new(RecordingSink::default());
    let ledger = request_ledger();
    let (observer, recorded_at_delete) = server_recorded_at_delete(&ledger, "srv-sbs-recorded");
    let mut replies = vec![
        catalogue_reply(),
        image_page(),
        empty_image_page(),
        unreadable_create_response(),
        delete_reply(delete_status),
    ];
    if !expect_unknown {
        replies.extend(verified_absent());
    }

    let (result, requests, events) = run_create_with_ledger_observed(
        backend_fixture,
        replies,
        ObservedCreate {
            ledger: ledger.clone(),
            sink,
            observer,
        },
    )
    .await?;
    let error = result.expect_err("a non-string state must fail the create");

    assert!(
        recorded_at_delete.load(Ordering::SeqCst),
        "the recovered server must be recorded when the DELETE arrives"
    );
    assert!(
        ledger
            .find(ResourceKind::Server, "srv-sbs-recorded")
            .is_some(),
        "the recovered server must be recorded before rollback"
    );

    let delete = requests.get(4).context("cleanup delete missing")?;
    assert!(delete.starts_with("DELETE "), "{delete}");
    assert_eq!(
        request_url(delete)?.path(),
        "/instance/v1/zones/fr-par-2/servers/srv-sbs-recorded"
    );

    if expect_unknown {
        assert!(
            matches!(error, ScalewayBackendError::AllocationOutcomeUnknown { .. }),
            "{error:?}"
        );
        assert_eq!(requests.len(), 5, "no verification follows a failed delete");
        assert!(ledger.has_unknown_outcome());
    } else {
        let ScalewayBackendError::UnreadableCreateResponse(details) = &error else {
            panic!("expected an unreadable-response failure, got {error:?}");
        };
        assert_eq!(details.server_id, "srv-sbs-recorded");
        assert_eq!(details.zone, REQUEST_ZONE);
        assert!(
            details.teardown_failure.is_none(),
            "a verified rollback has no teardown failure: {:?}",
            details.teardown_failure
        );
        assert_eq!(
            requests.len(),
            7,
            "delete and identity-checked absence run after the create"
        );
    }

    let [
        LifecycleEvent::AllocationUncertain {
            provider,
            location,
            reason,
            resource_id,
        },
    ] = events.as_slice()
    else {
        panic!("expected one uncertain allocation, got {events:?}");
    };
    assert_eq!(provider, "scaleway");
    assert_eq!(location, REQUEST_ZONE);
    assert!(reason.contains("srv-sbs-recorded"), "{reason}");
    assert_eq!(resource_id.as_deref(), Some("srv-sbs-recorded"));
    Ok(())
}
