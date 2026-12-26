//! Source-level check that only `mriya-process-group` sends signals.
//!
//! `SignallableGroup` makes the guarded path the only typed path to a group
//! signal, but nothing in the type system stops code from building its own
//! `Command::new("/bin/kill")` and bypassing the guard. On 5 December 2026 a
//! test did exactly that with a placeholder PID of `u32::MAX`, and ran
//! `kill -KILL -1`.
//!
//! This test scans every Rust source file under `src/` for the primitives
//! that signal processes and fails if any appears. The signaller itself lives
//! in `crates/mriya-process-group`, which is not scanned. The check runs no
//! process: it reads source text only, so a regression it catches cannot
//! signal anything.
//!
//! It is a tripwire, not a proof. A program name assembled at run time would
//! pass it. It catches the direct bypass, which is the realistic one.

use std::io;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};

/// Source text that starts or sends a process signal.
const SIGNAL_PRIMITIVES: &[&str] = &[
    "\"kill\"",
    "\"/bin/kill\"",
    "\"/usr/bin/kill\"",
    "\"pkill\"",
    "\"killall\"",
    "libc::kill",
    "killpg",
    "nix::sys::signal",
];

/// Files allowed to name a signal primitive, each with the reason it is safe.
///
/// Empty: every signalling path in `src/` goes through `mriya_process_group`,
/// and the streaming tests observe process liveness through `/proc` rather
/// than spawning `/bin/kill`. Add an entry only with a written reason why that
/// file cannot use the crate, and only for a file that exists, so
/// `every_allowed_file_exists` can still police the list.
const ALLOWED: &[&str] = &[];

/// Returns the primitives `source` names.
fn primitives_in(source: &str) -> Vec<&'static str> {
    SIGNAL_PRIMITIVES
        .iter()
        .copied()
        .filter(|primitive| source.contains(primitive))
        .collect()
}

/// Collects every `.rs` file under `dir`, as paths relative to the root.
fn rust_files(dir: &Dir, prefix: &Utf8Path, found: &mut Vec<Utf8PathBuf>) -> io::Result<()> {
    for listed in dir.entries()? {
        let entry = listed?;
        let name = entry.file_name()?;
        let path = prefix.join(&name);
        if entry.file_type()?.is_dir() {
            rust_files(&dir.open_dir(&name)?, &path, found)?;
        } else if path.extension() == Some("rs") {
            found.push(path);
        }
    }
    Ok(())
}

/// Lists each file under `src/` that names a primitive, with what it names.
fn violations(root: &Dir) -> io::Result<Vec<String>> {
    let mut files = Vec::new();
    rust_files(&root.open_dir("src")?, Utf8Path::new("src"), &mut files)?;
    let mut found = Vec::new();
    for path in files {
        if ALLOWED.iter().any(|allowed| path == *allowed) {
            continue;
        }
        let named = primitives_in(&root.read_to_string(&path)?);
        if !named.is_empty() {
            found.push(format!("{path}: {named:?}"));
        }
    }
    Ok(found)
}

/// Opens the package root, the directory holding `src/` and `Cargo.toml`.
fn package_root() -> io::Result<Dir> {
    Dir::open_ambient_dir(env!("CARGO_MANIFEST_DIR"), ambient_authority())
}

/// No file under `src/` sends a signal except through `mriya-process-group`.
#[test]
fn only_the_process_group_crate_signals_processes() {
    let root = package_root().expect("the package root should open");
    let found = violations(&root).expect("the source tree should be readable");

    assert!(
        found.is_empty(),
        "signal primitives outside mriya-process-group; send signals through \
         `mriya_process_group::PinnedLeader` or `mriya_process_group::send_group_kill`: {found:#?}"
    );
}

/// The scan finds the bypass it exists to catch.
///
/// This is the mutation a reviewer asked about: a raw `/bin/kill` call added
/// to `kill_tree` beside the guarded path. Checking the scanner against that
/// text shows the guard test would fail, without running `kill`.
#[test]
fn the_scan_catches_a_raw_kill_in_kill_tree() {
    let bypass = r#"
        fn kill_tree(
            child: &mut Child,
            group: Option<u32>,
            pin: Option<&PinnedLeader>,
        ) -> String {
            let _ = Command::new("/bin/kill").arg("-KILL").arg(format!("-{}", group.unwrap_or(0))).status();
            stop_tree(child, group, pin, send_group_kill)
        }
    "#;

    assert_eq!(primitives_in(bypass), ["\"/bin/kill\""]);
}

/// The allow list names files that still exist, so it cannot go stale.
#[test]
fn every_allowed_file_exists() {
    let root = package_root().expect("the package root should open");
    for allowed in ALLOWED {
        assert!(
            root.is_file(allowed),
            "{allowed} is allowed to signal but no longer exists"
        );
    }
}
