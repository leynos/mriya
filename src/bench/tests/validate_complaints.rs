//! Tests for the named complaints a campaign can report.

use super::{
    super::{
        record::{
            CampaignHeader,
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
    ];
    for (complaint, needle) in cases {
        let message = complaint.to_string();
        assert!(message.contains(needle), "{message}");
    }
}

#[test]
fn a_remote_carrying_http_credentials_is_incoherent() {
    let mut run = valid_run();
    run.tree.remote = String::from("https://user:secret@github.com/leynos/mriya.git");
    let complaints = validate_str(&campaign_with_run(&run))
        .expect_err("a credential must not be persisted in a record");
    assert!(
        format_complaints(&complaints).contains("carries HTTP(S) credentials"),
        "{}",
        format_complaints(&complaints)
    );
}

#[test]
fn a_remote_carrying_a_credential_query_is_incoherent() {
    let mut run = valid_run();
    run.tree.remote = String::from("https://example.com/repo.git?access_token=secret");
    let complaints = validate_str(&campaign_with_run(&run))
        .expect_err("a credential query must not be persisted in a record");
    assert!(
        format_complaints(&complaints).contains("carries HTTP(S) credentials"),
        "{}",
        format_complaints(&complaints)
    );
}
