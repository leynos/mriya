//! Tests for the guest probe parsers.
//!
//! The inputs here are the shapes the documented tools print, including the
//! awkward ones: a login banner before the value, a diagnostic in the middle of
//! Cargo's JSON stream, and a truncated JSON object.

use rstest::rstest;

use super::super::{
    probe::{
        BuildMessageCounts,
        ProbeError,
        ProbeName,
        ProbeOutputs,
        ProbeText,
        allocation_from,
        cache_from,
        concurrency_from,
        count_build_messages,
        parse_architecture,
        parse_mount_status,
        parse_probe_report,
        parse_unsigned,
        parse_version_banner,
        probe_command,
        split_banner,
    },
    record::{CacheDigest, CacheState, GuestArchitecture},
};

#[rstest]
#[case(ProbeText::new("8\n"), 8)]
#[case(ProbeText::new("  4  \n"), 4)]
#[case(ProbeText::new("\n16\n"), 16)]
#[case(ProbeText::new("0\n"), 0)]
fn parse_unsigned_reads_the_first_non_blank_line(
    #[case] output: ProbeText<'static>,
    #[case] expected: u64,
) {
    assert_eq!(
        parse_unsigned(ProbeName::new("probe"), output).expect("a number"),
        expected
    );
}

#[rstest]
#[case(ProbeText::new(""), Err(ProbeError::Empty { probe: "probe" }))]
#[case(ProbeText::new("\n \n"), Err(ProbeError::Empty { probe: "probe" }))]
#[case(ProbeText::new("8\n16\n"), Ok(8))]
fn parse_unsigned_reads_or_rejects(
    #[case] output: ProbeText<'static>,
    #[case] expected: Result<u64, ProbeError>,
) {
    assert_eq!(parse_unsigned(ProbeName::new("probe"), output), expected);
}

#[test]
fn a_non_numeric_value_is_not_read_as_a_number() {
    let error = parse_unsigned(ProbeName::new("probe"), ProbeText::new("eight\n"))
        .expect_err("not a number");
    assert!(matches!(
        error,
        ProbeError::NotANumber { probe: "probe", .. }
    ));
}

#[test]
fn an_empty_probe_names_the_probe() {
    let error = parse_unsigned(
        ProbeName::new("getconf _NPROCESSORS_ONLN"),
        ProbeText::new(""),
    )
    .expect_err("no value");
    assert!(
        error.to_string().contains("getconf _NPROCESSORS_ONLN"),
        "{error}"
    );
}

#[test]
fn a_non_numeric_probe_names_what_it_found() {
    let error =
        parse_unsigned(ProbeName::new("probe"), ProbeText::new("eight")).expect_err("not a number");
    assert!(matches!(error, ProbeError::NotANumber { .. }), "{error}");
    assert!(error.to_string().contains("eight"), "{error}");
}

#[rstest]
#[case(ProbeText::new("x86_64\n"), GuestArchitecture::X86_64)]
#[case(ProbeText::new("amd64"), GuestArchitecture::X86_64)]
#[case(ProbeText::new("aarch64\n"), GuestArchitecture::Aarch64)]
#[case(ProbeText::new("arm64\n"), GuestArchitecture::Aarch64)]
#[case(ProbeText::new("riscv64\n"), GuestArchitecture::Other)]
fn parse_architecture_maps_the_guest_string(
    #[case] output: ProbeText<'static>,
    #[case] expected: GuestArchitecture,
) {
    assert_eq!(
        parse_architecture(output).expect("an architecture"),
        expected
    );
}

#[rstest]
#[case(ProbeText::new("0\n"), true)]
#[case(ProbeText::new("1\n"), false)]
fn parse_mount_status_reads_the_exit_status(
    #[case] output: ProbeText<'static>,
    #[case] expected: bool,
) {
    assert_eq!(parse_mount_status(output).expect("a status"), expected);
}

/// Digest the probe reports for an empty cache.
const EMPTY_DIGEST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Digest the probe reports for a populated cache.
const WARM_DIGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

/// One cache-observation scenario.
struct CacheCase {
    /// Mount-status probe output.
    mount: ProbeText<'static>,
    /// Used-bytes probe output.
    size: ProbeText<'static>,
    /// Entry-count probe output.
    entries: ProbeText<'static>,
    /// Cache-digest probe output.
    digest: ProbeText<'static>,
    /// Expected cache digest.
    content_digest: CacheDigest,
    /// Expected cache state.
    state: CacheState,
    /// Expected used bytes.
    bytes: u64,
    /// Expected mount flag.
    mounted: bool,
}

#[rstest]
#[case(CacheCase {
    mount: ProbeText::new("1\n"),
    size: ProbeText::new("4096\n"),
    entries: ProbeText::new("1\n"),
    digest: ProbeText::new("absent\n"),
    content_digest: CacheDigest::Absent,
    state: CacheState::Absent,
    bytes: 0,
    mounted: false,
})]
#[case(CacheCase {
    mount: ProbeText::new("0\n"),
    size: ProbeText::new("0\n"),
    entries: ProbeText::new("0\n"),
    digest: ProbeText::new(EMPTY_DIGEST),
    content_digest: CacheDigest::Content(String::from(EMPTY_DIGEST)),
    state: CacheState::Empty,
    bytes: 0,
    mounted: true,
})]
#[case(CacheCase {
    mount: ProbeText::new("0\n"),
    size: ProbeText::new("4096\n"),
    entries: ProbeText::new("3\n"),
    digest: ProbeText::new(WARM_DIGEST),
    content_digest: CacheDigest::Content(String::from(WARM_DIGEST)),
    state: CacheState::Warm,
    bytes: 4096,
    mounted: true,
})]
fn a_cache_observation_reflects_the_mount_and_entry_count(#[case] case: CacheCase) {
    let observation =
        cache_from(case.mount, case.size, case.entries, case.digest).expect("a cache observation");
    assert_eq!(
        (
            observation.state,
            observation.size_bytes,
            observation.mounted,
            observation.content_digest,
        ),
        (case.state, case.bytes, case.mounted, case.content_digest)
    );
}

#[test]
fn a_parsed_report_builds_the_measured_allocation_and_warm_cache() {
    let report = parse_probe_report(concat!(
        "arch=aarch64\ncpu=4\nmem=8589934592\ndisk=107374182400\n",
        "cache_mounted=1\ncache_bytes=4096\ncache_total_bytes=8192\ncache_entries=3\n",
        "cache_digest=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n",
        "rustc=rustc 1.93.0\ncargo=cargo 1.93.0\n",
    ))
    .expect("a complete report parses");
    let allocation = report.allocation();
    assert_eq!(allocation.requested_architecture, "");
    assert_eq!(allocation.cpu_count, 4);
    assert_eq!(allocation.memory_bytes, 8_589_934_592);
    assert_eq!(allocation.disk_bytes, 107_374_182_400);
    assert_eq!(allocation.guest_architecture, GuestArchitecture::Aarch64);
    let cache = report.cache();
    assert_eq!(cache.state, CacheState::Warm);
    assert_eq!(cache.size_bytes, 4096);
    assert!(cache.mounted);
    assert_eq!(cache.saved_bytes, 0);
}

#[test]
fn an_unmounted_report_builds_an_absent_empty_cache() {
    let report = parse_probe_report(concat!(
        "arch=x86_64\ncpu=2\nmem=1024\ndisk=2048\n",
        "cache_mounted=0\ncache_bytes=4096\ncache_total_bytes=8192\ncache_entries=3\n",
        "cache_digest=absent\n",
        "rustc=rustc 1.93.0\ncargo=cargo 1.93.0\n",
    ))
    .expect("a complete report parses");
    let cache = report.cache();
    assert_eq!(cache.state, CacheState::Absent);
    assert_eq!(cache.size_bytes, 0);
    assert!(!cache.mounted);
}

#[test]
fn an_allocation_is_built_only_from_measured_values() {
    let allocation = allocation_from(&ProbeOutputs {
        architecture: ProbeText::new("x86_64\n"),
        cpu_count: ProbeText::new("4\n"),
        memory: ProbeText::new("8589934592\n"),
        disk: ProbeText::new("107374182400\n"),
    })
    .expect("an allocation");
    assert_eq!(allocation.cpu_count, 4);
    assert_eq!(allocation.memory_bytes, 8_589_934_592);
    assert_eq!(allocation.disk_bytes, 107_374_182_400);
    assert_eq!(allocation.guest_architecture, GuestArchitecture::X86_64);
}

#[test]
fn an_allocation_with_a_broken_memory_probe_is_an_error_rather_than_a_zero() {
    let error = allocation_from(&ProbeOutputs {
        architecture: ProbeText::new("x86_64\n"),
        cpu_count: ProbeText::new("4\n"),
        memory: ProbeText::new("MemTotal: 8589934592 kB\n"),
        disk: ProbeText::new("1\n"),
    })
    .expect_err("the awk probe should have printed a number");
    assert!(matches!(error, ProbeError::NotANumber { .. }), "{error}");
}

#[test]
fn concurrency_records_both_the_intent_and_what_the_guest_gave() {
    let concurrency = concurrency_from(8, ProbeText::new("2\n")).expect("a concurrency");
    assert_eq!(concurrency.intended_workers, 8);
    assert_eq!(concurrency.effective_workers, 2);
}

#[test]
fn cargo_messages_count_fresh_and_rebuilt_artefacts_separately() {
    let stream = concat!(
        r#"{"reason":"compiler-artifact","fresh":true}"#,
        "\n",
        r#"{"reason":"compiler-artifact"}"#,
        "\n",
        r#"{"reason":"compiler-artifact","fresh":false}"#,
        "\r\n",
        r#"{"reason":"build-finished","success":true}"#,
        "\n",
    );
    let counts = count_build_messages(stream).expect("counts");
    assert_eq!(
        counts,
        BuildMessageCounts {
            fresh: 1,
            rebuilt: 2
        }
    );
    assert!(counts.reused_anything());
    assert_eq!(counts.total(), 3);
}

#[test]
fn a_stream_with_no_artefacts_reports_no_reuse() {
    let counts = count_build_messages(r#"{"reason":"build-finished"}"#).expect("counts");
    assert!(!counts.reused_anything());
    assert_eq!(counts.total(), 0);
}

#[test]
fn human_diagnostics_interleaved_with_json_are_skipped() {
    let stream = concat!(
        "   Compiling mriya v0.1.0\n",
        r#"{"reason":"compiler-artifact","fresh":true}"#,
        "\n",
        "warning: unused import\n",
    );
    let counts = count_build_messages(stream).expect("counts");
    assert_eq!(counts.fresh, 1);
    assert_eq!(counts.rebuilt, 0);
}

#[test]
fn a_truncated_json_line_is_reported_rather_than_silently_ignored() {
    let error = count_build_messages(r#"{"reason":"compiler-artifact""#)
        .expect_err("a truncated object is not a diagnostic");
    assert!(
        matches!(error, ProbeError::MalformedMessage { .. }),
        "{error}"
    );
}

#[test]
fn a_version_banner_is_kept_verbatim() {
    let banner = parse_version_banner(ProbeText::new("rustc 1.93.0-nightly (abc 2026-11-01)\n"))
        .expect("a version banner");
    assert_eq!(banner, "rustc 1.93.0-nightly (abc 2026-11-01)");
}

#[test]
fn a_version_banner_splits_into_the_tool_and_its_version() {
    let (tool, version) =
        split_banner(ProbeText::new("cargo 1.93.0-nightly (abc 2026-11-01)")).expect("a banner");
    assert_eq!(tool, "cargo");
    assert_eq!(version, "1.93.0-nightly (abc 2026-11-01)");
}

#[test]
fn an_empty_version_banner_is_an_error() {
    assert!(parse_version_banner(ProbeText::new("\n \n")).is_err());
    assert!(split_banner(ProbeText::new("   ")).is_err());
}

#[test]
fn a_cache_whose_listing_failed_is_a_probe_error() {
    let error = cache_from(
        ProbeText::new("0\n"),
        ProbeText::new("4096\n"),
        ProbeText::new("unreadable\n"),
        ProbeText::new("unavailable\n"),
    )
    .expect_err("a failed listing must not be counted as zero");
    assert!(matches!(error, ProbeError::NotANumber { .. }), "{error}");
}

#[test]
fn the_probe_uses_the_configured_mount_path_and_ignores_empty_entries() {
    let command = probe_command("/custom cache");
    assert!(command.contains("cache='/custom cache'"), "{command}");
    assert!(command.contains("-type f"), "{command}");
}
