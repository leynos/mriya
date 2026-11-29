//! The named complaints a campaign file can raise.
//!
//! Each variant reports one fact a reader can act on. Keeping them in one
//! module makes the vocabulary of rejection explicit and keeps the file reader
//! focused on what a file contains rather than how it is refused.

use std::fmt;

use crate::bench::record::SCHEMA_VERSION;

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
    /// A partial-failure record whose cleanup was not verified.
    UnverifiedAttempt {
        /// One-based line number of the partial-failure record.
        line: usize,
        /// Identifier of the failed attempt.
        run_id: String,
        /// Provider identifiers the attempt is known to have created.
        resource_ids: Vec<String>,
        /// Whether a create may have produced an unidentified resource.
        allocation_uncertain: bool,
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
            Self::UnverifiedAttempt {
                line,
                run_id,
                resource_ids,
                allocation_uncertain,
            } => {
                write!(
                    formatter,
                    "line {line}: attempt {run_id:?} did not verify cleanup"
                )?;
                write_known_resources(formatter, resource_ids, *allocation_uncertain)
            }
        }
    }
}

/// Returns the line a complaint refers to, or `usize::MAX` for a file-level one.
pub(super) fn complaint_line(complaint: &Complaint) -> usize {
    match complaint {
        Complaint::Unreadable { line, .. }
        | Complaint::SchemaMismatch { line, .. }
        | Complaint::MissingPin { line, .. }
        | Complaint::Incoherent { line, .. }
        | Complaint::CleanupDoubt { line, .. }
        | Complaint::UnverifiedAttempt { line, .. } => *line,
        // The second header is where the file first departs from the
        // one-header contract, so it is the located problem a reader must fix.
        Complaint::RepeatedHeader { lines } => lines.get(1).copied().unwrap_or(usize::MAX),
        Complaint::MissingHeader | Complaint::NoRuns | Complaint::MixedCampaigns { .. } => {
            usize::MAX
        }
    }
}

/// Writes what is known about the resources an unverified attempt may hold.
fn write_known_resources(
    formatter: &mut fmt::Formatter<'_>,
    resource_ids: &[String],
    allocation_uncertain: bool,
) -> fmt::Result {
    match resource_ids {
        [] if allocation_uncertain => {
            formatter.write_str("; a create may have produced an unidentified resource")
        }
        [] => formatter.write_str("; no resource identifier is known"),
        ids => write!(
            formatter,
            "; known resources {ids:?} may remain{}",
            if allocation_uncertain {
                ", and a create may have produced another"
            } else {
                ""
            }
        ),
    }
}
