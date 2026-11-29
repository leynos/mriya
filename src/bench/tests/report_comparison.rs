//! Tests for the report's comparisons, totals and merged campaigns.

use super::{
    super::report::{build_report, merge_campaigns, render},
    support::{campaign_with, example_sheet, run_with},
};

#[test]
fn the_total_account_cost_per_gate_is_reported() {
    let report = build_report(
        &campaign_with(vec![run_with(|_| {})]).expect("a valid campaign"),
        &example_sheet().expect("the example sheet parses"),
    )
    .expect("priced");
    let result = report
        .workloads
        .get("cold-build")
        .and_then(|results| results.first())
        .expect("one result");
    assert_eq!(
        result.total_account_per_gate_micros(),
        result.marginal_per_gate_micros()
    );
    assert!(
        render(&report).contains("total-account cost per completed gate"),
        "{}",
        render(&report)
    );
}

#[test]
fn a_cpu_and_a_gpu_experiment_are_never_grouped_together() {
    let cpu = run_with(|run| {
        run.repetition = 1;
    });
    let gpu = run_with(|run| {
        run.repetition = 2;
        run.class = super::super::record::WorkloadClass::Gpu;
        run.gpu = Some(super::super::record::GpuSpec {
            model: String::from("H100"),
            count: 1,
            memory_bytes_per_device: 1,
            driver_version: String::from("560.0"),
            runtime_version: String::from("12.6"),
            correctness_passed: true,
        });
    });
    let report = build_report(
        &campaign_with(vec![cpu, gpu]).expect("a valid campaign"),
        &example_sheet().expect("the example sheet parses"),
    )
    .expect("priced");
    let results = report.workloads.get("cold-build").expect("the workload");
    assert_eq!(results.len(), 2, "the classes are separate groups");
    assert!(
        report
            .comparability_problems
            .iter()
            .any(|problem| problem.contains("mixes CPU and GPU")),
        "{:?}",
        report.comparability_problems
    );
}

#[test]
fn two_warm_caches_with_different_contents_are_not_equal_work() {
    use super::super::record::{CacheDigest, CacheState};

    let first = run_with(|run| {
        run.repetition = 1;
        run.cache.state = CacheState::Warm;
        run.cache.size_bytes = 4096;
        run.cache.mounted = true;
        run.cache.content_digest = CacheDigest::Content(String::from(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        ));
    });
    let second = run_with(|run| {
        run.repetition = 2;
        run.cache.state = CacheState::Warm;
        run.cache.size_bytes = 4096;
        run.cache.mounted = true;
        run.cache.content_digest = CacheDigest::Content(String::from(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ));
    });
    let report = build_report(
        &campaign_with(vec![first, second]).expect("a valid campaign"),
        &example_sheet().expect("the example sheet parses"),
    )
    .expect("priced");
    assert_eq!(
        report
            .workloads
            .get("cold-build")
            .and_then(|results| results.first())
            .map(|result| result.cache_bytes),
        Some(4096),
        "the two caches are the same class and size"
    );
    assert!(
        report
            .comparability_problems
            .iter()
            .any(|problem| problem.contains("different content identities")),
        "{:?}",
        report.comparability_problems
    );
}

#[test]
fn an_unavailable_cache_identity_is_unverified_not_different() {
    use super::super::record::CacheDigest;

    let first = run_with(|run| {
        run.repetition = 1;
        run.cache.content_digest = CacheDigest::Unavailable;
    });
    let second = run_with(|run| {
        run.repetition = 2;
        run.cache.content_digest = CacheDigest::Content(String::from(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ));
    });
    let report = build_report(
        &campaign_with(vec![first, second]).expect("a valid campaign"),
        &example_sheet().expect("the example sheet parses"),
    )
    .expect("priced");
    assert!(
        report
            .comparability_problems
            .iter()
            .any(|problem| problem.contains("contents are unverified")),
        "{:?}",
        report.comparability_problems
    );
    assert!(
        !report
            .comparability_problems
            .iter()
            .any(|problem| problem.contains("different content identities")),
        "an unavailable identity cannot establish a difference: {:?}",
        report.comparability_problems
    );
}

#[test]
fn two_dirty_trees_are_not_treated_as_equal_work() {
    let first = run_with(|run| {
        run.repetition = 1;
        run.tree.dirty = true;
    });
    let second = run_with(|run| {
        run.repetition = 2;
        run.tree.dirty = true;
    });
    let report = build_report(
        &campaign_with(vec![first, second]).expect("a valid campaign"),
        &example_sheet().expect("the example sheet parses"),
    )
    .expect("priced");
    assert!(
        report
            .comparability_problems
            .iter()
            .any(|problem| problem.contains("attempts include a dirty tree")),
        "{:?}",
        report.comparability_problems
    );
}

#[test]
fn retained_storage_scope_is_stated_as_incomplete() {
    let run = run_with(|run| {
        run.retained = vec![super::super::record::RetainedStorageRecord {
            class: String::from("block-ssd"),
            bytes: 1_000_000_000,
            held_nanos: 1_000_000_000,
        }];
    });
    let report = build_report(
        &campaign_with(vec![run]).expect("a valid campaign"),
        &example_sheet().expect("the example sheet parses"),
    )
    .expect("priced");
    assert!(
        report
            .incomplete_totals
            .iter()
            .any(|note| note.contains("retained storage is priced")),
        "{:?}",
        report.incomplete_totals
    );
}

#[test]
fn two_campaigns_can_be_compared_from_one_report() {
    let scaleway = run_with(|run| {
        run.run_id = String::from("scaleway/attempt");
        run.provider.provider = String::from("scaleway");
        run.provider.product = String::from("DEV1-S");
    });
    let hetzner = run_with(|run| {
        run.run_id = String::from("hetzner/attempt");
        run.provider.provider = String::from("hetzner");
        run.provider.product = String::from("CX23");
    });
    let first = campaign_with(vec![scaleway]).expect("a valid campaign");
    let second = campaign_with(vec![hetzner]).expect("a valid campaign");
    let merged = merge_campaigns(&[first, second]).expect("distinct runs merge");
    let report =
        build_report(&merged, &example_sheet().expect("the example sheet parses")).expect("priced");
    let results = report.workloads.get("cold-build").expect("the workload");
    assert_eq!(results.len(), 2, "each provider keeps its own group");
}

/// Asserts that two campaigns cannot be merged, naming `needle`.
fn assert_merge_refused(
    first: super::super::validate::Campaign,
    second: super::super::validate::Campaign,
    needle: &str,
) {
    let error = merge_campaigns(&[first, second]).expect_err("the merge is ambiguous");
    assert!(error.to_string().contains(needle), "{error}");
}

#[test]
fn an_ambiguous_merge_is_refused() {
    let first = campaign_with(vec![run_with(|run| {
        run.run_id = String::from("same/attempt");
    })])
    .expect("a valid campaign");
    let second = campaign_with(vec![run_with(|run| {
        run.run_id = String::from("same/attempt");
        run.provider.provider = String::from("hetzner");
        run.provider.product = String::from("CX23");
    })])
    .expect("a valid campaign");
    assert_merge_refused(first, second, "more than one campaign");

    let provider_first = campaign_with(vec![run_with(|run| {
        run.run_id = String::from("first/attempt");
    })])
    .expect("a valid campaign");
    let provider_second = campaign_with(vec![run_with(|run| {
        run.run_id = String::from("second/attempt");
    })])
    .expect("a valid campaign");
    assert_merge_refused(provider_first, provider_second, "more than one campaign");
}
