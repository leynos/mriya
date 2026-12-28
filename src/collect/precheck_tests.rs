//! Unit tests for workspace boundary command construction.

use super::{boundary_check_command, cumulative_prefixes};
use crate::collect::CollectPath;

#[test]
fn the_boundary_command_checks_every_cumulative_prefix_in_order() {
    let path = CollectPath::parse("results/link/file.txt").expect("valid path");

    let command = boundary_check_command(&path);

    let expected = ["./results", "./results/link", "./results/link/file.txt"];
    let mut search_from = 0;
    for prefix in expected {
        let found = command
            .get(search_from..)
            .and_then(|rest| rest.find(prefix))
            .unwrap_or_else(|| panic!("expected `{prefix}` in {command}"));
        search_from += found + prefix.len();
    }
    assert!(
        command.contains("exit 42"),
        "a symbolic link component must use the sentinel status: {command}"
    );
}

#[test]
fn the_boundary_command_shell_escapes_difficult_names() {
    let path = CollectPath::parse("results dir/it's[1]/data").expect("valid path");

    let command = boundary_check_command(&path);

    assert!(
        command.contains("'./results dir/it'\\''s[1]'"),
        "the prefix must be one shell-escaped operand: {command}"
    );
}

#[test]
fn cumulative_prefixes_stop_at_the_declared_path() {
    let path = CollectPath::parse("results/link").expect("valid path");

    assert_eq!(
        cumulative_prefixes(&path),
        vec![String::from("results"), String::from("results/link")]
    );
}
