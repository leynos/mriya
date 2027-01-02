//! The per-syncer OpenSSH configuration that carries Mriya's keepalive defaults.
//!
//! OpenSSH uses the first value it sees for an option, and command-line `-o`
//! options precede every configuration file. Passing keepalive defaults with
//! `-o` therefore prevents a user's `~/.ssh/config` from overriding them.
//! Instead each `Syncer` owns a private temporary configuration file that
//! includes the user and system configuration first and sets the keepalive
//! defaults only in a final `Host *` block. The user include uses `%d`, the
//! account home OpenSSH's ordinary lookup reads, rather than `~`, which
//! expands from `HOME`; the system tree is copied privately and its includes
//! rewritten to absolute paths so relative system includes keep their
//! `/etc/ssh` base. The configuration and its copies are created exclusively
//! with mode `0600` and removed when the last clone of the `Syncer` drops.

use std::io::Write as _;

use camino::{Utf8Path, Utf8PathBuf};
#[cfg(unix)]
use cap_std::fs_utf8::{DirBuilderExt as _, OpenOptionsExt as _};
use cap_std::{
    ambient_authority,
    fs_utf8::{Dir, DirBuilder, OpenOptions},
};
use mockable::{DefaultEnv, Env};
use uuid::Uuid;

use super::ssh::{SSH_KEEPALIVE_COUNT_MAX, SSH_KEEPALIVE_INTERVAL_SECONDS};

mod directive;
mod glob;
mod system;
mod tokens;

/// Prefix of the generated configuration file name.
const CONFIG_FILE_PREFIX: &str = "mriya-ssh-config-";

/// System OpenSSH configuration path whose tree is copied privately.
const SYSTEM_CONFIG_PATH: &str = "/etc/ssh/ssh_config";

/// System include base for relative `Include` paths.
const SYSTEM_INCLUDE_BASE: &str = "/etc/ssh";

/// A generated SSH configuration file that removes itself when dropped.
#[derive(Debug)]
pub(super) struct SshConfigFile {
    /// Capability over the directory that contains the private tree.
    parent: Dir,
    /// Capability over the private tree root.
    directory: Dir,
    /// UUID-stamped name of the private tree below `parent`.
    name: String,
    /// Absolute path of the tree's root directory.
    root: Utf8PathBuf,
    /// Absolute path handed to `ssh -F`.
    path: Utf8PathBuf,
}

impl SshConfigFile {
    /// Creates a private configuration tree in the system temporary directory.
    ///
    /// The private tree holds the top-level configuration and any rewritten
    /// system configuration copies. It is created with a fresh name and
    /// owner-only permissions, and the top-level file is created with
    /// `create_new` so an existing file can never be reused or truncated.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the temporary directory cannot be opened, the
    /// private tree cannot be created, or the system configuration cannot be
    /// copied.
    pub(super) fn create() -> std::io::Result<Self> {
        Self::create_with_paths_and_env(
            Utf8Path::new(SYSTEM_CONFIG_PATH),
            Utf8Path::new(SYSTEM_INCLUDE_BASE),
            None,
            &DefaultEnv,
        )
    }

    /// Creates a private configuration tree using explicit source paths and
    /// an environment for expanding `${NAME}` references in system includes.
    ///
    /// This is the injection seam used by tests to supply a temporary system
    /// configuration tree, a fixed user configuration path, or an environment;
    /// production passes `/etc/ssh/ssh_config`, `/etc/ssh`, `None` (selecting
    /// `%d/.ssh/config`) and [`DefaultEnv`]. The platform temporary directory
    /// holds the private tree, so a Windows host without a rooted `/tmp` can
    /// still construct a syncer.
    ///
    /// # Errors
    ///
    /// Returns the same I/O errors as [`SshConfigFile::create`].
    pub(super) fn create_with_paths_and_env<E: Env + ?Sized>(
        system_config: &Utf8Path,
        system_base: &Utf8Path,
        user_config: Option<&Utf8Path>,
        env: &E,
    ) -> std::io::Result<Self> {
        let tmp_path = platform_temp_dir()?;
        let parent = Dir::open_ambient_dir(&tmp_path, ambient_authority())?;
        let name = format!("{CONFIG_FILE_PREFIX}{}", Uuid::new_v4().simple());
        let builder = private_dir_builder();
        parent.create_dir_with(&name, &builder)?;
        let directory = parent.open_dir(&name)?;
        let root = tmp_path.join(&name);
        let guard = Self {
            parent,
            directory,
            name,
            root: root.clone(),
            path: root.join("config"),
        };
        let system_path = guard.copy_system_config(system_config, system_base, env)?;
        let contents = config_contents(system_path.as_deref(), user_config);
        guard.write_top_level(&contents)?;
        Ok(guard)
    }

    /// Returns the absolute path passed to `ssh -F`.
    pub(super) fn path(&self) -> &Utf8Path { &self.path }

    /// Copies and rewrites the system configuration tree, if present.
    fn copy_system_config<E: Env + ?Sized>(
        &self,
        system_config: &Utf8Path,
        system_base: &Utf8Path,
        env: &E,
    ) -> std::io::Result<Option<Utf8PathBuf>> {
        let tree = system::SystemTree {
            private_dir: &self.directory,
            private_root: &self.root,
            system_root: system_base,
        };
        system::prepare(&tree, system_config, env)
    }

    /// Writes the top-level generated configuration file.
    fn write_top_level(&self, contents: &str) -> std::io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = self.directory.open_with("config", &options)?;
        file.write_all(contents.as_bytes())?;
        drop(file);
        Ok(())
    }
}

impl Drop for SshConfigFile {
    fn drop(&mut self) {
        // The temporary directory may already have been cleaned by the host.
        drop(self.parent.remove_dir_all(&self.name));
    }
}

/// Returns the platform temporary directory as a UTF-8 path.
///
/// On Unix this is the usual `/tmp`-style location, and on Windows it is the
/// configured user temporary directory from `TEMP`/`TMP`; construction never
/// assumes a rooted `/tmp` exists.
fn platform_temp_dir() -> std::io::Result<Utf8PathBuf> {
    let directory = std::env::temp_dir();
    Utf8PathBuf::from_path_buf(directory).map_err(|path| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("temporary directory is not UTF-8: {}", path.display()),
        )
    })
}

/// Builds the directory builder for the private configuration tree.
///
/// The tree is owner-only on Unix so another local user cannot read SSH
/// configuration copies, while non-Unix targets keep the default builder.
#[cfg(unix)]
fn private_dir_builder() -> DirBuilder {
    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    builder
}

/// Builds the directory builder for the private configuration tree on
/// platforms without Unix permission bits.
#[cfg(not(unix))]
fn private_dir_builder() -> DirBuilder { DirBuilder::new() }

/// Builds the generated configuration contents.
///
/// The user's configuration comes first so its values win, then the system
/// configuration, and finally a `Host *` fallback carrying Mriya's keepalive
/// defaults. `%d` expands to the account home directory that OpenSSH's
/// ordinary configuration lookup uses, so a differing `HOME` cannot load a
/// different user configuration. Missing `Include` paths are ignored by
/// OpenSSH, so a host without one of the files still works.
fn config_contents(system_path: Option<&Utf8Path>, user_config: Option<&Utf8Path>) -> String {
    let user_include = user_config.map_or_else(
        || String::from("Include \"%d/.ssh/config\"\n"),
        |path| format!("Include {}\n", root_escape(path)),
    );
    let system_include = system_path.map_or_else(
        || String::from("Include /etc/ssh/ssh_config\n"),
        |path| format!("Include {}\n", root_escape(path)),
    );
    format!(
        concat!(
            "# Generated by mriya: user and system SSH configuration precede the keepalive fallback.\n",
            "{user_include}",
            "{system_include}",
            "Host *\n",
            "  ServerAliveInterval {interval}\n",
            "  ServerAliveCountMax {count}\n",
        ),
        user_include = user_include,
        system_include = system_include,
        interval = SSH_KEEPALIVE_INTERVAL_SECONDS,
        count = SSH_KEEPALIVE_COUNT_MAX,
    )
}

/// Quotes a path for an `Include` argument.
fn root_escape(path: &Utf8Path) -> String {
    format!(
        "\"{}\"",
        path.as_str().replace('\\', "\\\\").replace('"', "\\\"")
    )
}
