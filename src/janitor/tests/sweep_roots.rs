//! Sweep tests for the retained volume's protection as a tagged server root.
//!
//! A tagged server's root volume carries no tag of its own and is recorded
//! from the server listing. When that root is the retained cache volume the
//! sweep must never delete or verify it, while every other recorded root is
//! still removed.

use rstest::rstest;

use crate::{
    janitor::{DEFAULT_SCW_BIN, Janitor, JanitorConfig, SweepSummary},
    test_support::{ScriptedRunner, json_servers, json_volumes},
};

/// Two tagged servers whose roots include the retained cache volume.
const SERVERS_WITH_CACHE_ROOT: &str = concat!(
    r#"{"servers":["#,
    r#"{"id":"srv-a","zone":"fr-par-1","tags":["mriya-test-run-run-1"],"#,
    r#""volumes":{"0":{"id":"vol-cache","zone":"fr-par-1","volume_type":"l_ssd"}}},"#,
    r#"{"id":"srv-b","zone":"fr-par-1","tags":["mriya-test-run-run-1"],"#,
    r#""volumes":{"0":{"id":"vol-root","zone":"fr-par-1","volume_type":"l_ssd"}}}"#,
    r#"],"total_count":2}"#,
);

/// The Instances API inventory before deletion: both roots are reported.
const BOTH_ROOTS_PRESENT: &str = concat!(
    r#"{"volumes":["#,
    r#"{"id":"vol-cache","zone":"fr-par-1","volume_type":"l_ssd"},"#,
    r#"{"id":"vol-root","zone":"fr-par-1","volume_type":"l_ssd"}"#,
    r#"]}"#,
);

/// The Instances API inventory after deletion: the retained root survives.
const CACHE_ROOT_PRESENT: &str =
    r#"{"volumes":[{"id":"vol-cache","zone":"fr-par-1","volume_type":"l_ssd"}]}"#;

/// A tagged server's root may be the configured retained cache volume. That
/// root must be filtered from deletion and verification while the other
/// roots are still removed.
#[rstest]
fn a_sweep_never_deletes_the_tagged_root_that_is_the_retained_volume() {
    let cfg = JanitorConfig::new("project", "run-1", DEFAULT_SCW_BIN)
        .expect("config")
        .with_excluded_volume("vol-cache");
    let runner = ScriptedRunner::new();

    // list servers (pre)
    runner.push_output(Some(0), SERVERS_WITH_CACHE_ROOT, "");
    // delete server srv-a, then srv-b
    runner.push_success();
    runner.push_success();
    // delete_recorded_roots: both roots are visible, but only vol-root is
    // attempted; the retained root is filtered out before this point.
    runner.push_output(Some(0), BOTH_ROOTS_PRESENT, "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    runner.push_success();
    // remaining_roots: only vol-root is verified, so the surviving retained
    // root is not reported as unclean.
    runner.push_output(Some(0), CACHE_ROOT_PRESENT, "");
    runner.push_output(Some(0), json_volumes(&[]), "");
    // tagged volumes (pre): the retained volume is tagged too, and filtered.
    runner.push_output(
        Some(0),
        json_volumes(&[("vol-cache", "fr-par-1", &["mriya-test-run-run-1"])]),
        "",
    );
    // list servers (post), list volumes (post)
    runner.push_output(Some(0), json_servers(&[]), "");
    runner.push_output(Some(0), json_volumes(&[]), "");

    let janitor = Janitor::new(cfg, runner.clone());
    let summary = janitor.sweep().expect("the sweep is clean");

    assert_eq!(
        summary,
        SweepSummary {
            deleted_servers: 2,
            deleted_volumes: 0,
            ..SweepSummary::default()
        }
    );
    let invocations = runner.invocations();
    let deleted = invocations
        .iter()
        .filter(|call| {
            call.args
                .iter()
                .any(|arg| arg.to_string_lossy() == "delete")
        })
        .flat_map(|call| call.args.iter())
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    assert!(
        deleted.iter().any(|arg| arg == "vol-root"),
        "the other root must still be deleted: {deleted:?}"
    );
    assert!(
        !deleted.iter().any(|arg| arg == "vol-cache"),
        "the retained root must never be deleted: {deleted:?}"
    );
}
