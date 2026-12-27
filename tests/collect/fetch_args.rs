//! Argument-shape tests for the reverse rsync transfer.
//!
//! These tests pin the exact rsync flags collection relies on: secluded
//! arguments, relative paths with a `/./` anchor, safe links, an I/O timeout,
//! a collection-only SSH `ConnectTimeout`, and no `--delete` or `.gitignore`
//! filter. They also prove a relative local destination is refused before any
//! command runs.

use std::net::{IpAddr, Ipv4Addr};

use anyhow::{Result, anyhow};
use camino::Utf8Path;
use mriya::{
    InstanceNetworking,
    sync::{
        COLLECTION_CONNECT_TIMEOUT_SECONDS,
        COLLECTION_IO_TIMEOUT_SECONDS,
        SyncConfig,
        SyncError,
        Syncer,
    },
    test_support::ScriptedRunner,
};
use rstest::rstest;

use super::double::FsRunner;

/// A base configuration with no identity file, keeping the remote shell
/// independent of the caller's `HOME`.
fn config() -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: None,
        volume_mount_path: String::from("/mriya"),
        route_build_caches: false,
        create_cache_directories: false,
    }
}

/// Loopback networking for the transfer.
fn networking() -> InstanceNetworking {
    InstanceNetworking {
        public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ssh_port: 2222,
    }
}

/// Parses the decoded `--rsh` tokens from an rsync argument vector.
fn rsh_tokens(args: &[std::ffi::OsString]) -> Result<Vec<String>> {
    let position = args
        .iter()
        .position(|arg| arg.to_str() == Some("--rsh"))
        .ok_or_else(|| anyhow!("rsync arguments contain --rsh"))?;
    let encoded = args
        .get(position + 1)
        .and_then(|arg| arg.to_str())
        .ok_or_else(|| anyhow!("--rsh has a value"))?;
    Ok(decode_remote_shell(encoded))
}

/// A minimal reference decoder for rsync's remote-shell string, matching the
/// encoder wrapped every token in double quotes.
fn decode_remote_shell(encoded: &str) -> Vec<String> {
    let mut decoder = ShellDecoder::default();
    let mut chars = encoded.chars().peekable();
    while let Some(ch) = chars.next() {
        let skip_next = decoder.consume(ch, chars.peek().copied());
        if skip_next {
            chars.next();
        }
    }
    decoder.finish()
}

/// Incremental decoder for rsync's quoted remote-shell string.
#[derive(Default)]
struct ShellDecoder {
    /// Completed tokens.
    tokens: Vec<String>,
    /// Token currently being assembled.
    current: String,
    /// Whether the decoder is inside a double-quoted run.
    in_quotes: bool,
}

impl ShellDecoder {
    /// Consumes one character and reports whether the following character is
    /// already accounted for (the second quote of an escaped quote).
    fn consume(&mut self, ch: char, peek: Option<char>) -> bool {
        match ch {
            '"' if self.in_quotes && peek == Some('"') => {
                self.current.push('"');
                true
            }
            '"' => {
                self.in_quotes = !self.in_quotes;
                false
            }
            ' ' if !self.in_quotes => {
                self.flush();
                false
            }
            other => {
                self.current.push(other);
                false
            }
        }
    }

    /// Completes the current token when it is non-empty.
    fn flush(&mut self) {
        if !self.current.is_empty() {
            self.tokens.push(std::mem::take(&mut self.current));
        }
    }

    /// Returns the decoded tokens, flushing any unterminated current token.
    fn finish(mut self) -> Vec<String> {
        self.flush();
        self.tokens
    }
}

#[test]
fn fetch_uses_the_reverse_transfer_flags_and_remote_anchor() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");

    syncer
        .fetch(&networking(), "results", Utf8Path::new("/tmp/abs-dest"))
        .expect("the scripted fetch succeeds");

    let invocations = runner.invocations();
    let invocation = invocations.first().expect("one rsync call");
    assert_eq!(invocation.program, "rsync");
    let args: Vec<String> = invocation
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    for flag in [
        "-a",
        "-s",
        "--relative",
        "--safe-links",
        &format!("--timeout={COLLECTION_IO_TIMEOUT_SECONDS}"),
        "--rsh",
        "--",
    ] {
        assert!(
            args.iter().any(|arg| arg == flag),
            "expected `{flag}` in {args:?}"
        );
    }
    assert!(
        !args.iter().any(|arg| arg == "--delete"),
        "collection must not delete: {args:?}"
    );
    assert!(
        !args.iter().any(|arg| arg.contains(".gitignore")),
        "collection must not apply the workspace filter: {args:?}"
    );
    let terminator = args.iter().position(|arg| arg == "--").expect("-- present");
    assert_eq!(
        args.get(terminator + 1).map(String::as_str),
        Some("ubuntu@127.0.0.1:/remote/./results"),
        "the remote operand must carry the /./ anchor without a doubled slash"
    );
    assert_eq!(
        args.get(terminator + 2).map(String::as_str),
        Some("/tmp/abs-dest"),
        "the local destination must be absolute"
    );
}

#[test]
fn fetch_adds_a_collection_only_connect_timeout_after_the_shared_options() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");

    syncer
        .fetch(&networking(), "results", Utf8Path::new("/tmp/abs-dest"))
        .expect("the scripted fetch succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("rsync called");
    let tokens = rsh_tokens(&invocation.args).expect("--rsh tokens are present");
    let connect = format!("ConnectTimeout={COLLECTION_CONNECT_TIMEOUT_SECONDS}");
    let Some(position) = tokens.iter().position(|token| *token == connect) else {
        panic!("ConnectTimeout must be passed as an option value: {tokens:?}");
    };
    assert_eq!(
        tokens.get(position.wrapping_sub(1)).map(String::as_str),
        Some("-o"),
        "ConnectTimeout must be an -o option value"
    );
    let last_shared = tokens
        .iter()
        .rposition(|token| token == "UserKnownHostsFile=/dev/null")
        .expect("the shared option is present");
    assert!(
        position > last_shared,
        "the collection timeout follows the shared options: {tokens:?}"
    );
}

#[test]
fn fetch_brackets_an_ipv6_host_in_the_remote_operand() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let mut v6 = networking();
    v6.public_ip = "2001:db8::1".parse().expect("IPv6 address");

    syncer
        .fetch(&v6, "results", Utf8Path::new("/tmp/abs-dest"))
        .expect("the scripted fetch succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("rsync called");
    let args: Vec<String> = invocation
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let terminator = args.iter().position(|arg| arg == "--").expect("-- present");
    assert_eq!(
        args.get(terminator + 1).map(String::as_str),
        Some("ubuntu@[2001:db8::1]:/remote/./results"),
        "an IPv6 host must be bracketed before the rsync path separator"
    );
}

#[test]
fn fetch_absolute_anchors_the_guest_path_below_the_destination() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");

    syncer
        .fetch_absolute(
            &networking(),
            "/tmp/mriya-collect-0.sha256",
            Utf8Path::new("/tmp/dest"),
        )
        .expect("the scripted fetch succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("rsync called");
    let args: Vec<String> = invocation
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let terminator = args.iter().position(|arg| arg == "--").expect("-- present");
    assert_eq!(
        args.get(terminator + 1).map(String::as_str),
        Some("ubuntu@127.0.0.1:/./tmp/mriya-collect-0.sha256"),
        "an absolute guest file mirrors below the destination via /./"
    );
}

#[test]
fn fetch_rejects_a_relative_local_destination_before_running_anything() {
    let runner = ScriptedRunner::new();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");

    let error = syncer
        .fetch(&networking(), "results", Utf8Path::new("relative/dest"))
        .expect_err("a relative destination must be refused");

    assert!(
        matches!(error, SyncError::NonAbsoluteDestination { .. }),
        "expected NonAbsoluteDestination, got {error:?}"
    );
    assert!(
        runner.invocations().is_empty(),
        "no rsync call may run for a relative destination"
    );
}

#[rstest]
#[case::non_zero_status(Some(23), "", "rsync: connection reset by peer\n", "23")]
#[case::missing_status(None, "", "killed by signal", "unknown")]
fn a_failed_transfer_status_is_a_command_failure(
    #[case] code: Option<i32>,
    #[case] stdout: &str,
    #[case] stderr: &str,
    #[case] expected_text: &str,
) {
    let runner = ScriptedRunner::new();
    runner.push_output(code, stdout, stderr);
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");

    let error = syncer
        .fetch(&networking(), "results", Utf8Path::new("/tmp/abs-dest"))
        .expect_err("a non-zero rsync must fail");

    match error {
        SyncError::CommandFailure {
            program,
            status,
            status_text,
            stderr: actual_stderr,
        } => {
            assert_eq!(program, "rsync");
            assert_eq!(status, code);
            assert_eq!(status_text, expected_text);
            assert_eq!(actual_stderr, stderr);
        }
        other => panic!("expected CommandFailure, got {other:?}"),
    }
}

#[test]
fn fetch_escapes_remote_wildcard_metacharacters() {
    let runner = ScriptedRunner::new();
    runner.push_success();
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");

    syncer
        .fetch(&networking(), "results[1]", Utf8Path::new("/tmp/abs-dest"))
        .expect("the scripted fetch succeeds");

    let invocation = runner
        .invocations()
        .into_iter()
        .next()
        .expect("rsync called");
    let args: Vec<String> = invocation
        .args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let terminator = args.iter().position(|arg| arg == "--").expect("-- present");
    assert_eq!(
        args.get(terminator + 1).map(String::as_str),
        Some("ubuntu@127.0.0.1:/remote/./results\\[1]"),
        "metacharacters must be escaped so the remote rsync takes the literal path"
    );
}

#[test]
fn the_filesystem_double_receives_the_real_arguments() {
    let runner = FsRunner::new("/remote").expect("double creates");
    runner
        .write_file("results/a.txt", b"hello")
        .expect("file writes");
    let syncer = Syncer::new(config(), runner.clone()).expect("config validates");
    let destination_temp = tempfile::TempDir::new().expect("temp dir");
    let destination = camino::Utf8PathBuf::from_path_buf(destination_temp.path().to_path_buf())
        .expect("UTF-8 path");

    syncer
        .fetch(&networking(), "results", &destination)
        .expect("the double copy succeeds");

    assert_eq!(runner.rsync_calls(), 1);
    let dest_dir =
        cap_std::fs_utf8::Dir::open_ambient_dir(&destination, cap_std::ambient_authority())
            .expect("destination opens");
    assert_eq!(
        dest_dir.read("results/a.txt").expect("copied file reads"),
        b"hello"
    );
}
