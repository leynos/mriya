//! Shared fixtures for the expiry-sweep tests.

/// Returns a server-detail payload with a local root and a Block Storage cache.
use crate::test_support::ScriptedRunner;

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

pub(super) fn expired_server_detail() -> String {
    // The CLI returns the server without the API envelope, with volumes as a
    // list rather than a keyed map.
    String::from(concat!(
        r#"{"id":"srv-expired","Volumes":["#,
        r#"{"id":"vol-root","boot":true,"volume_type":"l_ssd"},"#,
        r#"{"id":"vol-cache","boot":false,"volume_type":"sbs_volume"}]}"#
    ))
}
