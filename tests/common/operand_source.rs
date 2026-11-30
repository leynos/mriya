//! Shared fixture and argument assertions for rsync operand regression tests.
//!
//! The fixture creates a source directory whose name begins with `-e` in the
//! process working directory, so tests pass only its bare name to the sync
//! APIs. The assertions pin the argument layout that keeps that name an
//! operand rather than an option.

use std::ffi::{OsStr, OsString};

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use tempfile::{Builder, TempDir};

/// Marker file written into every option-shaped source directory.
pub const MARKER_FILE: &str = "marker.txt";

/// Contents of [`MARKER_FILE`].
pub const MARKER_CONTENT: &str = "option-shaped source\n";

/// A `-e`-prefixed source directory and the marker file written inside it.
pub struct OptionShapedSource {
    /// Keeps the directory alive for as long as the test holds the fixture.
    _dir: TempDir,
    /// The bare directory name, relative to the process working directory.
    name: Utf8PathBuf,
}

impl OptionShapedSource {
    /// Returns the bare, cwd-relative name to pass as an rsync source.
    #[must_use]
    pub fn name(&self) -> &Utf8Path { self.name.as_path() }
}

/// Reasons the option-shaped source fixture could not be created.
#[derive(Debug, thiserror::Error)]
pub enum OptionShapedSourceError {
    /// The temporary directory could not be created.
    #[error("could not create the option-shaped source directory: {0}")]
    Create(#[source] std::io::Error),
    /// The generated directory name was not valid UTF-8.
    #[error("the option-shaped source directory name is not UTF-8")]
    NonUtf8,
    /// The process working directory could not be opened.
    #[error("could not open the process working directory: {0}")]
    OpenCwd(#[source] std::io::Error),
    /// The marker file could not be written.
    #[error("could not write the option-shaped source marker: {0}")]
    Marker(#[source] std::io::Error),
}

/// Creates the fixture and writes its marker file.
///
/// # Errors
///
/// Returns [`OptionShapedSourceError`] when the directory or marker file
/// cannot be created, or the generated name is not UTF-8.
pub fn option_shaped_source() -> Result<OptionShapedSource, OptionShapedSourceError> {
    let dir = Builder::new()
        .prefix("-e")
        .tempdir_in(".")
        .map_err(OptionShapedSourceError::Create)?;
    let name = dir
        .path()
        .file_name()
        .and_then(OsStr::to_str)
        .map(Utf8PathBuf::from)
        .ok_or(OptionShapedSourceError::NonUtf8)?;
    let fs = Dir::open_ambient_dir(".", ambient_authority())
        .map_err(OptionShapedSourceError::OpenCwd)?;
    fs.write(name.join(MARKER_FILE), MARKER_CONTENT)
        .map_err(OptionShapedSourceError::Marker)?;

    Ok(OptionShapedSource { _dir: dir, name })
}

/// Asserts that `--` immediately precedes `<source>/` and that `destination`
/// is the final operand.
///
/// # Panics
///
/// Panics when the layout differs, including the whole argv in the message so
/// a failure names the argument that moved.
pub fn assert_operands_follow_terminator(args: &[OsString], source: &Utf8Path, destination: &str) {
    let source_operand = format!("{source}/");
    let Some(terminator) = args.iter().position(|arg| arg == "--") else {
        panic!("the argv has no -- terminator: {args:?}");
    };
    assert_eq!(
        args.len(),
        terminator + 3,
        "the terminator must be followed by exactly the source and destination: {args:?}"
    );
    assert_eq!(
        args.get(terminator + 1).map(OsString::as_os_str),
        Some(OsStr::new(&source_operand)),
        "the source operand must immediately follow the terminator: {args:?}"
    );
    assert_eq!(
        args.last().map(OsString::as_os_str),
        Some(OsStr::new(destination)),
        "the destination must be the final operand: {args:?}"
    );
    let leading = args.get(..terminator).unwrap_or_default();
    assert!(
        !leading
            .iter()
            .any(|arg| arg.to_string_lossy().contains(source.as_str())),
        "no option may carry the source name: {args:?}"
    );
}

/// Asserts the remote layout: `--rsh` and its value precede `--`, which
/// immediately precedes the source and the remote destination.
///
/// # Panics
///
/// Panics when the layout differs, including the whole argv in the message.
pub fn assert_remote_operands_follow_terminator(
    args: &[OsString],
    source: &Utf8Path,
    destination: &str,
) {
    assert_operands_follow_terminator(args, source, destination);
    let Some(rsh) = args.iter().position(|arg| arg == "--rsh") else {
        panic!("the remote argv has no --rsh option: {args:?}");
    };
    let Some(terminator) = args.iter().position(|arg| arg == "--") else {
        panic!("the remote argv has no -- terminator: {args:?}");
    };
    assert!(
        rsh < terminator,
        "the remote shell option must precede the terminator: {args:?}"
    );
}
