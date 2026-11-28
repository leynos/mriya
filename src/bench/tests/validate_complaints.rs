//! Tests for the named complaints a campaign can report.

use super::{
    super::validate::{Complaint, validate_str},
    fixture,
};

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
