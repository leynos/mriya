//! Shared SSH access fixtures for the run and init behavioural suites.
//!
//! Both orchestrator suites need a readable identity home, an injected
//! environment, and the same fixed reason strings so refusal assertions can
//! compare the exact text without depending on the developer's home directory.

use std::{env::VarError, sync::Arc};

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mockable::MockEnv;
use mriya::{
    ssh_access::{EphemeralKey, PreparedAccess, SshAccessError, prepare_with},
    sync::SyncConfig,
};
use tempfile::TempDir;

/// Reason a forbidden project-key listing produces in scenarios.
pub const FORBIDDEN_REASON: &str = "listing project SSH keys was forbidden (HTTP 403): permissions_denied; grant \
     SSHKeysReadOnly";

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

/// Prepares `config` through the CLI's access sequence.
///
/// The order matches [`crate::cli_access::prepare_access`]: preparation first,
/// so an invalid combination is reported as the configuration conflict, then
/// the readability check for a configured identity file. A generation failure
/// is injected when `key_generation_fails` is true, so scenarios can assert
/// the exact refusal without depending on the operating system's random source.
///
/// # Errors
///
/// Returns the preparation or identity-file error the CLI would report.
pub fn prepare_cli_access(
    config: &SyncConfig,
    home: &str,
    workspace: &Utf8Path,
    key_generation_fails: bool,
) -> Result<PreparedAccess, SshAccessError> {
    let env = access_env(home);
    let prepared = prepare_with(config, |comment| {
        if key_generation_fails {
            return Err(SshAccessError::KeyGeneration {
                message: String::from(KEY_GENERATION_FAILURE),
            });
        }
        EphemeralKey::generate(comment, workspace)
    })?;
    if let Err(error) = mriya::ssh_access::check_identity_file(config, &env) {
        prepared
            .close()
            .expect("prepared access cleanup should succeed");
        return Err(error);
    }
    Ok(prepared)
}
