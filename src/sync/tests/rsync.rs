//! Tests for rsync argument construction and sync behaviour.

use std::ffi::OsString;

use camino::Utf8Path;
use rstest::rstest;
use tempfile::TempDir;

use super::{super::*, fixtures::base_config};
use crate::test_support::ScriptedRunner;

/// The options every sync passes before its operands.
const COMMON_OPTIONS: [&str; 5] = [
    "-az",
    "--delete",
    "--filter=:- .gitignore",
    "--exclude",
    ".git/",
];

/// Builds the complete local argv the builder must produce.
fn expected_local_args(source: &Utf8Path, destination: &str) -> Vec<OsString> {
    COMMON_OPTIONS
        .into_iter()
        .map(OsString::from)
        .chain([
            OsString::from("--"),
            OsString::from(format!("{source}/")),
            OsString::from(destination),
        ])
        .collect()
}

/// Builds the complete remote argv for the deterministic base configuration.
///
/// The base configuration carries no identity file, so the remote shell holds
/// only the port and the two fixed options and no `HOME` lookup can vary it.
fn expected_remote_args(source: &Utf8Path, destination: &str) -> Vec<OsString> {
    COMMON_OPTIONS
        .into_iter()
        .map(OsString::from)
        .chain([
            OsString::from("--rsh"),
            OsString::from(concat!(
                "\"ssh\" \"-p\" \"2222\" \"-o\" \"BatchMode=yes\" ",
                "\"-o\" \"ConnectTimeout=15\" \"-o\" \"ServerAliveInterval=15\" ",
                "\"-o\" \"ServerAliveCountMax=3\" ",
                "\"-o\" \"StrictHostKeyChecking=no\" ",
                "\"-o\" \"UserKnownHostsFile=/dev/null\"",
            )),
            OsString::from("--"),
            OsString::from(format!("{source}/")),
            OsString::from(destination),
        ])
        .collect()
}

/// A syncer whose remote shell does not depend on the process environment.
fn syncer_without_identity(base_config: SyncConfig) -> Syncer<ScriptedRunner> {
    let config = SyncConfig {
        ssh_identity_file: None,
        ..base_config
    };
    Syncer::new(config, ScriptedRunner::new()).expect("config should validate")
}

fn utf8_temp_dir() -> (TempDir, Utf8PathBuf) {
    let dir = TempDir::new().expect("temp dir");
    let path = Utf8PathBuf::from_path_buf(dir.path().to_path_buf()).expect("utf8 path");
    (dir, path)
}

/// Builds the rsync arguments for a cached transfer of `source`.
///
/// Every cached case shares the same environment and protection, so the helper
/// keeps that policy in one place.
fn cached_args(
    syncer: &Syncer<ScriptedRunner>,
    source: &Utf8Path,
    destination: &SyncDestination,
) -> Vec<OsString> {
    syncer
        .build_rsync_args_with_state(
            source,
            destination,
            &CacheProtection::Attached.state(&mockable::DefaultEnv),
        )
        .expect("args should build")
}

#[rstest]
fn build_rsync_args_local_pins_complete_argv(base_config: SyncConfig) {
    let syncer = syncer_without_identity(base_config);
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };

    let args = cached_args(&syncer, &source, &destination);

    assert_eq!(
        args,
        expected_local_args(&source, "/tmp/dst"),
        "the local argv must keep every option before the terminator"
    );
}

#[rstest]
fn build_rsync_args_remote_pins_complete_argv(base_config: SyncConfig) {
    let syncer = syncer_without_identity(base_config);
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 2222,
        path: Utf8PathBuf::from("/remote"),
    };

    let args = cached_args(&syncer, &source, &destination);

    assert_eq!(
        args,
        expected_remote_args(&source, "ubuntu@1.2.3.4:/remote"),
        "the remote argv must place -- after the --rsh value and before both operands"
    );
}

/// A cwd-relative source whose name begins with `-e` must reach rsync as an
/// operand, not as the `-e`/`--rsh` option.
#[rstest]
fn build_rsync_args_terminates_options_before_option_shaped_source(base_config: SyncConfig) {
    let source_dir = tempfile::Builder::new()
        .prefix("-e")
        .tempdir_in(".")
        .expect("cwd-relative temp dir");
    let name = source_dir
        .path()
        .file_name()
        .expect("temp dir has a name")
        .to_str()
        .expect("temp dir name is UTF-8")
        .to_owned();
    let source = Utf8PathBuf::from(&name);
    assert!(
        source.is_dir(),
        "the fixture must exist relative to the process working directory"
    );

    let syncer = syncer_without_identity(base_config);
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let args = cached_args(&syncer, &source, &destination);

    let terminator = args
        .len()
        .checked_sub(3)
        .expect("the argv ends with --, the source and the destination");
    assert_eq!(
        args.get(terminator),
        Some(&OsString::from("--")),
        "the terminator must be third-last: {args:?}"
    );
    assert_eq!(
        args.get(terminator + 1),
        Some(&OsString::from(format!("{name}/"))),
        "the option-shaped source must be second-last: {args:?}"
    );
    let leading = args
        .get(..terminator)
        .expect("the terminator is inside the argv");
    assert!(
        !leading
            .iter()
            .any(|arg| arg.to_string_lossy().contains(&name)),
        "no option may carry the source name: {args:?}"
    );
}

/// A destination that begins with `-` must also follow the terminator; the
/// builder does not require the destination to exist.
#[rstest]
fn build_rsync_args_keeps_option_shaped_destination_after_terminator(base_config: SyncConfig) {
    let syncer = syncer_without_identity(base_config);
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("-edest"),
    };

    let args = cached_args(&syncer, &source, &destination);

    assert_eq!(
        args.last(),
        Some(&OsString::from("-edest")),
        "the option-shaped destination must be the final operand: {args:?}"
    );
    let terminator = args
        .len()
        .checked_sub(3)
        .expect("the argv ends with --, the source and the destination");
    assert_eq!(
        args.get(terminator),
        Some(&OsString::from("--")),
        "the destination must sit after the terminator: {args:?}"
    );
}

#[rstest]
fn sync_returns_error_on_non_zero_rsync_status(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_failure(12);
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    let err = syncer
        .sync(Utf8Path::new("/"), &destination)
        .expect_err("non-zero rsync should error");
    let SyncError::CommandFailure {
        status,
        status_text,
        ..
    } = err
    else {
        panic!("expected CommandFailure");
    };
    assert_eq!(status, Some(12));
    assert_eq!(status_text, "12");
}

#[rstest]
fn sync_succeeds_on_zero_status(base_config: SyncConfig) {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(base_config, runner).expect("config should validate");
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };
    assert!(syncer.sync(Utf8Path::new("/"), &destination).is_ok());
}

/// Returns every value that follows an `--exclude` option.
fn exclusions(args: &[OsString]) -> Vec<String> {
    args.windows(2)
        .filter(|pair| pair.first() == Some(&OsString::from("--exclude")))
        .filter_map(|pair| pair.get(1))
        .map(|value| value.to_string_lossy().into_owned())
        .collect()
}

/// Runs the builder for `mount` against `remote_path`.
fn remote_exclusions_with(
    mount: &str,
    remote_path: &str,
    base_config: SyncConfig,
) -> (Vec<String>, Vec<OsString>) {
    let config = SyncConfig {
        remote_path: String::from(remote_path),
        volume_mount_path: String::from(mount),
        ssh_identity_file: None,
        ..base_config
    };
    let syncer = Syncer::new(config, ScriptedRunner::new()).expect("config should validate");
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Remote {
        user: String::from("ubuntu"),
        host: String::from("1.2.3.4"),
        port: 2222,
        path: Utf8PathBuf::from(remote_path),
    };
    let args = cached_args(&syncer, &source, &destination);
    (exclusions(&args), args)
}

/// Runs the builder for `mount` against the remote `/work` destination.
fn remote_exclusions(mount: &str, base_config: SyncConfig) -> (Vec<String>, Vec<OsString>) {
    remote_exclusions_with(mount, "/work", base_config)
}

/// A cache mounted below the remote destination is excluded by name.
#[rstest]
fn build_rsync_args_excludes_a_nested_cache_mount(base_config: SyncConfig) {
    let (exclusions, args) = remote_exclusions("/work/cache", base_config);
    assert_eq!(exclusions, vec![".git/", "/cache"], "argv: {args:?}");
}

/// Equivalent spellings of the mount path still produce the exclusion.
#[rstest]
#[case::dot_component("/work/./cache")]
#[case::trailing_dot("/work/cache/.")]
#[case::trailing_separator("/work/cache/")]
fn build_rsync_args_normalizes_the_mount_path(base_config: SyncConfig, #[case] mount: &str) {
    let (exclusions, args) = remote_exclusions(mount, base_config);
    assert_eq!(exclusions, vec![".git/", "/cache"], "argv: {args:?}");
}

/// An equivalent destination spelling still protects a cache below it.
#[rstest]
fn build_rsync_args_normalizes_the_destination_path(base_config: SyncConfig) {
    let (exclusions, args) = remote_exclusions_with("/work/cache", "/work/.", base_config);
    assert_eq!(exclusions, vec![".git/", "/cache"], "argv: {args:?}");
}

/// A mount below a different destination must not be excluded.
#[rstest]
fn build_rsync_args_omits_the_cache_exclusion_elsewhere(base_config: SyncConfig) {
    let config = SyncConfig {
        remote_path: String::from("/work"),
        volume_mount_path: String::from("/work/cache"),
        ssh_identity_file: None,
        ..base_config
    };
    let syncer = Syncer::new(config, ScriptedRunner::new()).expect("config should validate");
    let (_source_dir, source) = utf8_temp_dir();
    let destination = SyncDestination::Local {
        path: Utf8PathBuf::from("/tmp/dst"),
    };

    let args = cached_args(&syncer, &source, &destination);

    assert!(
        !args
            .iter()
            .any(|arg| arg.to_string_lossy().contains("/cache")),
        "a local destination has no remote cache mount: {args:?}"
    );
}

/// Rsync wildcard characters in a mount name are escaped literally.
#[rstest]
#[case("/work/cache[1]", "/cache\\[1]")]
#[case("/work/cache*", "/cache\\*")]
#[case("/work/cache?x", "/cache\\?x")]
#[case("/work/cache\\name", "/cache\\name")]
#[case("/work/cache\\name[1]", "/cache\\\\name\\[1]")]
fn build_rsync_args_escapes_literal_wildcards(
    base_config: SyncConfig,
    #[case] mount: &str,
    #[case] expected: &str,
) {
    let (exclusions, args) = remote_exclusions(mount, base_config);
    assert_eq!(
        exclusions,
        vec![String::from(".git/"), String::from(expected)],
        "argv: {args:?}"
    );
}
