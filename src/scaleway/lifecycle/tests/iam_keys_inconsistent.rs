//! Inconsistency and non-listing classification tests for the IAM SSH-key listing.
//!
//! Each case scripts a malformed or contradictory 2xx listing and asserts the
//! gate yields `Unknown` rather than `Present` or `Empty`, while legitimate
//! omitted defaults stay accepted.

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    http_stub::Reply,
    iam_keys::{KeyState, key_page, status, unknown_reason},
};
use crate::{backend::ProjectKeyStatus, scaleway::ScalewayBackend};

/// An enabled key on a page that exceeds `total_count` is inconsistent and
/// must be `Unknown`, never `Present`.
#[rstest]
#[tokio::test]
async fn an_enabled_key_with_total_count_zero_is_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (status, requests) =
        status(backend_fixture, vec![key_page(KeyState::Enabled, 1, 0)]).await?;

    let reason = unknown_reason(
        status,
        "one enabled key with total_count 0 must be Unknown, not Present",
    )?;
    assert!(reason.contains("across pages"), "{reason}");
    assert_eq!(
        requests.len(),
        1,
        "the contradictory listing is detected on page 1"
    );
    Ok(())
}

/// An enabled key among more entries than `total_count` is also inconsistent.
#[rstest]
#[tokio::test]
async fn an_enabled_key_exceeding_total_count_is_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (status, _) = status(backend_fixture, vec![key_page(KeyState::Enabled, 2, 1)]).await?;

    let reason = unknown_reason(
        status,
        "two entries with total_count 1 must be Unknown, not Present",
    )?;
    assert!(reason.contains("across pages"), "{reason}");
    Ok(())
}

/// A JSON error object returned with a 2xx status is not a listing and must be
/// `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn a_json_error_object_lacking_listing_fields_is_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let error_body = Reply::new(
        200,
        r#"{"type":"unknown_error","message":"unexpected response"}"#,
    );
    let (status, _) = status(backend_fixture, vec![error_body]).await?;

    let reason = unknown_reason(
        status,
        "a JSON error object without listing fields must be Unknown",
    )?;
    assert!(reason.contains("not an SSH-key listing"), "{reason}");
    Ok(())
}

/// An empty JSON object is not a listing and must be `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn an_empty_json_object_is_unknown(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, _) = status(backend_fixture, vec![Reply::new(200, "{}")]).await?;

    let reason = unknown_reason(status, "an empty JSON object must be Unknown")?;
    assert!(reason.contains("not an SSH-key listing"), "{reason}");
    Ok(())
}

/// A listing that omits the provider-optional `total_count` defaults to zero;
/// an empty `ssh_keys` with no total is still a valid empty listing.
#[rstest]
#[tokio::test]
async fn omitted_defaults_keep_an_empty_listing_valid(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (status, _) = status(backend_fixture, vec![Reply::new(200, r#"{"ssh_keys":[]}"#)]).await?;

    assert_eq!(status, ProjectKeyStatus::Empty);
    Ok(())
}

/// A response carrying only `total_count` is a listing with an omitted
/// `ssh_keys`, so a zero total is `Empty`.
#[rstest]
#[tokio::test]
async fn a_listing_omitting_ssh_keys_defaults_to_an_empty_page(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (status, _) = status(
        backend_fixture,
        vec![Reply::new(200, r#"{"total_count":0}"#)],
    )
    .await?;

    assert_eq!(status, ProjectKeyStatus::Empty);
    Ok(())
}

/// A response carrying only a non-zero `total_count` has an omitted
/// `ssh_keys` page, which is inconsistent and must be `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn a_listing_omitting_ssh_keys_with_a_nonzero_total_is_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (status, _) = status(
        backend_fixture,
        vec![Reply::new(200, r#"{"total_count":3}"#)],
    )
    .await?;

    let reason = unknown_reason(
        status,
        "an omitted ssh_keys page with a non-zero total must be Unknown",
    )?;
    assert!(reason.contains("empty page"), "{reason}");
    Ok(())
}
