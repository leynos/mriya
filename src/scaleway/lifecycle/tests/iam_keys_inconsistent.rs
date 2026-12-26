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
    iam_keys::{KeyState, key_page, status, unknown_parts},
};
use crate::{
    backend::{ProjectKeyStatus, ProjectKeyUnknownCause},
    scaleway::ScalewayBackend,
};

/// An enabled key on a page that exceeds `total_count` is inconsistent and
/// must be `Unknown`, never `Present`.
#[rstest]
#[tokio::test]
async fn an_enabled_key_with_total_count_zero_is_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let (status, requests) =
        status(backend_fixture, vec![key_page(KeyState::Enabled, 1, 0)]).await?;

    let (cause, detail) = unknown_parts(
        status,
        "one enabled key with total_count 0 must be Unknown, not Present",
    )?;
    assert_eq!(cause, ProjectKeyUnknownCause::Inconsistent);
    assert!(detail.contains("across pages"), "{detail}");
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

    let (cause, detail) = unknown_parts(
        status,
        "two entries with total_count 1 must be Unknown, not Present",
    )?;
    assert_eq!(cause, ProjectKeyUnknownCause::Inconsistent);
    assert!(detail.contains("across pages"), "{detail}");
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

    let (cause, detail) = unknown_parts(
        status,
        "a JSON error object without listing fields must be Unknown",
    )?;
    assert_eq!(cause, ProjectKeyUnknownCause::Undecodable);
    assert!(detail.contains("not an SSH-key listing"), "{detail}");
    Ok(())
}

/// An empty JSON object is not a listing and must be `Unknown`, never `Empty`.
#[rstest]
#[tokio::test]
async fn an_empty_json_object_is_unknown(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, _) = status(backend_fixture, vec![Reply::new(200, "{}")]).await?;

    let (cause, detail) = unknown_parts(status, "an empty JSON object must be Unknown")?;
    assert_eq!(cause, ProjectKeyUnknownCause::Undecodable);
    assert!(detail.contains("not an SSH-key listing"), "{detail}");
    Ok(())
}

/// A listing with one provider-optional field omitted keeps its permitted
/// default: an empty `ssh_keys` with no total, and a zero `total_count` with
/// no `ssh_keys`, are both valid empty listings.
#[rstest]
#[case(r#"{"ssh_keys":[]}"#, "omitted total_count defaults to zero")]
#[case(r#"{"total_count":0}"#, "omitted ssh_keys defaults to an empty page")]
#[tokio::test]
async fn omitted_defaults_keep_an_empty_listing_valid(
    backend_fixture: ScalewayBackend,
    #[case] body: &str,
    #[case] description: &str,
) -> Result<()> {
    let (status, _) = status(backend_fixture, vec![Reply::new(200, body)]).await?;

    assert_eq!(status, ProjectKeyStatus::Empty, "{description}");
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

    let (cause, detail) = unknown_parts(
        status,
        "an omitted ssh_keys page with a non-zero total must be Unknown",
    )?;
    assert_eq!(cause, ProjectKeyUnknownCause::Inconsistent);
    assert!(detail.contains("empty page"), "{detail}");
    Ok(())
}

/// An enabled key on a short page before `total_count` is inconsistent and
/// must be `Unknown`, never `Present`.
#[rstest]
#[tokio::test]
async fn an_enabled_key_on_a_short_page_is_unknown(backend_fixture: ScalewayBackend) -> Result<()> {
    let (status, requests) =
        status(backend_fixture, vec![key_page(KeyState::Enabled, 1, 5)]).await?;

    let (cause, detail) = unknown_parts(
        status,
        "an enabled key on a short page must be Unknown, not Present",
    )?;
    assert_eq!(cause, ProjectKeyUnknownCause::Inconsistent);
    assert!(detail.contains("short page"), "{detail}");
    assert_eq!(requests.len(), 1, "the short page is detected on page 1");
    Ok(())
}

/// An enabled key on the first page does not hide an inconsistent later page;
/// the later page is still checked and its contradiction is `Unknown`.
#[rstest]
#[tokio::test]
async fn an_enabled_key_does_not_skip_later_page_checks(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let first = key_page(KeyState::Enabled, 100, 150);
    let second = key_page(KeyState::Disabled, 10, 150);
    let (status, requests) = status(backend_fixture, vec![first, second]).await?;

    let (cause, detail) = unknown_parts(
        status,
        "a short later page after an enabled key must be Unknown, not Present",
    )?;
    assert_eq!(cause, ProjectKeyUnknownCause::Inconsistent);
    assert!(detail.contains("short page"), "{detail}");
    assert_eq!(requests.len(), 2, "the later page must still be requested");
    Ok(())
}

/// A later page whose total changes is rejected even when the first page held
/// an enabled key.
#[rstest]
#[tokio::test]
async fn a_changed_total_after_an_enabled_key_is_unknown(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let first = key_page(KeyState::Enabled, 100, 101);
    let second = key_page(KeyState::Disabled, 1, 100);
    let (status, requests) = status(backend_fixture, vec![first, second]).await?;

    let (cause, detail) = unknown_parts(
        status,
        "a changed total after an enabled key must be Unknown, not Present",
    )?;
    assert_eq!(cause, ProjectKeyUnknownCause::Inconsistent);
    assert!(detail.contains("changed total_count"), "{detail}");
    assert_eq!(requests.len(), 2, "both pages must be requested");
    Ok(())
}
