//! The authenticated probe invocation.
//!
//! The probe goes through the shared SSH helper, so its argument form and
//! identity expansion cannot drift from every other remote call.

use mockable::Env;

use super::{
    super::{CommandRunner, RemoteCommandOutput, SyncError, Syncer, ssh::SshCall},
    ReadinessCall,
};
use crate::backend::InstanceNetworking;

/// Command whose success proves the configured user can authenticate.
///
/// `true` is a shell builtin that does nothing and needs no working directory,
/// so a failure cannot be mistaken for a missing project path.
const AUTHENTICATION_PROBE: &str = "true";

impl<R: CommandRunner> Syncer<R> {
    /// Runs the authentication probe under `deadline`, using `call` for the
    /// environment and optional shared control.
    ///
    /// The environment is injected so the gate can be tested without a
    /// process-wide `HOME`. A stop recorded on the control classifies the
    /// probe as cancelled before its SSH output is interpreted.
    pub(in crate::sync) fn probe_until_with_env<E: Env + ?Sized>(
        &self,
        networking: &InstanceNetworking,
        deadline: std::time::Instant,
        call: &ReadinessCall<'_, E>,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_ssh_controlled(
            &SshCall {
                networking,
                command: AUTHENTICATION_PROBE,
                deadline: Some(deadline),
                track: None,
            },
            call.env,
            call.control,
        )
    }
}
