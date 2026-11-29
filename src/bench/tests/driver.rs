//! Tests for the driver helpers that turn repository facts into record fields.
//!
//! These run without a provider: they check that a credential cannot be written
//! into a record through the remote URL, that the tree size is read from the
//! listing rather than guessed, and that a command vector is escaped so the
//! remote shell sees the words the record pins.

use std::time::Duration;

use rstest::rstest;

use super::{
    super::{
        campaign::{
            CampaignId,
            CommandVector,
            RecordScope,
            RemoteUrl,
            StatusText,
            VersionBanner,
            WorkloadId,
            banner_parts,
            bounded_command,
            elapsed_nanos,
            intended_workers,
            outcome_of,
            phase_records,
            redact_remote,
            run_identifier,
            shell_escape,
            status_signature,
            toolchain_pin,
            tree_size,
            workload_command,
        },
        observe::RecordedObservation,
        record::{PhaseKind, PhaseStatus, RecordKind, RunOutcome, SCHEMA_VERSION},
    },
    campaign_doubles::plan,
    support::probe_report,
};
use crate::sync::RemoteCommandOutput;

#[rstest]
#[case(
    "https://oauth2:ghp_secret@github.com/leynos/mriya.git",
    "https://github.com/leynos/mriya.git"
)]
#[case(
    "https://user:pa@ss@github.com/leynos/mriya.git",
    "https://github.com/leynos/mriya.git"
)]
#[case(
    "ssh://git@github.com/leynos/mriya.git",
    "ssh://git@github.com/leynos/mriya.git"
)]
#[case("git@github.com:leynos/mriya.git", "git@github.com:leynos/mriya.git")]
fn a_remote_url_is_redacted_only_where_it_holds_credentials(
    #[case] remote: &str,
    #[case] expected: &str,
) {
    assert_eq!(redact_remote(&RemoteUrl(remote)), expected);
}

#[test]
fn a_tree_listing_gives_the_file_count_and_total_size() {
    let listing = concat!(
        "100644 blob aaaa 12\tREADME.md\n",
        "100644 blob bbbb 4096\tsrc/lib.rs\n",
        "040000 tree cccc -\tsrc\n",
    );
    let (count, bytes) = tree_size(listing);
    assert_eq!(count, 3);
    assert_eq!(bytes, 12 + 4096);
}

#[rstest]
#[case(vec!["sh", "-c", "echo 'hello world'"], "sh -c 'echo '\\''hello world'\\'''")]
#[case(vec!["cargo", "build", "a b"], "cargo build 'a b'")]
#[case(vec!["echo", ""], "echo ''")]
#[case(vec!["sh", "-c", "a; rm -rf /#"], "sh -c 'a; rm -rf /#'")]
fn a_command_vector_is_escaped_argument_by_argument(
    #[case] command: Vec<&str>,
    #[case] expected: &str,
) {
    let owned: Vec<String> = command.into_iter().map(str::to_owned).collect();
    assert_eq!(shell_escape(&CommandVector(&owned)), expected);
}

#[rstest]
#[case(
    "cold-build",
    "if [ -n \"$CARGO_TARGET_DIR\" ]; then rm -rf \"$CARGO_TARGET_DIR\"; \
     else rm -rf target; fi && cargo build --workspace --all-targets --all-features"
)]
#[case(
    "warm-incremental",
    "if grep -q 'mriya-benchmark-warm-edit-A' src/lib.rs; then \
     sed -i 's/mriya-benchmark-warm-edit-A/mriya-benchmark-warm-edit-B/' src/lib.rs; \
     else printf '\n// mriya-benchmark-warm-edit-A\n' >> src/lib.rs; fi && \
     cargo build --workspace --all-targets --all-features"
)]
#[case(
    "link-heavy",
    "touch src/lib.rs && cargo test --workspace --all-features --no-run"
)]
#[case(
    "test-execution",
    "cargo nextest run --workspace --all-targets --all-features --test-threads=8 && \
     cargo test --doc --workspace --all-features"
)]
fn every_workload_is_one_pinned_shell_command(
    #[case] workload_id: &str,
    #[case] expected_script: &str,
) {
    let command =
        workload_command(&WorkloadId(workload_id)).expect("the protocol defines this workload");
    let [program, flag, script] = command.as_slice() else {
        panic!("expected three arguments, got {}", command.len());
    };
    assert_eq!(program, "sh");
    assert_eq!(flag, "-c");
    assert_eq!(
        script,
        &format!("export CARGO_BUILD_JOBS=8; {expected_script}")
    );
}

#[test]
fn an_unknown_workload_is_refused_by_name() {
    let error = workload_command(&WorkloadId("compile-everything"))
        .expect_err("the workload is not defined");
    assert!(error.contains("unknown workload"), "{error}");
    assert!(error.contains("compile-everything"), "{error}");
}

#[rstest]
#[case(Some(0), RunOutcome::Completed { exit_code: 0, correctness_passed: true })]
#[case(
    Some(7),
    RunOutcome::Failed {
        exit_code: 7,
        summary: String::from("the workload exited non-zero"),
    }
)]
#[case(
    None,
    RunOutcome::Aborted {
        phase: PhaseKind::RemoteExecution,
        summary: String::from("the workload terminated without an exit status"),
    }
)]
fn an_exit_status_maps_to_the_recorded_outcome(
    #[case] exit_code: Option<i32>,
    #[case] expected: RunOutcome,
) {
    let output = RemoteCommandOutput {
        exit_code,
        stdout: String::new(),
        stderr: String::new(),
    };
    assert_eq!(outcome_of(&output), expected);
}

#[test]
fn toolchain_banners_split_into_name_and_version() {
    assert_eq!(
        banner_parts(&VersionBanner("rustc 1.93.0-nightly (abc)")),
        (String::from("rustc"), String::from("1.93.0-nightly (abc)"))
    );
    assert_eq!(
        banner_parts(&VersionBanner("rustc")),
        (String::from("unknown"), String::from("rustc"))
    );
    assert_eq!(
        banner_parts(&VersionBanner(" rustc 1.93 ")),
        (String::from("unknown"), String::from("rustc 1.93"))
    );
}

#[test]
fn the_toolchain_pin_reads_both_banners() {
    let pin = toolchain_pin(&probe_report());
    assert_eq!(
        (
            pin.compiler.as_str(),
            pin.compiler_version.as_str(),
            pin.package_manager.as_str(),
            pin.package_manager_version.as_str(),
        ),
        (
            "rustc",
            "1.93.0-nightly (abc 2026-11-01)",
            "cargo",
            "1.93.0-nightly (abc 2026-11-01)",
        )
    );
}

#[test]
fn the_intended_worker_count_is_the_protocol_value() {
    assert_eq!(intended_workers(), 8);
}

#[test]
fn the_status_signature_changes_with_the_status_text() {
    let clean = status_signature(&StatusText(""));
    let modified = status_signature(&StatusText(" M src/lib.rs\n"));
    assert!(clean.starts_with("status-fnv64:"));
    assert_eq!(clean, status_signature(&StatusText("")));
    assert_ne!(clean, modified);
}

#[test]
fn elapsed_time_converts_to_nanoseconds() {
    assert_eq!(elapsed_nanos(Duration::from_secs(2)), 2_000_000_000);
    assert_eq!(elapsed_nanos(Duration::ZERO), 0);
}

#[test]
fn a_run_identifier_names_every_attempt_distinguisher() {
    let attempt_plan = plan(1);
    let attempt = attempt_plan.attempts.first().expect("one attempt");
    let identifier = run_identifier(&CampaignId("campaign"), attempt);
    assert_eq!(identifier, "campaign/scaleway/DEV1-S/cold-build-0/1");
}

#[rstest]
#[case(60_000_000_000, "60")]
#[case(500_000_000, "1")]
#[case(0, "1")]
fn the_guest_guard_uses_the_declared_lifetime(#[case] nanos: u64, #[case] seconds: &str) {
    let workload = vec![String::from("sh"), String::from("-c"), String::from("true")];
    let command = bounded_command(&CommandVector(&workload), nanos);
    assert_eq!(
        command,
        vec![
            String::from("timeout"),
            String::from("--signal=TERM"),
            String::from("--kill-after=30"),
            String::from(seconds),
            String::from("sh"),
            String::from("-c"),
            String::from("true"),
        ]
    );
}

#[test]
fn phase_observations_become_numbered_records() {
    let attempt_plan = plan(1);
    let attempt = attempt_plan.attempts.first().expect("one attempt");
    let observations = phase_observations();
    let records = phase_records(
        RecordScope {
            campaign_id: "campaign",
            run_id: "run-1",
        },
        attempt,
        &observations,
    );
    let [first, second, third, fourth, fifth] = records.as_slice() else {
        panic!("expected five records, got {}", records.len());
    };
    assert_eq!(
        (
            first.schema,
            first.kind,
            first.phase,
            first.segment,
            first.status,
        ),
        (
            SCHEMA_VERSION,
            RecordKind::Phase,
            PhaseKind::Sync,
            1,
            PhaseStatus::Ok
        )
    );
    assert_eq!(
        (
            (second.segment, second.status),
            (third.phase, third.status),
            (
                fourth.phase,
                fourth.segment,
                fourth.run_id.as_str(),
                fourth.campaign_id.as_str(),
            ),
        ),
        (
            (2, PhaseStatus::Failed),
            (PhaseKind::Teardown, PhaseStatus::Unverified),
            (PhaseKind::Bootstrap, 1, "run-1", "campaign"),
        )
    );
    assert_eq!(
        (
            fifth.phase,
            fifth.segment,
            fifth.status,
            fifth.duration_nanos
        ),
        (PhaseKind::CacheSave, 1, PhaseStatus::Unverified, 0)
    );
}

/// Returns the observations one attempt reports, including a repeated phase.
fn phase_observations() -> Vec<RecordedObservation> {
    vec![
        RecordedObservation::Started(PhaseKind::Sync),
        RecordedObservation::Finished {
            phase: PhaseKind::Sync,
            duration_nanos: 10,
            succeeded: true,
        },
        RecordedObservation::Finished {
            phase: PhaseKind::Sync,
            duration_nanos: 20,
            succeeded: false,
        },
        RecordedObservation::Unverified {
            phase: PhaseKind::Teardown,
            duration_nanos: 30,
        },
        RecordedObservation::Finished {
            phase: PhaseKind::Bootstrap,
            duration_nanos: 40,
            succeeded: true,
        },
    ]
}

#[test]
fn an_http_remote_query_is_redacted_with_the_userinfo() {
    assert_eq!(
        redact_remote(&RemoteUrl(
            "https://example.com/repo.git?access_token=secret#fragment"
        )),
        "https://example.com/repo.git"
    );
}
