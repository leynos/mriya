//! Shared fixtures for the expiry-sweep tests.

/// Returns a server-detail payload with a local root and a Block Storage cache.
use crate::test_support::ScriptedRunner;

/// Queues one server listing containing the expired server.
pub(super) fn queue_expired_server(runner: &ScriptedRunner, run: Option<&str>) {
    let mut tags = vec!["mriya", "ephemeral", "mriya-expires-100"];
    let run_tag;
    if let Some(run_id) = run {
        run_tag = format!("mriya-run-{run_id}");
        tags.push(run_tag.as_str());
    }
    runner.push_output(
        Some(0),
        crate::test_support::json_servers(&[("srv-expired", "fr-par-1", &tags)]),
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
