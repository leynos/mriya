//! Contract: the domain modules hold no adapter-facing text or paths.
//!
//! The domain outcome model and the run/init/cancel/ownership/cleanup modules must
//! not name the CLI binary, the cache-volume environment variable or
//! configuration key, the process-exit call, or a path type. Those belong to
//! the adapters, which render domain types and own the file system. The scan
//! reads source text only, stops at a `#[cfg(test)]` marker, and skips files
//! whose names mark them as tests.

/// Modules the contract covers.
const DOMAIN_ROOTS: [&str; 5] = ["init", "run", "cancel", "ownership", "cleanup"];

/// Tokens that must not appear outside a test module.
const FORBIDDEN: [(&str, &str); 6] = [
    ("mriya ", "the CLI binary name"),
    ("SCW_", "a provider environment variable"),
    ("default_volume_id", "the configuration key"),
    ("std::process::exit", "the process-exit call"),
    ("Utf8PathBuf", "a path type"),
    ("fn render_", "operator-text rendering"),
];

/// Returns the offending tokens a single source line names, unless the
/// line is a comment or a test-only construct.
///
/// Comments explain the workflow to a maintainer and may name the binary
/// without depending on it; the contract is about code a compiled module
/// carries. Test modules and helpers carry rendered text and paths on
/// purpose, so their lines are excluded too.
fn offences_in(line: &str) -> Vec<&'static str> {
    FORBIDDEN
        .iter()
        .filter(|(token, _)| line.contains(token))
        .map(|(_, reason)| *reason)
        .collect()
}

/// Accumulated scan findings and directories still to visit.
#[derive(Default)]
struct Scan {
    /// Directories queued for a later visit.
    pending: Vec<camino::Utf8PathBuf>,
    /// Offences found so far.
    offences: Vec<String>,
}

/// Reports every production line under `src/<module>` naming a forbidden
/// token.
///
/// A module can be a directory (`src/init/...`) or a single file
/// (`src/cleanup.rs`), so both forms are scanned.
fn scan_module(root: &camino::Utf8Path, module: &str) -> Vec<String> {
    let src = root.join("src");
    let mut scan = Scan {
        pending: Vec::new(),
        offences: Vec::new(),
    };
    let module_dir = src.join(module);
    if open_dir(&module_dir).is_some() {
        scan.pending.push(module_dir);
        while let Some(current) = scan.pending.pop() {
            let Some(dir) = open_dir(&current) else {
                continue;
            };
            for entry in dir.read_dir(".").into_iter().flatten().flatten() {
                scan.entry(&current, &dir, &entry);
            }
        }
    }
    let module_file = src.join(format!("{module}.rs"));
    if let Some(offences) = scan_source_file(&module_file) {
        scan.offences.extend(offences);
    }
    scan.offences
}

/// Returns the offences in one source file, or `None` when it cannot be read.
fn scan_source_file(path: &camino::Utf8Path) -> Option<Vec<String>> {
    let parent = path.parent()?;
    let name = path.file_name()?;
    let dir = open_dir(parent)?;
    let source = dir.read_to_string(name).ok()?;
    Some(scan_source(path, &source))
}

/// Opens `path` as a directory, or reports that it cannot be a module.
fn open_dir(path: &camino::Utf8Path) -> Option<cap_std::fs_utf8::Dir> {
    cap_std::fs_utf8::Dir::open_ambient_dir(path, cap_std::ambient_authority()).ok()
}

impl Scan {
    /// Records a directory to visit later, or scans one source file.
    fn entry(
        &mut self,
        current: &camino::Utf8Path,
        dir: &cap_std::fs_utf8::Dir,
        entry: &cap_std::fs_utf8::DirEntry,
    ) {
        let Ok(name) = entry.file_name() else {
            return;
        };
        let child = current.join(&name);
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            self.pending.push(child);
            return;
        }
        if child.extension() != Some("rs") || is_test_file(&child) {
            return;
        }
        let Ok(source) = dir.read_to_string(&name) else {
            return;
        };
        self.offences.extend(scan_source(&child, &source));
    }
}

/// Returns every offence in one source file.
///
/// Everything from a `#[cfg(test)]` marker onwards is test-only, so the
/// scan stops there. Comment lines are explainable prose, not a
/// dependency, and are skipped.
fn scan_source(path: &camino::Utf8Path, source: &str) -> Vec<String> {
    source
        .lines()
        .take_while(|line| !line.trim_start().starts_with("#[cfg(test)]"))
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .flat_map(|(number, line)| {
            offences_in(line)
                .into_iter()
                .map(move |reason| format!("{path}:{number}: {reason}"))
        })
        .collect()
}

/// Reports whether `path` names a test-only source file.
fn is_test_file(path: &camino::Utf8Path) -> bool {
    let name = path.file_name().unwrap_or_default();
    name.ends_with("_tests.rs")
        || name == "tests.rs"
        || path
            .parent()
            .is_some_and(|parent| parent.file_name().is_some_and(|dir| dir == "tests"))
}

/// No domain module names an adapter-facing token outside its tests.
#[test]
fn domain_modules_hold_no_adapter_text_or_paths() {
    let root = camino::Utf8Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offences = Vec::new();
    for module in DOMAIN_ROOTS {
        offences.extend(scan_module(root, module));
    }
    assert!(
        offences.is_empty(),
        "adapter-facing tokens leaked into the domain:\n{}",
        offences.join("\n")
    );
}

/// The scan catches a known offender, so an empty result means the tokens
/// were absent rather than the scan broken.
#[test]
fn the_scan_catches_a_planted_adapter_token() {
    let offences = offences_in("run `mriya recover`");
    assert!(
        !offences.is_empty(),
        "a line naming the binary must be caught"
    );
    assert!(
        offences_in("let journal: Option<Utf8PathBuf> = None;").contains(&"a path type"),
        "a path type must be caught"
    );
    assert!(
        offences_in("std::process::exit(1);").contains(&"the process-exit call"),
        "the process-exit call must be caught"
    );
    assert!(
        offences_in("pub fn render_init_note() -> String").contains(&"operator-text rendering"),
        "a domain-side operator renderer must be caught"
    );
}

/// A domain module that starts rendering operator text fails the scan.
#[test]
fn a_domain_module_that_renders_operator_text_is_rejected() {
    let source = concat!(
        "pub fn render_init_note() -> String {\n",
        "    String::from(\"run `mriya recover`\")\n",
        "}\n"
    );
    let offences = scan_source(camino::Utf8Path::new("src/init/outcome/mod.rs"), source);
    assert!(
        !offences.is_empty(),
        "a domain renderer must be rejected by the contract scan"
    );
}
