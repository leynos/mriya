//! Identity resolution for readiness diagnostics.
//!
//! A readiness failure names the identity `ssh` was configured to present, so
//! the operator can tell a missing key from a not-yet-installed one. The path
//! expansion reads `HOME` through the caller's injected environment.

use mockable::Env;

use super::super::{
    CommandRunner,
    SyncError,
    Syncer,
    util::{expand_tilde_with_home, home_from_env},
};

/// Description used when SSH falls back to its own identity search.
pub(crate) const DEFAULT_IDENTITY_DESCRIPTION: &str =
    "the default SSH identities (for example ~/.ssh/id_ed25519)";

impl<R: CommandRunner> Syncer<R> {
    /// Describes the identity SSH will authenticate with for this
    /// configuration.
    ///
    /// A configured `ssh_identity_file` is named as the path `ssh` receives,
    /// with a leading `~/` expanded through `env` exactly as
    /// `Syncer::common_ssh_options` expands it. With no identity configured,
    /// the description names SSH's default identity search, so a readiness
    /// failure says what was actually tried rather than leaving the reader to
    /// guess.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::HomeUnavailable`] when the configured identity
    /// needs a `HOME` that `env` cannot decode.
    pub(in crate::sync) fn identity_description(
        &self,
        env: &(impl Env + ?Sized),
    ) -> Result<String, SyncError> {
        let Some(identity_file) = self.config.ssh_identity_file.as_deref() else {
            return Ok(String::from(DEFAULT_IDENTITY_DESCRIPTION));
        };
        let home =
            home_from_env(env, identity_file).map_err(|source| SyncError::HomeUnavailable {
                path: identity_file.to_owned(),
                source,
            })?;
        Ok(expand_tilde_with_home(identity_file, home.as_deref()))
    }
}
