//! Shared scenario fixture for collection integration tests.
//!
//! Builds a collection request, filesystem runner and syncer over a fresh
//! temporary destination so tests can write guest files and run the collector
//! against real bytes.

use std::{
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use camino::Utf8PathBuf;
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::{
    InstanceNetworking,
    collect::{CollectPath, CollectionPolicy, CollectionReport, CollectionRequest, Collector},
    sync::{SyncConfig, Syncer},
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

use super::double::FsRunner;

/// The sync configuration every collection scenario shares.
///
/// # Returns
/// A configuration with no identity file whose tools are named on `PATH`, so
/// the scenario is independent of the caller's `HOME`.
#[must_use]
pub fn sync_config() -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    }
}

/// Loopback networking shared by every collection scenario.
///
/// # Returns
/// Networking pointing at `127.0.0.1` on port 22.
#[must_use]
pub fn networking() -> InstanceNetworking {
    InstanceNetworking {
        public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ssh_port: 22,
    }
}

/// A complete scenario fixture.
pub struct Scenario {
    /// The validated request and prepared destination.
    pub request: CollectionRequest,
    /// Filesystem double standing in for the guest workspace.
    pub runner: FsRunner,
    /// Configured syncer used by the collector.
    syncer: Syncer<FsRunner>,
    /// Loopback networking used by the collector.
    networking: InstanceNetworking,
    /// Prepared local destination directory.
    destination: Utf8PathBuf,
    /// Retained for the test's lifetime.
    _temp: TempDir,
}

/// Builds a scenario whose destination sits inside a fresh temporary dir.
///
/// # Parameters
/// - `paths`: declared collection paths to validate.
///
/// # Returns
/// A scenario whose destination is `<temp>/artefacts`.
///
/// # Errors
///
/// Returns an error when a path is invalid, the destination cannot be
/// prepared, or the double cannot be created.
pub fn scenario(paths: &[&str]) -> Result<Scenario> { scenario_with_leaf(paths, "artefacts") }

/// Builds a scenario whose destination leaf name is `leaf`.
///
/// # Parameters
/// - `paths`: declared collection paths to validate.
/// - `leaf`: the final destination directory name below the temporary root.
///
/// # Returns
/// A scenario ready to run collection.
///
/// # Errors
///
/// Returns an error when a path is invalid, the destination cannot be
/// prepared, or the double cannot be created.
pub fn scenario_with_leaf(paths: &[&str], leaf: &str) -> Result<Scenario> {
    scenario_configured(paths, leaf, "/remote")
}

/// Builds a scenario whose configured remote workspace is `remote_path`.
///
/// # Parameters
/// - `paths`: declared collection paths to validate.
/// - `remote_path`: the remote workspace path configured on the syncer.
///
/// # Returns
/// A scenario ready to run collection against a workspace named
/// `remote_path`.
///
/// # Errors
///
/// Returns an error when a path is invalid, the destination cannot be
/// prepared, or the double cannot be created.
pub fn scenario_in_workspace(paths: &[&str], remote_path: &str) -> Result<Scenario> {
    scenario_configured(paths, "artefacts", remote_path)
}

/// Builds a scenario with explicit destination leaf and remote workspace.
fn scenario_configured(paths: &[&str], leaf: &str, remote_path: &str) -> Result<Scenario> {
    let temp = TempDir::new().context("temp dir")?;
    let destination = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| anyhow!("non-UTF-8 path: {}", path.display()))?
        .join(leaf);
    let parsed = paths
        .iter()
        .map(|raw| CollectPath::parse(raw).map_err(|error| anyhow!("{error}")))
        .collect::<Result<Vec<_>>>()?;
    let request =
        CollectionRequest::new(parsed, &destination).map_err(|error| anyhow!("{error}"))?;
    let runner = FsRunner::new(remote_path).map_err(|error| anyhow!("{error}"))?;
    let config = SyncConfig {
        remote_path: remote_path.to_owned(),
        ..sync_config()
    };
    let syncer = Syncer::new(config, runner.clone()).map_err(|error| anyhow!("{error}"))?;
    Ok(Scenario {
        request,
        runner,
        syncer,
        networking: networking(),
        destination,
        _temp: temp,
    })
}

impl Scenario {
    /// Runs the collector with a zero-delay policy of `attempts`.
    ///
    /// # Parameters
    /// - `attempts`: the attempt budget for digests and transfers.
    ///
    /// # Returns
    /// The collection report for every declared path.
    #[must_use]
    pub fn collect(&self, attempts: u32) -> CollectionReport {
        self.collect_with_policy(CollectionPolicy {
            max_attempts: attempts,
            retry_delay: Duration::ZERO,
            digest_timeout: mriya::collect::DEFAULT_COLLECTION_DIGEST_TIMEOUT,
        })
    }

    /// Runs the collector with an explicit policy.
    ///
    /// # Parameters
    /// - `policy`: the attempt budget, retry delay and digest deadline.
    ///
    /// # Returns
    /// The collection report for every declared path.
    #[must_use]
    pub fn collect_with_policy(&self, policy: CollectionPolicy) -> CollectionReport {
        Collector::new(&self.syncer, &self.networking, &self.request)
            .with_policy(policy)
            .run(&mockable::DefaultEnv)
    }

    /// Reads a file below the destination.
    ///
    /// # Parameters
    /// - `relative`: the file path relative to the destination root.
    ///
    /// # Returns
    /// The bytes read from the file.
    ///
    /// # Errors
    ///
    /// Returns an error when the destination cannot be opened or the file
    /// cannot be read.
    pub fn read_destination(&self, relative: &str) -> Result<Vec<u8>> {
        let dir = Dir::open_ambient_dir(&self.destination, ambient_authority())
            .context("destination opens")?;
        dir.read(relative).context("file reads")
    }
}

/// Returns the lowercase hex SHA-256 of `bytes`.
///
/// # Parameters
/// - `bytes`: the bytes to hash.
///
/// # Returns
/// The lowercase hexadecimal SHA-256 digest.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }
