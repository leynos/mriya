//! Live SSH test for an unresponsive guest digest.
//!
//! A guest `sha256sum` can block on a filesystem while `sshd` continues to
//! answer keepalives, so keepalive settings alone cannot bound the digest. This
//! test starts an unprivileged loopback `sshd` with a fake `sha256sum` that
//! never returns, runs collection over a real SSH client with a short digest
//! timeout, and proves the digest is stopped at the configured bound while the
//! server remains responsive and cleanup still runs.

#![cfg(unix)]

use std::time::{Duration, Instant};

use camino::{Utf8Path, Utf8PathBuf};
use mriya::{
    collect::{CollectPath, CollectStatus, CollectionPolicy, CollectionRequest, Collector},
    sync::{StreamingCommandRunner, Syncer},
};
use tempfile::TempDir;

use super::live_digest_support::{GuestServer, ensure, rsync_available};

/// Runs collection against `server` with a short digest bound and verifies
/// the bounded failure, surviving SSH server, cleanup and transferred file.
fn assert_bounded_digest(server: &GuestServer, destination: &Utf8Path) -> Result<(), String> {
    let request = CollectionRequest::new(
        vec![CollectPath::parse("results").map_err(|error| error.to_string())?],
        destination,
    )
    .map_err(|error| error.to_string())?;
    let runner = StreamingCommandRunner::default();
    let syncer = Syncer::new(server.sync_config(), runner).map_err(|error| error.to_string())?;
    let policy = CollectionPolicy {
        max_attempts: 1,
        retry_delay: Duration::ZERO,
        digest_timeout: Duration::from_secs(2),
    };
    let started = Instant::now();
    let networking = server.networking()?;
    let collector = Collector::new(&syncer, &networking, &request).with_policy(policy);
    let guest_directory = collector.guest_directory().to_owned();
    let report = collector.run(&mockable::DefaultEnv);
    let elapsed = started.elapsed();

    let Some(path) = report.paths.first() else {
        return Err(String::from("expected one path report"));
    };
    ensure(
        path.status == CollectStatus::Unverified,
        format!("the bounded digest leaves only verification unavailable: {path:?}"),
    )?;
    ensure(
        path.last_error
            .as_deref()
            .is_some_and(|reason| reason.contains("timed out")),
        format!("the deadline must be reported: {:?}", path.last_error),
    )?;
    ensure(
        elapsed < Duration::from_secs(10),
        format!("collection must return near the short digest bound, took {elapsed:?}"),
    )?;
    ensure(
        destination.join("results/a.txt").is_file(),
        "the transfer must still run after the digest deadline",
    )?;
    let probe_key = server.guest.join("client_key");
    let alive = server.ssh(&probe_key, "echo alive")?;
    ensure(
        alive.status.success() && String::from_utf8_lossy(&alive.stdout).contains("alive"),
        format!(
            "the loopback sshd must remain responsive after the digest timeout: {}",
            String::from_utf8_lossy(&alive.stderr)
        ),
    )?;
    ensure(
        !Utf8Path::new(&guest_directory).exists(),
        format!(
            "the guest digest directory {guest_directory} must be cleaned up after the bounded digest"
        ),
    )
}

#[test]
fn an_unresponsive_digest_over_live_ssh_is_bounded_and_cleanup_still_runs() -> Result<(), String> {
    if !rsync_available() {
        return Err(String::from(
            "the live digest test needs an rsync binary on PATH; install rsync and retry",
        ));
    }
    let server = GuestServer::start()?;
    let destination_temp =
        TempDir::new().map_err(|error| format!("creating the destination: {error}"))?;
    let destination = Utf8PathBuf::from_path_buf(destination_temp.path().to_path_buf())
        .map_err(|path| format!("destination is not UTF-8: {}", path.display()))?
        .join("artefacts");
    assert_bounded_digest(&server, &destination)?;
    server.stop();
    Ok(())
}
