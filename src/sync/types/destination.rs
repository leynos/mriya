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
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteCommandOutput {
    /// Exit code reported by the remote command (`None` when the process exits
    /// without an exit status, for example after being killed by a signal).
    pub exit_code: Option<i32>,
    /// Captured standard output stream.
    pub stdout: String,
    /// Captured standard error stream.
    pub stderr: String,
    /// How the guest-side deadline wrapper ended.
    ///
    /// The wrapper's own result is captured separately from the workload's
    /// status, so a workload that exits with the wrapper's sentinel status or
    /// prints its marker text is still recorded as a workload exit.
    pub wrapper: WrapperOutcome,
}

/// Result of running an external command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CommandOutput {
    /// Exit code reported by the process, if available.
    pub code: Option<i32>,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
}

impl CommandOutput {
    /// Returns `true` when the exit code equals zero.
    #[must_use]
    pub const fn is_success(&self) -> bool { matches!(self.code, Some(0)) }
}

/// How the guest-side deadline wrapper itself ended.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WrapperOutcome {
    /// The wrapper ran the workload; `exit_code` is the workload's status.
    #[default]
    WorkloadFinished,
    /// `timeout` stopped the workload at the deadline.
    DeadlineExceeded,
    /// The wrapper could not run the workload at all.
    WrapperFailed,
}

impl From<CommandOutput> for RemoteCommandOutput {
    fn from(output: CommandOutput) -> Self {
        Self {
            exit_code: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
            wrapper: WrapperOutcome::WorkloadFinished,
        }
    }
}
