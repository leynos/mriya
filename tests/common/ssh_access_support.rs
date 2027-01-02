//! Shared SSH access fixtures for the run and init behavioural suites.
//!
//! The scenarios drive the same request-preparation functions the production
//! CLI calls, so an attachment step dropped from `mriya run` or `mriya init`
//! fails these suites. This module holds the shared fixtures; the per-suite
//! `run_access_support.rs` and `init_access_support.rs` wrappers call the
//! production `prepare_run_request` and `prepare_init_request` functions.

use std::{env::VarError, sync::Arc};

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mockable::MockEnv;
use mriya::{
    ssh_access::{AccessContext, EphemeralKey, SshAccessError},
    sync::SyncConfig,
};
use tempfile::TempDir;

/// Provider detail a forbidden project-key listing produces in scenarios.
pub const FORBIDDEN_DETAIL: &str =
    "the API key cannot list project SSH keys (HTTP 403: permissions_denied)";

/// Absolute path used by a missing-identity-file scenario.
pub const MISSING_IDENTITY_PATH: &str = "/nonexistent/mriya/id_ed25519";

/// Message an injected key generator reports in scenarios.
pub const KEY_GENERATION_FAILURE: &str = "simulated randomness failure";

/// Builds a temporary home directory with a readable SSH identity file.
///
/// The fixture's `~/.ssh/id_ed25519` resolves to this file when the injected
/// environment is used, so identity checks never read the developer's home.
///
/// # Errors
///
/// Returns a descriptive message when the temporary home or its identity file
/// cannot be created.
pub fn fixture_home() -> Result<(Arc<TempDir>, String), String> {
    let home = TempDir::new().map_err(|err| format!("home tempdir: {err}"))?;
    let path = camino::Utf8Path::from_path(home.path())
        .ok_or_else(|| String::from("home path is not UTF-8"))?
        .to_owned();
    let dir = Dir::open_ambient_dir(&path, ambient_authority())
        .map_err(|err| format!("open home: {err}"))?;
    dir.create_dir_all(".ssh")
        .map_err(|err| format!("create .ssh: {err}"))?;
    dir.write(".ssh/id_ed25519", "mriya test identity")
        .map_err(|err| format!("write identity: {err}"))?;
    Ok((Arc::new(home), path.into_string()))
}

/// Builds an environment whose only variable is `HOME`.
///
/// The value is owned, so the returned `MockEnv` can be moved into an
/// orchestrator that requires `'static`.
#[must_use]
pub fn access_env(home: &str) -> MockEnv {
    let raw_home = home.to_owned();
    let string_home = home.to_owned();
    let mut env = MockEnv::new();
    env.expect_raw().returning(move |key| {
        if key == "HOME" {
            Ok(raw_home.clone())
        } else {
            Err(VarError::NotPresent)
        }
    });
    env.expect_string()
        .returning(move |key| (key == "HOME").then(|| string_home.clone()));
    env
}

/// Inputs a behavioural scenario supplies to the production preparation path.
#[derive(Clone, Copy)]
pub struct ScenarioAccess<'a> {
    /// Sync configuration selecting the access route.
    pub config: &'a SyncConfig,
    /// Temporary home whose `.ssh/id_ed25519` backs the fixture identity.
    pub home: &'a str,
    /// Synchronized workspace outside which the ephemeral key is created.
    pub workspace: &'a Utf8Path,
    /// Whether the scenario injects a key-generation failure.
    pub key_generation_fails: bool,
}

/// Returns the fixed key-generation failure scenarios inject.
pub(crate) fn generate_failure(_comment: &str) -> Result<EphemeralKey, SshAccessError> {
    Err(SshAccessError::KeyGeneration {
        message: String::from(KEY_GENERATION_FAILURE),
    })
}

/// Builds the production access context for `access`, keeping the injected
/// environment alive for the call.
pub(crate) const fn access_context_for<'a>(
    access: &'a ScenarioAccess<'a>,
    env: &'a MockEnv,
) -> AccessContext<'a, MockEnv> {
    AccessContext {
        config: access.config,
        env,
        workspace: access.workspace,
    }
}
