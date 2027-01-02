//! Git-aware rsync synchronization and remote command execution applying
//! `.gitignore` filters and wrapping SSH commands while preserving remote
//! exit codes.

mod config;
mod host_probe;
mod mount_outcome;
mod paths;
mod readiness;
mod registry;
mod remote_command;
mod ssh;
mod syncer;
mod transfer;
mod types;
mod util;
mod workspace;

pub use camino::Utf8PathBuf;
pub use config::{
    DEFAULT_REMOTE_PATH,
    DEFAULT_VOLUME_MOUNT_PATH,
    SyncConfig,
    SyncConfigLoadError,
    SyncError,
};
pub use host_probe::{
    HOST_PROBE_COMMAND,
    HostProbe,
    HostProbeError,
    parse_host_probe,
    probe_host,
    probe_host_with_env,
};
pub(crate) use mount_outcome::CacheMountOutcome;
pub(crate) use paths::paths_overlap;
pub use readiness::{
    DEFAULT_SSH_READINESS_INTERVAL,
    DEFAULT_SSH_READINESS_TIMEOUT,
    SshReadinessError,
    SshReadinessPolicy,
    SshReadinessTimeout,
};
pub use registry::kill_active_children;
#[cfg(test)]
pub(crate) use remote_command::WRAPPER_TIMEOUT_EXIT_STATUS;
pub(crate) use remote_command::{
    ArmCommand,
    CommandResult,
    WrapperChannel,
    arm_targets_command,
    build_arm_command,
    mount_cache_command,
    unbounded_channel,
    wrapper_channel,
};
pub use remote_command::{CACHE_SUBDIRECTORIES, create_cache_directories_command};
pub use ssh::BoundedRemoteCommand;
pub use syncer::{StagedTransfer, Syncer};
pub use types::{
    CommandOutput,
    CommandRunner,
    DeadlineCommandRunner,
    ProcessCommandRunner,
    RemoteCommandOutput,
    StreamingCommandRunner,
    SyncDestination,
    WrapperOutcome,
};
pub use util::{
    HomeUnavailable,
    expand_tilde,
    expand_tilde_with_env,
    expand_tilde_with_home,
    home_from_env,
};
pub use workspace::WorkspaceSource;

#[cfg(test)]
mod tests;

/// Maps the sync command runner onto the provenance tool port.
///
/// Provenance owns the Git and archive steps while the sync module owns the
/// process-backed runner and its typed failures. This adapter is the only
/// place the two meet.
impl<R: CommandRunner> crate::provenance::ToolRunner for R {
    fn run_captured_with_env(
        &self,
        program: &str,
        args: &[std::ffi::OsString],
        removed: &[&str],
    ) -> Result<crate::provenance::ToolOutput, crate::provenance::ToolError> {
        match CommandRunner::run_captured_with_env(self, program, args, removed) {
            Ok(output) => Ok(crate::provenance::ToolOutput {
                code: output.code,
                stdout: output.stdout,
                stderr: output.stderr,
            }),
            Err(SyncError::DeadlineExceeded {
                program: command_program,
                stop_note,
                ..
            }) => Err(crate::provenance::ToolError::DeadlineExceeded {
                program: command_program,
                stop_note,
            }),
            Err(err) => Err(crate::provenance::ToolError::Other(err.to_string())),
        }
    }
}
