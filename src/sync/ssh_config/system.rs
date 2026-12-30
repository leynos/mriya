//! Private rewritten copies of the system SSH configuration tree.
//!
//! Passing a generated configuration with `ssh -F` makes OpenSSH parse every
//! included file in user-configuration context, so a relative `Include` in
//! `/etc/ssh/ssh_config` would resolve below `~/.ssh`. Copying the system
//! tree into a private directory and rewriting each `Include` to an absolute
//! private path keeps the system include base while preserving option and
//! `Match` order.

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

use super::{
    directive::{parse_include, render_include},
    glob,
};

/// A private copy of one system configuration file.
struct Copier<'a> {
    /// Capability over the private directory holding copied files.
    private_dir: &'a Dir,
    /// Absolute path of the private directory.
    private_root: &'a Utf8Path,
    /// System include base for relative includes, normally `/etc/ssh`.
    system_root: &'a Utf8Path,
    /// Next private file sequence number.
    next_index: usize,
    /// Map from original source path to its private copy.
    copies: BTreeMap<String, Utf8PathBuf>,
}

/// Copies `entry` and every file its `Include` directives reach.
///
/// Returns `Ok(None)` when `entry` does not exist, because OpenSSH ignores a
/// missing system configuration file.
///
/// # Errors
///
/// Returns an I/O error when a configuration file or included directory cannot
/// be read or a private copy cannot be written.
pub(super) fn prepare(
    private_dir: &Dir,
    private_root: &Utf8Path,
    system_root: &Utf8Path,
    entry: &Utf8Path,
) -> io::Result<Option<Utf8PathBuf>> {
    if !file_exists(entry) {
        return Ok(None);
    }
    let mut copier = Copier {
        private_dir,
        private_root,
        system_root,
        next_index: 0,
        copies: BTreeMap::new(),
    };
    let copy = copier.copy_file(entry.as_str())?;
    Ok(Some(copy))
}

impl Copier<'_> {
    /// Copies one source file, rewriting its `Include` lines.
    fn copy_file(&mut self, source: &str) -> io::Result<Utf8PathBuf> {
        if let Some(copy) = self.copies.get(source) {
            return Ok(copy.clone());
        }
        let name = format!("{:04}.conf", self.next_index);
        self.next_index += 1;
        let private = self.private_root.join(&name);
        self.copies.insert(source.to_owned(), private.clone());
        let content = read_text(source)?;
        let rewritten = self.rewrite(&content)?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = self.private_dir.open_with(&name, &options)?;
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

    /// Expands one include argument and appends its private copies.
    ///
    /// A relative argument is anchored below the system base even when it
    /// carries OpenSSH `%` tokens or `${VAR}` environment references. The
    /// generated file is parsed as a user configuration, so a relative path
    /// left unchanged would resolve below `~/.ssh` after token expansion
    /// instead of `/etc/ssh`. A tilde path is rejected in ordinary system
    /// configuration; anchoring it below the system base keeps the private
    /// copy from resolving it against the user's `HOME` instead.
    fn rewrite_argument(&mut self, argument: &str, out: &mut Vec<String>) -> io::Result<()> {
        if Self::is_named_user_home(argument) {
            // OpenSSH rejects `~user` in system configuration. Keeping it
            // below the system base prevents the rewritten file from
            // resolving it against a different user's home.
            out.push(argument.to_owned());
            return Ok(());
        }
        if argument.contains('%') || argument.contains("${") {
            out.push(self.anchor_system_path(argument));
            return Ok(());
        }
        let pattern = self.anchor_system_path(argument);
        let matches = glob::expand(&pattern)?;
        if matches.is_empty() {
            out.push(pattern);
            return Ok(());
        }
        for source in matches {
            out.push(self.copy_file(&source)?.to_string());
        }
        Ok(())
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
