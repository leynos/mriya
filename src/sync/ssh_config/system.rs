//! Private rewritten copies of the system SSH configuration tree.
//!
//! Passing a generated configuration with `ssh -F` makes OpenSSH parse every
//! included file in user-configuration context, so a relative `Include` in
//! `/etc/ssh/ssh_config` would resolve below `~/.ssh`. Every included file is
//! therefore copied into a private directory and rewritten so its own includes
//! become absolute private paths. Relative includes keep the system include
//! base, and token-bearing or environment-bearing includes that match
//! filesystem entries are mirrored under a private root that preserves the
//! original absolute path shape. Nested includes inside those mirrored files
//! are rewritten recursively, so an absolute token-bearing include outside the
//! system base keeps system include semantics instead of falling back to
//! user-configuration context.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read as _, Write as _},
};

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(unix)]
use cap_std::fs_utf8::OpenOptionsExt as _;
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, File, OpenOptions},
};
use mockable::Env;

use super::{
    directive::{DirectiveArgument, parse_include, render_include},
    glob,
    tokens::{expand_environment, has_runtime_token, wildcard_for_tokens},
};

/// Relative directory below the private root holding mirrored token-bearing
/// include trees.
const MIRROR_PREFIX: &str = "mirror";

/// A private copy of one system configuration file.
struct Copier<'a, E: Env + ?Sized> {
    /// Capability over the private directory holding copied files.
    private_dir: &'a Dir,
    /// Absolute path of the private directory.
    private_root: &'a Utf8Path,
    /// System include base for relative includes, normally `/etc/ssh`.
    system_root: &'a Utf8Path,
    /// Environment used to evaluate concrete `${NAME}` include references.
    env: &'a E,
    /// Next private file sequence number.
    next_index: usize,
    /// Map from original source path to its first private relative copy.
    copies: BTreeMap<Utf8PathBuf, String>,
    /// Sources whose contents are currently being rewritten, guarding cycles.
    in_progress: BTreeSet<String>,
    /// Private relative paths already written by this copier.
    written: BTreeSet<String>,
}

/// The directory handles and base paths used to copy a system tree.
pub(super) struct SystemTree<'a> {
    /// Capability over the private directory holding copied files.
    pub(super) private_dir: &'a Dir,
    /// Absolute path of the private directory.
    pub(super) private_root: &'a Utf8Path,
    /// System include base for relative includes, normally `/etc/ssh`.
    pub(super) system_root: &'a Utf8Path,
}

/// Copies `entry` and every file its `Include` directives reach.
///
/// Returns `Ok(None)` when `entry` does not exist because OpenSSH ignores a
/// missing system configuration file.
///
/// # Errors
///
/// Returns an I/O error when a configuration file or included directory cannot
/// be read or a private copy cannot be written.
pub(super) fn prepare<E: Env + ?Sized>(
    tree: &SystemTree<'_>,
    entry: &Utf8Path,
    env: &E,
) -> io::Result<Option<Utf8PathBuf>> {
    if !file_exists(entry) {
        return Ok(None);
    }
    let mut copier = Copier {
        private_dir: tree.private_dir,
        private_root: tree.private_root,
        system_root: tree.system_root,
        env,
        next_index: 0,
        copies: BTreeMap::new(),
        in_progress: BTreeSet::new(),
        written: BTreeSet::new(),
    };
    let copy = copier.copy_file(entry)?;
    Ok(Some(copy))
}

impl<E: Env + ?Sized> Copier<'_, E> {
    /// Copies one source file, rewriting its `Include` lines into a numbered
    /// private file.
    fn copy_file(&mut self, source: &Utf8Path) -> io::Result<Utf8PathBuf> {
        if let Some(canonical) = self.copies.get(source) {
            return Ok(self.private_root.join(canonical.as_str()));
        }
        let name = format!("{:04}.conf", self.next_index);
        self.next_index += 1;
        self.copy_file_to(source, Utf8Path::new(&name))
    }

    /// Copies one source file into `relative` below the private root.
    ///
    /// Every requested destination is materialized even when the source was
    /// copied earlier under another name, so a mirrored path emitted for a
    /// later token-bearing include always exists.
    fn copy_file_to(&mut self, source: &Utf8Path, relative: &Utf8Path) -> io::Result<Utf8PathBuf> {
        let private = self.private_root.join(relative);
        let relative_text = relative.as_str().to_owned();
        if self.written.contains(&relative_text) {
            return Ok(private);
        }
        if self.in_progress.contains(source.as_str())
            && let Some(canonical) = self.copies.get(source)
        {
            // A cyclic include reaches the file being rewritten. Its canonical
            // copy is written by the outer call, so emitting that path avoids
            // recursing forever while keeping the emitted path present.
            return Ok(self.private_root.join(canonical.as_str()));
        }
        let content = if let Some(canonical) = self.copies.get(source) {
            self.private_dir.read_to_string(canonical.as_str())?
        } else {
            let source_text = read_text(source)?;
            self.copies.insert(source.to_owned(), relative_text.clone());
            self.in_progress.insert(source.as_str().to_owned());
            let rewritten = self.rewrite(&source_text)?;
            self.in_progress.remove(source.as_str());
            rewritten
        };
        self.write_private(relative, &content)?;
        self.written.insert(relative_text);
        Ok(private)
    }

    /// Writes `content` to `relative` below the private root.
    fn write_private(&self, relative: &Utf8Path, content: &str) -> io::Result<()> {
        if let Some(parent) = relative.parent()
            && !parent.as_str().is_empty()
        {
            self.private_dir.create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = self.private_dir.open_with(relative, &options)?;
        file.write_all(content.as_bytes())?;
        Ok(())
    }

    /// Rewrites every `Include` line in `content`.
    fn rewrite(&mut self, content: &str) -> io::Result<String> {
        let mut output = String::with_capacity(content.len());
        for line in content.split_inclusive('\n') {
            output.push_str(&self.rewrite_line(line)?);
        }
        Ok(output)
    }

    /// Rewrites one line when it is an `Include` directive.
    fn rewrite_line(&mut self, line: &str) -> io::Result<String> {
        let Some(parsed) = parse_include(line) else {
            return Ok(line.to_owned());
        };
        let mut rewritten = Vec::new();
        for argument in &parsed.arguments {
            self.rewrite_argument(argument.as_str(), &mut rewritten)?;
        }
        let rendered_arguments: Vec<DirectiveArgument> = rewritten
            .into_iter()
            .map(DirectiveArgument::from_text)
            .collect();
        Ok(render_include(
            &parsed.indent,
            parsed.ending,
            &rendered_arguments,
        ))
    }

    /// Reports whether `argument` is a `~user` path OpenSSH rejects in system
    /// configuration.
    ///
    /// Plain `~` and `~/...` paths are accepted and anchored below the system
    /// base; any other tilde spelling names another user's home directory.
    fn is_named_user_home(argument: &str) -> bool {
        argument.starts_with('~') && argument != "~" && !argument.starts_with("~/")
    }

    /// Anchors an include argument below the system base when it is relative.
    fn anchor_system_path(&self, argument: &str) -> Utf8PathBuf {
        if argument == "~" {
            self.system_root.to_path_buf()
        } else if let Some(relative) = argument.strip_prefix("~/") {
            self.system_root.join(relative)
        } else if argument.starts_with('/') {
            Utf8PathBuf::from(argument)
        } else {
            self.system_root.join(argument)
        }
    }

    /// Rewrites one include argument into zero or more private include
    /// arguments.
    ///
    /// Known `${NAME}` references are expanded before anchoring, so an
    /// absolute expansion keeps its path while a relative expansion still
    /// resolves below the system base. Runtime tokens and unresolved references
    /// are matched against concrete system files under a mirrored private tree
    /// that preserves the absolute path shape, and the token-bearing argument
    /// is rewritten to that tree so OpenSSH still selects only the file
    /// matching the runtime host or environment. A missing leading environment
    /// reference is left unchanged so an absolute expansion is not prefixed
    /// with the system base.
    fn rewrite_argument(&mut self, argument: &str, out: &mut Vec<String>) -> io::Result<()> {
        if Self::is_named_user_home(argument) {
            // OpenSSH rejects `~user` in system configuration. Keeping it
            // below the system base prevents the rewritten file from
            // resolving it against a different user's home.
            out.push(argument.to_owned());
            return Ok(());
        }
        let expanded = expand_environment(argument, self.env);
        if expanded.missing_environment && argument.starts_with("${") {
            out.push(argument.to_owned());
            return Ok(());
        }
        let resolved = self.anchor_system_path(&expanded.text);
        if expanded.missing_environment || has_runtime_token(&expanded.text) {
            return self.rewrite_dynamic_pattern(&resolved, out);
        }
        self.rewrite_concrete(&resolved, out)
    }

    /// Rewrites a concrete include argument that has no runtime tokens.
    fn rewrite_concrete(&mut self, resolved: &Utf8Path, out: &mut Vec<String>) -> io::Result<()> {
        let matches = glob::expand(resolved.as_str())?;
        if matches.is_empty() {
            out.push(resolved.to_string());
            return Ok(());
        }
        for source in matches {
            let copied = self.copy_file(Utf8Path::new(&source))?;
            out.push(copied.to_string());
        }
        Ok(())
    }

    /// Rewrites a token-bearing include argument to a mirrored private pattern.
    ///
    /// Every matching file is copied into the private mirror at the same
    /// absolute path shape and its nested relative includes are rewritten
    /// recursively, so nested includes keep system base semantics whether the
    /// original pattern named a file below the system base or outside it.
    fn rewrite_dynamic_pattern(
        &mut self,
        resolved: &Utf8Path,
        out: &mut Vec<String>,
    ) -> io::Result<()> {
        let pattern = wildcard_for_tokens(resolved.as_str());
        let matches = glob::expand(&pattern)?;
        let Some(relative_pattern) = mirror_relative(resolved.as_str()) else {
            out.push(resolved.to_string());
            return Ok(());
        };
        if matches.is_empty() {
            out.push(resolved.to_string());
            return Ok(());
        }
        for source in &matches {
            self.mirror_source(Utf8Path::new(source))?;
        }
        let private_pattern = self.private_root.join(MIRROR_PREFIX).join(relative_pattern);
        out.push(private_pattern.to_string());
        Ok(())
    }

    /// Copies one token-matched source below the mirrored tree.
    fn mirror_source(&mut self, source: &Utf8Path) -> io::Result<()> {
        let Some(relative) = mirror_relative(source.as_str()) else {
            return Ok(());
        };
        let destination = Utf8PathBuf::from(MIRROR_PREFIX).join(relative);
        drop(self.copy_file_to(source, &destination)?);
        Ok(())
    }
}

/// Returns `path` as a safe relative path preserving its absolute shape.
///
/// The result keeps wildcard components for patterns and concrete names for
/// matched files, while lexically removing empty and `.` components and
/// resolving `..`: the private mirror is only a storage layout, and no path
/// may escape the private root.
fn mirror_relative(path: &str) -> Option<Utf8PathBuf> {
    if !path.starts_with('/') {
        return None;
    }
    let mut components: Vec<&str> = Vec::new();
    for component in path.split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop()?;
            }
            other => components.push(other),
        }
    }
    if components.is_empty() {
        return None;
    }
    Some(Utf8PathBuf::from(components.join("/")))
}

/// Returns whether `path` exists and can be opened as a file.
fn file_exists(path: &Utf8Path) -> bool {
    File::open_ambient(path, ambient_authority())
        .and_then(|file| file.metadata())
        .is_ok_and(|metadata| metadata.is_file())
}

/// Reads an ambient text file, following symlinks such as crypto-policy files.
fn read_text(path: &Utf8Path) -> io::Result<String> {
    let mut file = File::open_ambient(path, ambient_authority())?;
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    Ok(content)
}
