//! Unit tests for collection path validation and destination preparation.

use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use rstest::rstest;
use tempfile::TempDir;

use super::super::{
    destination::{absolute_destination, canonical_destination},
    spec::{
        CollectPath,
        CollectSpecError,
        CollectionRequest,
        MANIFEST_FILE_NAME,
        STAGING_DIRECTORY_NAME,
    },
};

/// Builds a canonical UTF-8 path for `temp`.
///
/// `CollectionRequest::new` stores the canonical destination, so expectations
/// built from a symlinked temporary root must be canonical too.
fn temp_path(temp: &TempDir) -> Utf8PathBuf {
    let raw = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("temp path is UTF-8");
    canonical_destination(&raw, &raw).expect("the temp directory canonicalizes")
}

/// A non-empty destination is rejected with the specific error.
fn request_error(paths: &[&str], destination: &Utf8PathBuf) -> CollectSpecError {
    let parsed = paths
        .iter()
        .map(|raw| CollectPath::parse(raw))
        .collect::<Result<Vec<_>, _>>();
    match parsed {
        Ok(valid_paths) => CollectionRequest::new(valid_paths, destination)
            .expect_err("the request should be rejected"),
        Err(error) => error,
    }
}

#[rstest]
#[case::plain("results", "results")]
#[case::trailing_slash("results/", "results")]
#[case::nested_trailing_slash("a/b/c/", "a/b/c")]
#[case::leading_dot_slash("./results", "results")]
#[case::leading_dot_slash_with_trailing("./a/b/", "a/b")]
#[case::dash_inside("re-sults", "re-sults")]
#[case::colon_inside("a:b/c", "a:b/c")]
#[case::bracket_inside("results[1]", "results[1]")]
#[case::glob_inside("logs/*.txt", "logs/*.txt")]
fn valid_paths_are_normalized(#[case] raw: &str, #[case] expected: &str) {
    let path = CollectPath::parse(raw).expect("the path should be valid");

    assert_eq!(path.as_str(), expected);
}

#[rstest]
#[case::empty("", CollectSpecError::EmptyPath)]
#[case::only_slashes("/", CollectSpecError::AbsolutePath { path: String::from("/") })]
#[case::only_dot("./", CollectSpecError::EmptyPath)]
#[case::dot(".", CollectSpecError::EmptyPath)]
#[case::absolute("/etc/passwd", CollectSpecError::AbsolutePath { path: String::from("/etc/passwd") })]
#[case::parent("../escape", CollectSpecError::ParentComponent { path: String::from("../escape") })]
#[case::parent_inside("a/../b", CollectSpecError::ParentComponent { path: String::from("a/../b") })]
#[case::empty_component("a//b", CollectSpecError::InvalidComponent { path: String::from("a//b") })]
#[case::dot_component("a/./b", CollectSpecError::InvalidComponent { path: String::from("a/./b") })]
#[case::nul("a\0b", CollectSpecError::ControlCharacter { path: String::from("a\0b") })]
#[case::newline("a\nb", CollectSpecError::ControlCharacter { path: String::from("a\nb") })]
#[case::tab("a\tb", CollectSpecError::ControlCharacter { path: String::from("a\tb") })]
#[case::del("a\u{7f}b", CollectSpecError::ControlCharacter { path: String::from("a\u{7f}b") })]
#[case::backslash("a\\b", CollectSpecError::Backslash { path: String::from("a\\b") })]
#[case::backslash_glob("a\\*b", CollectSpecError::Backslash { path: String::from("a\\*b") })]
#[case::leading_dash("-results", CollectSpecError::LeadingDash { path: String::from("-results") })]
#[case::leading_dash_after_dot("./-results", CollectSpecError::LeadingDash { path: String::from("./-results") })]
#[case::reserved_manifest(
    MANIFEST_FILE_NAME,
    CollectSpecError::ReservedName { path: String::from(MANIFEST_FILE_NAME), name: String::from(MANIFEST_FILE_NAME) }
)]
#[case::reserved_manifest_child(
    "mriya-manifest.json/nested",
    CollectSpecError::ReservedName { path: String::from("mriya-manifest.json/nested"), name: String::from(MANIFEST_FILE_NAME) }
)]
#[case::reserved_staging(
    STAGING_DIRECTORY_NAME,
    CollectSpecError::ReservedName { path: String::from(STAGING_DIRECTORY_NAME), name: String::from(STAGING_DIRECTORY_NAME) }
)]
#[case::reserved_staging_slash(
    ".mriya-collect/",
    CollectSpecError::ReservedName { path: String::from(".mriya-collect/"), name: String::from(STAGING_DIRECTORY_NAME) }
)]
fn invalid_paths_are_rejected(#[case] raw: &str, #[case] expected: CollectSpecError) {
    assert_eq!(CollectPath::parse(raw), Err(expected));
}

#[test]
fn duplicate_paths_are_rejected_after_normalization() {
    let temp = TempDir::new().expect("temp dir");
    let destination = temp_path(&temp);

    let error = request_error(&["results", "results/"], &destination);

    assert_eq!(
        error,
        CollectSpecError::Duplicate {
            path: String::from("results"),
        }
    );
}

#[test]
fn nested_paths_are_rejected_in_either_order() {
    let temp = TempDir::new().expect("temp dir");
    let destination = temp_path(&temp);

    let outer_first = request_error(&["results", "results/raw"], &destination);
    let inner_first = request_error(&["results/raw", "results"], &destination);

    let expected = CollectSpecError::Nested {
        outer: String::from("results"),
        inner: String::from("results/raw"),
    };
    assert_eq!(outer_first, expected);
    assert_eq!(inner_first, expected);
}

#[test]
fn sibling_paths_sharing_a_prefix_are_accepted() {
    let temp = TempDir::new().expect("temp dir");
    let destination = temp_path(&temp).join("artefacts");
    let paths = vec![
        CollectPath::parse("results").expect("valid path"),
        CollectPath::parse("results2").expect("valid path"),
    ];

    let request = CollectionRequest::new(paths, &destination).expect("sibling paths are valid");

    assert_eq!(request.paths().len(), 2);
    assert!(destination.is_dir(), "the destination should be created");
}

#[test]
fn an_absent_nested_destination_is_created() {
    let temp = TempDir::new().expect("temp dir");
    let destination = temp_path(&temp).join("one/two");

    let request =
        CollectionRequest::new(Vec::new(), &destination).expect("absent destination is prepared");

    assert!(request.destination().is_absolute());
    assert_eq!(request.destination(), destination.as_std_path());
    assert!(destination.is_dir(), "the destination should be created");
}

#[test]
fn an_existing_empty_destination_is_accepted() {
    let temp = TempDir::new().expect("temp dir");
    let destination = temp_path(&temp);

    let request = CollectionRequest::new(Vec::new(), &destination)
        .expect("an existing empty destination is accepted");

    assert!(request.destination().is_absolute());
}

#[test]
fn a_non_empty_destination_with_a_file_is_rejected() {
    let temp = TempDir::new().expect("temp dir");
    let destination = temp_path(&temp);
    Dir::open_ambient_dir(&destination, ambient_authority())
        .expect("destination opens")
        .write("existing.txt", "x")
        .expect("file writes");

    let error = request_error(&[], &destination);

    assert_eq!(
        error,
        CollectSpecError::DestinationNotEmpty { path: destination }
    );
}

#[test]
fn a_non_empty_destination_with_a_directory_is_rejected() {
    let temp = TempDir::new().expect("temp dir");
    let destination = temp_path(&temp);
    Dir::open_ambient_dir(&destination, ambient_authority())
        .expect("destination opens")
        .create_dir("nested")
        .expect("subdirectory creates");

    let error = request_error(&[], &destination);

    assert_eq!(
        error,
        CollectSpecError::DestinationNotEmpty { path: destination }
    );
}

#[test]
fn a_relative_destination_resolves_against_the_working_directory() {
    let resolved = absolute_destination(camino::Utf8Path::new("relative/artefacts"))
        .expect("the working directory is readable");
    let cwd = std::env::current_dir().expect("working directory reads");

    assert!(resolved.is_absolute());
    assert!(
        resolved.ends_with("relative/artefacts"),
        "the relative tail must survive: {resolved}"
    );
    assert!(
        resolved.starts_with(Utf8PathBuf::from_path_buf(cwd).expect("cwd is UTF-8")),
        "the result must be rooted at the working directory: {resolved}"
    );
}

#[cfg(unix)]
#[test]
fn a_symlinked_destination_resolves_to_its_target() {
    let temp = TempDir::new().expect("temp dir");
    let root = temp_path(&temp);
    let target = root.join("real/artefacts");
    let link = root.join("link");
    let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("root opens");
    dir.create_dir_all("real/artefacts")
        .expect("target creates");
    dir.symlink_contents("real/artefacts", "link")
        .expect("symlink creates");

    let request = CollectionRequest::new(Vec::new(), &link).expect("symlinked destination works");

    assert_eq!(request.destination(), target.as_std_path());
    assert!(
        request.destination().is_absolute(),
        "the canonical path is absolute"
    );
}

#[test]
fn manifest_and_staging_paths_live_under_the_destination() {
    let temp = TempDir::new().expect("temp dir");
    let destination = temp_path(&temp);

    let request =
        CollectionRequest::new(Vec::new(), &destination).expect("destination is prepared");

    assert_eq!(
        request.manifest_path(),
        destination.join(MANIFEST_FILE_NAME)
    );
    assert_eq!(
        request.staging_directory(),
        destination.join(STAGING_DIRECTORY_NAME)
    );
}

#[cfg(unix)]
#[test]
fn an_absolute_symlinked_destination_resolves_to_its_target() {
    let temp = TempDir::new().expect("temp dir");
    let root = temp_path(&temp);
    let target = root.join("real/artefacts");
    let link = root.join("link");
    let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("root opens");
    dir.create_dir_all("real/artefacts")
        .expect("target creates");
    dir.symlink_contents(target.as_str(), "link")
        .expect("symlink creates");

    let request = CollectionRequest::new(Vec::new(), &link)
        .expect("an absolute symlink resolves to its target");

    assert_eq!(request.destination(), target.as_std_path());
}

#[cfg(unix)]
#[test]
fn an_absolute_symlinked_ancestor_resolves_to_its_target() {
    let temp = TempDir::new().expect("temp dir");
    let root = temp_path(&temp);
    let real = root.join("real");
    let link = root.join("link");
    let dir = Dir::open_ambient_dir(&root, ambient_authority()).expect("root opens");
    dir.create_dir("real").expect("target creates");
    dir.symlink_contents(real.as_str(), "link")
        .expect("symlink creates");
    let destination = link.join("artefacts");

    let request = CollectionRequest::new(Vec::new(), &destination)
        .expect("an absolute symlink ancestor resolves to its target");

    assert_eq!(request.destination(), real.join("artefacts").as_std_path());
    assert!(destination.is_dir(), "the destination should be created");
}

#[rstest]
#[case::staging_upper(".MRIYA-COLLECT", STAGING_DIRECTORY_NAME)]
#[case::staging_mixed(".Mriya-Collect", STAGING_DIRECTORY_NAME)]
#[case::manifest_upper("MRIYA-MANIFEST.JSON", MANIFEST_FILE_NAME)]
#[case::manifest_mixed_child("Mriya-Manifest.json/nested", MANIFEST_FILE_NAME)]
fn reserved_names_are_matched_case_insensitively(#[case] raw: &str, #[case] reserved: &str) {
    let error = CollectPath::parse(raw).expect_err("an alias of a reserved name is rejected");

    assert_eq!(
        error,
        CollectSpecError::ReservedName {
            path: String::from(raw),
            name: String::from(reserved),
        }
    );
}

#[rstest]
#[case::same_path(&["Results", "results"], CollectSpecError::Duplicate { path: String::from("Results") })]
#[case::nested(&["Results", "results/raw"], CollectSpecError::Nested { outer: String::from("Results"), inner: String::from("results/raw") })]
#[case::nested_reverse(&["results/raw", "Results"], CollectSpecError::Nested { outer: String::from("Results"), inner: String::from("results/raw") })]
fn declarations_are_compared_case_insensitively(
    #[case] paths: &[&str],
    #[case] expected: CollectSpecError,
) {
    let temp = TempDir::new().expect("temp dir");
    let destination = temp_path(&temp);

    let error = request_error(paths, &destination);

    assert_eq!(error, expected);
}
