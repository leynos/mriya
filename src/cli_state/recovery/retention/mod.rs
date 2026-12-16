//! Retention policy for the volumes a recovery replay preserves.
//!
//! A journal can describe a volume as owned while the operator has since
//! configured it as a cache, or while `init` may already have formatted it.
//! Replay must never delete either. This module owns those two decisions and
//! the effective-value helpers they share; the replay engine calls them before
//! cleanup runs, and the command reports the warnings a failed promotion
//! leaves behind.
//!
//! The module deliberately knows nothing about how a replay is scheduled or
//! how it is reported, so a change to the command's output or the engine's
//! ports leaves it untouched.

use mriya::{Disposition, ResourceKind, ResourceLedger, ScalewayConfig};

/// Marks a volume named in configuration as retained before recovery cleanup.
///
/// The journal can still say `Owned` when promoting a formatted `init` volume
/// failed and cleanup could not persist the retry. Replaying that journal must
/// not delete a volume the user has configured as a cache, so the in-memory
/// disposition takes precedence for this replay even if the journal cannot be
/// updated.
///
/// # Returns
///
/// A warning for each promotion whose durable write failed. The in-memory
/// disposition is already `Retained`, so cleanup still preserves the volume;
/// the journal may keep it as `Owned`, and the caller must keep the journal
/// while reporting that a later replay could delete the cache.
pub(super) fn retain_configured_volume(
    ledger: &ResourceLedger,
    configured: Option<&str>,
) -> Vec<String> {
    let Some(volume_id) = configured else {
        return Vec::new();
    };
    [ResourceKind::InstanceVolume, ResourceKind::BlockVolume]
        .into_iter()
        .filter(|kind| {
            ledger
                .find(*kind, volume_id)
                .is_some_and(|entry| entry.disposition == Disposition::Owned)
        })
        .filter_map(|kind| {
            ledger
                .promote(kind, volume_id, Disposition::Retained)
                .err()
                .map(|error| {
                    format!(
                        "the configured volume {volume_id} was preserved in memory, but its \
                         retention could not be written to the journal: {error}"
                    )
                })
        })
        .collect()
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
pub(super) fn preserve_formatted_volume(ledger: &ResourceLedger) {
    if !ledger.has_format_pending() {
        return;
    }
    let Some(volume_id) = formatted_volume_id(ledger) else {
        return;
    };
    // The recorded cache may already have been promoted by the configured-ID
    // policy below; only an owned entry needs the format marker's promotion.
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
pub(super) fn configured_volume_id(config: &ScalewayConfig) -> Option<String> {
    config
        .default_volume_id
        .clone()
        .filter(|volume_id| !volume_id.trim().is_empty())
}

#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod tests;
