//! The ports the campaign harness drives, and the errors it reports.
//!
//! Every collaborator is a port so the harness's policy — opt-in, limits,
//! fail-closed cleanup — can be tested without a provider, a credential, or a
//! spend. The production implementations live in the binary and in
//! `scaleway_driver.rs`.

use std::fmt;

use super::plan::PlannedAttempt;
use crate::bench::record::{OPT_IN_ENV, OPT_IN_VALUE, PhaseRecord, Record, RunRecord, to_line};

/// What a pre-sweep found.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SweepReport {
    /// Identifiers an earlier campaign left behind.
    pub residual_ids: Vec<String>,
}

/// Whether a driver can prove that every resource it creates is gone.
///
/// A paid campaign must refuse to allocate when the driver cannot reconcile
/// every resource class it can create: a charge that cannot be verified gone is
/// not measurable, and discovering that after the first attempt has already
/// spent money is too late.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TeardownCapability {
    /// Every resource class the driver can create is inventoried and swept.
    Reconcilable,
    /// At least one resource class is not inventoried, so a paid attempt
    /// cannot be reconciled after it runs.
    NotReconcilable {
        /// Why the driver cannot reconcile its own resources.
        reason: String,
    },
}

impl TeardownCapability {
    /// Returns whether a paid campaign may allocate.
    ///
    /// # Examples
    ///
    /// ```
    /// use mriya::bench::campaign::TeardownCapability;
    ///
    /// assert!(TeardownCapability::Reconcilable.is_paid_run_allowed());
    /// assert!(
    ///     !TeardownCapability::NotReconcilable {
    ///         reason: String::from("flexible IPs are not inventoried"),
    ///     }
    ///     .is_paid_run_allowed()
    /// );
    /// ```
    #[must_use]
    pub const fn is_paid_run_allowed(&self) -> bool { matches!(self, Self::Reconcilable) }
}

/// The outcome of verifying that one attempt's resources are gone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TeardownReport {
    /// Identifiers that could not be verified gone.
    pub residual_ids: Vec<String>,
    /// Why verification failed, when it did.
    pub reason: String,
}

impl TeardownReport {
    /// Returns a verified teardown with nothing left behind.
    #[must_use]
    pub const fn verified() -> Self {
        Self {
            residual_ids: Vec::new(),
            reason: String::new(),
        }
    }

    /// Returns whether this teardown is verified.
    ///
    /// A driver that could not confirm the teardown must set `reason` even when
    /// it can name no identifier, so a report with no residual IDs but a reason
    /// is still a doubt.
    #[must_use]
    pub fn is_verified(&self) -> bool {
        self.residual_ids.is_empty() && self.reason.trim().is_empty()
    }
}

/// The records one attempt produced.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttemptRecords {
    /// The attempt's summary record.
    pub run: RunRecord,
    /// Every phase the attempt reported, in the order it finished.
    pub phases: Vec<PhaseRecord>,
    /// Provider identifiers the attempt created.
    ///
    /// A campaign needs them to write an actionable residual record when an
    /// attempt fails after allocating. An empty list means the attempt created
    /// nothing it knows of, which is different from "the provider was never
    /// asked".
    pub resource_ids: Vec<String>,
}

/// Why an attempt could not produce a record, and what it may have left behind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AttemptFailure {
    /// What went wrong, in one sentence.
    pub reason: String,
    /// Provider identifiers the attempt created before it failed.
    ///
    /// Empty when the attempt is known to have created nothing, or when its
    /// teardown was verified before the failure. Non-empty identifiers are
    /// written into a residual record so an operator can act on them.
    pub resource_ids: Vec<String>,
    /// Whether a create may have produced a resource whose identifier is
    /// unknown.
    ///
    /// This is not the same as an empty identifier list: it tells the operator
    /// to list the provider's resources in the target zone, because the harness
    /// cannot name what may exist.
    pub allocation_uncertain: bool,
    /// Available measurements from an attempt that failed before a complete
    /// run record could be written.
    pub partial: Option<Box<crate::bench::record::PartialFailureRecord>>,
}

impl AttemptFailure {
    /// Returns a failure that certainly left nothing behind.
    #[must_use]
    pub fn without_resources(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            resource_ids: Vec::new(),
            allocation_uncertain: false,
            partial: None,
        }
    }
}

/// Runs one attempt and reports the resources it used.
pub trait CampaignDriver {
    /// Returns the provider this driver serves.
    ///
    /// A plan may declare several providers, but one driver serves one of them.
    /// The harness checks every attempt against this before it sweeps or
    /// allocates, so a plan cannot quietly run on a provider it did not name.
    fn provider(&self) -> &'static str;

    /// Reports whether every resource class this driver can create is
    /// inventoried well enough to verify it is gone.
    ///
    /// The campaign checks this before the pre-sweep and before any allocation.
    /// A driver that cannot reconcile its own resources must say so rather
    /// than let an operator pay for an attempt whose teardown cannot be
    /// proven.
    fn teardown_capability(&self) -> TeardownCapability;

    /// Lists and deletes anything an earlier run of this campaign left behind.
    ///
    /// # Errors
    ///
    /// Returns a message when the sweep could not be completed. A sweep that
    /// could not run is not a sweep that found nothing.
    fn pre_sweep(&self, campaign_id: &str) -> Result<SweepReport, String>;

    /// Runs one attempt and returns its record.
    ///
    /// # Errors
    ///
    /// Returns a message when the attempt could not produce a record at all.
    fn run_attempt(
        &self,
        campaign_id: &str,
        attempt: &PlannedAttempt,
    ) -> Result<AttemptRecords, AttemptFailure>;

    /// Verifies that the attempt's resources are gone.
    ///
    /// # Errors
    ///
    /// Returns a message when verification itself failed, which is a cleanup
    /// doubt rather than a clean result.
    fn verify_teardown(
        &self,
        campaign_id: &str,
        attempt: &PlannedAttempt,
        run: &RunRecord,
    ) -> Result<TeardownReport, String>;
}

/// Receives each record as it is produced, so an interrupted campaign leaves a
/// readable prefix.
pub trait RecordSink {
    /// Appends one record.
    ///
    /// # Errors
    ///
    /// Returns a message when the record could not be written. The campaign
    /// stops, because a record that cannot be written is evidence that cannot
    /// be recovered later.
    fn append(&mut self, record: &Record) -> Result<(), String>;

    /// Pushes any buffered records to their destination.
    ///
    /// The default is a no-op, for a sink that writes through immediately.
    ///
    /// # Errors
    ///
    /// Returns a message when the destination rejects the data, so a caller
    /// never reports success for records that were lost in a buffer.
    fn flush(&mut self) -> Result<(), String> { Ok(()) }
}

/// Writes records as JSON Lines to any [`std::io::Write`].
#[derive(Debug)]
pub struct JsonLinesSink<W: std::io::Write> {
    /// Destination for the records.
    writer: W,
}

impl<W: std::io::Write> JsonLinesSink<W> {
    /// Wraps `writer`.
    #[must_use]
    pub const fn new(writer: W) -> Self { Self { writer } }

    /// Returns the wrapped writer.
    pub fn into_inner(self) -> W { self.writer }
}

impl<W: std::io::Write> RecordSink for JsonLinesSink<W> {
    fn append(&mut self, record: &Record) -> Result<(), String> {
        let line = to_line(record).map_err(|err| err.to_string())?;
        writeln!(self.writer, "{line}").map_err(|err| err.to_string())?;
        // Flush every record: an interrupted campaign must leave a readable
        // prefix, and a buffer that a dropped writer silently loses would not.
        self.writer.flush().map_err(|err| err.to_string())
    }

    fn flush(&mut self) -> Result<(), String> { self.writer.flush().map_err(|err| err.to_string()) }
}

/// Why a campaign stopped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CampaignError {
    /// The operator has not enabled paid runs.
    NotEnabled {
        /// The variable the operator must set.
        variable: &'static str,
        /// The value it must carry.
        value: &'static str,
    },
    /// The plan itself is not usable.
    InvalidPlan(String),
    /// Another process is already running this campaign.
    CampaignAlreadyRunning {
        /// Path of the lock file that is held.
        path: String,
    },
    /// The pre-sweep could not be completed.
    SweepFailed(String),
    /// The pre-sweep found resources from an earlier campaign.
    SweepFoundResiduals(Vec<String>),
    /// An attempt could not produce a record.
    AttemptFailed(String),
    /// A teardown could not be verified.
    CleanupDoubt {
        /// Identifiers that could not be verified gone.
        residual_ids: Vec<String>,
        /// Why verification failed.
        reason: String,
    },
    /// The driver cannot reconcile every resource it creates, so a paid run
    /// is refused before anything is allocated.
    TeardownNotReconcilable {
        /// Why the driver cannot prove its resources gone.
        reason: String,
    },
    /// A record could not be written.
    RecordWriteFailed {
        /// What the writer reported.
        message: String,
        /// What the lost record was about, when it was a residual record.
        ///
        /// A failed cleanup whose residual cannot be persisted must still tell
        /// an operator which resources to look for.
        residual: Option<String>,
    },
}

impl fmt::Display for CampaignError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotEnabled { variable, value } => write!(
                formatter,
                "paid benchmark runs are disabled; set {variable}={value} to enable them"
            ),
            Self::InvalidPlan(message) => write!(formatter, "campaign plan is invalid: {message}"),
            Self::CampaignAlreadyRunning { path } => write!(
                formatter,
                "this campaign is already running; the lock {path} is held. If no other run is \
                 active, move that file aside and retry"
            ),
            Self::SweepFailed(message) => {
                write!(formatter, "pre-sweep could not be completed: {message}")
            }
            Self::SweepFoundResiduals(ids) => {
                write!(formatter, "pre-sweep found residual resources: {ids:?}")
            }
            Self::AttemptFailed(message) => write!(formatter, "attempt failed: {message}"),
            Self::CleanupDoubt {
                residual_ids,
                reason,
            } => write!(
                formatter,
                "cleanup could not be verified, campaign stopped; residual resources {residual_ids:?}: \
                 {reason}"
            ),
            Self::TeardownNotReconcilable { reason } => write!(
                formatter,
                "a paid run is refused before allocation because the driver cannot verify that \
                 every resource it creates is gone: {reason}"
            ),
            Self::RecordWriteFailed { message, residual } => match residual {
                Some(named) => write!(
                    formatter,
                    "a residual record could not be written, but the resources it names are \
                     {named}: {message}"
                ),
                None => write!(formatter, "a record could not be written: {message}"),
            },
        }
    }
}

impl std::error::Error for CampaignError {}

/// Returns the opt-in verdict for an environment.
///
/// # Errors
///
/// Returns [`CampaignError::NotEnabled`] unless `value` is exactly
/// [`OPT_IN_VALUE`]. A value of `true`, `yes`, or `0` is not accepted: an
/// operator enabling spending should have to type the documented value.
///
/// # Examples
///
/// ```
/// use mriya::bench::campaign::require_opt_in;
///
/// assert!(require_opt_in(Some("1")).is_ok());
/// assert!(require_opt_in(None).is_err());
/// assert!(require_opt_in(Some("yes")).is_err());
/// ```
pub fn require_opt_in(value: Option<&str>) -> Result<(), CampaignError> {
    if value.map(str::trim) == Some(OPT_IN_VALUE) {
        return Ok(());
    }
    Err(CampaignError::NotEnabled {
        variable: OPT_IN_ENV,
        value: OPT_IN_VALUE,
    })
}

impl AttemptRecords {
    /// Returns the attempt's records in the order they are written.
    ///
    /// # Returns
    ///
    /// The run record first, then each phase record.
    #[must_use]
    pub fn as_records(&self) -> Vec<Record> {
        let mut records = Vec::with_capacity(self.phases.len().saturating_add(1));
        records.push(Record::Run(Box::new(self.run.clone())));
        records.extend(
            self.phases
                .iter()
                .map(|phase| Record::Phase(Box::new(phase.clone()))),
        );
        records
    }
}
