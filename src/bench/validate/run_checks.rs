//! The per-run checks a campaign file must satisfy.
//!
//! These are separate from the file reader so each rule can be read and tested
//! on its own: a missing pin, a contradictory lifetime, a GPU record without
//! its accelerator details. The reader decides what a file contains; this
//! module decides whether what it contains is evidence.

use crate::bench::{
    record::{
        CacheDigest,
        CacheState,
        GpuSpec,
        GuestArchitecture,
        PartialFailureRecord,
        RunOutcome,
        RunRecord,
        WorkloadClass,
    },
    validate::Complaint,
};

/// Reports every run record that cannot support a comparison.
pub(super) fn check_runs(runs: &[(usize, RunRecord)], complaints: &mut Vec<Complaint>) {
    if runs.is_empty() {
        complaints.push(Complaint::NoRuns);
    }
    let mut seen: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    for (line, run) in runs {
        report_missing_pins(*line, run, complaints);
        report_incoherence(*line, run, complaints);
        if !run.run_id.trim().is_empty()
            && let Some(first) = seen.insert(run.run_id.as_str(), *line)
        {
            complaints.push(Complaint::Incoherent {
                line: *line,
                message: format!(
                    "run identifier {:?} is already used by the record on line {first}",
                    run.run_id
                ),
            });
        }
    }
}

/// Requires every attempt identifier to be present and unique across complete
/// runs and partial failures.
///
/// A partial failure is evidence for the same attempt namespace as a run
/// record. An empty identifier cannot be attributed, and one shared with a run
/// or another failure would let a reader merge two attempts into one.
pub(super) fn check_attempt_identities(
    runs: &[(usize, RunRecord)],
    partials: &[(usize, PartialFailureRecord)],
    complaints: &mut Vec<Complaint>,
) {
    for (line, failure) in partials {
        if failure.run_id.trim().is_empty() {
            complaints.push(Complaint::MissingPin {
                line: *line,
                field: "run_id",
            });
        }
    }
    // Complete runs are seeded without a complaint: their own duplicates are
    // already reported by `check_runs`, and only a partial failure reusing an
    // identifier is a cross-namespace problem.
    let mut seen: std::collections::BTreeMap<String, usize> = runs
        .iter()
        .filter(|(_, run)| !run.run_id.trim().is_empty())
        .map(|(line, run)| (run.run_id.clone(), *line))
        .collect();
    let identifiers = partials
        .iter()
        .filter(|(_, failure)| !failure.run_id.trim().is_empty())
        .map(|(line, failure)| (*line, failure.run_id.as_str()));
    for (line, identifier) in identifiers {
        report_reused_identifier(&mut seen, identifier, line, complaints);
    }
}

/// Reports an identifier already claimed by an earlier attempt.
fn report_reused_identifier(
    seen: &mut std::collections::BTreeMap<String, usize>,
    identifier: &str,
    line: usize,
    complaints: &mut Vec<Complaint>,
) {
    if let Some(first) = seen.insert(identifier.to_owned(), line) {
        complaints.push(Complaint::Incoherent {
            line,
            message: format!(
                "attempt identifier {identifier:?} is already used by the record on line {first}"
            ),
        });
    }
}

/// Names each pin the record leaves empty.
fn report_missing_pins(line: usize, run: &RunRecord, complaints: &mut Vec<Complaint>) {
    let pins: &[(&'static str, bool)] = &[
        ("campaign_id", run.campaign_id.trim().is_empty()),
        ("workload_id", run.workload_id.trim().is_empty()),
        ("run_id", run.run_id.trim().is_empty()),
        ("command", run.command.is_empty()),
        ("tree.remote", run.tree.remote.trim().is_empty()),
        ("tree.commit", run.tree.commit.trim().is_empty()),
        ("tree.tree_digest", run.tree.tree_digest.trim().is_empty()),
        (
            "toolchain.compiler",
            run.toolchain.compiler.trim().is_empty(),
        ),
        (
            "toolchain.compiler_version",
            run.toolchain.compiler_version.trim().is_empty(),
        ),
        (
            "toolchain.package_manager",
            run.toolchain.package_manager.trim().is_empty(),
        ),
        (
            "toolchain.package_manager_version",
            run.toolchain.package_manager_version.trim().is_empty(),
        ),
        ("provider.provider", run.provider.provider.trim().is_empty()),
        ("provider.product", run.provider.product.trim().is_empty()),
        ("provider.location", run.provider.location.trim().is_empty()),
        (
            "allocation.guest_architecture",
            run.allocation.guest_architecture == GuestArchitecture::Other,
        ),
        (
            "allocation.requested_architecture",
            run.allocation.requested_architecture.trim().is_empty(),
        ),
        ("allocation.cpu_count", run.allocation.cpu_count == 0),
        ("allocation.memory_bytes", run.allocation.memory_bytes == 0),
        ("allocation.disk_bytes", run.allocation.disk_bytes == 0),
        (
            "concurrency.intended_workers",
            run.concurrency.intended_workers == 0,
        ),
        (
            "concurrency.effective_workers",
            run.concurrency.effective_workers == 0,
        ),
        ("tree.size_bytes", run.tree.size_bytes == 0),
        ("tree.file_count", run.tree.file_count == 0),
    ];
    for (field, missing) in pins {
        if *missing {
            complaints.push(Complaint::MissingPin { line, field });
        }
    }
}

/// Reports the contradictions a driver or reader could not otherwise notice.
///
/// Each check exists because the alternative is a record that reads as evidence
/// but cannot be compared: a repetition zero, a chargeable lifetime shorter
/// than the attempt, or a GPU class without accelerator details.
fn report_incoherence(line: usize, run: &RunRecord, complaints: &mut Vec<Complaint>) {
    report_lifetime(line, run, complaints);
    report_class(line, run, complaints);
    report_completed_outcome(line, run, complaints);
    report_cache_and_kind(line, run, complaints);
    report_cache_identity(line, run, complaints);
    report_remote_credentials(line, run, complaints);
}

/// Reports a cache identity that is malformed or contradicts the mount status.
fn report_cache_identity(line: usize, run: &RunRecord, complaints: &mut Vec<Complaint>) {
    let malformed = match (&run.cache.content_digest, run.cache.mounted) {
        (CacheDigest::Content(digest), _) if !is_sha256(digest) => {
            Some("the cache content identity is not a 64-character SHA-256 hex digest")
        }
        (CacheDigest::Absent, true) => {
            Some("the record claims a mounted cache but records an absent identity")
        }
        (CacheDigest::Unavailable | CacheDigest::Content(_), false) => {
            Some("the record records a cache identity for a cache it did not mount")
        }
        _ => None,
    };
    if let Some(message) = malformed {
        complaints.push(Complaint::Incoherent {
            line,
            message: String::from(message),
        });
    }
}

/// Returns whether `text` is one lower- or upper-case SHA-256 hex digest.
fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Reports a repository remote that still carries HTTP(S) credentials.
fn report_remote_credentials(line: usize, run: &RunRecord, complaints: &mut Vec<Complaint>) {
    if remote_has_credentials(&run.tree.remote) {
        complaints.push(Complaint::Incoherent {
            line,
            message: String::from(
                "the repository remote carries HTTP(S) credentials, which a record must not persist",
            ),
        });
    }
}

/// Returns whether an HTTP(S) remote carries userinfo.
fn remote_has_credentials(remote: &str) -> bool {
    let trimmed = remote.trim();
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return false;
    }
    let authority = rest.split('/').next().unwrap_or(rest);
    authority.contains('@') || has_credential_query(rest)
}

/// Returns whether an HTTP(S) remote's query names a credential.
fn has_credential_query(rest: &str) -> bool {
    let Some((_, query)) = rest.split_once('?') else {
        return false;
    };
    query.split(['&', '#']).any(|pair| {
        let key = pair.split('=').next().unwrap_or(pair).to_ascii_lowercase();
        [
            "token",
            "access_token",
            "key",
            "secret",
            "password",
            "signature",
            "sig",
            "credential",
        ]
        .iter()
        .any(|needle| key.contains(needle))
    })
}

/// Reports the repetition and lifetime contradictions.
fn report_lifetime(line: usize, run: &RunRecord, complaints: &mut Vec<Complaint>) {
    if run.repetition == 0 {
        complaints.push(Complaint::Incoherent {
            line,
            message: String::from("repetition numbers start at one"),
        });
    }
    // A provider bills at least the time measured, and legitimately bills more
    // when a granularity or a minimum period rounds up: a two-minute Scaleway
    // run is charged for an hour. Billing less than the measurement is the
    // contradiction, because it would mean the figure came from somewhere
    // other than this attempt.
    if run.lifetime.chargeable_nanos < run.lifetime.total_nanos {
        complaints.push(Complaint::Incoherent {
            line,
            message: String::from(
                "chargeable lifetime is shorter than the measured lifetime, so the record was \
                 not priced from its own measurement",
            ),
        });
    }
    if run.lifetime.total_nanos == 0 {
        complaints.push(Complaint::Incoherent {
            line,
            message: String::from("a completed attempt has a non-zero lifetime"),
        });
    }
}

/// Reports a CPU/GPU class that disagrees with its accelerator details.
fn report_class(line: usize, run: &RunRecord, complaints: &mut Vec<Complaint>) {
    match (run.class, run.gpu.as_ref()) {
        (WorkloadClass::Gpu, None) => complaints.push(Complaint::Incoherent {
            line,
            message: String::from("a GPU experiment must record its accelerator details"),
        }),
        (WorkloadClass::Cpu, Some(_)) => complaints.push(Complaint::Incoherent {
            line,
            message: String::from("a CPU experiment must not carry accelerator details"),
        }),
        (WorkloadClass::Gpu, Some(gpu)) => {
            report_gpu_pins(line, gpu, complaints);
            // A failed attempt must still be priced, so only a *completed* GPU
            // attempt is held to the correctness check. Its failure is the
            // record's outcome, not a defect in the record.
            if matches!(run.outcome, RunOutcome::Completed { .. }) && !gpu.correctness_passed {
                complaints.push(Complaint::Incoherent {
                    line,
                    message: String::from(
                        "a completed GPU experiment without a passing correctness check is a \
                         failure, not a ranking candidate",
                    ),
                });
            }
        }
        (WorkloadClass::Cpu, None) => {}
    }
}

/// Reports a cache claim or kind tag the record cannot support.
fn report_cache_and_kind(line: usize, run: &RunRecord, complaints: &mut Vec<Complaint>) {
    if claims_an_unmounted_cache(run) {
        complaints.push(Complaint::Incoherent {
            line,
            message: String::from(
                "a run that claims a cache state other than absent did not have it mounted",
            ),
        });
    }
    if run.kind != crate::bench::record::RecordKind::Run {
        complaints.push(Complaint::Incoherent {
            line,
            message: String::from("a run record carries the run kind tag"),
        });
    }
}

/// Returns whether a completed run claims a cache it did not have mounted.
fn claims_an_unmounted_cache(run: &RunRecord) -> bool {
    matches!(run.outcome, RunOutcome::Completed { .. })
        && !run.cache.mounted
        && run.cache.state != CacheState::Absent
}

/// Names each accelerator pin a GPU record leaves empty.
///
/// Each pin is checked independently rather than through one match, so a record
/// missing four facts reports four defects instead of only the first.
fn report_gpu_pins(line: usize, gpu: &GpuSpec, complaints: &mut Vec<Complaint>) {
    let pins: [(&'static str, bool); 5] = [
        ("gpu.model", gpu.model.trim().is_empty()),
        ("gpu.driver_version", gpu.driver_version.trim().is_empty()),
        ("gpu.runtime_version", gpu.runtime_version.trim().is_empty()),
        ("gpu.count", gpu.count == 0),
        (
            "gpu.memory_bytes_per_device",
            gpu.memory_bytes_per_device == 0,
        ),
    ];
    for (field, missing) in pins {
        if missing {
            complaints.push(Complaint::MissingPin { line, field });
        }
    }
}

/// Returns whether a record calls an attempt completed while reporting failure.
const fn completed_but_failed(run: &RunRecord) -> bool {
    matches!(
        run.outcome,
        RunOutcome::Completed {
            exit_code,
            correctness_passed,
        } if exit_code != 0 || !correctness_passed
    )
}

/// Reports a completed attempt whose own result is a failure.
fn report_completed_outcome(line: usize, run: &RunRecord, complaints: &mut Vec<Complaint>) {
    if completed_but_failed(run) {
        complaints.push(Complaint::Incoherent {
            line,
            message: String::from(
                "a completed attempt must exit zero and pass its correctness check; anything else \
                 is a failure and must be recorded as one",
            ),
        });
    }
}
