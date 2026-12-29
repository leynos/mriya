//! Work-budget enforcement for Scaleway provider requests.
//!
//! These helpers keep the run budget and teardown budget distinct: requests
//! issued while a run is active are bounded by the remaining work time, while
//! cleanup clones disable that bound so teardown can apply its own deadline.
//! A stopped or expired run can therefore finish teardown without every
//! provider call being cut short by an exhausted work budget.

use std::time::Duration;

use super::{ScalewayBackend, lifecycle};
use crate::run_control::RunControl;

impl ScalewayBackend {
    /// Returns the stop reason recorded on the shared run control, if any.
    pub(in crate::scaleway) fn stopped_reason(&self) -> Option<crate::run_control::StopReason> {
        self.control.as_ref().and_then(RunControl::poll_stop)
    }

    /// Returns the stop reason while the work budget applies to this backend.
    pub(in crate::scaleway) fn work_stopped_reason(
        &self,
    ) -> Option<crate::run_control::StopReason> {
        self.enforce_work_deadline
            .then(|| self.stopped_reason())
            .flatten()
    }

    /// Returns the timeout for one provider request.
    ///
    /// Read-only and mutating requests started during the work phase are
    /// bounded by the remaining run budget so an unresponsive provider cannot
    /// hold the run past its declared deadline. Cleanup disables the work
    /// budget and uses the shared per-request timeout instead.
    pub(in crate::scaleway) fn request_timeout(&self) -> Duration {
        let remaining = self.remaining_work_budget();
        remaining.map_or(lifecycle::HTTP_TIMEOUT, |left| {
            left.max(Duration::from_millis(1))
                .min(lifecycle::HTTP_TIMEOUT)
        })
    }

    /// Returns the remaining work budget when it bounds this backend.
    ///
    /// A recorded stop means no further work request is admitted; a request
    /// already in flight is still bounded by the remaining time to the run's
    /// deadline, so an operation started just before a signal cannot hang for
    /// a full request timeout.
    fn remaining_work_budget(&self) -> Option<Duration> {
        if !self.enforce_work_deadline {
            return None;
        }
        self.control.as_ref()?.remaining()
    }

    /// Returns a clone whose provider requests are not bounded by work stops.
    pub(in crate::scaleway) fn without_work_deadline(&self) -> Self {
        let mut cleanup = self.clone();
        cleanup.enforce_work_deadline = false;
        cleanup
    }
}
