//! Operator-facing reporting for provisioning workflows.
//!
//! Both the run and init workflows resolve a boot plan before they create
//! anything, and both end up with an instance whose root volume they can
//! describe. Reporting those facts through a small trait keeps the
//! orchestrators free of output code and lets a test assert the text without
//! capturing a process stream.
//!
//! Boot and cache are always reported on separate lines and derived from
//! separate inputs. Deriving one from the other would let a stale cache
//! setting masquerade as the boot disk, which is exactly the confusion this
//! change exists to remove.

use std::{
    fmt::{Debug, Display, Formatter},
    io::Write,
    sync::Mutex,
};

use crate::{
    backend::InstanceHandle,
    boot_volume::{BYTES_PER_DECIMAL_GB, BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::provider_id,
};

mod events;

pub use events::{
    CacheUnmount,
    ReconciliationOutcome,
    VolumeReconciliation,
    VolumeSkipped,
    VolumeStatusPoll,
};

/// Renders a byte size as both decimal gigabytes and raw bytes.
///
/// For example, `20_000_000_000` bytes renders as
/// `20 GB (20000000000 bytes)`, so a reader never has to guess the unit.
#[must_use]
pub fn format_size(size_bytes: u64) -> String {
    format!(
        "{} GB ({size_bytes} bytes)",
        size_bytes.div_ceil(BYTES_PER_DECIMAL_GB)
    )
}

/// The settings a compatibility default supplied, as report text.
///
/// For example, a plan defaulted only in size yields `size`, and one defaulted
/// in both yields `type, size`.
const fn defaulted_settings(defaulted: CompatibilityDefault) -> &'static str {
    match (defaulted.volume_type, defaulted.size) {
        (true, true) => "type, size",
        (true, false) => "type",
        (false, true) => "size",
        (false, false) => "",
    }
}

/// Receives provisioning facts an operator should see.
///
/// Every method has a no-op default, so an implementation only overrides what
/// it reports.
///
/// # Examples
///
/// ```ignore
/// // Reporting the same plan twice is not an error; a reporter is a sink.
/// let reporter = StderrReporter::new(std::io::stderr());
/// reporter.plan_resolved(&plan);
/// ```
pub trait ProvisioningReporter: Debug + Send + Sync {
    /// Reports a resolved boot plan, before any billable resource exists.
    ///
    /// # Parameters
    /// - `plan`: the resolved type, capacity, and compatibility default.
    fn plan_resolved(&self, _plan: &BootVolumePlan) {}

    /// Reports the instance that now exists, before readiness checks begin.
    ///
    /// # Parameters
    /// - `handle`: the created instance, including the root volume the provider reported when one
    ///   was captured.
    /// - `cache_volume_id`: the retained cache volume the request named, or `None` when the run has
    ///   no cache. This is the requested identifier, not a separately verified allocation.
    fn instance_created(&self, _handle: &InstanceHandle, _cache_volume_id: Option<&str>) {}

    /// Reports one completed volume status read while waiting for a volume.
    ///
    /// The reporter receives every attempt; a text reporter may choose to
    /// print only state transitions so a long wait does not flood output.
    fn volume_status_polled(&self, _poll: &VolumeStatusPoll) {}

    /// Reports whether create reconciliation found, listed or deleted a volume.
    fn volume_reconciled(&self, _event: &VolumeReconciliation) {}

    /// Reports one guest cache unmount and whether provider teardown followed.
    fn cache_unmounted(&self, _event: &CacheUnmount) {}

    /// Reports a volume the janitor skipped because it is protected.
    fn volume_skipped(&self, _event: &VolumeSkipped) {}
}

/// Discards every event.
///
/// This is the default for an orchestrator built without a reporter, so
/// existing callers keep their silent behaviour.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoopReporter;

impl ProvisioningReporter for NoopReporter {}

/// Renders the boot plan as one line.
///
/// The compatibility-default marker is included only when a setting was
/// defaulted, so a reader can tell a chosen value from an inherited one.
///
/// # Parameters
/// - `plan`: the resolved plan to render.
///
/// # Returns
/// One line naming the provider identifier, both size units, and whether the
/// settings were configured or defaulted.
///
/// For example, an explicit 20 GB local plan renders
/// `boot volume: l_ssd 20 GB (20000000000 bytes) [configured]`.
#[must_use]
pub fn render_plan_line(plan: &BootVolumePlan) -> String {
    format!(
        "boot volume: {} {} [{}]",
        provider_id(plan.volume_type),
        format_size(plan.size_bytes),
        source_label(plan)
    )
}

/// Renders the created instance's boot and cache allocations.
///
/// The boot line comes from the handle's recorded root volume and the cache
/// line from the request's own cache setting; neither is inferred from the
/// other. A handle without a recorded root renders `unknown` rather than
/// omitting the line, so an operator can see that the value is missing.
///
/// # Parameters
/// - `handle`: the created instance, whose boot record supplies the boot line.
/// - `cache_volume_id`: the retained cache volume the request named, or `None` to report `none`.
///
/// # Returns
/// Two lines: the boot allocation, then the cache allocation.
///
/// For example, a handle with a 20 GB local root and no cache renders
/// `boot volume: vol-root l_ssd 20 GB (20000000000 bytes) [configured]` then
/// `cache volume: none`.
#[must_use]
pub fn render_allocation_lines(handle: &InstanceHandle, cache_volume_id: Option<&str>) -> String {
    let boot = handle.boot_volume.as_ref().map_or_else(
        || String::from("boot volume: unknown"),
        |record| {
            format!(
                "boot volume: {} {} {} [{}]",
                record.root.id,
                provider_id(record.root.volume_type),
                format_size(record.root.size_bytes),
                source_label(&record.plan)
            )
        },
    );
    let cache = cache_volume_id.map_or_else(
        || String::from("cache volume: none"),
        |id| format!("cache volume: {id}"),
    );
    format!("{boot}\n{cache}")
}

/// Describes where the plan's settings came from, and why each default was
/// used.
///
/// The rationale is chosen per defaulted setting, not per plan: a type-only
/// default explains why that storage type was chosen, while a size-only
/// default explains how the capacity was derived. Reporting the size reason
/// for a type-only default would misdescribe an explicitly configured size.
///
/// For example, a type-only local default renders
/// `compatibility default: type (local available)`, while a size-only
/// Block Storage default renders
/// `compatibility default: size (image root or 10 GB)`.
fn source_label(plan: &BootVolumePlan) -> String {
    let defaulted = plan.compatibility_default;
    if !defaulted.has_default() {
        return String::from("configured");
    }
    let mut reasons = Vec::with_capacity(2);
    if defaulted.volume_type {
        reasons.push(type_default_reason(plan.volume_type));
    }
    if defaulted.size {
        reasons.push(size_default_reason(plan.volume_type));
    }
    format!(
        "compatibility default: {} ({})",
        defaulted_settings(defaulted),
        reasons.join("; ")
    )
}

/// Why the compatibility default chose `volume_type`.
///
/// Block Storage is the default when either the instance type or the image
/// cannot use local storage, so the wording covers both conditions rather
/// than claiming one.
const fn type_default_reason(volume_type: BootVolumeType) -> &'static str {
    match volume_type {
        BootVolumeType::Local => "local available",
        BootVolumeType::Sbs => "no usable local storage",
    }
}

/// How the compatibility default derived a capacity for `volume_type`.
const fn size_default_reason(volume_type: BootVolumeType) -> &'static str {
    match volume_type {
        BootVolumeType::Local => "type maximum",
        BootVolumeType::Sbs => "image root or 10 GB",
    }
}

/// Writes each reported fact to a stream, one line per fact.
///
/// A write failure is swallowed: a closed stream must not change the outcome
/// of a provisioning run.
///
/// # Examples
///
/// ```ignore
/// let reporter = StderrReporter::new(std::io::stderr());
/// orchestrator.with_reporter(Arc::new(reporter));
/// ```
pub struct StderrReporter<W: Write> {
    /// Destination for the lines.
    writer: Mutex<W>,
}

impl<W: Write> StderrReporter<W> {
    /// Creates a reporter writing to `writer`.
    ///
    /// # Parameters
    /// - `writer`: destination for the report lines, usually [`std::io::stderr`].
    ///
    /// # Returns
    /// A reporter that writes one line per reported fact.
    #[must_use]
    pub const fn new(writer: W) -> Self {
        Self {
            writer: Mutex::new(writer),
        }
    }

    /// Writes `line` followed by a newline, ignoring failures.
    fn emit(&self, line: impl Display) {
        let mut guard = match self.writer.lock() {
            Ok(guard) => guard,
            // A poisoned lock means a previous write panicked mid-line. The
            // report is diagnostic, so it is skipped rather than escalated.
            Err(poisoned) => poisoned.into_inner(),
        };
        writeln!(guard, "{line}").ok();
    }
}

impl<W: Write> Debug for StderrReporter<W> {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("StderrReporter")
    }
}

impl<W: Write + Send> ProvisioningReporter for StderrReporter<W> {
    fn plan_resolved(&self, plan: &BootVolumePlan) { self.emit(render_plan_line(plan)); }

    fn instance_created(&self, handle: &InstanceHandle, cache_volume_id: Option<&str>) {
        self.emit(render_allocation_lines(handle, cache_volume_id));
    }

    fn volume_status_polled(&self, poll: &VolumeStatusPoll) {
        if poll.is_transition {
            self.emit(poll);
        }
    }

    fn volume_reconciled(&self, event: &VolumeReconciliation) { self.emit(event); }

    fn cache_unmounted(&self, event: &CacheUnmount) { self.emit(event); }

    fn volume_skipped(&self, event: &VolumeSkipped) { self.emit(event); }
}

#[cfg(test)]
mod tests;
