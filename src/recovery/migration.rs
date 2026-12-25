//! Discovery and repair of interrupted migration-barrier publication.
//!
//! On a platform or filesystem without atomic rename exchange, fallback
//! publication renames the version-1 journal aside to a hidden backup before
//! moving the staged barrier into the logical `.json` path. If the process dies
//! between those renames, the logical path is absent while the backup and the
//! staged barrier both remain. This module recognizes those hidden names so
//! journal listing still discovers the logical journal, and a later claim
//! promotes the staged barrier or restores the backup before replay starts.

use std::io;

use camino::Utf8Path;
use cap_std::fs_utf8::Dir;
use uuid::Uuid;

use super::layout::{is_barrier_directory, sync_dir};

/// Marker separating a logical journal name from a fallback backup suffix.
const BACKUP_MARKER: &str = ".barrier-old-";
/// Marker separating a logical journal name from a migration staging suffix.
const STAGING_MARKER: &str = ".migrate-";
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
/// When the logical path exists, leftover artefacts for a published barrier
/// are removed best-effort and nothing is moved. When the logical path is
/// absent, the staged barrier is promoted into it; if that fails or no staging
/// directory exists, the renamed-aside original is restored instead. Either
/// outcome leaves a discoverable journal at the logical path so replay can
/// continue.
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
    let artefacts = collect_artefacts(&publication)?;
    if publication.dir.symlink_metadata(publication.name).is_ok() {
        clean_published_publication(&publication, &artefacts);
        return Ok(());
    }
    if let Some(staging) = artefacts.staging.first() {
        return promote_staging(&publication, &artefacts, staging);
    }
    if let Some(backup) = artefacts.backup.first() {
        restore_backup(&publication, &artefacts, backup)?;
    }
    Ok(())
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

/// Removes obsolete artefacts when a logical journal is already in place.
///
/// A published barrier makes any backup and staging obsolete. A plain journal
/// is left untouched while only a stale staging directory is removed, because
/// a failed fallback completion can restore the original beside its staging.
fn clean_published_publication(publication: &Publication<'_>, artefacts: &Artefacts) {
    if is_barrier_directory(publication.dir, publication.name) {
        remove_artefacts(publication.dir, artefacts);
    } else {
        remove_staging_artefacts(publication.dir, artefacts);
    }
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
            remove_artefacts(dir, artefacts);
            sync_dir(dir)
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

/// Renames a hidden backup back to the logical journal and cleans the rest.
fn restore_backup(
    publication: &Publication<'_>,
    artefacts: &Artefacts,
    backup: &str,
) -> io::Result<()> {
    let dir = publication.dir;
    dir.rename(backup, dir, publication.name)?;
    remove_artefacts(dir, artefacts);
    sync_dir(dir)
}

/// Migration artefacts found in one journal directory for one journal.
#[derive(Default)]
struct Artefacts {
    /// Staging directories holding a complete migrated record, sorted.
    staging: Vec<String>,
    /// Hidden copies of the original journal file, sorted.
    backup: Vec<String>,
}

/// Collects the valid artefacts belonging to one journal.
fn collect_artefacts(publication: &Publication<'_>) -> io::Result<Artefacts> {
    let mut artefacts = Artefacts::default();
    for entry_result in publication.dir.read_dir(".")? {
        let entry = entry_result?;
        let name = entry.file_name()?;
        let Some(artefact) = parse_artefact(&name) else {
            continue;
        };
        if artefact.journal_name != publication.name {
            continue;
        }
        let file_type = entry.file_type()?;
        match artefact.kind {
            ArtefactKind::Backup if file_type.is_file() => artefacts.backup.push(name),
            ArtefactKind::Staging if is_barrier_directory(publication.dir, &name) => {
                artefacts.staging.push(name);
            }
            _ => {}
        }
    }
    artefacts.staging.sort();
    artefacts.backup.sort();
    Ok(artefacts)
}

/// Removes collected artefacts, ignoring failures after the logical journal is
/// safely in place.
fn remove_artefacts(dir: &Dir, artefacts: &Artefacts) {
    remove_staging_artefacts(dir, artefacts);
    for backup in &artefacts.backup {
        drop(dir.remove_file(backup));
    }
}

/// Removes staging directories, leaving backups for a caller that cannot prove
/// they are obsolete.
fn remove_staging_artefacts(dir: &Dir, artefacts: &Artefacts) {
    for staging in &artefacts.staging {
        drop(dir.remove_dir_all(staging));
    }
}
