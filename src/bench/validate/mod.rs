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

use std::{collections::BTreeSet, fmt};

mod run_checks;

use run_checks::check_runs;

use super::record::{CampaignHeader, Record, RunRecord, SCHEMA_VERSION, parse_line};

/// One reason a campaign file is not acceptable evidence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Complaint {
    /// A line could not be read at all.
    Unreadable {
        /// One-based line number.
        line: usize,
        /// Why the line could not be read.
        message: String,
    },
    /// A record declares a schema version this build does not read.
    SchemaMismatch {
        /// One-based line number.
        line: usize,
        /// The version the record declares.
        found: u32,
    },
    /// The file has no campaign header.
    MissingHeader,
    /// The file has more than one campaign header.
    RepeatedHeader {
        /// One-based line numbers where headers appear.
        lines: Vec<usize>,
    },
    /// The file has no run records, so it cannot support any claim.
    NoRuns,
    /// Two records disagree about the campaign they belong to.
    MixedCampaigns {
        /// The identifier the header declares.
        expected: String,
        /// The identifiers that disagree with it.
        found: Vec<String>,
    },
    /// A required pin is empty or absent.
    MissingPin {
        /// One-based line number.
        line: usize,
        /// The dotted name of the missing pin.
        field: &'static str,
    },
    /// A run record does not describe a coherent experiment.
    Incoherent {
        /// One-based line number.
        line: usize,
        /// What is wrong, in one sentence.
        message: String,
    },
    /// A residual resource means the campaign stopped on a cleanup doubt.
    CleanupDoubt {
        /// One-based line number of the residual record.
        line: usize,
        /// Identifiers that could not be verified gone.
        resource_ids: Vec<String>,
    },
}

impl fmt::Display for Complaint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable { line, message } | Self::Incoherent { line, message } => {
                write!(formatter, "line {line}: {message}")
            }
            Self::SchemaMismatch { line, found } => write!(
                formatter,
                "line {line}: schema {found} is not readable by this build (expected {SCHEMA_VERSION})"
            ),
            Self::MissingHeader => formatter.write_str("no campaign header record"),
            Self::RepeatedHeader { lines } => {
                write!(formatter, "campaign header repeated on lines {lines:?}")
            }
            Self::NoRuns => formatter.write_str("no run records; the file proves nothing"),
            Self::MixedCampaigns { expected, found } => write!(
                formatter,
                "records name campaigns other than {expected:?}: {found:?}"
            ),
            Self::MissingPin { line, field } => {
                write!(formatter, "line {line}: missing pin {field}")
            }
            Self::CleanupDoubt { line, resource_ids } => write!(
                formatter,
                "line {line}: campaign stopped with unverified resources {resource_ids:?}"
            ),
        }
    }
}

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
            complaints.push(Complaint::CleanupDoubt {
                line: *line,
                resource_ids: vec![failure.run_id.clone()],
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

/// Returns the line a complaint refers to, or `usize::MAX` for a file-level one.
fn complaint_line(complaint: &Complaint) -> usize {
    match complaint {
        Complaint::Unreadable { line, .. }
        | Complaint::SchemaMismatch { line, .. }
        | Complaint::MissingPin { line, .. }
        | Complaint::Incoherent { line, .. }
        | Complaint::CleanupDoubt { line, .. } => *line,
        // The second header is where the file first departs from the
        // one-header contract, so it is the located problem a reader must fix.
        Complaint::RepeatedHeader { lines } => lines.get(1).copied().unwrap_or(usize::MAX),
        Complaint::MissingHeader | Complaint::NoRuns | Complaint::MixedCampaigns { .. } => {
            usize::MAX
        }
    }
}
