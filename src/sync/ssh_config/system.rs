//! Private rewritten copies of the system SSH configuration tree.
//!
//! Passing a generated configuration with `ssh -F` makes OpenSSH parse every
//! included file in user-configuration context, so a relative `Include` in
//! `/etc/ssh/ssh_config` would resolve below `~/.ssh`. Copying the system
//! tree into a private directory and rewriting each `Include` to an absolute
//! private path keeps the system include base while preserving option and
//! `Match` order. Relative includes reached through `%` tokens or environment
//! references are copied by matching their concrete system files and rewriting
//! their contents recursively; an environment reference that resolves to an
//! absolute path is kept absolute rather than being prefixed with `/etc/ssh`.

use std::{
    collections::BTreeMap,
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
    directive::{parse_include, render_include},
    glob,
    tokens::{expand_environment, has_runtime_token, wildcard_for_tokens},
};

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
    /// Map from original source path to its private copy.
    copies: BTreeMap<String, Utf8PathBuf>,
    /// Relative private path prefix for token-bearing system directory trees.
    tree_prefix: String,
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
        tree_prefix: String::from("tree"),
    };
    let copy = copier.copy_file(entry.as_str())?;
    Ok(Some(copy))
}

impl<E: Env + ?Sized> Copier<'_, E> {
    /// Copies one source file, rewriting its `Include` lines into a numbered
    /// private file.
    fn copy_file(&mut self, source: &str) -> io::Result<Utf8PathBuf> {
        if let Some(copy) = self.copies.get(source) {
            return Ok(copy.clone());
        }
        let name = format!("{:04}.conf", self.next_index);
        self.next_index += 1;
        self.copy_file_to(source, &name)
    }

    /// Copies one source file into `relative` below the private root.
    fn copy_file_to(&mut self, source: &str, relative: &str) -> io::Result<Utf8PathBuf> {
        if let Some(copy) = self.copies.get(source) {
            return Ok(copy.clone());
        }
        let private = self.private_root.join(relative);
        self.copies.insert(source.to_owned(), private.clone());
        let content = read_text(source)?;
        let rewritten = self.rewrite(&content)?;
        if let Some(parent) = Utf8Path::new(relative).parent()
            && !parent.as_str().is_empty()
        {
            self.private_dir.create_dir_all(parent)?;
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = self.private_dir.open_with(relative, &options)?;
        file.write_all(rewritten.as_bytes())?;
        Ok(private)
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
        for argument in parsed.arguments {
            self.rewrite_argument(&argument, &mut rewritten)?;
        }
        Ok(render_include(&parsed.indent, &parsed.ending, &rewritten))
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
    fn anchor_system_path(&self, argument: &str) -> String {
        if argument == "~" {
            self.system_root.to_string()
        } else if let Some(relative) = argument.strip_prefix("~/") {
            self.system_root.join(relative).to_string()
        } else if argument.starts_with('/') {
            argument.to_owned()
        } else {
            self.system_root.join(argument).to_string()
        }
    }

    /// Rewrites one include argument into zero or more private include
    /// arguments.
    ///
    /// Known `${NAME}` references are expanded before anchoring, so an
    /// absolute expansion keeps its path while a relative expansion still
    /// resolves below the system base. Runtime tokens and unresolved references
    /// are matched against concrete system files under a mirrored private tree,
    /// and the token-bearing argument is rewritten to that tree so OpenSSH
    /// still selects only the file matching the runtime host or environment.
    /// A missing leading environment reference is left unchanged so an absolute
    /// expansion is not prefixed with the system base.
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
    fn rewrite_concrete(&mut self, resolved: &str, out: &mut Vec<String>) -> io::Result<()> {
        let matches = glob::expand(resolved)?;
        if matches.is_empty() {
            out.push(resolved.to_owned());
            return Ok(());
        }
        for source in matches {
            out.push(self.copy_file(&source)?.to_string());
        }
        Ok(())
    }

    /// Rewrites a token-bearing include argument to a mirrored private pattern.
    ///
    /// Matching system files are copied into the private tree and their nested
    /// relative includes are rewritten recursively. A pattern outside the
    /// system base cannot be mirrored, so the anchored expression is kept for
    /// OpenSSH to expand against its real location.
    fn rewrite_dynamic_pattern(&mut self, resolved: &str, out: &mut Vec<String>) -> io::Result<()> {
        let pattern = wildcard_for_tokens(resolved);
        let matches = glob::expand(&pattern)?;
        let Some(relative_pattern) = self.pattern_relative(resolved) else {
            out.push(resolved.to_owned());
            return Ok(());
        };
        if matches.is_empty() {
            out.push(resolved.to_owned());
            return Ok(());
        }
        for source in &matches {
            self.mirror_source(source, out)?;
        }
        let private_pattern = self
            .private_root
            .join(&self.tree_prefix)
            .join(relative_pattern);
        out.push(private_pattern.to_string());
        Ok(())
    }

    /// Copies one token-matched source below the mirrored tree when possible.
    fn mirror_source(&mut self, source: &str, out: &mut Vec<String>) -> io::Result<()> {
        if let Some(relative) = self.tree_relative(source) {
            let mirrored = format!("{}/{}", self.tree_prefix, relative);
            drop(self.copy_file_to(source, &mirrored)?);
            Ok(())
        } else {
            out.push(self.copy_file(source)?.to_string());
            Ok(())
        }
    }

    /// Returns `source` relative to the system base when it lies below it.
    fn tree_relative(&self, source: &str) -> Option<String> {
        let prefix = format!("{}/", self.system_root.as_str());
        source.strip_prefix(&prefix).map(str::to_owned)
    }

    /// Returns an anchored pattern relative to the system base when possible.
    fn pattern_relative(&self, pattern: &str) -> Option<String> {
        let prefix = format!("{}/", self.system_root.as_str());
        pattern.strip_prefix(&prefix).map(str::to_owned)
    }
}

/// Returns whether `path` exists and can be opened as a file.
fn file_exists(path: &Utf8Path) -> bool {
    File::open_ambient(path, ambient_authority())
        .and_then(|file| file.metadata())
        .is_ok_and(|metadata| metadata.is_file())
}

/// Reads an ambient text file, following symlinks such as crypto-policy files.
fn read_text(path: &str) -> io::Result<String> {
    let mut file = File::open_ambient(path, ambient_authority())?;
    let mut content = String::new();
    file.read_to_string(&mut content)?;
    Ok(content)
}
