//! The repository and command facts a benchmark record pins.
//!
//! These are the parts of the driver that read the local checkout and define
//! what each workload runs. They are separate from measurement so a reader can
//! check what a record will say without following the provider calls.

use super::{
    PlannedAttempt,
    ids::{CampaignId, CommandVector, RecordScope, RemoteUrl, VersionBanner, WorkloadId},
    scaleway_driver::DriverResult,
};

/// The worker count every workload is asked to use.
///
/// Exported into each workload's environment so the intended concurrency is a
/// real setting rather than a copy of what the guest happened to provide. A
/// guest with fewer CPUs then shows up as a difference between intended and
/// effective, which is the point of recording both.
pub(crate) const INTENDED_WORKERS: u32 = 8;
use crate::bench::{
    observe::RecordedObservation,
    probe::ProbeReport,
    record::{PhaseRecord, PhaseStatus, RecordKind, RunOutcome, SCHEMA_VERSION},
};

/// Returns the workload command the protocol pins for `workload_id`, as the
/// exact argument vector the record carries.
///
/// Each workload does what its identifier claims:
///
/// - `cold-build` clears the routed target directory before building, so it cannot silently reuse a
///   cache.
/// - `warm-incremental` touches one source file before building, so it measures a real recompile
///   rather than a no-op.
/// - `link-heavy` links every test binary without running it.
/// - `test-execution` runs the repository's test command over the warm build.
///
/// # Errors
///
/// Returns a message naming the workload when the identifier is not one the
/// protocol defines, rather than running a command that does not match the
/// record.
pub(crate) fn workload_command(workload_id: &WorkloadId<'_>) -> DriverResult<Vec<String>> {
    let mut cargo = String::from("cargo");
    let script = match workload_id.0 {
        "cold-build" => concat!(
            "if [ -n \"$CARGO_TARGET_DIR\" ]; then rm -rf \"$CARGO_TARGET_DIR\"; ",
            "else rm -rf target; fi && ",
            "cargo build --workspace --all-targets --all-features"
        ),
        "warm-incremental" => concat!(
            // Alternate a marker line so every attempt changes file content and
            // forces rustc work, rather than only touching the modification time.
            "if grep -q 'mriya-benchmark-warm-edit-A' src/lib.rs; then ",
            "sed -i 's/mriya-benchmark-warm-edit-A/mriya-benchmark-warm-edit-B/' src/lib.rs; ",
            "else printf '\n// mriya-benchmark-warm-edit-A\n' >> src/lib.rs; fi && ",
            "cargo build --workspace --all-targets --all-features"
        ),
        // Touching the library forces the test binaries to be relinked, so this
        // workload measures linking rather than an up-to-date check.
        "link-heavy" => concat!(
            "touch src/lib.rs && ",
            "cargo test --workspace --all-features --no-run"
        ),
        "test-execution" => concat!(
            "cargo nextest run --workspace --all-targets --all-features ",
            "--test-threads=8 && cargo test --doc --workspace --all-features"
        ),
        other => {
            return Err(format!(
                "unknown workload {other:?}; the protocol defines cold-build, warm-incremental, \
                 link-heavy and test-execution"
            ));
        }
    };
    // The script is one argument of `sh -c`, and the exported worker count is
    // part of the pinned command vector so a reader can see it.
    let workers = intended_workers();
    let exported = format!("export CARGO_BUILD_JOBS={workers}; {script}");
    cargo.clear();
    Ok(vec![String::from("sh"), String::from("-c"), exported])
}

/// Maps the remote command's output onto a protocol outcome.
pub(crate) fn outcome_of(output: &crate::sync::RemoteCommandOutput) -> RunOutcome {
    match output.exit_code {
        Some(0) => RunOutcome::Completed {
            exit_code: 0,
            correctness_passed: true,
        },
        Some(code) => RunOutcome::Failed {
            exit_code: code,
            summary: String::from("the workload exited non-zero"),
        },
        None => RunOutcome::Aborted {
            phase: crate::bench::record::PhaseKind::RemoteExecution,
            summary: String::from("the workload terminated without an exit status"),
        },
    }
}

/// Builds the toolchain pin from the probe's version banners.
pub(crate) fn toolchain_pin(probe: &ProbeReport) -> crate::bench::record::ToolchainPin {
    let (compiler, compiler_version) = banner_parts(&VersionBanner(&probe.rustc));
    let (package_manager, package_manager_version) = banner_parts(&VersionBanner(&probe.cargo));
    crate::bench::record::ToolchainPin {
        compiler,
        compiler_version,
        package_manager,
        package_manager_version,
    }
}

/// Splits a banner into name and version, keeping the whole banner as the
/// version when it does not split cleanly.
pub(crate) fn banner_parts(banner: &VersionBanner<'_>) -> (String, String) {
    match banner.0.split_once(char::is_whitespace) {
        Some((tool, version)) if !tool.is_empty() => (tool.to_owned(), version.trim().to_owned()),
        _ => (String::from("unknown"), banner.0.trim().to_owned()),
    }
}

/// Returns the worker count every workload was asked to use.
pub(crate) const fn intended_workers() -> u32 { INTENDED_WORKERS }

/// Removes any userinfo or query from an HTTP(S) repository URL before it is persisted.
///
/// A remote configured as `https://user:token@host/path?access_token=secret`
/// would otherwise write a credential into every record. The host and path are
/// kept, because they identify the repository; userinfo and the query are
/// dropped.
pub(crate) fn redact_remote(remote: &RemoteUrl<'_>) -> String {
    let trimmed = remote.0.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return trimmed.to_owned();
    };
    // In an HTTP(S) URL the userinfo is a credential. In an SSH URL it is the
    // login name, which identifies the repository's owner rather than
    // authenticating the caller, so it is kept.
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return trimmed.to_owned();
    }
    // Split at the authority's last `@`, not its first: a password may contain
    // one, and splitting at the first would leave the password's tail in the
    // recorded URL. The authority ends at the first `/`. A query is dropped
    // because it can carry an access token even when the userinfo is empty.
    let rest_without_query = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, path) = match rest_without_query.split_once('/') {
        Some((authority, path)) => (authority, Some(path)),
        None => (rest_without_query, None),
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_credentials, host)| host);
    let stripped_path = path.map(|suffix| suffix.split(['?', '#']).next().unwrap_or(suffix));
    stripped_path.map_or_else(
        || format!("{scheme}://{host}"),
        |suffix| format!("{scheme}://{host}/{suffix}"),
    )
}

/// Converts a `Duration` into nanoseconds without a lossy cast.
pub(crate) fn elapsed_nanos(elapsed: std::time::Duration) -> u64 {
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

/// Renders a command vector as one shell command line.
///
/// The orchestrator takes a string, and each argument is escaped so the remote
/// shell sees the same words the record pins.
pub(crate) fn shell_escape(command: &CommandVector<'_>) -> String {
    command
        .0
        .iter()
        .map(|argument| shell_escape::unix::escape(argument.as_str().into()).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Returns the identifier a run and its phases share within one campaign.
///
/// It includes the provider and product because a campaign compares backends
/// with the same workload and repetition, and those attempts must not share
/// timings.
pub(crate) fn run_identifier(campaign_id: &CampaignId<'_>, attempt: &PlannedAttempt) -> String {
    format!(
        "{}/{}/{}/{}/{}",
        campaign_id.0, attempt.provider, attempt.product, attempt.workload_id, attempt.repetition
    )
}

/// Wraps a workload command in a guest-side deadline.
///
/// `timeout` sends `TERM` at the deadline and `KILL` thirty seconds later, so a
/// workload that ignores the first signal still stops. The wrapper is part of
/// the command the record pins, because it is part of what ran.
pub(crate) fn bounded_command(workload: &CommandVector<'_>, limit_nanos: u64) -> Vec<String> {
    const NANOS_PER_SECOND: u64 = 1_000_000_000;
    let seconds = limit_nanos
        .checked_div(NANOS_PER_SECOND)
        .unwrap_or(0)
        .max(1);
    let mut command = vec![
        String::from("timeout"),
        String::from("--signal=TERM"),
        String::from("--kill-after=30"),
        seconds.to_string(),
    ];
    command.extend(workload.0.iter().cloned());
    command
}

/// Converts observations into the embedded phases of a partial-failure record.
pub(crate) fn partial_phases(
    observations: &[crate::bench::observe::RecordedObservation],
) -> Vec<crate::bench::record::PartialPhase> {
    let mut segments: std::collections::BTreeMap<crate::bench::record::PhaseKind, u32> =
        std::collections::BTreeMap::new();
    observations
        .iter()
        .filter_map(|observation| {
            let (phase, duration_nanos, status) = match observation {
                crate::bench::observe::RecordedObservation::Started(_) => return None,
                crate::bench::observe::RecordedObservation::Finished {
                    phase,
                    duration_nanos,
                    succeeded,
                } => (
                    *phase,
                    *duration_nanos,
                    if *succeeded {
                        crate::bench::record::PhaseStatus::Ok
                    } else {
                        crate::bench::record::PhaseStatus::Failed
                    },
                ),
                crate::bench::observe::RecordedObservation::Unverified {
                    phase,
                    duration_nanos,
                } => (
                    *phase,
                    *duration_nanos,
                    crate::bench::record::PhaseStatus::Unverified,
                ),
            };
            let segment = segments.entry(phase).or_insert(0);
            *segment = segment.saturating_add(1);
            Some(crate::bench::record::PartialPhase {
                phase,
                segment: *segment,
                duration_nanos,
                status,
            })
        })
        .collect()
}

/// Converts an attempt's observations into persisted phase records.
///
/// A phase may be observed more than once in one attempt, so each observation
/// takes the next segment number for its phase. The validator then sees a
/// prefix of complete phases and a segment count that matches the observations,
/// rather than a set of records that cannot be distinguished.
pub(crate) fn phase_records(
    scope: RecordScope<'_>,
    attempt: &PlannedAttempt,
    observations: &[RecordedObservation],
) -> Vec<PhaseRecord> {
    let mut segments: std::collections::BTreeMap<crate::bench::record::PhaseKind, u32> =
        std::collections::BTreeMap::new();
    let mut records: Vec<PhaseRecord> = observations
        .iter()
        .filter_map(|observation| {
            let (phase, duration_nanos, status) = match observation {
                RecordedObservation::Started(_) => return None,
                RecordedObservation::Finished {
                    phase,
                    duration_nanos,
                    succeeded,
                } => (
                    *phase,
                    *duration_nanos,
                    if *succeeded {
                        PhaseStatus::Ok
                    } else {
                        PhaseStatus::Failed
                    },
                ),
                RecordedObservation::Unverified {
                    phase,
                    duration_nanos,
                } => (*phase, *duration_nanos, PhaseStatus::Unverified),
            };
            let segment = segments.entry(phase).or_insert(0);
            *segment = segment.saturating_add(1);
            Some(PhaseRecord {
                schema: SCHEMA_VERSION,
                kind: RecordKind::Phase,
                campaign_id: scope.campaign_id.to_owned(),
                run_id: scope.run_id.to_owned(),
                workload_id: attempt.workload_id.clone(),
                repetition: attempt.repetition,
                phase,
                segment: *segment,
                duration_nanos,
                status,
            })
        })
        .collect();
    // The protocol requires a cache-save phase even when the backend cannot
    // save this cache; the zero-duration unverified record says so rather than
    // leaving the phase absent.
    if !records
        .iter()
        .any(|record| record.phase == crate::bench::record::PhaseKind::CacheSave)
    {
        records.push(PhaseRecord {
            schema: SCHEMA_VERSION,
            kind: RecordKind::Phase,
            campaign_id: scope.campaign_id.to_owned(),
            run_id: scope.run_id.to_owned(),
            workload_id: attempt.workload_id.clone(),
            repetition: attempt.repetition,
            phase: crate::bench::record::PhaseKind::CacheSave,
            segment: 1,
            duration_nanos: 0,
            status: PhaseStatus::Unverified,
        });
    }
    records
}

/// Summarizes what an attempt measured when it failed.
pub(crate) fn measurement_summary(
    elapsed: std::time::Duration,
    observations: &[crate::bench::observe::RecordedObservation],
) -> String {
    let phases = observations
        .iter()
        .filter(|observation| observation.duration_nanos().is_some())
        .count();
    format!(
        "measured {} ns over {} completed phase observations before the failure",
        elapsed_nanos(elapsed),
        phases
    )
}
