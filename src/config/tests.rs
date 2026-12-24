//! Unit tests for command-line source detection.

use rstest::rstest;

use super::volume_id_flag_present;

/// A volume-ID flag is recognized only before the `--` separator.
///
/// The presence of either spelling is enough: the derived loader has already
/// parsed and validated the value by the time this check runs. Arguments after
/// `--` belong to the remote command and must not suppress the file value.
#[rstest]
#[case(&["mriya"], false)]
#[case(&["mriya", "run", "--instance-type", "DEV1-S"], false)]
#[case(&["mriya", "run", "--default-volume-id", "11111111-1111-1111-1111-111111111111"], true)]
#[case(&["mriya", "run", "--default-volume-id=11111111-1111-1111-1111-111111111111"], true)]
#[case(&["mriya", "run", "--", "--default-volume-id", "11111111-1111-1111-1111-111111111111"], false)]
fn volume_id_flag_is_detected_before_the_separator(#[case] args: &[&str], #[case] expected: bool) {
    assert_eq!(
        volume_id_flag_present(args.iter().copied()),
        expected,
        "args: {args:?}"
    );
}
