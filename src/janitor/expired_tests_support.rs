//! Shared fixtures for the expiry-sweep tests.

use crate::{
    provenance::{Clock, ClockError},
    test_support::ScriptedRunner,
};

/// A clock fixed at the expiry second the tests compare against.
pub(super) struct FixedClock;

impl Clock for FixedClock {
    fn now_rfc3339(&self) -> String { String::from("1970-01-01T00:16:40Z") }

    fn now_unix_seconds(&self) -> Result<u64, ClockError> { Ok(1_000) }
}

/// The shared fixed clock for expiry-sweep tests.
pub(super) static FIXED_CLOCK: FixedClock = FixedClock;

/// Queues one server listing containing the expired server.
pub(super) fn queue_expired_server(runner: &ScriptedRunner, run: Option<&str>) {
    queue_expired_server_in_state(runner, run, None);
}

/// Queues one expired server listing carrying a lifecycle `state`.
pub(super) fn queue_expired_server_in_state(
    runner: &ScriptedRunner,
    run: Option<&str>,
    state: Option<&str>,
) {
    let mut tags = vec![
        String::from("mriya"),
        String::from("ephemeral"),
        String::from("mriya-expires-100"),
    ];
    if let Some(run_id) = run {
        tags.push(format!("mriya-run-{run_id}"));
    }
    let tag_refs = tags.iter().map(String::as_str).collect::<Vec<_>>();
    runner.push_output(
        Some(0),
        crate::test_support::json_servers_with_state(&[(
            "srv-expired",
            "fr-par-1",
            &tag_refs,
            state,
        )]),
        "",
    );
}

/// Queues an empty server listing.
pub(super) fn queue_empty_servers(runner: &ScriptedRunner) {
    runner.push_output(Some(0), crate::test_support::json_servers(&[]), "");
}

/// Queues `count` successful commands.
pub(super) fn queue_successes(runner: &ScriptedRunner, count: usize) {
    for _ in 0..count {
        runner.push_success();
    }
}

/// Queues the server-detail response.
pub(super) fn queue_detail(runner: &ScriptedRunner) {
    runner.push_output(Some(0), expired_server_detail(), "");
}

/// Queues one volume listing.
pub(super) fn queue_volumes(runner: &ScriptedRunner, volumes: &[(&str, &str, &[&str])]) {
    runner.push_output(Some(0), crate::test_support::json_volumes(volumes), "");
}

/// Queues both empty volume listings.
pub(super) fn queue_no_volumes(runner: &ScriptedRunner) {
    queue_volumes(runner, &[]);
    queue_volumes(runner, &[]);
}

/// Queues the sweep that records `volume_id` as a residual root.
///
/// The sweep stops and detaches the server, tags and deletes it, then deletes
/// the recorded root and re-lists to check residuals. `run` adds the owning
/// run tag to the expired server; `survivors` is the local volume listing the
/// recheck sees, so an empty slice models a clean sweep and one entry models
/// a root that survived its delete.
pub(super) fn queue_residual_root_sweep(
    runner: &ScriptedRunner,
    run: Option<&str>,
    volume_id: &str,
    survivors: &[(&str, &str, &[&str])],
) {
    queue_expired_server(runner, run);
    queue_detail(runner);
    queue_successes(runner, 2);
    // Tag the root before the server delete.
    queue_successes(runner, 2);
    queue_empty_servers(runner);
    queue_volumes(runner, &[(volume_id, "fr-par-1", &[])]);
    queue_volumes(runner, &[]);
    queue_successes(runner, 1);
    queue_volumes(runner, survivors);
    queue_volumes(runner, &[]);
}

pub(super) fn expired_server_detail() -> String {
    // The CLI returns the server without the API envelope, with volumes as a
    // list rather than a keyed map.
    String::from(concat!(
        r#"{"id":"srv-expired","Volumes":["#,
        r#"{"id":"vol-root","boot":true,"volume_type":"l_ssd"},"#,
        r#"{"id":"vol-cache","boot":false,"volume_type":"sbs_volume"}]}"#
    ))
}
