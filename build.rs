//! Build script for generating the `mriya` man page.
//!
//! The packaging pipeline expects the man page to be available from the
//! build output directory, so we generate it using clap-mangen here.

use std::{
    env::VarError,
    io::{self, ErrorKind, Write},
};

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, DirEntry, File},
};
use clap::CommandFactory;
use clap_mangen::Man;
use mockable::{DefaultEnv, Env};

#[expect(
    dead_code,
    unused_imports,
    reason = "the build script renders the CLI definition; the binary reads these fields and re-exports"
)]
#[path = "src/cli/mod.rs"]
mod cli;

use cli::Cli;

/// Generates the `mriya` man page into Cargo's `OUT_DIR`.
///
/// # Errors
///
/// Returns an error when `OUT_DIR` is unset or not valid UTF-8, when the CLI
/// definition cannot be rendered, or when the page cannot be written.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/cli");

    // Cargo exposes `OUT_DIR` only through the environment; read it via the
    // injectable `Env` seam rather than `std::env`.
    let out_dir = Utf8PathBuf::from(DefaultEnv.raw("OUT_DIR").map_err(|err| match err {
        VarError::NotPresent => {
            std::io::Error::new(std::io::ErrorKind::NotFound, "OUT_DIR was not set")
        }
        VarError::NotUnicode(path) => std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("OUT_DIR is not valid UTF-8: {}", path.to_string_lossy()),
        ),
    })?);

    let mut buffer = Vec::new();
    Man::new(Cli::command()).render(&mut buffer)?;

    let mut file = File::create_ambient(out_dir.join("mriya.1"), ambient_authority())?;
    file.write_all(&buffer)?;

    cleanup_duplicate_manpages(&out_dir)?;

    Ok(())
}

/// Removes `mriya.1` from the `out` directories of other `mriya-*` build
/// directories, so only the current build's manpage remains.
///
/// See `resolve_build_paths` for how the build directories are located.
fn cleanup_duplicate_manpages(out_dir: &Utf8Path) -> io::Result<()> {
    let build_paths = resolve_build_paths(out_dir)?;
    let build_root_dir = Dir::open_ambient_dir(&build_paths.build_root, ambient_authority())?;

    for entry_result in build_root_dir.read_dir(".")? {
        let entry = entry_result?;
        process_build_entry(&entry, &build_paths.current_build_name)?;
    }
    Ok(())
}

/// Paths for the current build context.
///
/// - `build_root`: the directory where build artefacts are placed (e.g., `target/.../build`).
/// - `current_build_name`: the identifier/name of the active build directory.
struct BuildPaths {
    /// Directory containing one subdirectory per build of each crate.
    build_root: Utf8PathBuf,
    /// Name of this build's own subdirectory, which cleanup must not touch.
    current_build_name: String,
}

/// Resolves the build root directory and current build name from `OUT_DIR`.
///
/// Cargo sets `OUT_DIR` to a path like `target/<profile>/build/<crate>-<hash>/out`.
/// This function extracts the parent build directory (`<crate>-<hash>`) and the
/// build root (`target/<profile>/build`) for use in cleanup operations.
///
/// # Errors
///
/// Returns [`io::ErrorKind::NotFound`] if:
/// - `out_dir` has no parent directory (missing build directory)
/// - The build directory has no parent (missing build root)
/// - The build directory has no file name component
fn resolve_build_paths(out_dir: &Utf8Path) -> io::Result<BuildPaths> {
    let current_build_dir = out_dir.parent().ok_or_else(|| {
        io::Error::new(
            ErrorKind::NotFound,
            "OUT_DIR does not have a parent build directory",
        )
    })?;
    let build_root = current_build_dir.parent().ok_or_else(|| {
        io::Error::new(
            ErrorKind::NotFound,
            "OUT_DIR does not have a build root directory",
        )
    })?;
    let current_build_name = current_build_dir.file_name().ok_or_else(|| {
        io::Error::new(ErrorKind::NotFound, "build directory does not have a name")
    })?;

    Ok(BuildPaths {
        build_root: build_root.to_path_buf(),
        current_build_name: current_build_name.to_owned(),
    })
}

/// Processes a single build directory entry, removing stale manpages from other builds.
///
/// Skips entries that do not start with `mriya-` or match `current_build_name`.
/// For matching entries, opens the `out` subdirectory (if present) and removes
/// any `mriya.1` manpage file to prevent duplicates across incremental builds.
///
/// # Errors
///
/// Returns an error if directory operations fail (excluding [`io::ErrorKind::NotFound`]
/// for missing `out` directories or manpage files, which are handled gracefully).
fn process_build_entry(entry: &DirEntry, current_build_name: &str) -> io::Result<()> {
    let entry_name = entry.file_name()?;
    if !entry_name.starts_with("mriya-") || entry_name == current_build_name {
        return Ok(());
    }

    let entry_dir = entry.open_dir()?;
    if let Some(entry_out_dir) = open_optional_dir(&entry_dir, "out")? {
        remove_duplicate_manpage(&entry_out_dir)?;
    }
    Ok(())
}

/// Opens a subdirectory, returning `None` if it does not exist.
///
/// Returns `Ok(Some(dir))` when the directory exists and can be opened,
/// `Ok(None)` when the directory does not exist ([`io::ErrorKind::NotFound`]),
/// or `Err` for other I/O failures (e.g., permission denied).
fn open_optional_dir(dir: &Dir, path: &str) -> io::Result<Option<Dir>> {
    match dir.open_dir(path) {
        Ok(opened_dir) => Ok(Some(opened_dir)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

/// Removes the `mriya.1` manpage from the given directory if it exists.
///
/// Succeeds silently if the file does not exist ([`io::ErrorKind::NotFound`]).
/// Returns an error for other I/O failures (e.g., permission denied).
fn remove_duplicate_manpage(dir: &Dir) -> io::Result<()> {
    match dir.remove_file("mriya.1") {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}
