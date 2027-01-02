//! Production tagging edge cases for unproven addresses and repeated passes.
//!
//! These tests assert that malformed or unproven dynamic addresses are never
//! tagged and that a repeated tagging pass leaves the shared cache untouched.

use anyhow::{Context, Result};
use rstest::rstest;

use super::{
    super::create_models::CreatedPublicIp,
    create_flow::{REQUEST_ZONE, request, request_ledger},
    fake_api::FakeApi,
    production_tagging::{
        identity,
        production_backend,
        reported_ip,
        seed_cache,
        server_with_addresses,
    },
};
use crate::{backend::Backend, ownership::StorageFamily};

/// Scenario: an imperfect create response reports a dynamic address with no
/// proven identifier.
///
/// Invariant: only addresses with a usable identifier and `dynamic = true`
/// are tagged, and none is recorded as known when it cannot be addressed.
#[rstest]
#[tokio::test]
async fn malformed_or_unproven_addresses_are_not_tagged() -> Result<()> {
    let api = FakeApi::start().await?;
    let identity = identity()?;
    let backend = production_backend(&api, &identity);
    let server = server_with_addresses(vec![
        CreatedPublicIp {
            id: None,
            address: Some(String::from("192.0.2.12")),
            dynamic: Some(true),
        },
        reported_ip("ip-unproven", None),
    ]);

    backend.tag_owned_public_ips(REQUEST_ZONE, &server).await?;

    assert!(
        api.lock().tag_updates.is_empty(),
        "no PATCH may target unproven addresses"
    );
    Ok(())
}

/// Scenario: a production create's root and dynamic address are tagged while
/// the server is still stopped.
///
/// Invariant: both `tag_created_resources` calls run and the cache volume
/// remains untouched after a repeated tagging pass.
#[rstest]
#[tokio::test]
async fn repeated_tagging_does_not_touch_the_cache() -> Result<()> {
    let api = FakeApi::start().await?;
    let identity = identity()?;
    seed_cache(&api, "vol-cache", vec![String::from("shared-cache")]);
    let backend = production_backend(&api, &identity);
    let ledger = request_ledger();
    let mut request = request();
    request.volume_id = Some(String::from("vol-cache"));

    let handle = backend.create(&request, &ledger).await?;
    let root_id = handle
        .boot_volume
        .as_ref()
        .context("the handle should carry the verified root")?
        .root
        .id
        .clone();
    let ip_id = {
        let state = api.lock();
        let server = state
            .servers
            .get(&handle.id)
            .context("the created server must remain")?;
        server
            .ips
            .first()
            .map(|ip| ip.id.clone())
            .context("the create must allocate a dynamic address")?
    };
    backend
        .tag_created_resources(
            REQUEST_ZONE,
            &server_with_addresses(vec![reported_ip(&ip_id, Some(true))]),
            Some(&(root_id.clone(), StorageFamily::Block)),
        )
        .await?;

    let state = api.lock();
    assert_eq!(
        state
            .block_volumes
            .get(&root_id)
            .map(|volume| volume.tags.clone()),
        Some(identity.tags()),
        "the repeated pass must leave the root tags intact"
    );
    assert_eq!(
        state.ips.get(&ip_id).map(|ip| ip.tags.clone()),
        Some(identity.tags()),
        "the repeated pass must leave the dynamic address tags intact"
    );
    let cache = state
        .block_volumes
        .get("vol-cache")
        .context("the shared cache must remain")?;
    assert_eq!(
        cache.tags,
        vec![String::from("shared-cache")],
        "the repeated pass must not tag the shared cache"
    );
    assert!(
        state
            .tag_updates
            .iter()
            .all(|update| !update.path.ends_with("/volumes/vol-cache")),
        "the cache must never receive a production PATCH: {:?}",
        state.tag_updates
    );
    Ok(())
}
