//! Tests for the lexical guest-path comparisons used by cache routing.
//!
//! Equivalent path spellings must agree about whether a workspace destination
//! lies inside the mounted cache and whether the cache must be excluded from
//! an rsync transfer.

use camino::Utf8Path;
use proptest::prelude::*;

use super::super::{
    guest::MountPath,
    remote_command::{cache_exclusion, destination_within_cache, normalize_guest_path},
};

/// One generated guest-path segment.
#[derive(Clone, Debug)]
enum Segment {
    /// An ordinary directory name.
    Name(String),
    /// The current-directory component.
    Dot,
    /// The parent-directory component.
    Parent,
    /// A repeated-separator run.
    Empty,
}

/// Arbitrary ordinary directory names, excluding the reserved components.
fn ordinary_name() -> impl Strategy<Value = String> {
    "[A-Za-z0-9_. -]{1,12}".prop_filter("ordinary name must not be a reserved component", |name| {
        !name.contains('/') && name != "." && name != ".."
    })
}

/// An arbitrary path segment, including repeated separators.
fn segment() -> impl Strategy<Value = Segment> {
    prop_oneof![
        ordinary_name().prop_map(Segment::Name),
        Just(Segment::Dot),
        Just(Segment::Parent),
        Just(Segment::Empty),
    ]
}

/// A non-empty path rendered from generated segments.
fn guest_path(absolute: bool) -> impl Strategy<Value = String> {
    (
        prop::collection::vec(segment(), 0..6),
        prop::collection::vec(any::<bool>(), 0..4),
    )
        .prop_map(move |(segments, trailing)| {
            let mut path = String::new();
            if absolute {
                path.push('/');
            }
            for (index, segment) in segments.iter().enumerate() {
                if index > 0 {
                    path.push('/');
                }
                match segment {
                    Segment::Name(name) => path.push_str(name),
                    Segment::Dot => path.push('.'),
                    Segment::Parent => path.push_str(".."),
                    Segment::Empty => {}
                }
            }
            for _ in &trailing {
                path.push('/');
            }
            if path.is_empty() {
                path.push('.');
            }
            path
        })
}

/// Adds trailing separators to build equivalent spellings of `path`.
fn respell(path: &str, spelling: u8) -> String {
    let absolute = path.starts_with('/');
    let body = path.trim_start_matches('/');
    match spelling % 4 {
        0 => format!("{path}/"),
        1 => format!("{path}/."),
        2 => format!("{path}//"),
        _ => {
            if absolute {
                format!("/./{body}")
            } else {
                format!("./{path}")
            }
        }
    }
}

proptest! {
    /// Equivalent spellings normalize identically and retain the same
    /// absolute/relative shape.
    #[test]
    fn equivalent_spellings_share_a_normalized_path(
        path in guest_path(true),
        spelling_1 in any::<u8>(),
        spelling_2 in any::<u8>(),
    ) {
        let first = respell(&path, spelling_1);
        let second = respell(&path, spelling_2);
        let normalized = normalize_guest_path(&path);
        prop_assert_eq!(normalize_guest_path(&first), normalized.clone());
        prop_assert_eq!(normalize_guest_path(&second), normalized);
        prop_assert!(normalized.starts_with('/'));
        prop_assert!(!normalized.contains("//"));
        prop_assert!(!normalized.split('/').any(|part| part == "." || part == ".."));
    }

    /// A mount at, below, or outside a workspace destination yields the
    /// corresponding exclusion decision from raw and equivalent spellings.
    #[test]
    fn cache_exclusion_tracks_the_normalized_destination(
        workspace in guest_path(true),
        mount in guest_path(true),
        workspace_spelling in any::<u8>(),
        mount_spelling in any::<u8>(),
    ) {
        let normalized_workspace = normalize_guest_path(&workspace);
        let normalized_mount = normalize_guest_path(&mount);
        let workspace = respell(&workspace, workspace_spelling);
        let mount = respell(&mount, mount_spelling);
        let remote = Utf8Path::new(&workspace);
        let mount_path = MountPath::from(mount.as_str());

        let expected = if normalized_workspace.is_empty() || normalized_mount.is_empty() {
            None
        } else if normalized_mount == normalized_workspace
            || !normalized_mount.starts_with(&format!("{}/", normalized_workspace.trim_end_matches('/')))
        {
            None
        } else {
            let relative = normalized_mount
                .strip_prefix(&format!("{}/", normalized_workspace.trim_end_matches('/')))
                .map(|value| value.trim_end_matches('/').to_owned());
            relative.map(|value| format!("/{value}"))
        };
        prop_assert_eq!(cache_exclusion(&mount_path, remote), expected);
    }

    /// A destination at or inside the mount is refused, and a strict ancestor
    /// or unrelated path is not.
    #[test]
    fn destination_within_cache_matches_the_lexical_relation(
        mount in guest_path(true),
        destination in guest_path(true),
        mount_spelling in any::<u8>(),
        destination_spelling in any::<u8>(),
    ) {
        let normalized_mount = normalize_guest_path(&mount);
        let normalized_destination = normalize_guest_path(&destination);
        let expected = !normalized_mount.is_empty()
            && (normalized_destination == normalized_mount
                || normalized_destination
                    .strip_prefix(normalized_mount.trim_end_matches('/'))
                    .is_some_and(|remainder| remainder.starts_with('/')));
        let mount_path = MountPath::from(respell(&mount, mount_spelling));
        let destination = Utf8Path::new(&respell(&destination, destination_spelling));
        prop_assert_eq!(destination_within_cache(&mount_path, destination), expected);
    }
}

/// A destination equal to the mount is inside it, while its parent is not.
#[test]
fn normalized_relations_are_non_vacuous() {
    let mount = MountPath::from("/work/cache/");
    assert!(destination_within_cache(
        &mount,
        Utf8Path::new("/work/cache/.")
    ));
    assert!(!destination_within_cache(&mount, Utf8Path::new("/work")));
    assert_eq!(
        cache_exclusion(&mount, Utf8Path::new("/work/")),
        Some(String::from("/cache"))
    );
    assert_eq!(normalize_guest_path("/work/cache/../other"), "/work/other");
}
