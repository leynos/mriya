//! Contract: the domain modules hold no adapter-facing text or paths.
//!
//! The domain outcome model and the run/init/cancel/ownership/cleanup modules must
//! not name the CLI binary, the cache-volume environment variable or
//! configuration key, the process-exit call, a path type, operator-rendering
//! helpers, or presentation types. Those belong to the adapters, which render
//! domain types and own the file system. The scan also rejects transport error
//! names outside the recorded legacy files, which predate the boundary and are
//! tracked for a follow-up translation. The scan reads source text only, stops
//! at a `#[cfg(test)]` marker, and skips files whose names mark them as tests.

/// Modules the contract covers.
const DOMAIN_ROOTS: [&str; 5] = ["init", "run", "cancel", "ownership", "cleanup"];

/// Tokens that must not appear outside a test module.
const FORBIDDEN: [(&str, &str); 7] = [
    ("mriya ", "the CLI binary name"),
    ("SCW_", "a provider environment variable"),
    ("default_volume_id", "the configuration key"),
    ("std::process::exit", "the process-exit call"),
    ("Utf8Path", "a path type"),
    ("fn render_", "operator-text rendering"),
    ("presentation::", "a presentation dependency"),
];

/// Transport error names that new domain code must not depend on.
const TRANSPORT_FORBIDDEN: [(&str, &str); 1] = [("SyncError", "a transport error type")];

/// Domain files that already named a transport error before the boundary guard.
///
/// Translating these older domain error shapes is a recorded follow-up; until
/// then only these files are exempt from the transport-name check, so a new
/// dependency still fails the contract.
const LEGACY_TRANSPORT_FILES: [&str; 7] = [
    "src/init/error.rs",
    "src/init/format.rs",
    "src/init/work/mod.rs",
    "src/run/cloud_init_wait.rs",
    "src/run/error/mod.rs",
    "src/run/mod.rs",
    "src/run/mount/classification.rs",
];

/// CLI adapter roots that must hand operator text to the presentation layer.
const CLI_ROOTS: [&str; 2] = ["cli_state/recovery", "cli_state/ledger"];

/// Tokens that must not appear in the CLI command modules outside tests.
const CLI_FORBIDDEN: [(&str, &str); 6] = [
    ("writeln!", "operator-text rendering"),
    ("write!", "operator-text rendering"),
    ("format!", "operator-text formatting"),
    ("\"default_volume_id\"", "the configuration key"),
    ("SCW_", "a provider environment variable"),
    ("presentation::", "a presentation dependency"),
];

/// Scanner used to check one source file's production text.
type SourceScanner = fn(&camino::Utf8Path, &str) -> Vec<String>;

/// Returns the offending tokens a single source line names, unless the
/// line is a comment or a test-only construct.
///
/// Comments explain the workflow to a maintainer and may name the binary
/// without depending on it; the contract is about code a compiled module
/// carries. Test modules and helpers carry rendered text and paths on
/// purpose, so their lines are excluded too.
fn offences_in(line: &str) -> Vec<&'static str> { line_offences(line, &FORBIDDEN) }

/// Returns the CLI-adapter tokens one production source line names.
fn cli_offences_in(line: &str) -> Vec<&'static str> { line_offences(line, &CLI_FORBIDDEN) }

/// Returns the transport error tokens one production source line names.
fn transport_offences_in(line: &str) -> Vec<&'static str> {
    line_offences(line, &TRANSPORT_FORBIDDEN)
}

/// Reports whether `path` is one of the recorded legacy transport files.
fn is_legacy_transport_file(path: &camino::Utf8Path) -> bool {
    LEGACY_TRANSPORT_FILES
        .iter()
        .any(|legacy| path.as_str().ends_with(legacy))
}

/// Returns every reason whose token `line` contains.
fn line_offences(line: &str, forbidden: &[(&'static str, &'static str)]) -> Vec<&'static str> {
    forbidden
        .iter()
        .filter(|(token, _)| line.contains(token))
        .map(|(_, reason)| *reason)
        .collect()
}

/// Accumulated scan findings and directories still to visit.
struct Scan {
    /// Directories queued for a later visit.
    pending: Vec<camino::Utf8PathBuf>,
    /// Offences found so far.
    offences: Vec<String>,
    /// Scanner applied to each production source file.
    scanner: SourceScanner,
}

/// Reports every production line under `src/<module>` using `scanner`.
///
/// A module can be a directory (`src/init/...`) or a single file
/// (`src/cleanup.rs`), so both forms are scanned.
fn scan_module_with(root: &camino::Utf8Path, module: &str, scanner: SourceScanner) -> Vec<String> {
    let src = root.join("src");
    let mut scan = Scan {
        pending: Vec::new(),
        offences: Vec::new(),
        scanner,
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
    if let Some(offences) = scan_source_file(&module_file, scanner) {
        scan.offences.extend(offences);
    }
    scan.offences
}

/// Returns the offences in one source file, or `None` when it cannot be read.
fn scan_source_file(path: &camino::Utf8Path, scanner: SourceScanner) -> Option<Vec<String>> {
    let parent = path.parent()?;
    let name = path.file_name()?;
    let dir = open_dir(parent)?;
    let source = dir.read_to_string(name).ok()?;
    Some(scanner(path, &source))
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
        self.offences.extend((self.scanner)(&child, &source));
    }
}

/// Returns every offence in one source file.
///
/// Everything from a `#[cfg(test)]` marker onwards is test-only, so the
/// scan stops there. Comment lines are explainable prose, not a
/// dependency, and are skipped.
fn scan_source(path: &camino::Utf8Path, source: &str) -> Vec<String> {
    let legacy_transport = is_legacy_transport_file(path);
    source
        .lines()
        .take_while(|line| !line.trim_start().starts_with("#[cfg(test)]"))
        .enumerate()
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .flat_map(|(number, line)| {
            let mut reasons = offences_in(line);
            if !legacy_transport {
                reasons.extend(transport_offences_in(line));
            }
            reasons
                .into_iter()
                .map(move |reason| format!("{path}:{number}: {reason}"))
        })
        .collect()
}

/// Returns every operator-text offence in one CLI adapter source file.
///
/// An external test module declaration (`#[cfg(test)] mod tests;`) skips only
/// those two lines, because production code can follow it. An inline test
/// module continues to the end of the file, so the scan stops there. Comment
/// lines are skipped as in the domain scan.
fn scan_cli_source(path: &camino::Utf8Path, source: &str) -> Vec<String> {
    let lines = source.lines().collect::<Vec<_>>();
    let mut offences = Vec::new();
    let mut index = 0;
    while let Some(&line) = lines.get(index) {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#[cfg(test)]") {
            let external = lines
                .get(index + 1)
                .map(|next| next.trim_start())
                .is_some_and(|next| next.starts_with("mod ") && next.ends_with(';'));
            if external {
                index += 2;
                continue;
            }
            break;
        }
        if !trimmed.starts_with("//") {
            offences.extend(
                cli_offences_in(line)
                    .into_iter()
                    .map(|reason| format!("{path}:{}: {reason}", index + 1)),
            );
        }
        index += 1;
    }
    offences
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

/// Each contract scan holds no forbidden token in its production code.
#[test]
fn contract_scans_hold_no_adapter_text_or_paths() {
    let root = camino::Utf8Path::new(env!("CARGO_MANIFEST_DIR"));
    let cases: [(&str, &[&str], SourceScanner); 2] = [
        ("domain", DOMAIN_ROOTS.as_slice(), scan_source),
        ("CLI adapter", CLI_ROOTS.as_slice(), scan_cli_source),
    ];
    for (label, modules, scanner) in cases {
        let mut offences = Vec::new();
        for module in modules {
            offences.extend(scan_module_with(root, module, scanner));
        }
        assert!(
            offences.is_empty(),
            "{label} modules leaked adapter-facing text:\n{}",
            offences.join("\n")
        );
    }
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
    assert!(
        offences_in("crate::presentation::run::render()").contains(&"a presentation dependency"),
        "a domain-to-presentation dependency must be caught"
    );
    assert!(
        transport_offences_in("source: SyncError,").contains(&"a transport error type"),
        "a transport error type must be caught"
    );
}

/// Only the recorded legacy files may name a transport error type.
#[test]
fn the_transport_scan_exempts_only_its_recorded_legacy_files() {
    let source = "source: SyncError,\n";
    let legacy = camino::Utf8Path::new("src/run/error/mod.rs");
    let fresh = camino::Utf8Path::new("src/run/new_module.rs");
    assert!(
        scan_source(legacy, source).is_empty(),
        "a recorded legacy file keeps its pre-existing transport reference"
    );
    assert!(
        scan_source(fresh, source)
            .iter()
            .any(|offence| offence.contains("a transport error type")),
        "a new domain module must not acquire a transport dependency"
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

/// The CLI scan catches a planted renderer.
#[test]
fn the_cli_scan_catches_a_planted_renderer() {
    let source = concat!(
        "fn show(stdout: &mut impl Write, line: &str) {\n",
        "    writeln!(stdout, \"warning: {line}\").ok();\n",
        "}\n"
    );
    let offences = scan_cli_source(
        camino::Utf8Path::new("src/cli_state/recovery/mod.rs"),
        source,
    );
    assert!(
        offences
            .iter()
            .any(|offence| offence.contains("operator-text rendering")),
        "a CLI renderer must be rejected: {offences:?}"
    );
}

/// A mid-file external test module declaration does not exempt production
/// code that follows it.
#[test]
fn the_cli_scan_continues_past_an_external_test_module() {
    let source = concat!(
        "#[cfg(test)]\n",
        "mod tests;\n",
        "fn show(stdout: &mut impl Write) {\n",
        "    writeln!(stdout, \"line\").ok();\n",
        "}\n"
    );
    let offences = scan_cli_source(
        camino::Utf8Path::new("src/cli_state/recovery/mod.rs"),
        source,
    );
    assert!(
        !offences.is_empty(),
        "production code after an external test module must still be scanned"
    );
}
