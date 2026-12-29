//! A create stopped before boot still returns its verified boot volume.
//!
//! Stopping after the server is created must skip user-data, cache attachment,
//! and power-on, while the returned handle still names the root volume so a
//! reporter does not render it as unknown.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use rstest::rstest;

use super::{
    backend_fixture,
    create_fixtures::{create_reply, request_with_user_data, resolved},
    http_stub::{RequestObserver, with_stub_observed},
    test_ledger,
};
use crate::{
    provisioning::render_allocation_lines,
    run_control::{RunControl, StopReason},
    scaleway::ScalewayBackend,
};

/// Observes the create POST and records a stop while the response is in flight.
fn stop_on_create_request(control: &RunControl) -> RequestObserver {
    let control = control.clone();
    Arc::new(move |request| {
        if request.contains("POST ") && request.contains("/servers") {
            let _recorded = control.request_stop(StopReason::Interrupted);
        }
    })
}

/// Scenario: a stop is recorded while the create response is in flight.
///
/// Invariant: the create returns the handle with its verified boot volume, no
/// user-data upload, cache attach, or power-on request is sent, and the
/// reporter renders the real root rather than `unknown`.
#[rstest]
#[tokio::test]
async fn a_create_stopped_before_boot_returns_its_boot_volume(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let control = RunControl::new();
    let observer = stop_on_create_request(&control);
    let ledger = test_ledger();
    let replies = vec![create_reply("stopped")?];
    let backend = backend_fixture.with_run_control(control.clone());

    let (result, requests) = with_stub_observed(backend, replies, observer, async |stubbed| {
        stubbed
            .create_with_resolved_image(&request_with_user_data(), &resolved(), &ledger)
            .await
    })
    .await?;

    let handle = result?;
    let boot = handle
        .boot_volume
        .as_ref()
        .context("a stopped create must still return its boot volume")?;
    ensure!(
        boot.root.id == "vol-root",
        "unexpected root id: {}",
        boot.root.id
    );
    ensure!(
        control.stop_reason() == Some(StopReason::Interrupted),
        "the stop must be recorded"
    );
    ensure!(
        control
            .known_resources()
            .iter()
            .any(|resource| resource.kind == "instance" && resource.id == "srv-1"),
        "the stopped server must be recorded for forced-exit diagnostics"
    );
    ensure!(
        requests.len() == 1,
        "only the create POST may run: {requests:?}"
    );
    ensure!(
        requests.iter().all(|request| {
            !request.contains("user_data")
                && !request.contains("/action")
                && !request.contains("PATCH ")
        }),
        "no user-data, attach, or power-on request may follow a stop: {requests:?}"
    );
    let rendered = render_allocation_lines(&handle, None);
    ensure!(
        rendered.contains("boot volume: vol-root"),
        "the reporter must not render the boot volume as unknown: {rendered}"
    );
    ensure!(
        !rendered.contains("unknown"),
        "the reporter must not render the boot volume as unknown: {rendered}"
    );
    Ok(())
}
