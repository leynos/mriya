//! Instance teardown and its outcome note.

use std::{fmt::Display, io::Write as _, time::Instant};

use super::{RunOrchestrator, TeardownTarget};
use crate::{
    backend::Backend,
    bench::record::PhaseKind,
    run::RunRecorder,
    sync::CommandRunner,
    teardown::append_teardown_note,
};

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: std::fmt::Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Tears down the instance and returns `err` as text, with a note appended
    /// when the detach or teardown also fails.
    ///
    /// The cache volume is detached before the destroy, because deleting an
    /// instance can delete an attached volume. A failed detach retains the
    /// instance and reports that the cache was not confirmed detached.
    ///
    /// For example, a destroy with no cache volume appends
    /// `" (teardown also failed: the instance may still exist)"` when the
    /// provider does not confirm the instance is gone.
    pub(in crate::run) async fn destroy_with_note<E: Display>(
        &self,
        target: &TeardownTarget<'_>,
        err: &E,
        recorder: Option<&mut RunRecorder<'_>>,
    ) -> String {
        self.observer
            .observe(crate::bench::observe::Observation::PhaseStarted(
                PhaseKind::Teardown,
            ));
        let started = Instant::now();
        let cleanup = crate::bootstrap::detach_and_destroy(
            &self.backend,
            target.handle,
            target.volume_id,
            err.to_string(),
        )
        .await;
        self.observer
            .observe(crate::bench::observe::Observation::PhaseFinished {
                phase: PhaseKind::Teardown,
                duration: started.elapsed(),
                succeeded: cleanup.confirmed,
            });
        if !cleanup.confirmed {
            drop(writeln!(
                std::io::stderr(),
                "mriya: instance cleanup failed: {message}",
                message = cleanup.message
            ));
        }
        let note = (!cleanup.confirmed).then(|| {
            if cleanup.message.contains("cache detach failed") {
                String::from(
                    " (cache detach failed; detachment could not be confirmed, so the instance was retained)",
                )
            } else {
                String::from(crate::run::error::TEARDOWN_FAILED_NOTE)
            }
        });
        if let Some(active) = recorder {
            active.record_teardown(cleanup.confirmed, note.clone(), self.clock);
        }
        append_teardown_note(err.to_string(), note.as_ref())
    }
}
