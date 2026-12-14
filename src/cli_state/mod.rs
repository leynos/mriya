//! Ledger creation and the `mriya recover` command.
//!
//! `run` and `init` open a journal-backed ledger before provisioning, and
//! `recover` replays every journal left behind. Recovery never deletes a
//! retained volume: it verifies the volume is present and detached, prints the
//! configuration setting that would make it reusable, and removes the journal
//! only after cleanup verified its postconditions.
//!
//! Cleanup and settlement are separate decisions. Cleanup acts on the
//! dispositions recorded in the journal, preserving a cache whose formatting
//! may have started while leaving the helper instance's local root owned.
//! Settlement then reads the effective configuration again and keeps the
//! journal until every retained volume it verified is recorded there, so a
//! setting removed during cleanup cannot settle the journal. Owned-volume
//! deletion shares a cross-process guard with configuration writes, which
//! closes the race between configuring a cache and cleanup deleting it.

use std::{
    io::{self, Write},
    sync::Arc,
};

use mriya::{
    AllocationScope,
    AllocationTag,
    Cancellation,
    Disposition,
    JournalStore,
    LedgerSink,
    ResourceKind,
    ResourceLedger,
    ScalewayBackend,
    ScalewayConfig,
};

use crate::CliError;

mod recovery;

use recovery::{LiveVolumeId, Recovery, ReplayStep};

/// Opens a journal-backed ledger for a new allocation.
///
/// # Parameters
///
/// - `scope`: the zone and project every recorded resource belongs to.
/// - `env`: environment that resolves the state directory.
///
/// # Errors
///
/// Returns [`CliError::Config`] when the state directory cannot be resolved.
pub(crate) fn open_ledger(
    scope: AllocationScope,
    env: &impl mockable::Env,
) -> Result<ResourceLedger, CliError> {
    let store = JournalStore::from_env(env).map_err(|error| CliError::Config(error.to_string()))?;
    Ok(open_ledger_with(&store, scope))
}

/// Opens a journal-backed ledger in an explicit store.
fn open_ledger_with(store: &JournalStore, scope: AllocationScope) -> ResourceLedger {
    let tag = AllocationTag::generate();
    let journal = store.handle(&tag);
    let sink: Arc<dyn LedgerSink> = Arc::new(journal);
    ResourceLedger::with_tag(scope, tag, Some(sink))
}

/// Warns on `target` when earlier runs left recovery journals behind.
///
/// # Parameters
///
/// - `env`: environment that resolves the state directory.
/// - `target`: writer that receives the warning, if any journals remain.
pub(crate) fn warn_about_pending_journals(env: &impl mockable::Env, target: &mut impl Write) {
    let Ok(store) = JournalStore::from_env(env) else {
        return;
    };
    let Ok(paths) = store.journals() else {
        return;
    };
    if paths.is_empty() {
        return;
    }
    warn_with(&store, &paths, target);
}

/// Writes the pending-journal warning, if any journals remain.
fn warn_with(store: &JournalStore, paths: &[camino::Utf8PathBuf], target: &mut impl Write) {
    if paths.is_empty() {
        return;
    }
    writeln!(
        target,
        "warning: {} recovery journal(s) from earlier runs remain in {}; run `mriya recover` to clean them up",
        paths.len(),
        store.root()
    )
    .ok();
}

/// Replays every recovery journal and reports the outcome.
///
/// A journal whose owning `mriya run` is still alive is skipped: that run is
/// rewriting it and using the resources it names. A journal whose owner could
/// not be identified, as happens on a host without `/proc`, may belong to a
/// live run; it is kept unless the operator passed `force`, the explicit
/// assertion that no run owns it. The retained cache identifiers a recovery
/// preserves must already be recorded in configuration before the journal is
/// removed, so a journal that only carries the ID stays available to `mriya
/// recover` after the configuration is fixed.
///
/// # Parameters
///
/// - `cancellation`: signal view used to stop between journals and during cleanup.
/// - `force`: replay journals whose owning process could not be identified.
///
/// # Errors
///
/// Returns [`CliError`] when configuration, the journal directory, or the
/// backend cannot be used. Residual resources are reported as a failed result
/// rather than as a configuration error.
pub(crate) async fn recover_command(
    cancellation: &Cancellation,
    force: bool,
) -> Result<i32, CliError> {
    let store = JournalStore::from_env(&mockable::DefaultEnv)
        .map_err(|error| CliError::Config(error.to_string()))?;
    let paths = store
        .journals()
        .map_err(|error| CliError::Config(error.to_string()))?;

    let mut stdout = io::stdout();
    if paths.is_empty() {
        writeln!(stdout, "no recovery journals found in {}", store.root()).ok();
        return Ok(0);
    }

    let config = ScalewayConfig::load_without_cli_args()
        .map_err(|error| CliError::Config(error.to_string()))?;
    let backend = ScalewayBackend::new(config.clone())
        .map_err(|error| CliError::Backend(error.to_string()))?;
    let configured = configured_volume_id(&config);
    let config_source = LiveVolumeId;
    let recovery: Recovery<'_, ScalewayBackend, LiveVolumeId> = Recovery {
        store: &store,
        backend: &backend,
        config: &config_source,
        configured: configured.as_deref(),
        force,
    };

    let mut failed = false;
    for path in paths {
        if let Some(signal) = cancellation.signal() {
            writeln!(
                stdout,
                "{} received; stopped before replaying {path}",
                signal.as_str()
            )
            .ok();
            return Ok(signal.exit_code());
        }
        match recovery.replay_path(&path, cancellation, &mut stdout).await {
            ReplayStep::Settled | ReplayStep::Skipped => {}
            ReplayStep::Kept(reason) => {
                failed = true;
                writeln!(stdout, "journal kept at {path}: {reason}").ok();
            }
            ReplayStep::Interrupted(signal) => {
                writeln!(
                    stdout,
                    "{} received while replaying {path}; the journal is kept",
                    signal.as_str()
                )
                .ok();
                return Ok(signal.exit_code());
            }
        }
    }

    if failed { Ok(1) } else { Ok(0) }
}

/// Marks a volume named in configuration as retained before recovery cleanup.
///
/// The journal can still say `Owned` when promoting a formatted `init` volume
/// failed and cleanup could not persist the retry. Replaying that journal must
/// not delete a volume the user has configured as a cache, so the in-memory
/// disposition takes precedence for this replay even if the journal cannot be
/// updated.
fn retain_configured_volume(ledger: &ResourceLedger, configured: Option<&str>) {
    let Some(volume_id) = configured else {
        return;
    };
    for kind in [ResourceKind::InstanceVolume, ResourceKind::BlockVolume] {
        if ledger
            .find(kind, volume_id)
            .is_some_and(|entry| entry.disposition == Disposition::Owned)
        {
            let _promotion = ledger.promote(kind, volume_id, Disposition::Retained);
        }
    }
}

/// Preserves the init cache volume whose formatting may have completed.
///
/// A crash after mkfs but before the promotion was written leaves the journal
/// with `format_pending` set and the cache volume marked owned. Recovery must
/// treat that volume as retained: it may already hold the user's cache data.
/// The marker records the cache volume's identifier, so recovery promotes
/// exactly that volume; the order in which entries were recorded cannot select
/// a different one.
///
/// Only the cache is promoted. `init` also records the helper instance's local
/// root as another owned `InstanceVolume`; promoting the root too would both
/// disable its cleanup and keep the journal waiting for a root that is never
/// configured.
///
/// Journals written before the marker carried an identifier keep the old
/// behaviour: the first recorded `InstanceVolume` stands in for the cache,
/// which is the ordering those journals relied on. That fallback is the
/// compatibility path only; a journal that names its cache never uses it.
fn preserve_formatted_volume(ledger: &ResourceLedger) {
    if !ledger.has_format_pending() {
        return;
    }
    let Some(volume_id) = formatted_volume_id(ledger) else {
        return;
    };
    // The recorded cache may already have been promoted by the configured-ID
    // policy above; only an owned entry needs the format marker's promotion.
    let is_owned = ledger
        .find(ResourceKind::InstanceVolume, &volume_id)
        .is_some_and(|entry| entry.disposition == Disposition::Owned);
    if is_owned {
        let _promotion = ledger.promote(
            ResourceKind::InstanceVolume,
            &volume_id,
            Disposition::Retained,
        );
    }
}

/// Returns the cache volume the format marker names, or its legacy stand-in.
///
/// A journal written by this build records the cache identifier with the
/// marker. A legacy journal only sets the marker, so the first recorded
/// `InstanceVolume` stands in for the cache, mirroring the order `init` used
/// before the identifier was stored. A named identifier that matches no
/// recorded entry returns `Some` and promotes nothing, so the fallback cannot
/// silently select the helper root instead.
fn formatted_volume_id(ledger: &ResourceLedger) -> Option<String> {
    ledger.format_pending_volume().or_else(|| {
        ledger
            .entries()
            .into_iter()
            .find(|entry| entry.resource.kind() == ResourceKind::InstanceVolume)
            .map(|entry| entry.resource.id().to_owned())
    })
}

/// Returns the cache volume ID the run selects, if any.
///
/// `config` is the merged configuration the run uses, where
/// `SCW_DEFAULT_VOLUME_ID` overrides the file. Reading the file separately
/// would protect only its value and miss an environment-selected cache.
fn configured_volume_id(config: &ScalewayConfig) -> Option<String> {
    config
        .default_volume_id
        .clone()
        .filter(|volume_id| !volume_id.trim().is_empty())
}

#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod tests;
