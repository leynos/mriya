//! Manifest construction and atomic-writer tests.

use serde_json::Value;

use super::{temp_dir, utf8};
use crate::provenance::{
    ManifestMode,
    ManifestWriter,
    OutcomeRecord,
    RequestRecord,
    RunIdSource,
    RunManifest,
    RunStatus,
    SYSTEM_RUN_IDS,
    SourceIdentity,
    SourceInput,
};

/// Builds a request record with no optional provider settings.
fn request() -> RequestRecord {
    RequestRecord {
        image_label: String::from("ubuntu"),
        instance_type: String::from("DEV1-S"),
        zone: String::from("fr-par-1"),
        architecture: String::from("x86_64"),
        cache_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_requested: false,
        run_id: Some(String::from("run-1")),
        expires_at_unix_seconds: Some(1_800_000_000),
    }
}

/// Builds a manifest with one source and no provider sections.
fn manifest() -> RunManifest {
    let mut manifest = RunManifest::new_at(
        "run-1",
        ManifestMode::Run,
        request(),
        String::from("2026-01-01T00:00:00Z"),
    );
    manifest.sources.push(SourceIdentity {
        arm: None,
        input: SourceInput::WorkingTree {
            path: String::from("/work"),
        },
        commit: None,
        tree_digest: String::from("sha256:00"),
        file_count: 0,
        total_bytes: 0,
        pinned_inputs: Vec::new(),
        git: None,
        git_unavailable_reason: Some(String::from("not a repository")),
    });
    manifest
}

#[test]
fn a_manifest_round_trips_through_the_writer() {
    let dir = temp_dir();
    let path = utf8(&dir).join("manifest.json");
    let writer = ManifestWriter::new(path.clone());
    let mut original = manifest();
    original.set_outcome_at(
        OutcomeRecord::new(RunStatus::Completed, Some(0), None),
        String::from("2026-01-01T00:00:05Z"),
    );

    writer.write(&original).expect("the manifest should write");
    let text = super::read_absolute(&path);
    let restored: RunManifest = serde_json::from_str(&text).expect("the manifest should parse");

    assert_eq!(restored, original);
    assert!(
        text.ends_with('\n'),
        "a manifest is one newline-terminated document"
    );
}

#[test]
fn absent_sections_are_not_invented() {
    let dir = temp_dir();
    let path = utf8(&dir).join("manifest.json");
    ManifestWriter::new(path.clone())
        .write(&manifest())
        .expect("the manifest should write");
    let text = super::read_absolute(&path);
    let value: Value = serde_json::from_str(&text).expect("the manifest should parse");

    assert!(value.get("instance").is_none());
    assert!(value.get("host").is_none());
    assert!(value.get("teardown").is_none());
    let source = value
        .get("sources")
        .and_then(Value::as_array)
        .and_then(|sources| sources.first())
        .expect("the source record");
    assert_eq!(
        source.get("git"),
        Some(&Value::Null),
        "an absent Git identity is recorded as null, not omitted"
    );
    assert_eq!(
        source.get("tree_digest").and_then(Value::as_str),
        Some("sha256:00")
    );
}

#[cfg(unix)]
#[test]
fn the_manifest_is_owner_only() {
    let dir = temp_dir();
    let path = utf8(&dir).join("manifest.json");
    ManifestWriter::new(path.clone())
        .write(&manifest())
        .expect("the manifest should write");

    assert_eq!(super::mode_of(&path), 0o600);
}

#[test]
fn rewriting_replaces_the_document_without_leaving_temporary_files() {
    let dir = temp_dir();
    let path = utf8(&dir).join("manifest.json");
    let writer = ManifestWriter::new(path.clone());

    writer.write(&manifest()).expect("the first write");
    let mut finished = manifest();
    finished.set_outcome_at(
        OutcomeRecord::new(RunStatus::Failed, None, Some(String::from("boom"))),
        String::from("2026-01-01T00:00:06Z"),
    );
    writer.write(&finished).expect("the second write");

    let entries = super::entry_count(dir.path());
    assert_eq!(entries, 1, "the temporary file must not survive the rename");
    let text = super::read_absolute(&path);
    let restored: RunManifest = serde_json::from_str(&text).expect("the manifest should parse");
    assert_eq!(restored.outcome.status, RunStatus::Failed);
    assert_eq!(restored.created_at, finished.created_at);
}

#[test]
fn a_manifest_path_without_a_file_name_is_refused() {
    let dir = temp_dir();
    let path = utf8(&dir).join("nested").join("");
    // A trailing separator leaves the path without a usable file name.
    let err = ManifestWriter::new(utf8(&dir).join("nested/").join("..").join(""))
        .write(&manifest())
        .expect_err("a path without a file name must be refused");
    let _ = path;

    assert!(matches!(
        err,
        crate::provenance::ProvenanceError::Manifest { .. }
    ));
}

#[test]
fn writing_into_a_missing_directory_is_refused() {
    let dir = temp_dir();
    let path = utf8(&dir).join("missing").join("manifest.json");

    let err = ManifestWriter::new(path)
        .write(&manifest())
        .expect_err("a missing parent must fail the write");

    assert!(
        err.to_string().contains("could not open"),
        "the error must name the directory: {err}"
    );
}

#[test]
fn writing_over_a_directory_is_refused_and_leaves_no_temporary_file() {
    let dir = temp_dir();
    let path = utf8(&dir).join("manifest.json");
    cap_std::fs_utf8::Dir::open_ambient_dir(utf8(&dir), cap_std::ambient_authority())
        .expect("the fixture directory")
        .create_dir("manifest.json")
        .expect("the fixture directory target");

    let err = ManifestWriter::new(path.clone())
        .write(&manifest())
        .expect_err("a directory destination must fail");

    assert!(matches!(
        err,
        crate::provenance::ProvenanceError::Manifest { .. }
    ));
    assert_eq!(
        super::entry_count(dir.path()),
        1,
        "the temporary file must be removed after a failed rename"
    );
}

/// A directory-sync stand-in that reports a real filesystem failure.
fn failing_directory_sync(_directory: &cap_std::fs_utf8::Dir) -> std::io::Result<()> {
    Err(std::io::Error::other("simulated directory sync failure"))
}

/// A directory-sync stand-in for a platform that does not support it.
fn unsupported_directory_sync(_directory: &cap_std::fs_utf8::Dir) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "directory sync is unsupported",
    ))
}

#[test]
fn a_directory_sync_failure_is_reported_and_the_manifest_is_renamed() {
    let dir = temp_dir();
    let path = utf8(&dir).join("manifest.json");
    let writer = ManifestWriter::new_with_directory_sync(path.clone(), failing_directory_sync);

    let err = writer
        .write(&manifest())
        .expect_err("a real directory sync failure must be reported");

    assert!(matches!(
        err,
        crate::provenance::ProvenanceError::Manifest { .. }
    ));
    assert!(
        err.to_string().contains("simulated directory sync failure"),
        "the failure must carry the sync error: {err}"
    );
    assert!(
        path.exists(),
        "the rename happened before the directory sync, so the document remains readable"
    );
}

#[test]
fn an_unsupported_directory_sync_still_succeeds() {
    let dir = temp_dir();
    let path = utf8(&dir).join("manifest.json");
    let writer = ManifestWriter::new_with_directory_sync(path.clone(), unsupported_directory_sync);

    writer
        .write(&manifest())
        .expect("an unsupported directory sync is treated as absent capability");

    assert!(path.exists(), "the document must still be written");
}

#[test]
fn finishing_a_manifest_records_a_completion_time() {
    let mut manifest = manifest();

    assert!(manifest.finished_at.is_none());
    manifest.set_outcome_at(
        OutcomeRecord::new(RunStatus::Expired, None, Some(String::from("deadline"))),
        String::from("2026-01-01T00:00:07Z"),
    );

    assert_eq!(manifest.outcome.status, RunStatus::Expired);
    assert_eq!(manifest.outcome.message.as_deref(), Some("deadline"));
    assert_eq!(
        manifest.finished_at.as_deref(),
        Some("2026-01-01T00:00:07Z")
    );
}

#[test]
fn generated_run_identifiers_are_unique() {
    assert_ne!(SYSTEM_RUN_IDS.next_run_id(), SYSTEM_RUN_IDS.next_run_id());
}

#[test]
fn a_host_record_without_the_clock_deserializes() {
    let older = r#"{
        "cpu_model": "AMD EPYC 7B12",
        "cpu_count": 8,
        "kernel": "6.8.0-45-generic",
        "architecture": "x86_64",
        "memory_bytes": 16777216000,
        "probe_error": null
    }"#;

    let host: crate::provenance::HostRecord =
        serde_json::from_str(older).expect("a host record without the clock parses");

    assert_eq!(host.cpu_model.as_deref(), Some("AMD EPYC 7B12"));
    assert_eq!(
        host.remote_utc_clock, None,
        "an absent guest clock is recorded as absent, not inferred"
    );
}
