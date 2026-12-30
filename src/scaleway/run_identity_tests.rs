//! Unit tests for production tag formatting and parsing.

use std::time::{Duration, UNIX_EPOCH};

use anyhow::ensure;
use rstest::rstest;
use uuid::Uuid;

use super::{
    EXPIRY_SWEEP_GRACE,
    ParsedRunIdentity,
    RunIdentity,
    RunIdentityError,
    TagRejection,
    is_valid_run_tag,
    parse_expiry_tag,
    parse_production_tags,
};

/// Builds the fixed identity the tests round-trip.
#[rstest::fixture]
fn identity() -> Result<RunIdentity, RunIdentityError> {
    RunIdentity::with_run_id(
        Uuid::parse_str("00000000-0000-4000-8000-000000000001")
            .map_err(|error| RunIdentityError::InvalidTag(error.to_string()))?,
        UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    )
}

#[rstest]
fn tags_round_trip_through_the_parser(
    #[from(identity)] identity_result: Result<RunIdentity, RunIdentityError>,
) -> anyhow::Result<()> {
    let identity = identity_result?;
    let parsed = parse_production_tags(&identity.tags())
        .expect("valid tags")
        .expect("present");
    ensure!(
        parsed.run_tag == identity.run_tag(),
        "run tag must round-trip"
    );
    ensure!(
        parsed.expires_at_epoch_secs == 1_700_000_000,
        "expiry must round-trip"
    );
    Ok(())
}

#[test]
fn untagged_resources_return_none() {
    assert_eq!(
        parse_production_tags(&[String::from("mriya"), String::from("cache")]),
        Ok(None)
    );
}

#[rstest]
fn malformed_and_incomplete_tag_sets_are_rejected(
    #[from(identity)] identity_result: Result<RunIdentity, RunIdentityError>,
) -> anyhow::Result<()> {
    let identity = identity_result?;
    ensure!(
        parse_production_tags(&[identity.expiry_tag()]) == Err(TagRejection::MissingRunTag),
        "a lone expiry tag must be rejected"
    );
    ensure!(
        parse_production_tags(&[identity.run_tag().to_owned()])
            == Err(TagRejection::MissingExpiryTag),
        "a lone run tag must be rejected"
    );
    ensure!(
        matches!(
            parse_production_tags(&[String::from("mriya-run-not-a-uuid"), identity.expiry_tag()]),
            Err(TagRejection::Malformed(_))
        ),
        "a malformed run tag must be rejected"
    );
    ensure!(
        matches!(
            parse_production_tags(&[
                identity.run_tag().to_owned(),
                identity.run_tag().to_owned(),
                identity.expiry_tag(),
            ]),
            Err(TagRejection::Ambiguous)
        ),
        "duplicate run tags must be rejected"
    );
    Ok(())
}

#[rstest]
fn expiry_and_grace_are_both_required_before_sweeping(
    #[from(identity)] identity_result: Result<RunIdentity, RunIdentityError>,
) -> anyhow::Result<()> {
    let identity = identity_result?;
    ensure!(!identity.is_sweepable_at(1_700_000_000, EXPIRY_SWEEP_GRACE));
    ensure!(!identity.is_sweepable_at(1_700_000_119, EXPIRY_SWEEP_GRACE));
    ensure!(identity.is_sweepable_at(1_700_000_120, EXPIRY_SWEEP_GRACE));
    Ok(())
}

#[test]
fn identity_error_and_tag_rejection_display_their_reason() {
    assert!(
        RunIdentityError::ExpiryUnrepresentable
            .to_string()
            .contains("cannot be represented")
    );
    assert!(
        RunIdentityError::InvalidTag(String::from("mriya-run-short"))
            .to_string()
            .contains("mriya-run-short")
    );
    for (rejection, needle) in [
        (TagRejection::MissingRunTag, "missing production run tag"),
        (
            TagRejection::MissingExpiryTag,
            "missing production expiry tag",
        ),
        (TagRejection::Ambiguous, "ambiguous production tags"),
        (
            TagRejection::Malformed(String::from("bad")),
            "malformed production tag",
        ),
    ] {
        assert!(rejection.to_string().contains(needle), "{rejection}");
    }
}

#[rstest]
fn identity_display_and_parsed_form_match_the_tags(
    #[from(identity)] identity_result: Result<RunIdentity, RunIdentityError>,
) -> anyhow::Result<()> {
    let identity = identity_result?;
    ensure!(identity.to_string() == identity.run_tag());
    ensure!(
        identity.parsed()
            == ParsedRunIdentity {
                run_tag: identity.run_tag().to_owned(),
                expires_at_epoch_secs: identity.expires_at_epoch_secs(),
            }
    );
    let parsed = identity.parsed();
    ensure!(!parsed.is_expired_at(1_700_000_000, EXPIRY_SWEEP_GRACE));
    ensure!(parsed.is_expired_at(1_700_000_120, EXPIRY_SWEEP_GRACE));
    Ok(())
}

#[test]
fn generated_identities_are_unique_and_timeout_based() {
    let first = RunIdentity::generate(UNIX_EPOCH + Duration::from_secs(100))
        .expect("the expiry is representable");
    let second = RunIdentity::generate(UNIX_EPOCH + Duration::from_secs(100))
        .expect("the expiry is representable");
    assert_ne!(first.run_tag(), second.run_tag());
    assert_eq!(first.expires_at_epoch_secs(), 100);

    let timed = RunIdentity::generate_for_timeout(
        UNIX_EPOCH + Duration::from_secs(50),
        Duration::from_secs(90),
    )
    .expect("the sum is representable");
    assert_eq!(timed.expires_at_epoch_secs(), 140);
    assert_eq!(
        RunIdentity::generate_for_timeout(UNIX_EPOCH, Duration::from_secs(u64::MAX)),
        Err(RunIdentityError::ExpiryUnrepresentable)
    );
}

#[rstest]
fn invalid_times_and_tags_are_rejected(
    #[from(identity)] identity_result: Result<RunIdentity, RunIdentityError>,
) -> anyhow::Result<()> {
    let before_epoch = UNIX_EPOCH
        .checked_sub(Duration::from_secs(1))
        .expect("the pre-epoch instant is representable");
    ensure!(
        RunIdentity::with_run_id(Uuid::nil(), before_epoch)
            == Err(RunIdentityError::ExpiryUnrepresentable)
    );

    let identity = identity_result?;
    let from_tags = RunIdentity::from_tags(identity.run_tag(), 123)?;
    ensure!(from_tags.expires_at_epoch_secs() == 123);
    ensure!(
        RunIdentity::from_tags("mriya-run-short", 123)
            == Err(RunIdentityError::InvalidTag(String::from(
                "mriya-run-short"
            )))
    );
    Ok(())
}

#[rstest]
fn tag_helpers_reject_malformed_expiry_and_accept_only_hex_run_tags(
    #[from(identity)] identity_result: Result<RunIdentity, RunIdentityError>,
) -> anyhow::Result<()> {
    let identity = identity_result?;
    ensure!(is_valid_run_tag(identity.run_tag()));
    ensure!(!is_valid_run_tag("mriya-run-short"));
    ensure!(!is_valid_run_tag(
        "mriya-run-zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
    ));
    ensure!(parse_expiry_tag(&identity.expiry_tag()) == Some(1_700_000_000));
    ensure!(parse_expiry_tag("mriya-expires-nope").is_none());
    ensure!(parse_expiry_tag("other").is_none());
    ensure!(
        parse_production_tags(&[
            identity.run_tag().to_owned(),
            String::from("mriya-expires-nope"),
        ]) == Err(TagRejection::Malformed(String::from("mriya-expires-nope")))
    );
    Ok(())
}
