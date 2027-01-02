//! The paid campaign harness, gated behind an explicit operator opt-in.
//!
//! Paid execution is the one thing in this repository that spends money, so the
//! harness is built around three refusals rather than three features:
//!
//! 1. It refuses to start unless the operator has set [`crate::bench::record::OPT_IN_ENV`] to
//!    [`crate::bench::record::OPT_IN_VALUE`] and declared every limit.
//! 2. It refuses to allocate until a pre-sweep has found nothing left behind by an earlier
//!    campaign.
//! 3. On any cleanup doubt it appends a residual record naming every identifier it could not verify
//!    gone, and stops. It never continues to the next attempt in the hope that the problem was
//!    transient.
//!
//! Every collaborator is injected, so the policy above is testable without a
//! provider, a credential, or a spend. The production implementations live in
//! the `mriya-bench` binary and in [`ScalewayDriver`].

mod ids;
mod lock;
mod partial;
mod plan;
mod ports;
mod residual;
mod runner;
mod scaleway_bounds;
mod scaleway_driver;
mod scaleway_facts;
mod scaleway_measure;
mod scaleway_probe;
mod tree_pin;

#[cfg(test)]
pub(crate) use ids::{
    CampaignId,
    CommandVector,
    RecordScope,
    RemoteUrl,
    VersionBanner,
    WorkloadId,
};
pub use lock::CampaignLock;
pub use plan::{CampaignPlan, PlannedAttempt};
pub use ports::{
    AttemptFailure,
    AttemptRecords,
    CampaignDriver,
    CampaignError,
    JsonLinesSink,
    RecordSink,
    SweepReport,
    TeardownCapability,
    TeardownReport,
    require_opt_in,
};
pub use runner::run_campaign;
pub use scaleway_driver::ScalewayDriver;
#[cfg(test)]
pub(crate) use scaleway_driver::retained_storage;
#[cfg(test)]
pub(crate) use scaleway_facts::{
    banner_parts,
    bounded_command,
    elapsed_nanos,
    intended_workers,
    measurement_summary,
    outcome_of,
    partial_phases,
    phase_records,
    redact_remote,
    run_identifier,
    shell_escape,
    toolchain_pin,
    workload_command,
};
#[cfg(test)]
pub(crate) use scaleway_measure::{SharedObserver, attempt_deadline, current_directory};
#[cfg(test)]
pub(crate) use tree_pin::tree_pin;
#[cfg(test)]
pub(crate) mod test_repository;
