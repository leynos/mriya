//! Tests for the named complaints a campaign can report.

use rstest::rstest;

use super::{
    super::{
        record::{
            CacheDigest,
            CampaignHeader,
            PartialFailureRecord,
            ProviderProduct,
            Record,
            RecordKind,
            RunRecord,
            SCHEMA_VERSION,
            parse_line,
            to_line,
        },
        validate::{Complaint, format_complaints, validate_str},
    },
    fixture,
};

/// Returns the fixture's run record.
fn valid_run() -> RunRecord {
    let line = fixture("valid-campaign.jsonl")
        .expect("the embedded fixture")
        .lines()
        .nth(1)
        .expect("the fixture has a run line");
    match parse_line(line).expect("the run line parses") {
        Record::Run(run) => *run,
        other => panic!("expected a run record, got {other:?}"),
    }
}

/// Wraps `run` in a campaign whose header matches it.
fn campaign_with_run(run: &RunRecord) -> String {
    let header = CampaignHeader {
        schema: SCHEMA_VERSION,
        kind: RecordKind::CampaignHeader,
        campaign_id: run.campaign_id.clone(),
        limits: None,
        price_sheet: None,
        providers: vec![run.provider.provider.clone()],
    };
    let header_line = to_line(&Record::Header(Box::new(header))).expect("header serializes");
    let run_line = to_line(&Record::Run(Box::new(run.clone()))).expect("run serializes");
    format!("{header_line}\n{run_line}\n")
}

#[test]
fn a_repeated_header_is_reported_at_the_line_where_the_repeat_occurs() {
    let header = fixture("valid-campaign.jsonl")
        .expect("the embedded fixture")
        .lines()
        .next()
        .expect("the fixture has a header");
    let text = format!("{header}\n{header}\nnot a record\n");
    let complaints = validate_str(&text).expect_err("two headers are ambiguous");
    assert!(
        matches!(complaints.first(), Some(Complaint::RepeatedHeader { lines }) if lines == &vec![1, 2]),
        "the second header is the earliest located problem: {complaints:?}"
    );
}

#[test]
fn every_complaint_explains_itself() {
    let cases = vec![
        (
            Complaint::Unreadable {
                line: 2,
                message: String::from("bad json"),
            },
            "line 2: bad json",
        ),
        (
            Complaint::SchemaMismatch { line: 3, found: 9 },
            "schema 9 is not readable",
        ),
        (Complaint::MissingHeader, "no campaign header"),
        (
            Complaint::RepeatedHeader { lines: vec![1, 2] },
            "repeated on lines",
        ),
        (Complaint::NoRuns, "no run records"),
        (
            Complaint::MixedCampaigns {
                expected: String::from("a"),
                found: vec![String::from("b")],
            },
            "campaigns other than",
        ),
        (
            Complaint::MissingPin {
                line: 4,
                field: "tree.commit",
            },
            "missing pin tree.commit",
        ),
        (
            Complaint::Incoherent {
                line: 5,
                message: String::from("wrong"),
            },
            "line 5: wrong",
        ),
        (
            Complaint::CleanupDoubt {
                line: 6,
                resource_ids: vec![String::from("srv-1")],
            },
            "unverified resources",
        ),
        (
            Complaint::UnverifiedAttempt {
                line: 7,
                run_id: String::from("c/1"),
                resource_ids: vec![String::from("vol-1")],
                allocation_uncertain: true,
            },
            "known resources [\"vol-1\"] may remain, and a create may have produced another",
        ),
    ];
    for (complaint, needle) in cases {
        let message = complaint.to_string();
        assert!(message.contains(needle), "{message}");
    }
}

#[test]
fn an_unverified_partial_failure_names_its_own_resources() {
    let run = valid_run();
    let mut text = campaign_with_run(&run);
    text.push_str(&partial_failure_line(&run, "c/1", false, &["vol-1"]));
    let complaints = validate_str(&text).expect_err("cleanup is unverified");
    let rendered = format_complaints(&complaints);
    assert!(
        rendered.contains("attempt \"c/1\" did not verify cleanup"),
        "{rendered}"
    );
    assert!(rendered.contains("vol-1"), "{rendered}");
}

#[test]
fn partial_attempt_identifiers_must_be_present_and_unique() {
    let run = valid_run();
    let mut duplicated = campaign_with_run(&run);
    duplicated.push_str(&partial_failure_line(&run, &run.run_id, true, &[]));
    let complaints = validate_str(&duplicated).expect_err("the identifier is shared");
    assert!(
        complaints.iter().any(|complaint| matches!(
            complaint,
            Complaint::Incoherent { message, .. } if message.contains("already used")
        )),
        "{complaints:?}"
    );

    let mut unnamed = campaign_with_run(&run);
    unnamed.push_str(&partial_failure_line(&run, "", true, &[]));
    let empty_id = validate_str(&unnamed).expect_err("the identifier is empty");
    assert!(
        empty_id.iter().any(|complaint| matches!(
            complaint,
            Complaint::MissingPin {
                field: "run_id",
                ..
            }
        )),
        "{empty_id:?}"
    );
}

/// Returns one serialized partial-failure record for `run`.
fn partial_failure_line(
    run: &RunRecord,
    run_id: &str,
    cleanup_verified: bool,
    resource_ids: &[&str],
) -> String {
    let record = PartialFailureRecord {
        schema: SCHEMA_VERSION,
        kind: RecordKind::AttemptFailure,
        campaign_id: run.campaign_id.clone(),
        run_id: run_id.to_owned(),
        workload_id: run.workload_id.clone(),
        repetition: run.repetition,
        provider: ProviderProduct {
            provider: run.provider.provider.clone(),
            product: run.provider.product.clone(),
            location: run.provider.location.clone(),
        },
        resource_ids: resource_ids.iter().map(|id| (*id).to_owned()).collect(),
        allocation_uncertain: false,
        total_nanos: 1,
        outcome: None,
        phases: Vec::new(),
        reason: String::from("the attempt failed"),
        cleanup_verified,
    };
    format!(
        "{}\n",
        to_line(&Record::AttemptFailure(Box::new(record))).expect("partial record serializes")
    )
}

#[test]
fn a_malformed_or_inconsistent_cache_identity_is_incoherent() {
    let mut malformed = valid_run();
    malformed.cache.content_digest = CacheDigest::Content(String::new());
    let malformed_complaints =
        validate_str(&campaign_with_run(&malformed)).expect_err("not a digest");
    assert!(
        format_complaints(&malformed_complaints).contains("not a 64-character SHA-256"),
        "{}",
        format_complaints(&malformed_complaints)
    );

    let mut absent_but_mounted = valid_run();
    absent_but_mounted.cache.content_digest = CacheDigest::Absent;
    let absent_complaints =
        validate_str(&campaign_with_run(&absent_but_mounted)).expect_err("absent with a mount");
    assert!(
        format_complaints(&absent_complaints).contains("records an absent identity"),
        "{}",
        format_complaints(&absent_complaints)
    );

    let mut content_but_unmounted = valid_run();
    content_but_unmounted.cache.mounted = false;
    content_but_unmounted.cache.content_digest = CacheDigest::Content(String::from(
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
    ));
    let complaints = validate_str(&campaign_with_run(&content_but_unmounted))
        .expect_err("content without mount");
    assert!(
        format_complaints(&complaints).contains("did not mount"),
        "{}",
        format_complaints(&complaints)
    );
}

#[rstest]
#[case("https://user:secret@github.com/leynos/mriya.git")]
#[case("https://example.com/repo.git?access_token=secret")]
fn a_remote_carrying_credentials_is_incoherent(#[case] remote: &str) {
    let mut run = valid_run();
    run.tree.remote = String::from(remote);
    let complaints = validate_str(&campaign_with_run(&run))
        .expect_err("a credential must not be persisted in a record");
    assert!(
        format_complaints(&complaints).contains("carries HTTP(S) credentials"),
        "{}",
        format_complaints(&complaints)
    );
}
