//! Tests for guest path resolution and lexical normalization.

use camino::Utf8Path;

use super::{normalize_path, parse_resolved, resolve_paths_command};

#[test]
fn normalizing_resolves_parent_and_current_components() {
    assert_eq!(
        normalize_path(Utf8Path::new("/tmp/../mriya/./baseline")),
        Utf8Path::new("/mriya/baseline")
    );
    assert_eq!(
        normalize_path(Utf8Path::new("/mriya/../work")),
        Utf8Path::new("/work")
    );
}

#[test]
fn normalizing_keeps_a_leading_parent_on_a_relative_path() {
    assert_eq!(
        normalize_path(Utf8Path::new("../work/./project")),
        Utf8Path::new("../work/project")
    );
}

#[test]
fn the_resolve_command_quotes_paths_and_uses_nul_separation() {
    let command =
        resolve_paths_command(&[Utf8Path::new("/mnt/mriya cache"), Utf8Path::new("/work/a")]);

    assert!(command.contains("realpath -m -z --"), "{command}");
    assert!(command.contains("'/mnt/mriya cache'"), "{command}");
    assert!(command.contains("/work/a"), "{command}");
}

#[test]
fn nul_separated_output_is_split_into_paths() {
    let resolved = parse_resolved("/mriya/baseline\0/mriya\0", 2).expect("two paths");

    assert_eq!(
        resolved,
        vec![
            camino::Utf8PathBuf::from("/mriya/baseline"),
            camino::Utf8PathBuf::from("/mriya"),
        ]
    );
}

#[test]
fn an_output_with_the_wrong_path_count_is_an_error() {
    let err = parse_resolved("/mriya\0", 2).expect_err("a missing path must fail");

    assert!(err.to_string().contains("reported 1 paths for 2"), "{err}");
}
