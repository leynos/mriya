//! Reporter that records every reported fact, in call order.

/// Reporter that records every fact it is given, in call order.
///
/// Used by the orchestration tests to assert what a run or init reports
/// without capturing a process stream. One ordered history is kept so a test
/// can prove the plan is reported before the allocation; separate per-kind
/// vectors would let the wrong order pass.
#[derive(Clone, Debug, Default)]
pub struct RecordingReporter {
    /// Every callback received so far, in call order.
    events: std::sync::Arc<std::sync::Mutex<Vec<ReportEvent>>>,
}

/// One reporter callback, in the order it happened.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReportEvent {
    /// A resolved boot plan was reported.
    Plan(crate::boot_volume::BootVolumePlan),
    /// A created instance was reported.
    Allocation(ReportedAllocation),
    /// A volume status read was reported.
    VolumeStatusPoll(crate::provisioning::VolumeStatusPoll),
    /// A create reconciliation observation was reported.
    VolumeReconciliation(crate::provisioning::VolumeReconciliation),
    /// A guest cache unmount was reported.
    CacheUnmount(crate::provisioning::CacheUnmount),
    /// A protected volume skipped by the janitor was reported.
    VolumeSkipped(crate::provisioning::VolumeSkipped),
}

/// One `instance_created` report, reduced to what the assertions read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReportedAllocation {
    /// The boot record the handle carried, or `None` when it had none.
    pub boot_volume: Option<String>,
    /// The cache volume identifier the request named.
    pub cache_volume_id: Option<String>,
}

impl RecordingReporter {
    /// Creates a reporter with nothing recorded.
    ///
    /// # Returns
    ///
    /// A reporter whose history starts empty.
    #[must_use]
    pub fn new() -> Self { Self::default() }

    /// Returns every event recorded so far, in call order.
    ///
    /// # Returns
    ///
    /// An owned snapshot of the recorded events in call order.
    #[must_use]
    pub fn events(&self) -> Vec<ReportEvent> {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Returns the plans recorded so far, in call order.
    ///
    /// # Returns
    ///
    /// An owned snapshot of the recorded boot plans in call order.
    #[must_use]
    pub fn plans(&self) -> Vec<crate::boot_volume::BootVolumePlan> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ReportEvent::Plan(plan) => Some(plan),
                _ => None,
            })
            .collect()
    }

    /// Appends one event in call order.
    fn push(&self, event: ReportEvent) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event);
    }

    /// Returns the allocations recorded so far, in call order.
    ///
    /// # Returns
    ///
    /// An owned snapshot of the recorded allocations in call order.
    #[must_use]
    pub fn allocations(&self) -> Vec<ReportedAllocation> {
        self.events()
            .into_iter()
            .filter_map(|event| match event {
                ReportEvent::Allocation(allocation) => Some(allocation),
                _ => None,
            })
            .collect()
    }
}

impl crate::provisioning::ProvisioningReporter for RecordingReporter {
    fn plan_resolved(&self, plan: &crate::boot_volume::BootVolumePlan) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ReportEvent::Plan(*plan));
    }

    fn instance_created(
        &self,
        handle: &crate::backend::InstanceHandle,
        cache_volume_id: Option<&str>,
    ) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(ReportEvent::Allocation(ReportedAllocation {
                boot_volume: handle
                    .boot_volume
                    .as_ref()
                    .map(|allocation| allocation.root.id.clone()),
                cache_volume_id: cache_volume_id.map(str::to_owned),
            }));
    }

    fn volume_status_polled(&self, poll: &crate::provisioning::VolumeStatusPoll) {
        self.push(ReportEvent::VolumeStatusPoll(poll.clone()));
    }

    fn volume_reconciled(&self, event: &crate::provisioning::VolumeReconciliation) {
        self.push(ReportEvent::VolumeReconciliation(event.clone()));
    }

    fn cache_unmounted(&self, event: &crate::provisioning::CacheUnmount) {
        self.push(ReportEvent::CacheUnmount(event.clone()));
    }

    fn volume_skipped(&self, event: &crate::provisioning::VolumeSkipped) {
        self.push(ReportEvent::VolumeSkipped(event.clone()));
    }
}
