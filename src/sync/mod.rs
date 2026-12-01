//! Git-aware rsync synchronization and remote command execution applying
//! `.gitignore` filters and wrapping SSH commands while preserving remote
//! exit codes.

mod config;
mod remote;
mod remote_command;
mod syncer;
mod types;
mod util;

pub use camino::Utf8PathBuf;
pub use config::{
    DEFAULT_REMOTE_PATH,
    DEFAULT_VOLUME_MOUNT_PATH,
    SyncConfig,
    SyncConfigLoadError,
    SyncError,
};
#[cfg(test)]
pub(crate) use remote_command::WRAPPER_TIMEOUT_EXIT_STATUS;
pub(crate) use remote_command::{
    ArmCommand,
    CommandResult,
    WrapperChannel,
    build_arm_command,
    unbounded_channel,
    wrapper_channel,
};
pub use remote_command::{CACHE_SUBDIRECTORIES, create_cache_directories_command};
pub use syncer::Syncer;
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

#[cfg(test)]
mod tests;
