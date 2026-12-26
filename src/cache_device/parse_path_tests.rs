//! Tests for the space-preserving path line.
use proptest::prelude::*;

use super::parse_report;
use crate::cache_device::script::encode_path_line;

#[test]
fn the_path_line_preserves_spaces() {
    let report = parse_report(concat!(
        "MRIYA_CACHE_PATH=/srv/build cache\n",
        "MRIYA_CACHE_STATUS=verified DEVICE=/dev/sdb PATH=/srv/build\n",
    ))
    .expect("status line parses");
    assert_eq!(report.path(), Some("/srv/build cache"));
}

#[test]
fn the_path_line_preserves_a_trailing_space() {
    let report = parse_report(concat!(
        "MRIYA_CACHE_PATH=/srv/cache \n",
        "MRIYA_CACHE_STATUS=verified DEVICE=/dev/sdb\n",
    ))
    .expect("status line parses");
    assert_eq!(report.path(), Some("/srv/cache "));
}

#[test]
fn the_path_line_decodes_escaped_line_breaks_and_backslashes() {
    let report = parse_report(concat!(
        "MRIYA_CACHE_PATH=/srv/build\\cache\\r\\n \n",
        "MRIYA_CACHE_STATUS=verified DEVICE=/dev/sdb\n",
    ))
    .expect("status line parses");
    assert_eq!(report.path(), Some("/srv/build\\cache\r\n "));
}

#[test]
fn the_status_line_path_is_used_when_the_path_line_is_absent() {
    let report = parse_report("MRIYA_CACHE_STATUS=verified DEVICE=/dev/sdb PATH=/mriya\n")
        .expect("status line parses");
    assert_eq!(report.path(), Some("/mriya"));
}

proptest! {
    /// Any path the script encodes occupies one line and decodes back to
    /// the original value.
    #[test]
    fn an_encoded_path_occupies_one_line_and_round_trips(
        path in prop::collection::vec(any::<char>(), 0..64)
            .prop_map(|chars| chars.into_iter().collect::<String>()),
    ) {
        let encoded = encode_path_line(&path);
        prop_assert!(!encoded.contains(['\r', '\n']));
        let output = format!(
            "MRIYA_CACHE_PATH={encoded}\nMRIYA_CACHE_STATUS=verified DEVICE=/dev/sdb\n"
        );
        let report = parse_report(&output).map_err(|err| TestCaseError::fail(err.to_string()))?;
        prop_assert_eq!(report.path(), Some(path.as_str()));
    }
}

proptest! {
    /// A status line carrying a device path marker and an encoded path line
    /// with arbitrary characters, spaces, and a trailing space reports both
    /// fields exactly as emitted.
    #[test]
    fn a_report_round_trips_spaced_paths_and_device_markers(
        path in prop::collection::vec(any::<char>(), 0..32).prop_map(|mut chars| {
            chars.push(' ');
            chars.into_iter().collect::<String>()
        }),
        device in "[A-Za-z0-9_./=-]{1,30}".prop_map(|suffix| format!("/dev/DEVICE={suffix}")),
    ) {
        let encoded = encode_path_line(&path);
        let output = format!(
            "MRIYA_CACHE_PATH={encoded}\nMRIYA_CACHE_STATUS=verified DEVICE={device} PATH=/mriya\n"
        );
        let report = parse_report(&output).map_err(|err| TestCaseError::fail(err.to_string()))?;
        prop_assert_eq!(report.path(), Some(path.as_str()));
        prop_assert_eq!(report.device(), Some(device.as_str()));
    }
}
