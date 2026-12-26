//! Cleanup preserves a volume configuration names, and keeps a volume whose
//! guard or cache lookup fails.
//!
//! Each case scripts the loopback provider and an injected protection port, so
//! the two protective branches are driven without a real configuration file.
//! Every case asserts the captured requests: "no DELETE" is measured on the
//! provider boundary rather than inferred from the outcome.

use std::sync::Arc;

use anyhow::Result;
use rstest::rstest;

use super::{
    backend_fixture,
    cleanup_flow::{CACHE_VOLUME, ledger_with},
    fixtures::FailingSink,
    http_stub::{Reply, StubApi},
};
use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    config_store::{
        ConfigStore,
        ConfigStoreError,
        VolumeConfigLock,
        test_support::store_selecting,
    },
    ownership::{AllocationScope, Disposition, ResourceKind, ResourceLedger, ResourceRef},
    scaleway::{ScalewayBackend, cleanup::cleanup_ledger_with, cleanup_volumes::VolumeProtection},
};

/// A detached Instances API volume the provider still reports.
const DETACHED_VOLUME: &str =
    r#"{"volume":{"id":"vol-cache","volume_type":"l_ssd","zone":"zone"}}"#;

/// A protection whose reported cache value is scripted by the test.
struct ScriptedProtection {
    /// Store whose discovered file the guard locks, as production does.
    store: ConfigStore,
    /// Cache volume the protection reports, or the reason it cannot.
    configured: Result<Option<String>, String>,
}

impl ScriptedProtection {
    /// Builds a protection whose guard locks the discovered file under `root`.
    ///
    /// The selected file is written first: discovery refuses a selector that
    /// names a file it cannot find, which is how the production store behaves
    /// when `MRIYA_CONFIG_PATH` points at a missing file. The guard then locks
    /// this file exactly as a real run would.
    fn new(root: &camino::Utf8Path, configured: Result<Option<String>, String>) -> Self {
        let name = "mriya.toml";
        let dir = cap_std::fs_utf8::Dir::open_ambient_dir(root, cap_std::ambient_authority())
            .expect("the fixture directory must open");
        dir.write(name, "# fixture configuration\n")
            .expect("the fixture configuration must be written");
        Self {
            store: store_selecting(root, name),
            configured,
        }
    }
}

impl VolumeProtection for ScriptedProtection {
    fn lock(&self) -> Result<VolumeConfigLock, ConfigStoreError> { self.store.lock_volume_config() }

    fn effective_volume_id(&self) -> Result<Option<String>, String> { self.configured.clone() }
}

/// Runs cleanup against the stub with `protection`, returning the outcome and
/// every captured request.
async fn protected_cleanup(
    mut backend: ScalewayBackend,
    ledger: &ResourceLedger,
    replies: Vec<Reply>,
    protection: &ScriptedProtection,
) -> Result<(Result<CleanupReport, CleanupFailure>, Vec<String>)> {
    let stub = StubApi::start(replies).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    let result = cleanup_ledger_with(&backend, ledger, protection).await;
    Ok((result, stub.finish().await?))
}

/// Returns whether any captured request deletes `volume_id`.
fn deletes_volume(requests: &[String], volume_id: &str) -> bool {
    requests
        .iter()
        .any(|request| request.starts_with("DELETE ") && request.contains(volume_id))
}

/// A detached owned volume, which is the only entry these cases need.
fn owned_cache_ledger() -> ResourceLedger {
    ledger_with(&[(
        ResourceRef::instance_volume("vol-cache", "zone"),
        Disposition::Owned,
    )])
}

/// A configured, owned, detached volume is promoted to retained and kept.
#[rstest]
#[tokio::test]
async fn a_configured_owned_volume_is_preserved_without_a_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let temp = tempfile::TempDir::new()?;
    let root = camino::Utf8Path::from_path(temp.path())
        .ok_or_else(|| anyhow::anyhow!("the temporary path must be UTF-8"))?;
    let protection = ScriptedProtection::new(root, Ok(Some(String::from("vol-cache"))));
    let ledger = owned_cache_ledger();
    // The presence read finds the volume detached; the preserved check then
    // reads it again and must find it present and detached.
    let replies = vec![
        Reply::new(200, DETACHED_VOLUME),
        Reply::new(200, CACHE_VOLUME),
    ];

    let (result, requests) =
        protected_cleanup(backend_fixture, &ledger, replies, &protection).await?;
    let report = result.expect("a configured volume is preserved, not residual");

    assert!(
        !deletes_volume(&requests, "vol-cache"),
        "a configured volume must never receive a DELETE: {requests:?}"
    );
    assert_eq!(
        report.preserved,
        vec![ResourceRef::instance_volume("vol-cache", "zone")],
        "the kept volume must be reported as preserved"
    );
    assert!(report.removed.is_empty(), "{:?}", report.removed);
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "cleanup must promote the volume it protects"
    );
    Ok(())
}

/// A promotion that cannot be persisted reports the retained volume as
/// residual, without a delete.
#[rstest]
#[tokio::test]
async fn a_failed_promotion_records_a_residual_without_a_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let temp = tempfile::TempDir::new()?;
    let root = camino::Utf8Path::from_path(temp.path())
        .ok_or_else(|| anyhow::anyhow!("the temporary path must be UTF-8"))?;
    let protection = ScriptedProtection::new(root, Ok(Some(String::from("vol-cache"))));
    let ledger =
        ResourceLedger::with_sink(AllocationScope::new("zone", "proj"), Arc::new(FailingSink));
    ledger.record_tolerant(
        ResourceRef::instance_volume("vol-cache", "zone"),
        Disposition::Owned,
    );
    let replies = vec![
        Reply::new(200, DETACHED_VOLUME),
        Reply::new(200, CACHE_VOLUME),
    ];

    let (result, requests) =
        protected_cleanup(backend_fixture, &ledger, replies, &protection).await?;
    let failure = result.expect_err("an unrecorded promotion must be reported");

    assert!(
        !deletes_volume(&requests, "vol-cache"),
        "a volume whose promotion failed must never receive a DELETE: {requests:?}"
    );
    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.resource.id() == "vol-cache"
                && residual
                    .cause
                    .contains("retained volume could not be recorded")),
        "{failure:?}"
    );
    assert_eq!(
        ledger
            .find(ResourceKind::InstanceVolume, "vol-cache")
            .map(|entry| entry.disposition),
        Some(Disposition::Retained),
        "memory still preserves the volume even though the journal write failed"
    );
    Ok(())
}

/// A guard that cannot be taken reports the volume as residual, without a
/// delete.
#[rstest]
#[tokio::test]
async fn a_lock_failure_records_a_residual_without_a_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let temp = tempfile::TempDir::new()?;
    let root = camino::Utf8Path::from_path(temp.path())
        .ok_or_else(|| anyhow::anyhow!("the temporary path must be UTF-8"))?;
    // A directory where the lock file belongs makes its open fail, which is
    // how a real lock acquisition fails on an unusable configuration path.
    cap_std::fs_utf8::Dir::open_ambient_dir(root, cap_std::ambient_authority())?
        .create_dir(".mriya.toml.lock")?;
    let protection = ScriptedProtection::new(root, Ok(Some(String::from("vol-cache"))));
    let ledger = owned_cache_ledger();
    // Only the presence read is scripted: a delete would consume a reply the
    // stub does not have, and `finish` would then report the skipped call.
    let replies = vec![Reply::new(200, DETACHED_VOLUME)];

    let (result, requests) =
        protected_cleanup(backend_fixture, &ledger, replies, &protection).await?;
    let failure = result.expect_err("an unprotected deletion must be reported");

    assert!(
        !deletes_volume(&requests, "vol-cache"),
        "a volume whose guard failed must never receive a DELETE: {requests:?}"
    );
    assert!(
        failure
            .residual
            .iter()
            .any(|residual| residual.resource.id() == "vol-cache"
                && residual.cause.contains("configuration lock unavailable")),
        "{failure:?}"
    );
    Ok(())
}

/// A cache lookup that fails reports the volume as residual, without a delete.
#[rstest]
#[tokio::test]
async fn a_failed_cache_lookup_records_a_residual_without_a_delete(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let temp = tempfile::TempDir::new()?;
    let root = camino::Utf8Path::from_path(temp.path())
        .ok_or_else(|| anyhow::anyhow!("the temporary path must be UTF-8"))?;
    let protection =
        ScriptedProtection::new(root, Err(String::from("the override is not valid UTF-8")));
    let ledger = owned_cache_ledger();
    let replies = vec![Reply::new(200, DETACHED_VOLUME)];

    let (result, requests) =
        protected_cleanup(backend_fixture, &ledger, replies, &protection).await?;
    let failure = result.expect_err("an unchecked volume must be reported");

    assert!(
        !deletes_volume(&requests, "vol-cache"),
        "a volume whose cache check failed must never receive a DELETE: {requests:?}"
    );
    assert!(
        failure.residual.iter().any(|residual| {
            residual.resource.id() == "vol-cache" && residual.cause.contains("could not be checked")
        }),
        "{failure:?}"
    );
    Ok(())
}
