//! Real-rsync regression tests for the remote-shell argument boundary.
//!
//! `build_remote_shell` hands rsync one command string, and rsync parses it
//! itself before executing the transport. These tests run a real `rsync`
//! against a shell shim that records the exact argv it receives, so the
//! encoding is verified against the parser that matters rather than against a
//! reimplementation of it.
//!
//! `rsync` is a prerequisite. A missing binary fails the test with installation
//! guidance instead of skipping the proof.

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{
    ambient_authority,
    fs::{Permissions, PermissionsExt as _},
    fs_utf8::Dir,
};
use mriya::sync::{SyncConfig, SyncDestination, SyncError, Syncer};
use rstest::rstest;
use tempfile::TempDir;

/// The hostname handed to the transport. The `.invalid` top-level domain is
/// reserved by RFC 2606 and can never resolve, so a shim that failed to
/// intercept the call could not reach a real host.
const DUMMY_HOST: &str = "mriya-transport.invalid";
/// The SSH port handed to the transport and checked in its argv.
const DUMMY_PORT: u16 = 2222;
/// The remote user in the rsync destination, which rsync passes as `-l user`.
const SSH_USER: &str = "ubuntu";
/// The argv-recording transport shim.
///
/// `$0` names the script path, so the capture lives beside the shim even when
/// that path contains a space or a quote. Each argument is written
/// NUL-delimited, because an argument may legitimately contain whitespace.
const SHIM_SCRIPT: &str = r#"#!/bin/sh
capture="$0.argv"
: > "$capture"
printf '%s\0' "$0" >> "$capture"
for argument in "$@"; do
  printf '%s\0' "$argument" >> "$capture"
done
printf 'mriya rsh transport shim\n' >&2
exit 42
"#;

/// A transport shim and the temporary tree that owns it.
struct Shim {
    /// Capability over the temporary root, used to read the capture file
    /// without bypassing the repository's filesystem policy.
    dir: Dir,
    /// Keeps the temporary tree alive for the test's lifetime.
    _temp: TempDir,
    /// Absolute path to the shim, under a directory containing a space and a
    /// single quote, so the executable token itself exercises the encoding.
    path: Utf8PathBuf,
    /// File the shim writes its captured argv to, NUL-delimited.
    capture: Utf8PathBuf,
    /// Capture file path relative to [`Shim::dir`].
    capture_name: Utf8PathBuf,
    /// The temporary root, for tests that need a marker path inside it.
    root: Utf8PathBuf,
}

impl Shim {
    /// Writes the shim into a new temporary tree.
    fn new() -> Result<Self, String> {
        let temp = TempDir::new().map_err(|error| format!("creating the shim tree: {error}"))?;
        let root = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
            .map_err(|path| format!("the shim tree is not UTF-8: {}", path.display()))?;
        let dir = Dir::open_ambient_dir(&root, ambient_authority())
            .map_err(|error| format!("opening the shim tree: {error}"))?;
        let shim_dir = "shim dir's";
        dir.create_dir(shim_dir)
            .map_err(|error| format!("creating {shim_dir}: {error}"))?;
        let script = format!("{shim_dir}/fake-ssh");
        dir.write(&script, SHIM_SCRIPT)
            .map_err(|error| format!("writing the shim: {error}"))?;
        dir.set_permissions(&script, Permissions::from_mode(0o755))
            .map_err(|error| format!("making the shim executable: {error}"))?;

        let capture_name = Utf8PathBuf::from(format!("{script}.argv"));
        let path = root.join(&script);
        let capture = root.join(&capture_name);
        Ok(Self {
            dir,
            _temp: temp,
            path,
            capture,
            capture_name,
            root,
        })
    }

    /// Reads the argv the shim recorded.
    ///
    /// # Panics
    ///
    /// Panics when the capture file is absent, which is how a shim that was
    /// never executed fails the test rather than passing with no evidence, or
    /// when a recorded argument is not UTF-8.
    fn captured_arguments(&self) -> Vec<String> {
        let bytes = match self.dir.read(&self.capture_name) {
            Ok(bytes) => bytes,
            Err(error) => panic!(
                "the transport shim should have recorded its arguments at {}: {error}",
                self.capture
            ),
        };
        let mut parts: Vec<&[u8]> = bytes.split(|byte| *byte == 0).collect();
        if parts.last().is_some_and(|part| part.is_empty()) {
            parts.pop();
        }
        parts
            .into_iter()
            .map(|part| {
                let Ok(argument) = String::from_utf8(part.to_vec()) else {
                    panic!("a captured transport argument is not UTF-8");
                };
                argument
            })
            .collect()
    }
}

/// One pathological combination of identity and known-hosts values.
///
/// Grouping the two strings keeps the helpers' argument lists from becoming
/// string-heavy as the case matrix grows.
struct TransportCase<'a> {
    /// Configured SSH identity file.
    identity: &'a str,
    /// Configured known-hosts value, after placeholder expansion.
    known_hosts: &'a str,
}

/// The arguments the shim must receive: its own path, the shared SSH options
/// in order, then rsync's destination arguments.
///
/// The tail after the host is generated by rsync and changes with its version,
/// so this function deliberately stops at the options `common_ssh_options`
/// owns.
fn expected_transport_arguments(shim: &Shim, case: &TransportCase<'_>) -> Vec<String> {
    vec![
        shim.path.to_string(),
        String::from("-p"),
        DUMMY_PORT.to_string(),
        String::from("-i"),
        String::from(case.identity),
        String::from("-o"),
        String::from("BatchMode=yes"),
        String::from("-o"),
        String::from("ConnectTimeout=15"),
        String::from("-o"),
        String::from("ServerAliveInterval=15"),
        String::from("-o"),
        String::from("ServerAliveCountMax=3"),
        String::from("-o"),
        String::from("StrictHostKeyChecking=no"),
        String::from("-o"),
        format!("UserKnownHostsFile={}", case.known_hosts),
    ]
}

/// Builds the syncer configuration under test.
fn config_for(shim: &Shim, case: &TransportCase<'_>) -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: shim.path.to_string(),
        ssh_user: String::from(SSH_USER),
        remote_path: String::from("/remote"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from(case.known_hosts),
        ssh_identity_file: Some(String::from(case.identity)),
        volume_mount_path: String::from("/mriya"),
        route_build_caches: true,
        create_cache_directories: true,
    }
}

/// Creates a temporary source tree containing one payload file.
///
/// The directory is returned so the caller keeps it alive for the sync.
///
/// # Errors
///
/// Returns a message naming the step that failed when the temporary tree or
/// its payload cannot be created.
fn source_tree() -> Result<(TempDir, Utf8PathBuf), String> {
    let temp = TempDir::new().map_err(|error| format!("creating the source tree: {error}"))?;
    let source = Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| format!("the source path is not UTF-8: {}", path.display()))?;
    Dir::open_ambient_dir(&source, ambient_authority())
        .map_err(|error| format!("opening the source tree: {error}"))?
        .write("payload.txt", "payload")
        .map_err(|error| format!("writing the source file: {error}"))?;
    Ok((temp, source))
}

/// The remote destination shared by every transport case.
fn dummy_destination() -> SyncDestination {
    SyncDestination::Remote {
        user: String::from(SSH_USER),
        host: String::from(DUMMY_HOST),
        port: DUMMY_PORT,
        path: Utf8PathBuf::from("/remote"),
    }
}

/// Asserts that rsync itself failed, which is how the shim's exit is observed.
fn assert_rsync_failed(result: &Result<(), SyncError>) {
    match result {
        Err(SyncError::CommandFailure { program, .. }) => {
            assert_eq!(program, "rsync", "the failing program should be rsync");
        }
        Err(SyncError::Spawn { program, message }) => panic!(
            "the transport regression test needs a real rsync binary on PATH; install \
             rsync (for example with `sudo apt-get install rsync`) and retry. Spawning \
             `{program}` failed: {message}"
        ),
        Ok(()) => panic!("rsync should fail after the shim exits 42"),
        Err(other) => panic!("rsync should fail after the shim exits 42, got {other:?}"),
    }
}

/// Asserts what the transport received and that the injection had no effect.
fn assert_transport_arguments(shim: &Shim, case: &TransportCase<'_>, marker: &Utf8Path) {
    let captured = shim.captured_arguments();
    let expected = expected_transport_arguments(shim, case);
    let Some(prefix) = captured.get(..expected.len()) else {
        panic!(
            "the transport should receive at least the expected {} arguments, got {}",
            expected.len(),
            captured.len()
        );
    };
    assert_eq!(
        prefix,
        expected.as_slice(),
        "the transport should receive each configured value as one argument"
    );

    assert_eq!(
        captured
            .iter()
            .filter(|argument| argument.as_str() == DUMMY_HOST)
            .count(),
        1,
        "the dummy host should be exactly one argument: {captured:?}"
    );
    assert_eq!(
        captured
            .iter()
            .filter(|argument| argument.as_str() == "-o")
            .count(),
        6,
        "each configured -o option should reach the transport exactly once: {captured:?}"
    );
    assert!(
        !captured
            .iter()
            .any(|argument| argument == "ProxyCommand=" || argument.starts_with("ProxyCommand=")),
        "an injected ProxyCommand must never become its own argument: {captured:?}"
    );
    assert!(
        !marker.exists(),
        "the injection marker must not be created: {marker}"
    );
}

/// Values that used to split into extra SSH arguments when the remote shell
/// joined raw tokens with spaces.
#[rstest]
#[case::spaces("/keys/key with space", "/known hosts/known hosts file")]
#[case::single_quotes("/keys/it's", "/known hosts/it's")]
#[case::embedded_double_quotes("/keys/a\"b", "/known \"hosts\"")]
#[case::trailing_double_quote("/keys/a\"", "/known hosts\"")]
#[case::backslashes("/keys/back\\slash", "/known\\hosts")]
#[case::tabs("/keys/key\tname", "/known\thosts")]
#[case::proxy_command_in_identity(
    "/keys/k -o ProxyCommand=touch {marker}",
    "/known hosts/known hosts file"
)]
#[case::proxy_command_in_known_hosts("/keys/key", "/keys/k -o ProxyCommand=touch {marker}")]
fn pathological_values_reach_the_transport_as_single_arguments(
    #[case] identity_template: &str,
    #[case] known_hosts_template: &str,
) -> Result<(), String> {
    let shim = Shim::new().expect("the shim fixture should be created");
    let marker = shim.root.join("injection-marker");
    let identity = identity_template.replace("{marker}", marker.as_str());
    let known_hosts = known_hosts_template.replace("{marker}", marker.as_str());
    let case = TransportCase {
        identity: &identity,
        known_hosts: &known_hosts,
    };
    let syncer =
        Syncer::with_process_runner(config_for(&shim, &case)).expect("config should validate");
    let (_source_temp, source) = source_tree()?;

    let result = syncer.sync(&source, &dummy_destination());

    assert_rsync_failed(&result);
    assert_transport_arguments(&shim, &case, &marker);
    Ok(())
}
