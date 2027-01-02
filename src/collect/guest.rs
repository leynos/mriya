//! The per-run guest directory that holds remote digest listings.
//!
//! Every collection run creates its own directory under `/tmp` before the
//! first digest is taken and removes it after the last transfer. The random
//! suffix makes the path unguessable, so a declared path relative to `/tmp`
//! cannot resolve to a listing file, and the exclusive `mkdir` prevents a
//! collision from silently reusing another run's directory. Short lifecycle
//! and boundary commands run under the collection command deadline and carry
//! the collection SSH connection timeout. The digest command runs under the
//! policy's configurable digest deadline, which bounds a `sha256sum` blocked
//! on a guest filesystem even while `sshd` keeps answering keepalives; SSH's
//! `ConnectTimeout` and keepalive defaults still end a stalled connection.

use std::{
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Fallback offset used when a configured digest timeout cannot be added to
/// `Instant` without overflowing.
const MAX_DIGEST_OFFSET: Duration = Duration::from_hours(1);

use mockable::Env;

use super::digest::{cleanup_command, guest_directory, setup_command};
use crate::{
    backend::InstanceNetworking,
    sync::{
        BoundedRemoteCommand,
        COLLECTION_COMMAND_TIMEOUT_SECONDS,
        CollectionWorkspaceCommand,
        CommandRunner,
        RemoteCommandOutput,
        SyncError,
        Syncer,
    },
};

/// Per-run guest state and the bounded lifecycle commands.
pub(super) struct GuestDigest<'a, R: CommandRunner> {
    /// Syncer that owns SSH command construction.
    syncer: &'a Syncer<R>,
    /// How to reach the live instance.
    networking: &'a InstanceNetworking,
    /// Absolute guest directory holding this run's listings.
    directory: String,
    /// `stat` device and inode identity of the workspace root captured by the
    /// boundary check, verified by later commands and the transfer wrapper.
    root_identity: Mutex<Option<String>>,
}

impl<'a, R: CommandRunner> GuestDigest<'a, R> {
    /// Allocates a fresh guest directory name for one collection run.
    pub(super) fn new(syncer: &'a Syncer<R>, networking: &'a InstanceNetworking) -> Self {
        Self {
            syncer,
            networking,
            directory: guest_directory(),
            root_identity: Mutex::new(None),
        }
    }

    /// Returns the absolute guest directory path.
    pub(super) fn directory(&self) -> &str { &self.directory }

    /// Returns the workspace root identity captured by an earlier boundary
    /// check, when one was reported.
    pub(super) fn expected_root_identity(&self) -> Option<String> {
        self.root_identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Records the workspace root identity reported by a boundary check.
    ///
    /// A different identity means the configured path now names another
    /// directory, so collection rejects the path instead of trusting the
    /// earlier boundary result.
    ///
    /// # Errors
    ///
    /// Returns a reason naming both identities when the recorded identity
    /// differs from `identity`.
    pub(super) fn record_root_identity(&self, identity: &str) -> Result<(), String> {
        let mut recorded = self
            .root_identity
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match recorded.as_deref() {
            Some(existing) if existing != identity => {
                Err(format!("expected {existing}, found {identity}"))
            }
            _ => {
                *recorded = Some(identity.to_owned());
                Ok(())
            }
        }
    }

    /// Creates the guest directory exclusively, returning a reason when it
    /// cannot be created.
    pub(super) fn setup(&self, env: &(impl Env + ?Sized)) -> Option<String> {
        let command = setup_command(&self.directory);
        match self.run_bounded(&command, false, env) {
            Ok(output) if output.exit_code == Some(0) => None,
            Ok(output) => Some(format!(
                "the guest digest directory could not be created (status {})",
                output
                    .exit_code
                    .map_or_else(|| String::from("unknown"), |code| code.to_string())
            )),
            Err(error) => Some(format!(
                "the guest digest directory could not be created: {error}"
            )),
        }
    }

    /// Removes the guest directory, ignoring failures: the report has already
    /// been produced, so cleanup cannot change any outcome.
    pub(super) fn cleanup(&self, env: &(impl Env + ?Sized)) {
        let command = cleanup_command(&self.directory);
        drop(self.run_bounded(&command, false, env));
    }

    /// Runs the guest digest command in the remote workspace under the
    /// configured digest deadline.
    ///
    /// The deadline bounds the local SSH process so a `sha256sum` blocked on a
    /// guest filesystem cannot hold teardown open while `sshd` still answers
    /// keepalives. A healthy digest of a large artefact fits the default
    /// thirty-minute budget, and callers can raise it through
    /// [`CollectionPolicy`](super::CollectionPolicy). A deadline expiry is
    /// reported as [`SyncError::DeadlineExceeded`] and is not retried by the
    /// collector, so a hung digest consumes at most one configured budget.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command, including
    /// [`SyncError::DeadlineExceeded`] when the child is stopped at the
    /// deadline.
    pub(super) fn run_digest(
        &self,
        command: &str,
        timeout: Duration,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        // `Instant` addition panics when the offset overflows the platform
        // clock. The digest timeout is a user configuration, so saturate the
        // local deadline instead of trusting it to fit.
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(|| Instant::now() + MAX_DIGEST_OFFSET);
        let root_identity = self.expected_root_identity();
        let call = CollectionWorkspaceCommand {
            command,
            deadline,
            root_identity: root_identity.as_deref(),
        };
        self.syncer
            .run_collection_command_until_with_env(self.networking, &call, env)
    }

    /// Runs a short workspace command under the collection command deadline.
    ///
    /// Used for the workspace boundary check, which must finish promptly so a
    /// stalled connection cannot hold collection open.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command, including
    /// [`SyncError::DeadlineExceeded`] when the child is stopped at the
    /// deadline.
    pub(super) fn run_bounded_workspace(
        &self,
        command: &str,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_bounded(command, true, env)
    }

    /// Runs `command`, wrapping it in the workspace when `workspace` is set,
    /// under the collection command deadline.
    fn run_bounded(
        &self,
        command: &str,
        workspace: bool,
        env: &(impl Env + ?Sized),
    ) -> Result<RemoteCommandOutput, SyncError> {
        let deadline =
            Instant::now() + Duration::from_secs(u64::from(COLLECTION_COMMAND_TIMEOUT_SECONDS));
        if workspace {
            let root_identity = self.expected_root_identity();
            let call = CollectionWorkspaceCommand {
                command,
                deadline,
                root_identity: root_identity.as_deref(),
            };
            self.syncer
                .run_collection_command_until_with_env(self.networking, &call, env)
        } else {
            let call = BoundedRemoteCommand { command, deadline };
            self.syncer
                .run_collection_raw_until_with_env(self.networking, &call, env)
        }
    }
}
