//! Retaining the formatted volume and recording its identifier.
//!
//! Once formatting succeeds the volume belongs to the user: it is promoted to
//! `Retained` before cleanup runs, so cleanup detaches but never deletes it,
//! and its identifier is written to configuration. A promotion that cannot be
//! persisted still runs helper cleanup, but the journal is removed so recovery
//! cannot delete the formatted cache.

use std::fmt::Display;

use super::{
    InitError,
    InitOrchestrator,
    InitOutcome,
    finish::InitContext,
    orchestrator::CleanupOutcome,
    outcome::{after_volume, interrupted_note, retained_note},
};
use crate::{
    backend::Backend,
    cancel::Signal,
    cleanup::CleanupFailure,
    config_store::ConfigWriter,
    ownership::{Disposition, LedgerError, ResourceKind, ResourceLedger, ResourceRef},
    sync::CommandRunner,
    volume::{VolumeBackend, VolumeHandle},
};

impl<B, R, W> InitOrchestrator<B, R, W>
where
    B: Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
    W: ConfigWriter,
{
    /// Marks the created volume as retained, refusing to continue unless the
    /// ledger and journal agree.
    pub(super) fn promote_retained(
        ledger: &ResourceLedger,
        volume: &VolumeHandle,
    ) -> Result<(), InitError<B::Error>> {
        // From here the volume is the user's cache: it must survive cleanup.
        // The promotion must reach the journal before cleanup can delete an
        // `Owned` volume, so a persistence failure stops here rather than
        // risking a later recovery deleting the formatted cache.
        match ledger.promote(
            ResourceKind::InstanceVolume,
            &volume.id,
            Disposition::Retained,
        ) {
            Ok(()) => {}
            Err(LedgerError::Persist { ref message }) => {
                // The journal still records the volume as owned, so letting
                // recovery replay it would delete the formatted cache. Report a
                // typed failure; `finish_success` runs helper cleanup with the
                // in-memory disposition still `Retained` and removes the
                // journal so recovery cannot delete the volume.
                return Err(after_volume(
                    InitError::Ledger(format!(
                        "the ledger could not record the retention: {message}"
                    )),
                    volume,
                    retained_note(&volume.id),
                    None,
                ));
            }
            Err(LedgerError::NotRecorded { .. }) => ledger.record(
                ResourceRef::instance_volume(&volume.id, &volume.zone),
                Disposition::Retained,
            ),
        }
        if ledger
            .find(ResourceKind::InstanceVolume, &volume.id)
            .is_some_and(|entry| entry.disposition == Disposition::Owned)
        {
            // A failed record() leaves the previous `Owned` entry in place; the
            // journal must not be trusted to preserve a volume it still marks
            // for deletion.
            return Err(after_volume(
                InitError::Cleanup(CleanupFailure::new()),
                volume,
                format!(
                    "{retained}; the ledger still records the volume as owned",
                    retained = retained_note(&volume.id)
                ),
                None,
            ));
        }
        Ok(())
    }

    /// Cleans up helper resources when the volume's retention could not be
    /// recorded durably.
    ///
    /// The in-memory disposition is `Retained`, so cleanup preserves and
    /// detaches the volume while removing the formatter instance and its
    /// resources. The journal is then removed: its durable record still marks
    /// the volume as owned, and leaving it would let `mriya recover` delete the
    /// formatted cache.
    pub(super) async fn finish_unrecorded_retention(
        &self,
        context: &InitContext<'_>,
        volume: &VolumeHandle,
        error: InitError<B::Error>,
    ) -> InitError<B::Error> {
        let mut note = format!(
            "{retained}; the journal was removed so `mriya recover` cannot delete it",
            retained = retained_note(&volume.id)
        );
        match self.cleanup_retained(context, volume).await {
            Ok(warnings) => {
                if let Some(journal) = context.ledger.journal_path()
                    && context.ledger.clear_journal().is_err()
                {
                    note = format!(
                        "{retained}; the journal {journal} still records the volume as owned, \
                         so remove it before running `mriya recover`",
                        retained = retained_note(&volume.id)
                    );
                }
                for warning in warnings {
                    note.push_str("; note: ");
                    note.push_str(&warning);
                }
                after_volume(error, volume, note, None)
            }
            Err(cleanup) => {
                // The journal still says `Owned`. Try the persistence once more
                // now that cleanup has run; a success means recovery preserves
                // the volume instead of deleting it.
                let persisted = context
                    .ledger
                    .promote(
                        ResourceKind::InstanceVolume,
                        &volume.id,
                        Disposition::Retained,
                    )
                    .is_ok();
                let journal_state = if persisted {
                    "the journal now records the volume as retained"
                } else {
                    "the journal may still record the volume as owned"
                };
                after_volume(
                    error,
                    volume,
                    format!(
                        "{retained}; cleanup also failed: {cleanup}; {journal_state}",
                        retained = retained_note(&volume.id)
                    ),
                    None,
                )
            }
        }
    }

    /// Runs the ownership-aware cleanup and keeps the warnings it reports.
    pub(super) async fn cleanup_retained(
        &self,
        context: &InitContext<'_>,
        volume: &VolumeHandle,
    ) -> Result<Vec<String>, InitError<B::Error>> {
        let mut warnings = Vec::new();
        match self.cleanup(context.ledger, context.cancellation).await {
            CleanupOutcome::Completed(report) => warnings.extend(report.warnings),
            CleanupOutcome::Failed(failure) => {
                let note = format!(
                    "{retained}; cleanup could not verify it: {failure}",
                    retained = retained_note(&volume.id)
                );
                return Err(after_volume(
                    InitError::Cleanup(failure.clone()),
                    volume,
                    note,
                    Some(failure),
                ));
            }
            CleanupOutcome::Interrupted => {
                return Err(after_volume(
                    InitError::Cleanup(CleanupFailure::new()),
                    volume,
                    interrupted_note(context.ledger),
                    None,
                ));
            }
        }
        Ok(warnings)
    }

    /// Reports a signal that arrived while cleanup ran; the volume is retained,
    /// so its identifier is still written first.
    pub(super) fn cancelled_after_cleanup(
        &self,
        context: &InitContext<'_>,
        volume: &VolumeHandle,
        signal: Signal,
    ) -> InitError<B::Error> {
        let InitContext {
            request, ledger, ..
        } = *context;
        let written = self
            .config_writer
            .write_volume_id(&volume.id, request.overwrite_existing_volume_id);
        let journal = match &written {
            Ok(_) => {
                if ledger.clear_journal().is_ok() {
                    None
                } else {
                    ledger.journal_path()
                }
            }
            Err(_) => ledger.journal_path(),
        };
        InitError::Cancelled {
            message: format!(
                "{} received during cleanup; the volume {volume_id} is retained{written}",
                signal.as_str(),
                volume_id = volume.id,
                written = match written {
                    Ok(path) => format!(" and recorded in {path}"),
                    Err(error) => format!(", but recording it failed: {error}"),
                }
            ),
            signal,
            cleanup: None,
            journal,
        }
    }

    /// Writes the retained volume identifier unless a signal interrupted the
    /// initialization during cleanup.
    pub(super) fn write_retained(
        &self,
        context: &InitContext<'_>,
        volume: &VolumeHandle,
        warnings: Vec<String>,
    ) -> Result<InitOutcome, InitError<B::Error>> {
        let InitContext {
            request,
            ledger,
            cancellation,
        } = *context;
        if let Some(signal) = cancellation.signal() {
            return Err(self.cancelled_after_cleanup(context, volume, signal));
        }
        match self
            .config_writer
            .write_volume_id(&volume.id, request.overwrite_existing_volume_id)
        {
            Ok(config_path) => {
                ledger.clear_journal().ok();
                Ok(InitOutcome {
                    volume_id: volume.id.clone(),
                    config_path,
                    warnings,
                })
            }
            Err(error) => Err(after_volume(
                InitError::Config(error),
                volume,
                retained_note(&volume.id),
                None,
            )),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    //! Unit tests for the retention, cleanup, and cancellation outcomes.

    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use camino::Utf8PathBuf;

    use super::*;
    use crate::{
        Cancellation,
        backend::{BackendFuture, InstanceHandle, InstanceNetworking},
        cancel::CancelHandle,
        cleanup::CleanupFailure,
        config_store::ConfigStoreError,
        init::{InitRequest, orchestrator::InitOrchestrator},
        ownership::{AllocationTag, LedgerPersistError, LedgerSink, LedgerSnapshot},
        sync::{SyncConfig, Syncer},
        test_support::ScriptedRunner,
        volume::VolumeRequest,
    };

    /// Provider failure raised by the fake backend.
    #[derive(Debug, thiserror::Error)]
    #[error("fake backend failure")]
    pub(crate) struct FakeError;

    /// Cleanup outcome the fake backend reports.
    #[derive(Clone, Copy, Debug)]
    pub(crate) enum CleanupMode {
        /// Cleanup verifies every postcondition.
        Completed,
        /// Cleanup cannot verify its postconditions.
        Failed,
    }

    /// Backend that records cleanup calls and reports a scripted outcome.
    #[derive(Clone, Debug)]
    pub(crate) struct FakeBackend {
        /// Scripted cleanup outcome.
        mode: CleanupMode,
        /// Number of cleanup calls.
        cleanups: Arc<AtomicUsize>,
    }

    impl FakeBackend {
        pub(crate) fn new(mode: CleanupMode) -> Self {
            Self {
                mode,
                cleanups: Arc::new(AtomicUsize::new(0)),
            }
        }

        pub(crate) fn cleanup_calls(&self) -> usize { self.cleanups.load(Ordering::Relaxed) }
    }

    /// The failure the fake reports when cleanup cannot verify its work.
    fn cleanup_failure() -> CleanupFailure {
        let mut failure = CleanupFailure::new();
        failure.add_cause("cleanup denied");
        failure
    }

    impl Backend for FakeBackend {
        type Error = FakeError;

        fn create<'a>(
            &'a self,
            _request: &'a crate::backend::InstanceRequest,
            _ledger: &'a ResourceLedger,
        ) -> BackendFuture<'a, InstanceHandle, Self::Error> {
            Box::pin(async { Err(FakeError) })
        }

        fn wait_for_ready<'a>(
            &'a self,
            _handle: &'a InstanceHandle,
        ) -> BackendFuture<'a, InstanceNetworking, Self::Error> {
            Box::pin(async { Err(FakeError) })
        }

        fn cleanup<'a>(
            &'a self,
            _ledger: &'a ResourceLedger,
        ) -> BackendFuture<'a, crate::cleanup::CleanupReport, CleanupFailure> {
            self.cleanups.fetch_add(1, Ordering::Relaxed);
            let mode = self.mode;
            Box::pin(async move {
                match mode {
                    CleanupMode::Completed => Ok(crate::cleanup::CleanupReport::default()),
                    CleanupMode::Failed => Err(cleanup_failure()),
                }
            })
        }
    }

    impl VolumeBackend for FakeBackend {
        fn create_volume<'a>(
            &'a self,
            _request: &'a VolumeRequest,
            _ledger: &'a ResourceLedger,
        ) -> BackendFuture<'a, VolumeHandle, Self::Error> {
            Box::pin(async { Err(FakeError) })
        }
    }

    /// Configuration writer that records writes and can fail them.
    #[derive(Clone, Debug)]
    pub(crate) struct FakeWriter {
        /// Whether the next write fails.
        fail: bool,
        /// Number of write attempts.
        writes: Arc<AtomicUsize>,
    }

    impl FakeWriter {
        pub(crate) fn new(fail: bool) -> Self {
            Self {
                fail,
                writes: Arc::new(AtomicUsize::new(0)),
            }
        }

        pub(crate) fn write_attempts(&self) -> usize { self.writes.load(Ordering::Relaxed) }
    }

    impl ConfigWriter for FakeWriter {
        fn current_volume_id(&self) -> Result<Option<String>, ConfigStoreError> { Ok(None) }

        fn write_volume_id(
            &self,
            _volume_id: &str,
            _force: bool,
        ) -> Result<Utf8PathBuf, ConfigStoreError> {
            self.writes.fetch_add(1, Ordering::Relaxed);
            if self.fail {
                return Err(ConfigStoreError::Io {
                    path: Utf8PathBuf::from("mriya.toml"),
                    message: String::from("simulated write failure"),
                });
            }
            Ok(Utf8PathBuf::from("mriya.toml"))
        }
    }

    /// Journal sink whose writes always fail.
    #[derive(Debug)]
    pub(crate) struct FailingSink;

    impl LedgerSink for FailingSink {
        fn persist(&self, _snapshot: &LedgerSnapshot) -> Result<(), LedgerPersistError> {
            Err(LedgerPersistError::new("disk full"))
        }

        fn location(&self) -> Option<Utf8PathBuf> {
            Some(Utf8PathBuf::from("/state/mriya/runs/journal.json"))
        }
    }

    pub(crate) fn request() -> InitRequest {
        let instance_request = crate::backend::InstanceRequest::builder()
            .image_label("ubuntu")
            .instance_type("DEV1-S")
            .zone("fr-par-1")
            .project_id("project")
            .architecture("x86_64")
            .build()
            .expect("the request must build");
        InitRequest {
            volume: VolumeRequest::new("cache", 10_000_000_000, "fr-par-1", "project"),
            instance_request,
            overwrite_existing_volume_id: true,
        }
    }

    pub(crate) fn volume() -> VolumeHandle {
        VolumeHandle::new(String::from("vol-1"), String::from("fr-par-1"))
    }

    fn sync_config() -> SyncConfig {
        SyncConfig {
            rsync_bin: String::from("rsync"),
            ssh_bin: String::from("ssh"),
            ssh_user: String::from("ubuntu"),
            remote_path: String::from("/remote"),
            ssh_batch_mode: true,
            ssh_strict_host_key_checking: false,
            ssh_known_hosts_file: String::from("/dev/null"),
            ssh_identity_file: None,
            volume_mount_path: String::from("/mriya"),
            route_build_caches: true,
            create_cache_directories: true,
        }
    }

    pub(crate) fn orchestrator(
        backend: FakeBackend,
        writer: FakeWriter,
    ) -> InitOrchestrator<FakeBackend, ScriptedRunner, FakeWriter> {
        let syncer =
            Syncer::new(sync_config(), ScriptedRunner::default()).expect("the syncer must build");
        InitOrchestrator::new(backend, syncer, writer)
    }

    fn ledger_with_owned_volume(sink: Option<Arc<dyn LedgerSink>>) -> ResourceLedger {
        let ledger = ResourceLedger::with_tag(
            crate::ownership::AllocationScope::new("fr-par-1", "project"),
            AllocationTag::generate(),
            sink,
        );
        ledger.record(
            ResourceRef::instance_volume("vol-1", "fr-par-1"),
            Disposition::Owned,
        );
        ledger
    }

    #[tokio::test]
    async fn a_successful_run_retains_and_records_the_volume() {
        let backend = FakeBackend::new(CleanupMode::Completed);
        let writer = FakeWriter::new(false);
        let orchestrator = orchestrator(backend.clone(), writer.clone());
        let request = request();
        let ledger = ledger_with_owned_volume(None);
        let cancellation = Cancellation::never();
        let context = InitContext {
            request: &request,
            ledger: &ledger,
            cancellation: &cancellation,
        };

        let outcome = orchestrator
            .finish_success(&context, &volume())
            .await
            .expect("retention must succeed");

        assert_eq!(outcome.volume_id, "vol-1");
        assert_eq!(writer.write_attempts(), 1);
        assert_eq!(backend.cleanup_calls(), 1);
        assert_eq!(
            ledger
                .find(ResourceKind::InstanceVolume, "vol-1")
                .map(|entry| entry.disposition),
            Some(Disposition::Retained)
        );
    }

    #[tokio::test]
    async fn a_failed_cleanup_keeps_the_retained_volume_note() {
        let backend = FakeBackend::new(CleanupMode::Failed);
        let writer = FakeWriter::new(false);
        let orchestrator = orchestrator(backend, writer.clone());
        let request = request();
        let ledger = ledger_with_owned_volume(None);
        let cancellation = Cancellation::never();
        let context = InitContext {
            request: &request,
            ledger: &ledger,
            cancellation: &cancellation,
        };

        let error = orchestrator
            .finish_success(&context, &volume())
            .await
            .expect_err("a failed cleanup must be reported");

        let rendered = error.to_string();
        assert!(rendered.contains("retained"), "{rendered}");
        assert!(rendered.contains("cleanup"), "{rendered}");
        assert_eq!(writer.write_attempts(), 0);
    }

    #[tokio::test]
    async fn a_config_write_failure_keeps_the_volume_recoverable() {
        let backend = FakeBackend::new(CleanupMode::Completed);
        let writer = FakeWriter::new(true);
        let orchestrator = orchestrator(backend, writer.clone());
        let request = request();
        let ledger = ledger_with_owned_volume(None);
        let cancellation = Cancellation::never();
        let context = InitContext {
            request: &request,
            ledger: &ledger,
            cancellation: &cancellation,
        };

        let error = orchestrator
            .finish_success(&context, &volume())
            .await
            .expect_err("a config failure must be reported");

        let rendered = error.to_string();
        assert!(rendered.contains("vol-1"), "{rendered}");
        assert!(rendered.contains("default_volume_id"), "{rendered}");
        assert_eq!(writer.write_attempts(), 1);
    }

    #[tokio::test]
    async fn an_unpersistable_retention_cleans_up_and_removes_the_journal() {
        let backend = FakeBackend::new(CleanupMode::Completed);
        let writer = FakeWriter::new(false);
        let orchestrator = orchestrator(backend.clone(), writer.clone());
        let request = request();
        let sink: Arc<dyn LedgerSink> = Arc::new(FailingSink);
        let ledger = ledger_with_owned_volume(Some(sink));
        let cancellation = Cancellation::never();
        let context = InitContext {
            request: &request,
            ledger: &ledger,
            cancellation: &cancellation,
        };

        let error = orchestrator
            .finish_success(&context, &volume())
            .await
            .expect_err("an unpersistable retention must be reported");

        let rendered = error.to_string();
        assert!(rendered.contains("retained"), "{rendered}");
        assert!(rendered.contains("journal was removed"), "{rendered}");
        assert_eq!(backend.cleanup_calls(), 1);
        assert_eq!(writer.write_attempts(), 0);
    }

    #[tokio::test]
    async fn a_signal_during_cleanup_retains_and_reports_the_volume() {
        let backend = FakeBackend::new(CleanupMode::Completed);
        let writer = FakeWriter::new(false);
        let orchestrator = orchestrator(backend, writer.clone());
        let request = request();
        let ledger = ledger_with_owned_volume(None);
        let (handle, cancellation) = CancelHandle::channel();
        handle.cancel(Signal::Interrupt);
        let context = InitContext {
            request: &request,
            ledger: &ledger,
            cancellation: &cancellation,
        };

        let error = orchestrator
            .finish_success(&context, &volume())
            .await
            .expect_err("a signal must be reported");

        let rendered = error.to_string();
        assert!(rendered.contains("SIGINT"), "{rendered}");
        assert!(rendered.contains("retained"), "{rendered}");
        assert_eq!(writer.write_attempts(), 1);
    }
}
