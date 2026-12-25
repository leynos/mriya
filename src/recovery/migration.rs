//! Discovery, retirement, and repair of migration-barrier artefacts.
//!
//! On a platform or filesystem without atomic rename exchange, fallback
//! publication renames the version-1 journal aside to a hidden backup before
//! moving the staged barrier into the logical `.json` path. If the process dies
//! between those renames, the logical path is absent while the backup and the
//! staged barrier both remain. This module recognizes those hidden names so
//! journal listing still discovers the logical journal, and a later claim
//! promotes the staged barrier or restores the backup before replay starts.
//!
//! Once a barrier or original journal is published, any leftover backup or
//! staging directory is obsolete. Retiring renames it out of the discoverable
//! namespace before deletion, so a deletion that fails cannot later be
//! mistaken for an interrupted publication and replayed as the logical journal.

use std::io;

use camino::Utf8Path;
use cap_std::fs_utf8::Dir;
use uuid::Uuid;

use super::layout::{is_barrier_directory, sync_dir};

#[cfg(test)]
#[path = "migration_test_support.rs"]
pub(super) mod test_support;

/// Marker separating a logical journal name from a fallback backup suffix.
const BACKUP_MARKER: &str = ".barrier-old-";
/// Marker separating a logical journal name from a migration staging suffix.
const STAGING_MARKER: &str = ".migrate-";
/// Marker for an obsolete artefact that journal listings and repair ignore.
const RETIRED_MARKER: &str = ".retired-";
/// Length of the simple UUID suffix generated for a migration artefact.
const ARTEFACT_SUFFIX_LEN: usize = 32;
/// Suffix shared by logical journal file names.
const JOURNAL_SUFFIX: &str = ".json";

/// Kinds of hidden artefact left by migration-barrier publication.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ArtefactKind {
    /// The original journal renamed aside before the barrier was moved in.
    Backup,
    /// The private staging directory holding the migrated `record.json`.
    Staging,
}

/// One parsed migration artefact name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Artefact<'a> {
    /// Logical journal name the artefact belongs to.
    pub(super) journal_name: &'a str,
    /// Kind of artefact named.
    pub(super) kind: ArtefactKind,
}

/// Builds the hidden name that holds a journal renamed aside during fallback
/// publication.
pub(super) fn backup_name(journal_name: &str) -> String {
    format!(".{journal_name}{BACKUP_MARKER}{}", Uuid::new_v4().simple())
}

/// Builds the hidden staging directory name holding a migrated record.
pub(super) fn staging_name(journal_name: &str) -> String {
    format!(".{journal_name}{STAGING_MARKER}{}", Uuid::new_v4().simple())
}

/// Parses a hidden migration artefact name into its logical journal and kind.
///
/// The artefact suffix is a simple UUID, so a logical journal name that itself
/// contains a marker or UUID text still parses correctly: the rightmost marker
/// followed by exactly 32 hexadecimal digits is the generated suffix.
pub(super) fn parse_artefact(name: &str) -> Option<Artefact<'_>> {
    let base = name.strip_prefix('.')?;
    [
        (BACKUP_MARKER, ArtefactKind::Backup),
        (STAGING_MARKER, ArtefactKind::Staging),
    ]
    .into_iter()
    .filter_map(|(marker, kind)| {
        let (journal_name, suffix) = base.rsplit_once(marker)?;
        (is_artefact_suffix(suffix) && is_logical_journal_name(journal_name))
            .then_some((journal_name, kind))
    })
    .max_by_key(|(journal_name, _)| journal_name.len())
    .map(|(journal_name, kind)| Artefact { journal_name, kind })
}

/// Reports whether `suffix` has the generated simple-UUID shape.
fn is_artefact_suffix(suffix: &str) -> bool {
    suffix.len() == ARTEFACT_SUFFIX_LEN && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Reports whether `name` is a logical journal file name with a non-empty stem.
fn is_logical_journal_name(name: &str) -> bool {
    name.strip_suffix(JOURNAL_SUFFIX)
        .is_some_and(|stem| !stem.is_empty())
}

/// Repairs an interrupted fallback publication for the logical journal.
///
/// When the logical path exists, any leftover artefacts are retired because a
/// journal is already in place. When the logical path is absent, the staged
/// barrier is promoted into it; if that fails or no staging directory exists,
/// the renamed-aside original is restored instead. Remaining artefacts are
/// retired before returning, so a later claim cannot restore an obsolete copy.
pub(super) fn recover_interrupted_publication(
    dir: &Dir,
    journal_name: &str,
    journal_path: &Utf8Path,
) -> io::Result<()> {
    let publication = Publication {
        dir,
        name: journal_name,
        path: journal_path,
    };
    let scoped = Scoped {
        dir,
        name: journal_name,
    };
    let artefacts = collect_artefacts(scoped)?;
    if dir.symlink_metadata(journal_name).is_ok() {
        if artefacts.is_empty() {
            return Ok(());
        }
        return retire_and_sync(&publication, &artefacts, Consumed::default());
    }
    promote_absent(&publication, &artefacts)
}

/// Directory capability and logical journal name for one journal.
#[derive(Clone, Copy)]
struct Scoped<'a> {
    /// Capability on the journal's parent directory.
    dir: &'a Dir,
    /// Logical journal name inside `dir`.
    name: &'a str,
}

/// Identity of the journal whose fallback publication is being repaired.
struct Publication<'a> {
    /// Capability on the journal's parent directory.
    dir: &'a Dir,
    /// Logical journal name inside `dir`.
    name: &'a str,
    /// Logical journal path reported in diagnostics.
    path: &'a Utf8Path,
}

impl<'a> Publication<'a> {
    /// Returns the directory capability and logical name view.
    const fn scoped(&self) -> Scoped<'a> {
        Scoped {
            dir: self.dir,
            name: self.name,
        }
    }
}

/// Promotes a staged barrier, or restores the backup when there is none.
fn promote_absent(publication: &Publication<'_>, artefacts: &Artefacts) -> io::Result<()> {
    if let Some(staging) = artefacts.staging.first() {
        return promote_staging(publication, artefacts, staging);
    }
    if let Some(backup) = artefacts.backup.first() {
        return restore_backup(publication, artefacts, backup);
    }
    Ok(())
}

/// Promotes the staged barrier, falling back to the original when that fails.
fn promote_staging(
    publication: &Publication<'_>,
    artefacts: &Artefacts,
    staging: &str,
) -> io::Result<()> {
    let dir = publication.dir;
    match dir.rename(staging, dir, publication.name) {
        Ok(()) => {
            let consumed = Consumed {
                staging: Some(staging),
                backup: None,
            };
            retire_and_sync(publication, artefacts, consumed)
        }
        Err(error) => promote_backup(publication, artefacts, &error),
    }
}

/// Restores the renamed-aside journal after the staged barrier could not be
/// promoted.
fn promote_backup(
    publication: &Publication<'_>,
    artefacts: &Artefacts,
    staging_error: &io::Error,
) -> io::Result<()> {
    let Some(backup) = artefacts.backup.first() else {
        return Err(io::Error::other(format!(
            "the staged migration barrier for {} could not be promoted: {staging_error}",
            publication.path
        )));
    };
    restore_backup(publication, artefacts, backup)
}

/// Renames a hidden backup back to the logical journal and retires the rest.
fn restore_backup(
    publication: &Publication<'_>,
    artefacts: &Artefacts,
    backup: &str,
) -> io::Result<()> {
    let dir = publication.dir;
    dir.rename(backup, dir, publication.name)?;
    let consumed = Consumed {
        staging: None,
        backup: Some(backup),
    };
    retire_and_sync(publication, artefacts, consumed)
}

/// Retires the unconsumed artefacts and syncs the journal directory.
fn retire_and_sync(
    publication: &Publication<'_>,
    artefacts: &Artefacts,
    consumed: Consumed<'_>,
) -> io::Result<()> {
    artefacts.retire_all(publication.scoped(), consumed)?;
    sync_dir(publication.dir)
}

/// Retires every obsolete artefact for `journal_name` before journal removal.
///
/// Settlement calls this so removing the logical journal cannot leave a hidden
/// backup or staging directory that a later listing reports as a journal and
/// a later claim restores as an old record.
pub(super) fn retire_for_journal(dir: &Dir, journal_name: &str) -> io::Result<()> {
    let scoped = Scoped {
        dir,
        name: journal_name,
    };
    let artefacts = collect_artefacts(scoped)?;
    if artefacts.is_empty() {
        return Ok(());
    }
    artefacts.retire_all(scoped, Consumed::default())?;
    sync_dir(dir)
}

/// Retires one backup artefact after its barrier is published.
pub(super) fn retire_backup(dir: &Dir, journal_name: &str, backup: &str) -> io::Result<()> {
    retire_entry(
        Scoped {
            dir,
            name: journal_name,
        },
        backup,
        ArtefactKind::Backup,
    )
}

/// Artefacts that have already been renamed to their final logical path.
#[derive(Clone, Copy, Default)]
struct Consumed<'a> {
    /// Staging directory promoted to the logical journal path.
    staging: Option<&'a str>,
    /// Backup restored to the logical journal path.
    backup: Option<&'a str>,
}

/// Migration artefacts found in one journal directory for one journal.
#[derive(Default)]
struct Artefacts {
    /// Staging directories holding a complete migrated record, sorted.
    staging: Vec<String>,
    /// Hidden copies of the original journal file, sorted.
    backup: Vec<String>,
}

impl Artefacts {
    /// Reports whether no pending artefact remains.
    const fn is_empty(&self) -> bool { self.staging.is_empty() && self.backup.is_empty() }

    /// Retires each artefact not already consumed by promotion or restoration.
    fn retire_all(&self, scoped: Scoped<'_>, consumed: Consumed<'_>) -> io::Result<()> {
        retire_unless(PendingSet {
            scoped,
            names: &self.staging,
            consumed: consumed.staging,
            kind: ArtefactKind::Staging,
        })?;
        retire_unless(PendingSet {
            scoped,
            names: &self.backup,
            consumed: consumed.backup,
            kind: ArtefactKind::Backup,
        })
    }
}

/// One set of artefacts of the same kind to retire.
#[derive(Clone, Copy)]
struct PendingSet<'a> {
    /// Journal directory and name containing the artefacts.
    scoped: Scoped<'a>,
    /// Artefact names to retire.
    names: &'a [String],
    /// Name already promoted or restored to the logical path.
    consumed: Option<&'a str>,
    /// Kind of artefact to retire.
    kind: ArtefactKind,
}

/// Retires every name in `set` except the consumed one, if any.
fn retire_unless(set: PendingSet<'_>) -> io::Result<()> {
    for name in set.names {
        if set.consumed != Some(name.as_str()) {
            retire_entry(set.scoped, name, set.kind)?;
        }
    }
    Ok(())
}

/// Collects the valid pending artefacts belonging to one journal.
fn collect_artefacts(scoped: Scoped<'_>) -> io::Result<Artefacts> {
    let mut artefacts = Artefacts::default();
    for entry_result in scoped.dir.read_dir(".")? {
        let entry = entry_result?;
        let name = entry.file_name()?;
        let Some(artefact) = parse_artefact(&name) else {
            continue;
        };
        if artefact.journal_name != scoped.name {
            continue;
        }
        let file_type = entry.file_type()?;
        match artefact.kind {
            ArtefactKind::Backup if file_type.is_file() => artefacts.backup.push(name),
            ArtefactKind::Staging if is_barrier_directory(scoped.dir, &name) => {
                artefacts.staging.push(name);
            }
            _ => {}
        }
    }
    artefacts.staging.sort();
    artefacts.backup.sort();
    Ok(artefacts)
}

/// Renames an obsolete artefact out of the discoverable namespace, then removes
/// it best-effort.
///
/// The rename is the safety boundary: once it succeeds the artefact can no
/// longer be discovered or restored, so a later deletion failure is harmless
/// and does not block publication or settlement. A failed rename is reported so
/// the caller refuses the claim or settlement while the artefact is still
/// discoverable.
fn retire_entry(scoped: Scoped<'_>, name: &str, kind: ArtefactKind) -> io::Result<()> {
    let retired = format!(
        ".{}{RETIRED_MARKER}{}",
        scoped.name,
        Uuid::new_v4().simple()
    );
    scoped
        .dir
        .rename(name, scoped.dir, retired.as_str())
        .map_err(|error| {
            io::Error::other(format!(
                "the obsolete migration artefact {name} for {} could not be retired: {error}",
                scoped.name
            ))
        })?;
    #[cfg(test)]
    if test_support::should_skip_removal(scoped.name, kind) {
        return Ok(());
    }
    let removal = match kind {
        ArtefactKind::Backup => scoped.dir.remove_file(retired.as_str()),
        ArtefactKind::Staging => scoped.dir.remove_dir_all(retired.as_str()),
    };
    drop(removal);
    Ok(())
}
