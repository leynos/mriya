//! Destination and output types shared by the sync runners.

use camino::Utf8PathBuf;

/// Target for rsync either on a remote host or locally (used for tests).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SyncDestination {
    /// Remote sync target.
    Remote {
        /// User used to authenticate via SSH.
        user: String,
        /// Hostname or IPv4 address.
        host: String,
        /// SSH port exposed by the instance.
        port: u16,
        /// Path on the remote machine that receives files.
        path: Utf8PathBuf,
    },
    /// Local path used for behavioural tests and dry-runs.
    Local {
        /// Destination path for the synchronized content.
        path: Utf8PathBuf,
    },
}

/// Output captured from a remote command executed over SSH.
///
/// The stream text holds the retained tail of each stream. When
/// `stdout_truncated` or `stderr_truncated` is `true`, the corresponding text
/// is the most recent configured number of bytes decoded lossily as UTF-8, and
/// a retained tail that began in the middle of a multi-byte character starts
/// with the Unicode replacement character `U+FFFD`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RemoteCommandOutput {
    /// Exit code reported by the remote command (`None` when the process exits
    /// without an exit status, for example after being killed by a signal).
    pub exit_code: Option<i32>,
    /// Captured standard output stream, or its retained tail when truncated.
    pub stdout: String,
    /// Captured standard error stream, or its retained tail when truncated.
    pub stderr: String,
    /// Whether standard output exceeded the capture limit and retained only
    /// its tail.
    pub stdout_truncated: bool,
    /// Whether standard error exceeded the capture limit and retained only its
    /// tail.
    pub stderr_truncated: bool,
}

/// Result of running an external command.
///
/// The stream text holds the retained tail of each stream. When
/// `stdout_truncated` or `stderr_truncated` is `true`, the corresponding text
/// is the most recent configured number of bytes decoded lossily as UTF-8, and
/// a retained tail that began in the middle of a multi-byte character starts
/// with the Unicode replacement character `U+FFFD`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandOutput {
    /// Exit code reported by the process, if available.
    pub code: Option<i32>,
    /// Captured standard output, or its retained tail when truncated.
    pub stdout: String,
    /// Captured standard error, or its retained tail when truncated.
    pub stderr: String,
    /// Whether standard output exceeded the capture limit and retained only
    /// its tail.
    pub stdout_truncated: bool,
    /// Whether standard error exceeded the capture limit and retained only its
    /// tail.
    pub stderr_truncated: bool,
}

impl CommandOutput {
    /// Returns `true` when the exit code equals zero.
    #[must_use]
    pub const fn is_success(&self) -> bool { matches!(self.code, Some(0)) }
}

impl From<CommandOutput> for RemoteCommandOutput {
    fn from(output: CommandOutput) -> Self {
        Self {
            exit_code: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
            stdout_truncated: output.stdout_truncated,
            stderr_truncated: output.stderr_truncated,
        }
    }
}
