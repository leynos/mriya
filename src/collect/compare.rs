//! Set comparison for collection verification.
//!
//! Given the guest digest listing and the locally hashed files, this module
//! reports whether they match, or names the files that differ, are missing or
//! are unexpected. A file name that cannot be represented as UTF-8 is reported
//! as an explicit mismatch reason rather than being dropped.

use std::collections::BTreeMap;

use super::{DigestEntry, FileEntry, VerificationResult, VerificationStatus, local::LocalFile};

/// The lists and reasons accumulated while comparing two file sets.
pub(super) struct Comparison {
    /// Why verification could not be confirmed beyond the file lists.
    reasons: Vec<String>,
    /// Files whose local digest differs from the guest digest.
    differing: Vec<String>,
    /// Expected files that are absent locally.
    missing: Vec<String>,
    /// Local files the guest listing did not name.
    unexpected: Vec<String>,
    /// Every received regular file with its size and digest.
    files: Vec<FileEntry>,
}

impl Comparison {
    /// Creates an empty comparison.
    const fn new() -> Self {
        Self {
            reasons: Vec::new(),
            differing: Vec::new(),
            missing: Vec::new(),
            unexpected: Vec::new(),
            files: Vec::new(),
        }
    }

    /// Records a file that differs, or the reason it could not be named.
    fn record_differing(&mut self, name: &[u8]) {
        match display_path(name) {
            Ok(path) => self.differing.push(path),
            Err(reason) => push_unique(&mut self.reasons, reason),
        }
    }

    /// Records a file that is missing locally, or the reason it cannot be named.
    fn record_missing(&mut self, name: &[u8]) {
        match display_path(name) {
            Ok(path) => self.missing.push(path),
            Err(reason) => push_unique(&mut self.reasons, reason),
        }
    }

    /// Records any local file the guest listing did not name.
    fn record_unexpected(&mut self, name: &[u8]) {
        match display_path(name) {
            Ok(path) => self.unexpected.push(path),
            Err(reason) => push_unique(&mut self.reasons, reason),
        }
    }

    /// Records a guest listing that gives one file conflicting digests.
    fn record_conflict(&mut self, name: &[u8]) {
        match display_path(name) {
            Ok(path) => push_unique(
                &mut self.reasons,
                format!("the guest digest listing gives `{path}` conflicting digests"),
            ),
            Err(reason) => push_unique(&mut self.reasons, reason),
        }
    }

    /// Records a received file's entry, or why it cannot be recorded.
    fn record_file(&mut self, name: &[u8], local: &LocalFile) {
        match display_path(name) {
            Ok(path) => self.files.push(FileEntry {
                path,
                size_bytes: local.size_bytes,
                sha256: local.sha256.clone(),
            }),
            Err(reason) => push_unique(&mut self.reasons, reason),
        }
    }

    /// Returns whether any discrepancy was found.
    const fn is_mismatched(&self) -> bool {
        !self.differing.is_empty()
            || !self.missing.is_empty()
            || !self.unexpected.is_empty()
            || !self.reasons.is_empty()
    }

    /// Turns the comparison into the result reported for one path.
    fn into_result(self) -> VerificationResult {
        if !self.is_mismatched() {
            return VerificationResult {
                status: VerificationStatus::Verified,
                reason: None,
                differing: self.differing,
                missing: self.missing,
                unexpected: self.unexpected,
                files: self.files,
            };
        }
        let mut parts = self.reasons;
        append_count(&mut parts, self.differing.len(), "file(s) differ");
        append_count(&mut parts, self.missing.len(), "file(s) missing locally");
        append_count(
            &mut parts,
            self.unexpected.len(),
            "unexpected file(s) received",
        );
        VerificationResult {
            status: VerificationStatus::Mismatch,
            reason: Some(parts.join("; ")),
            differing: self.differing,
            missing: self.missing,
            unexpected: self.unexpected,
            files: self.files,
        }
    }
}

/// Appends a count phrase to `parts` when `count` is non-zero.
fn append_count(parts: &mut Vec<String>, count: usize, phrase: &str) {
    if count > 0 {
        parts.push(format!("{count} {phrase}"));
    }
}

/// Compares expected digests with received local files.
pub(super) fn compare(
    expected_entries: Vec<DigestEntry>,
    actual: &BTreeMap<Vec<u8>, LocalFile>,
) -> VerificationResult {
    let mut comparison = Comparison::new();
    let expected = index_expected(expected_entries, &mut comparison);
    compare_expected(&expected, actual, &mut comparison);
    compare_actual(&expected, actual, &mut comparison);
    comparison.into_result()
}

/// Indexes the guest listing by file name, recording conflicts and unnameable
/// entries.
fn index_expected(
    entries: Vec<DigestEntry>,
    comparison: &mut Comparison,
) -> BTreeMap<Vec<u8>, String> {
    let mut expected: BTreeMap<Vec<u8>, String> = BTreeMap::new();
    for entry in entries {
        if let Err(reason) = display_path(&entry.name) {
            push_unique(&mut comparison.reasons, reason);
        }
        insert_expected(&mut expected, entry, comparison);
    }
    expected
}

/// Adds one listing record, flagging a repeat that disagrees with the first.
fn insert_expected(
    expected: &mut BTreeMap<Vec<u8>, String>,
    entry: DigestEntry,
    comparison: &mut Comparison,
) {
    if let Some(existing) = expected.get(&entry.name) {
        // A listing that repeats a name with the same digest adds nothing; a
        // conflicting repeat must not let a later record decide the verdict.
        if existing != &entry.sha256 {
            comparison.record_conflict(&entry.name);
        }
    } else {
        expected.insert(entry.name, entry.sha256);
    }
}

/// Records each expected file as matching, differing or missing locally.
fn compare_expected(
    expected: &BTreeMap<Vec<u8>, String>,
    actual: &BTreeMap<Vec<u8>, LocalFile>,
    comparison: &mut Comparison,
) {
    for (name, expected_sha) in expected {
        match actual.get(name) {
            Some(local) if local.sha256 == *expected_sha => {}
            Some(_) => comparison.record_differing(name),
            None => comparison.record_missing(name),
        }
    }
}

/// Records each received file and flags any the listing did not name.
fn compare_actual(
    expected: &BTreeMap<Vec<u8>, String>,
    actual: &BTreeMap<Vec<u8>, LocalFile>,
    comparison: &mut Comparison,
) {
    for (name, local) in actual {
        if !expected.contains_key(name) {
            comparison.record_unexpected(name);
        }
        comparison.record_file(name, local);
    }
}

/// Turns a raw path into UTF-8, or returns a reason when it is not valid UTF-8.
pub(super) fn display_path(bytes: &[u8]) -> Result<String, String> {
    String::from_utf8(bytes.to_vec()).map_err(|_| non_utf8_reason())
}

/// Returns the explicit reason for a non-UTF-8 file name.
fn non_utf8_reason() -> String {
    String::from("a collected file name is not valid UTF-8 and cannot be recorded")
}

/// Appends `reason` when it is not already present.
fn push_unique(reasons: &mut Vec<String>, reason: String) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}
