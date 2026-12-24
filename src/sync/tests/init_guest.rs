//! Unit tests for the sync adapter that implements the init guest formatter.

use mockable::DefaultEnv;

use super::super::Syncer;
use crate::{
    cache_device::{CacheDeviceStatus, parse_report},
    init::FormatFailure,
    test_support::ScriptedRunner,
};

/// Builds a syncer over a scripted runner and the shared test config.
fn syncer(runner: ScriptedRunner) -> Syncer<ScriptedRunner> {
    Syncer::new(super::super::tests::fixtures::base_config(), runner)
        .expect("the fixture sync config should validate")
}

/// Builds a networking target for the scripts; the runner never dials.
fn networking() -> crate::backend::InstanceNetworking {
    crate::backend::InstanceNetworking {
        public_ip: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        ssh_port: 22,
    }
}

/// The adapter requires the formatter's own success token and accepts it.
#[test]
fn formatted_report_is_accepted() {
    let runner = ScriptedRunner::new();
    runner.push_output(
        Some(0),
        "MRIYA_CACHE_STATUS=formatted DEVICE=/dev/sdb PATH=/mriya\n",
        "",
    );
    let syncer = syncer(runner);

    let result = crate::init::GuestFormatter::format_volume(
        &syncer,
        &networking(),
        "11111111-1111-1111-1111-111111111111",
        &DefaultEnv,
    );

    assert!(
        result.is_ok(),
        "a formatted report should succeed: {result:?}"
    );
}

/// A refusal keeps its dedicated variant even when stderr is present.
#[test]
fn a_refusal_keeps_its_variant_when_stderr_is_present() {
    let report = parse_report("MRIYA_CACHE_STATUS=root-disk\n").expect("status parses");
    let failure = super::classify_format_failure(&report, "mkfs diagnostic");

    assert!(
        matches!(failure, FormatFailure::RootDisk { ref message } if message.contains("root-disk"))
    );
}

/// A failed format keeps its stderr diagnostic and maps to protocol failure.
#[test]
fn a_failed_format_includes_stderr() {
    let report =
        parse_report("MRIYA_CACHE_STATUS=format-failed DEVICE=/dev/sdb\n").expect("status parses");
    let failure = super::classify_format_failure(&report, "write error at block 7");

    let FormatFailure::Protocol { message } = failure else {
        panic!("a failed format should carry its diagnostic");
    };
    assert!(message.contains("write error at block 7"), "{message}");
}

/// A missing status line is a protocol failure naming the parse error.
#[test]
fn a_missing_status_line_is_a_protocol_failure() {
    let runner = ScriptedRunner::new();
    runner.push_output(Some(0), "not a status line", "stderr detail");
    let syncer = syncer(runner);

    let failure = crate::init::GuestFormatter::format_volume(
        &syncer,
        &networking(),
        "11111111-1111-1111-1111-111111111111",
        &DefaultEnv,
    )
    .expect_err("missing status must fail");

    let FormatFailure::Protocol { message } = failure else {
        panic!("expected a protocol failure, got {failure:?}");
    };
    assert!(message.contains("stderr detail"), "{message}");
}

/// A transport failure becomes a spawn failure whose message keeps the cause.
#[test]
fn a_spawn_failure_keeps_the_underlying_cause() {
    let failure = super::format_spawn_failure(&crate::sync::SyncError::HomeUnavailable {
        path: String::from("~/keys/id"),
        source: crate::sync::HomeUnavailable,
    });

    let FormatFailure::Spawn { message } = failure else {
        panic!("expected a spawn failure");
    };
    for expected in [
        "~/keys/id",
        "HOME is set to a value that is not valid UTF-8",
        "configure an absolute ssh_identity_file",
    ] {
        assert!(
            message.contains(expected),
            "`{expected}` should appear in the diagnostic: {message}"
        );
    }
}

/// Every typed refusal status maps to its own domain variant.
#[test]
fn refusal_statuses_map_to_domain_variants() {
    for (token, status) in [
        ("not-found", CacheDeviceStatus::NotFound),
        ("ambiguous", CacheDeviceStatus::Ambiguous),
        ("root-disk", CacheDeviceStatus::RootDisk),
        ("root-unknown", CacheDeviceStatus::RootUnknown),
        ("signature-present", CacheDeviceStatus::SignaturePresent),
        ("format-failed", CacheDeviceStatus::FormatFailed),
    ] {
        let report = parse_report(&format!("MRIYA_CACHE_STATUS={token}\n"))
            .expect("status token should parse");
        assert_eq!(report.status(), &status);
        let failure = super::classify_format_failure(&report, "");
        let expected = match token {
            "not-found" => matches!(failure, FormatFailure::DeviceNotFound { .. }),
            "ambiguous" => matches!(failure, FormatFailure::DeviceAmbiguous { .. }),
            "root-disk" => matches!(failure, FormatFailure::RootDisk { .. }),
            "root-unknown" => matches!(failure, FormatFailure::RootUnknown { .. }),
            "signature-present" => matches!(failure, FormatFailure::SignaturePresent { .. }),
            _ => matches!(failure, FormatFailure::Failed { .. }),
        };
        assert!(expected, "{token} mapped to {failure:?}");
    }
}
