//! Offline validation of a campaign file.
//!
//! The validator is the part of the protocol that runs without a provider, a
//! credential, or a clock. It reads a JSON Lines campaign into [`Record`]s and
//! reports every defect it finds by name, rather than stopping at the first:
//! an operator fixing a campaign should see the whole list once.
//!
//! A file that validates clean is still not evidence of a cheap backend. It is
//! evidence that the records can be compared under the protocol, which is the
//! precondition for the report.

use std::collections::BTreeSet;

mod complaints;
mod run_checks;

pub use complaints::Complaint;
use complaints::complaint_line;
use run_checks::{check_attempt_identities, check_runs};

use super::record::{CampaignHeader, Record, RunRecord, SCHEMA_VERSION, parse_line};

/// A campaign file that passed validation, with its records and line numbers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Campaign {
    /// The campaign header that governs the file.
    pub header: CampaignHeader,
    /// Every run record, paired with the line it came from.
    pub runs: Vec<(usize, RunRecord)>,
    /// Every phase record, paired with the line it came from.
    pub phases: Vec<(usize, super::record::PhaseRecord)>,
    /// Every partial-failure record, paired with the line it came from.
    pub partial_failures: Vec<(usize, super::record::PartialFailureRecord)>,
}

impl Campaign {
    /// Returns the campaign identifier the header declares.
    #[must_use]
    pub fn id(&self) -> &str { &self.header.campaign_id }
}

/// Validates a campaign file's text, returning the parsed campaign when clean.
///
/// Every complaint is reported, so the returned list is empty exactly when the
/// file is acceptable evidence.
///
/// # Errors
///
/// Returns the full complaint list when the text is not an acceptable campaign
/// file. The list is never empty on that path, and the first complaint is
/// always about the earliest problem in file order.
///
/// # Examples
///
/// ```
/// use mriya::bench::validate::validate_str;
///
/// let complaints = validate_str("").unwrap_err();
/// assert!(
///     complaints
///         .iter()
///         .any(|c| c.to_string().contains("no campaign header"))
/// );
/// assert!(
///     complaints
///         .iter()
///         .any(|c| c.to_string().contains("no run records"))
/// );
/// ```
pub fn validate_str(text: &str) -> Result<Campaign, Vec<Complaint>> {
    let mut complaints = Vec::new();
    let mut buckets = Buckets::default();
    for (index, line) in text.lines().enumerate() {
        parse_line_into(line, index.saturating_add(1), &mut buckets, &mut complaints);
    }
    finish(buckets, complaints)
}

/// Parses one line into the buckets, or records why it could not be read.
fn parse_line_into(
    line: &str,
    line_number: usize,
    buckets: &mut Buckets,
    complaints: &mut Vec<Complaint>,
) {
    if line.trim().is_empty() {
        return;
    }
    match parse_line(line) {
        Ok(record) if record.schema() == SCHEMA_VERSION => {
            collect(record, line_number, buckets, complaints);
        }
        Ok(record) => complaints.push(Complaint::SchemaMismatch {
            line: line_number,
            found: record.schema(),
        }),
        Err(err) => complaints.push(Complaint::Unreadable {
            line: line_number,
            message: err.to_string(),
        }),
    }
}

/// Judges the collected records and returns the campaign when clean.
fn finish(buckets: Buckets, mut complaints: Vec<Complaint>) -> Result<Campaign, Vec<Complaint>> {
    let header = judge_headers(&buckets.headers, &mut complaints);
    check_campaign_identity(header.as_ref(), &buckets, &mut complaints);
    check_partial_cleanup(&buckets.partial_failures, &mut complaints);
    check_runs(&buckets.runs, &mut complaints);
    check_attempt_identities(&buckets.runs, &buckets.partial_failures, &mut complaints);
    check_phase_references(&buckets.runs, &buckets.phases, &mut complaints);

    if let Some(single) = header
        && complaints.is_empty()
    {
        return Ok(Campaign {
            header: single,
            runs: buckets.runs,
            phases: buckets.phases,
            partial_failures: buckets.partial_failures,
        });
    }
    if complaints.is_empty() {
        complaints.push(Complaint::NoRuns);
    }
    // Sort by line so the first complaint is the earliest problem in the file,
    // which is what the contract promises; file-level complaints have no line
    // and sort after the per-line ones.
    complaints.sort_by_key(complaint_line);
    Err(complaints)
}

/// Files one parsed record into the bucket its kind belongs to.
fn collect(record: Record, line: usize, buckets: &mut Buckets, complaints: &mut Vec<Complaint>) {
    match record {
        Record::Header(header) => buckets.headers.push((line, *header)),
        Record::Run(run) => buckets.runs.push((line, *run)),
        Record::Phase(phase) => buckets.phases.push((line, *phase)),
        Record::AttemptFailure(failure) => buckets.partial_failures.push((line, *failure)),
        Record::Residual(residual) => complaints.push(Complaint::CleanupDoubt {
            line,
            resource_ids: residual.resource_ids,
        }),
    }
}

/// The records a campaign file's lines are sorted into.
#[derive(Default)]
struct Buckets {
    /// Campaign headers, with their line numbers.
    headers: Vec<(usize, CampaignHeader)>,
    /// Run records, with their line numbers.
    runs: Vec<(usize, RunRecord)>,
    /// Phase records, with their line numbers.
    phases: Vec<(usize, super::record::PhaseRecord)>,
    /// Partial-failure records, with their line numbers.
    partial_failures: Vec<(usize, super::record::PartialFailureRecord)>,
}

/// Reports header problems and returns the single header when there is one.
fn judge_headers(
    headers: &[(usize, CampaignHeader)],
    complaints: &mut Vec<Complaint>,
) -> Option<CampaignHeader> {
    match headers {
        [] => {
            complaints.push(Complaint::MissingHeader);
            None
        }
        [(_, header)] => Some(header.clone()),
        many => {
            complaints.push(Complaint::RepeatedHeader {
                lines: many.iter().map(|(line, _)| *line).collect(),
            });
            None
        }
    }
}

/// Requires every phase to belong to a run, with matching workload and
/// repetition.
///
/// A phase that names no run cannot be attributed, and a phase whose workload
/// or repetition disagrees with its run would be summarized under one attempt
/// while claiming another.
fn check_phase_references(
    runs: &[(usize, RunRecord)],
    phases: &[(usize, super::record::PhaseRecord)],
    complaints: &mut Vec<Complaint>,
) {
    let by_id: std::collections::BTreeMap<&str, &RunRecord> = runs
        .iter()
        .map(|(_, run)| (run.run_id.as_str(), run))
        .collect();
    for (line, phase) in phases {
        let Some(run) = by_id.get(phase.run_id.as_str()) else {
            complaints.push(Complaint::Incoherent {
                line: *line,
                message: format!(
                    "phase names run {:?}, which no run record describes",
                    phase.run_id
                ),
            });
            continue;
        };
        if run.workload_id != phase.workload_id || run.repetition != phase.repetition {
            complaints.push(Complaint::Incoherent {
                line: *line,
                message: format!(
                    "phase for run {:?} names workload {:?} repetition {}, but the run is {:?} \
                     repetition {}",
                    phase.run_id,
                    phase.workload_id,
                    phase.repetition,
                    run.workload_id,
                    run.repetition
                ),
            });
        }
    }
}

/// Requires every record to name the campaign the header declares.
fn check_campaign_identity(
    header: Option<&CampaignHeader>,
    buckets: &Buckets,
    complaints: &mut Vec<Complaint>,
) {
    let Some(expected) = header else {
        return;
    };
    let foreign = foreign_campaigns(
        &buckets.runs,
        &buckets.phases,
        &buckets.partial_failures,
        &expected.campaign_id,
    );
    if !foreign.is_empty() {
        complaints.push(Complaint::MixedCampaigns {
            expected: expected.campaign_id.clone(),
            found: foreign.into_iter().collect(),
        });
    }
}

/// Returns every campaign identifier that disagrees with `expected`.
fn foreign_campaigns(
    runs: &[(usize, RunRecord)],
    phases: &[(usize, super::record::PhaseRecord)],
    partial_failures: &[(usize, super::record::PartialFailureRecord)],
    expected: &str,
) -> BTreeSet<String> {
    let run_campaigns = runs.iter().map(|(_, run)| &run.campaign_id);
    let phase_campaigns = phases.iter().map(|(_, phase)| &phase.campaign_id);
    let partial_campaigns = partial_failures
        .iter()
        .map(|(_, failure)| &failure.campaign_id);
    run_campaigns
        .chain(phase_campaigns)
        .chain(partial_campaigns)
        .filter(|campaign_id| campaign_id.as_str() != expected)
        .cloned()
        .collect()
}

/// Reports a partial failure whose cleanup was not verified.
fn check_partial_cleanup(
    failures: &[(usize, super::record::PartialFailureRecord)],
    complaints: &mut Vec<Complaint>,
) {
    for (line, failure) in failures {
        if !failure.cleanup_verified {
            complaints.push(Complaint::UnverifiedAttempt {
                line: *line,
                run_id: failure.run_id.clone(),
                resource_ids: failure.resource_ids.clone(),
                allocation_uncertain: failure.allocation_uncertain,
            });
        }
    }
}

/// Formats a complaint list for an operator, one complaint per line.
///
/// # Examples
///
/// ```
/// use mriya::bench::validate::{Complaint, format_complaints};
///
/// let rendered = format_complaints(&[Complaint::MissingHeader]);
/// assert_eq!(rendered, "no campaign header record");
/// ```
#[must_use]
pub fn format_complaints(complaints: &[Complaint]) -> String {
    complaints
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}
