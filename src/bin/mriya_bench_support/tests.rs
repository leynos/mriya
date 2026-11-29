//! Tests for the benchmark binary's offline helpers and subcommands.
//!
//! These cover the capability-handle reads, the output claim and the two
//! offline subcommands. The paid path is exercised by `tests/bench_cli.rs`,
//! which runs the binary with a cleared environment.

use std::io::Write as _;

use camino::Utf8Path;
use cap_std::{ambient_authority, fs::Dir as StdDir, fs_utf8::Dir};
use mockable::MockEnv;
use tempfile::TempDir;

use super::{
    OPT_IN_ENV,
    OutputClaim,
    OutputPath,
    ReportArgs,
    ValidateArgs,
    exec_report,
    exec_validate,
    open_append,
    paid_run_opt_in,
    parent_handle,
    read_text,
    require_empty,
};

/// Returns a temporary directory and a capability handle on it.
fn temp_dir() -> (TempDir, Dir) {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let utf8 = Utf8Path::from_path(directory.path()).expect("a UTF-8 temporary path");
    let handle =
        Dir::open_ambient_dir(utf8, ambient_authority()).expect("the temporary directory opens");
    (directory, handle)
}

/// Returns the absolute UTF-8 path of `name` inside `directory`.
fn path_of(directory: &TempDir, name: &str) -> String {
    directory
        .path()
        .join(name)
        .to_str()
        .expect("a UTF-8 temporary path")
        .to_owned()
}

/// Writes `contents` to `name` in `handle`.
fn write(handle: &Dir, name: &str, contents: &str) {
    handle.write(name, contents).expect("the file writes");
}

#[test]
fn a_file_is_read_through_its_parent_handle() {
    let (directory, handle) = temp_dir();
    write(&handle, "campaign.txt", "hello");
    assert_eq!(
        read_text(OutputPath(&path_of(&directory, "campaign.txt"))).expect("the file reads"),
        "hello"
    );
}

#[test]
fn a_missing_file_is_reported_with_the_path() {
    let (directory, _handle) = temp_dir();
    let path = path_of(&directory, "missing.txt");
    let error = read_text(OutputPath(&path)).expect_err("the file is absent");
    assert!(error.contains(&path), "{error}");
}

#[test]
fn an_absent_output_file_is_empty() {
    let (directory, _handle) = temp_dir();
    require_empty(OutputPath(&path_of(&directory, "out.jsonl")))
        .expect("an absent file is acceptable");
}

#[test]
fn an_empty_or_blank_output_file_is_empty() {
    let (directory, handle) = temp_dir();
    write(&handle, "empty.jsonl", "");
    write(&handle, "blank.jsonl", " \n\t\n");
    require_empty(OutputPath(&path_of(&directory, "empty.jsonl")))
        .expect("an empty file is acceptable");
    require_empty(OutputPath(&path_of(&directory, "blank.jsonl")))
        .expect("a blank file is acceptable");
}

#[test]
fn an_output_file_holding_records_is_refused() {
    let (directory, handle) = temp_dir();
    write(&handle, "out.jsonl", "{}\n");
    let error = require_empty(OutputPath(&path_of(&directory, "out.jsonl")))
        .expect_err("an existing record set must not be mixed");
    assert!(error.contains("already holds records"), "{error}");
}

#[test]
fn an_output_that_cannot_be_inspected_is_refused() {
    let (directory, _handle) = temp_dir();
    // A directory named like the output file cannot be read as text.
    let parent = StdDir::open_ambient_dir(directory.path(), ambient_authority())
        .expect("the temporary directory opens");
    parent
        .create_dir("out.jsonl")
        .expect("the directory is created");
    let error = require_empty(OutputPath(&path_of(&directory, "out.jsonl")))
        .expect_err("an unreadable output must not be appended to");
    assert!(error.contains("cannot inspect"), "{error}");
}

#[test]
fn opening_for_append_creates_and_preserves_existing_content() {
    let (directory, handle) = temp_dir();
    let path = path_of(&directory, "out.jsonl");
    {
        let mut file = open_append(OutputPath(&path)).expect("the file opens");
        file.write_all(b"one\n").expect("the first write succeeds");
    }
    {
        let mut file = open_append(OutputPath(&path)).expect("the file reopens");
        file.write_all(b"two\n").expect("the second write succeeds");
    }
    let contents = handle.read_to_string("out.jsonl").expect("the file reads");
    assert_eq!(contents, "one\ntwo\n");
}

#[test]
fn a_path_without_a_file_name_is_refused() {
    let error = parent_handle(OutputPath("/")).expect_err("the root names no file");
    assert!(error.contains("names no file"), "{error}");
}

#[test]
fn an_output_claim_excludes_a_second_claim_until_it_is_dropped() {
    let (directory, _handle) = temp_dir();
    let output = path_of(&directory, "out.jsonl");
    let first = OutputClaim::acquire(OutputPath(&output)).expect("the first claim succeeds");
    let error = OutputClaim::acquire(OutputPath(&output)).expect_err("the second claim must fail");
    assert!(error.contains("claimed by a run"), "{error}");
    drop(first);
    let third =
        OutputClaim::acquire(OutputPath(&output)).expect("the claim is released with its guard");
    drop(third);
}

#[test]
fn the_valid_fixture_validates_clean() {
    let records = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/bench/fixtures/valid-campaign.jsonl"
    );
    assert_eq!(
        exec_validate(&ValidateArgs {
            records: records.to_owned()
        }),
        0
    );
}

#[test]
fn a_defective_fixture_is_reported() {
    let records = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/bench/fixtures/defective-campaign.jsonl"
    );
    assert_eq!(
        exec_validate(&ValidateArgs {
            records: records.to_owned()
        }),
        1
    );
}

#[test]
fn an_unreadable_campaign_file_is_reported() {
    let (directory, _handle) = temp_dir();
    assert_eq!(
        exec_validate(&ValidateArgs {
            records: path_of(&directory, "missing.jsonl"),
        }),
        1
    );
}

#[test]
fn a_valid_campaign_prices_against_the_example_sheet() {
    let records = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/bench/fixtures/valid-campaign.jsonl"
    );
    let sheet = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/benchmarks/price-sheet.example.toml"
    );
    assert_eq!(
        exec_report(&ReportArgs {
            records: vec![records.to_owned()],
            price_sheet: sheet.to_owned(),
        }),
        0
    );
}

#[test]
fn a_sheet_without_a_currency_is_reported_by_the_report_command() {
    let records = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/bench/fixtures/valid-campaign.jsonl"
    );
    let (directory, handle) = temp_dir();
    write(&handle, "sheet.toml", "[sheet]\n");
    assert_eq!(
        exec_report(&ReportArgs {
            records: vec![records.to_owned()],
            price_sheet: path_of(&directory, "sheet.toml"),
        }),
        1
    );
}

#[test]
fn the_opt_in_is_read_through_the_environment_boundary() {
    let mut env = MockEnv::new();
    env.expect_string()
        .returning(|key| (key == OPT_IN_ENV).then(|| String::from("1")));
    assert_eq!(paid_run_opt_in(&env).as_deref(), Some("1"));
}

#[test]
fn an_unset_opt_in_is_reported_as_absent() {
    let mut env = MockEnv::new();
    env.expect_string().returning(|_| None);
    assert_eq!(paid_run_opt_in(&env), None);
}

#[test]
fn a_paid_run_without_the_opt_in_is_refused_before_credentials() {
    let campaign = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/benchmarks/campaign.example.toml"
    );
    let (directory, handle) = temp_dir();
    let mut env = MockEnv::new();
    env.expect_string().returning(|_| None);
    let status = super::exec_run_with(
        &super::RunArgs {
            campaign: campaign.to_owned(),
            out: path_of(&directory, "out.jsonl"),
        },
        &env,
    );
    assert_eq!(status, 1);
    assert!(handle.open("out.lock").is_err());
}

#[test]
fn a_paid_run_with_an_unreadable_campaign_is_refused() {
    let (directory, _handle) = temp_dir();
    let mut env = MockEnv::new();
    env.expect_string().returning(|_| Some(String::from("1")));
    let status = super::exec_run_with(
        &super::RunArgs {
            campaign: path_of(&directory, "missing.toml"),
            out: path_of(&directory, "out.jsonl"),
        },
        &env,
    );
    assert_eq!(status, 1);
}

#[test]
fn a_paid_run_that_cannot_claim_its_output_is_refused() {
    let campaign = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/benchmarks/campaign.example.toml"
    );
    let (directory, handle) = temp_dir();
    write(&handle, "out.jsonl.lock", "held");
    let mut env = MockEnv::new();
    env.expect_string().returning(|_| Some(String::from("1")));
    let status = super::exec_run_with(
        &super::RunArgs {
            campaign: campaign.to_owned(),
            out: path_of(&directory, "out.jsonl"),
        },
        &env,
    );
    assert_eq!(status, 1);
}
