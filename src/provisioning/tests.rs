//! Unit tests for the report wording.

use std::time::Duration;

use rstest::rstest;

use super::*;
use crate::boot_volume::{
    BootVolumeAllocation,
    BootVolumePlan,
    BootVolumeRequest,
    BootVolumeType,
    CompatibilityDefault,
    ImageFacts,
    ImageStorage,
    InstanceStorageOffer,
    Resolution,
    RootVolume,
    SizeRange,
    resolve_boot_volume,
};

/// A plan with the given settings.
fn plan(
    volume_type: BootVolumeType,
    size_bytes: u64,
    defaulted: CompatibilityDefault,
) -> BootVolumePlan {
    BootVolumePlan::new(volume_type, size_bytes, defaulted)
}

/// A handle recording `plan` with identifier `root_id`.
fn handle(plan: BootVolumePlan, root_id: &str) -> InstanceHandle {
    InstanceHandle {
        id: String::from("srv-1"),
        zone: String::from("zone"),
        boot_volume: Some(BootVolumeAllocation {
            plan,
            root: RootVolume {
                id: root_id.to_owned(),
                volume_type: plan.volume_type,
                size_bytes: plan.size_bytes,
            },
        }),
    }
}

/// An explicit plan says so, and states both units.
#[test]
fn plan_line_marks_a_configured_plan() {
    let line = render_plan_line(&plan(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    ));
    assert_eq!(
        line,
        "boot volume: l_ssd 20 GB (20000000000 bytes) [configured]"
    );
}

/// A defaulted plan names exactly which settings were defaulted, and gives
/// the reason for each one rather than one reason for the whole plan.
#[rstest]
#[case::local_type_only(
    BootVolumeType::Local,
    CompatibilityDefault { volume_type: true, size: false },
    "compatibility default: type (local available)"
)]
#[case::local_size_only(
    BootVolumeType::Local,
    CompatibilityDefault { volume_type: false, size: true },
    "compatibility default: size (type maximum)"
)]
#[case::local_both(
    BootVolumeType::Local,
    CompatibilityDefault { volume_type: true, size: true },
    "compatibility default: type, size (local available; type maximum)"
)]
#[case::sbs_type_only(
    BootVolumeType::Sbs,
    CompatibilityDefault { volume_type: true, size: false },
    "compatibility default: type (no usable local storage)"
)]
#[case::sbs_size_only(
    BootVolumeType::Sbs,
    CompatibilityDefault { volume_type: false, size: true },
    "compatibility default: size (image root or 10 GB)"
)]
#[case::sbs_both(
    BootVolumeType::Sbs,
    CompatibilityDefault { volume_type: true, size: true },
    "compatibility default: type, size (no usable local storage; image root or 10 GB)"
)]
fn plan_line_names_the_defaulted_settings(
    #[case] volume_type: BootVolumeType,
    #[case] defaulted: CompatibilityDefault,
    #[case] expected: &str,
) {
    let line = render_plan_line(&plan(volume_type, 10_000_000_000, defaulted));
    assert!(line.contains(expected), "{line}");
}

/// The allocation report carries the reported root identifier and both
/// units, and states the cache separately.
#[test]
fn allocation_lines_report_boot_and_cache_separately() {
    let lines = render_allocation_lines(
        &handle(
            plan(
                BootVolumeType::Local,
                20_000_000_000,
                CompatibilityDefault::default(),
            ),
            "vol-root",
        ),
        Some("vol-cache"),
    );
    assert_eq!(
        lines,
        concat!(
            "boot volume: vol-root l_ssd 20 GB (20000000000 bytes) [configured]\n",
            "cache volume: vol-cache"
        )
    );
}

/// A request with no cache says `none` rather than borrowing the boot
/// values.
#[test]
fn allocation_lines_report_no_cache() {
    let lines = render_allocation_lines(
        &handle(
            plan(
                BootVolumeType::Sbs,
                10_000_000_000,
                CompatibilityDefault::default(),
            ),
            "vol-root",
        ),
        None,
    );
    assert!(lines.contains("cache volume: none"), "{lines}");
    assert!(
        lines.contains("boot volume: vol-root sbs_volume"),
        "the boot line must not be derived from the cache: {lines}"
    );
}

/// A handle without a recorded root says `unknown` instead of omitting the
/// line.
#[test]
fn allocation_lines_report_an_unknown_boot_record() {
    let handle = InstanceHandle {
        id: String::from("srv-1"),
        zone: String::from("zone"),
        boot_volume: None,
    };
    let lines = render_allocation_lines(&handle, None);
    assert_eq!(lines, "boot volume: unknown\ncache volume: none");
}

/// The stderr reporter writes one line per fact and survives a dead
/// stream.
#[test]
fn stderr_reporter_writes_both_facts() {
    let reporter = StderrReporter::new(Vec::new());
    reporter.plan_resolved(&plan(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    ));
    reporter.instance_created(
        &handle(
            plan(
                BootVolumeType::Local,
                20_000_000_000,
                CompatibilityDefault::default(),
            ),
            "vol-root",
        ),
        Some("vol-cache"),
    );

    let guard = reporter.writer.lock().expect("lock");
    let text = String::from_utf8(guard.clone()).expect("utf8");
    assert!(text.contains("boot volume: l_ssd"), "{text}");
    assert!(text.contains("cache volume: vol-cache"), "{text}");
}

/// A Block Storage type default names the shared cause, whether the instance
/// type or the image is the one without usable local storage.
#[test]
fn block_storage_type_default_covers_both_conditions() {
    let request = BootVolumeRequest::default();
    let unified = ImageFacts {
        size_bytes: 10_000_000_000,
        storage: ImageStorage::new(true, true),
        volume_type: "unified",
    };
    let no_local_type = InstanceStorageOffer {
        local: None,
        block_storage: true,
        block_storage_bounds: SizeRange::new(5_000_000_000, 15_000_000_000_000),
        default_block_storage_floor: 10_000_000_000,
        alignment_bytes: 512,
        volumes: SizeRange::new(1, 100_000_000_000),
        architecture: String::from("x86_64"),
    };
    let plan = resolve_boot_volume(Resolution {
        request: &request,
        offer: &no_local_type,
        image: unified,
        requested_architecture: "x86_64",
    })
    .expect("Block Storage is available");
    assert!(
        render_plan_line(&plan).contains("no usable local storage"),
        "the instance type's lack of local storage must be reported"
    );

    let local_type = InstanceStorageOffer {
        local: Some(SizeRange::new(10_000_000_000, 40_000_000_000)),
        ..no_local_type
    };
    let sbs_image = ImageFacts {
        size_bytes: 10_000_000_000,
        storage: ImageStorage::new(false, true),
        volume_type: "sbs_snapshot",
    };
    let sbs_plan = resolve_boot_volume(Resolution {
        request: &request,
        offer: &local_type,
        image: sbs_image,
        requested_architecture: "x86_64",
    })
    .expect("Block Storage is available");
    assert!(
        render_plan_line(&sbs_plan).contains("no usable local storage"),
        "the image's lack of local support must be reported"
    );
}

/// Diagnostics print state transitions and each long-running decision point.
#[test]
fn stderr_reporter_prints_transitions_and_decision_points() {
    let reporter = StderrReporter::new(Vec::new());
    reporter.volume_status_polled(&VolumeStatusPoll {
        volume_id: String::from("vol-1"),
        expected: String::from("available"),
        observed: String::from("creating"),
        attempt: 1,
        elapsed: Duration::from_millis(10),
        is_transition: false,
    });
    reporter.volume_status_polled(&VolumeStatusPoll {
        volume_id: String::from("vol-1"),
        expected: String::from("available"),
        observed: String::from("available"),
        attempt: 2,
        elapsed: Duration::from_millis(20),
        is_transition: true,
    });
    reporter.volume_reconciled(&VolumeReconciliation {
        attempt_tag: String::from("mriya-init-abc"),
        volume_id: Some(String::from("vol-1")),
        outcome: ReconciliationOutcome::Deleted,
    });
    reporter.cache_unmounted(&CacheUnmount {
        volume_id: String::from("vol-1"),
        mount_path: String::from("/mriya"),
        verified: true,
        provider_teardown_followed: true,
        provider_teardown_succeeded: Some(true),
        elapsed: Duration::from_millis(30),
    });
    reporter.volume_skipped(&VolumeSkipped {
        volume_id: String::from("vol-cache"),
        reason: String::from("excluded_volume_id"),
    });

    let guard = reporter.writer.lock().expect("lock");
    let text = String::from_utf8(guard.clone()).expect("utf8");
    assert!(
        !text.contains("attempt=1"),
        "non-transition poll printed: {text}"
    );
    for expected in [
        "volume status: volume=vol-1 expected=available observed=available attempt=2",
        "volume reconciliation: attempt_tag=mriya-init-abc volume=vol-1 outcome=deleted",
        "cache unmount: volume=vol-1 mount=/mriya verified=true provider_teardown_followed=true provider_teardown_succeeded=some(true) elapsed_ms=30",
        "janitor skip: volume=vol-cache reason=excluded_volume_id",
    ] {
        assert!(text.contains(expected), "missing `{expected}` in {text}");
    }
}
