//! Structural classification tests for recorded run invocations.
//!
//! A requested workload is matched by its wrapper and exact command, not by
//! substrings, so workloads that mention `umount`, `mount /dev/vdb`, `sync`,
//! or `boot-finished` stay distinct from the auxiliary SSH calls around them.

use std::ffi::OsString;

use mriya::test_support::CommandInvocation;
use shell_escape::unix::escape;

use super::invocation_steps::{InvocationRole, classify_invocation};

/// The SSH program name the scenarios use.
const SSH: &str = "ssh";

/// The production cloud-init readiness poll payload.
const CLOUD_INIT: &str = "sudo test -f /var/lib/cloud/instance/boot-finished";

/// A production-shaped cache mount payload.
const MOUNT: &str = concat!(
    "if mountpoint -q /mriya 2>/dev/null; then status=0; else ",
    "sudo mkdir -p /mriya && sudo mount /dev/vdb /mriya; status=$?; ",
    "if mountpoint -q /mriya 2>/dev/null; then status=0; ",
    "elif [ \"$status\" -eq 0 ]; then status=1; fi; fi; ",
    "if [ \"$status\" -eq 255 ]; then exit 1; fi; ",
    "exit \"$status\""
);

/// The production cache release payload for the default mount path.
const CACHE_RELEASE: &str = "sync; if mountpoint -q /mriya; then sudo umount /mriya; fi";

/// Builds an SSH invocation with `payload` as the last argument.
fn ssh(payload: &str) -> CommandInvocation {
    CommandInvocation {
        program: String::from(SSH),
        args: vec![OsString::from("host"), OsString::from(payload.to_owned())],
    }
}

/// Classifies `payload` for the requested `command`.
fn role(payload: &str, command: &str) -> InvocationRole {
    classify_invocation(&ssh(payload), SSH, command)
}

/// Auxiliary calls keep their own roles by their complete payload structure.
#[test]
fn auxiliary_calls_keep_distinct_roles() {
    assert_eq!(role("true", "echo ok"), InvocationRole::Probe);
    assert_eq!(role(CLOUD_INIT, "echo ok"), InvocationRole::CloudInit);
    assert_eq!(role(MOUNT, "echo ok"), InvocationRole::Mount);
    assert_eq!(role(CACHE_RELEASE, "echo ok"), InvocationRole::CacheRelease);
    assert_eq!(role("unrecognized", "echo ok"), InvocationRole::OtherSsh);
}

/// Workloads that share words with auxiliary payloads are remote commands.
#[test]
fn workloads_are_not_confused_with_auxiliary_calls() {
    for command in [
        "echo umount",
        "sync",
        "umount",
        "umount /dev/vdb",
        "echo boot-finished",
    ] {
        for prefix in [
            String::from("cd '/remote/path' && "),
            String::from(
                "if mountpoint -q /mriya 2>/dev/null; then \
                 export CARGO_HOME=/mriya/cargo; fi; cd '/remote/path' && ",
            ),
        ] {
            let payload = format!("{prefix}{command}");
            assert_eq!(
                role(&payload, command),
                InvocationRole::RemoteCommand,
                "{payload:?} must be classified as the requested workload"
            );
        }
    }
}

/// A workload containing an apostrophe survives the shell-escape decoder.
#[test]
fn a_workload_with_an_apostrophe_is_classified_as_the_remote_command() {
    let command = "echo 'ok'";
    let wrapped = format!("cd /remote/path && {command}");
    let escaped = escape(wrapped.as_str().into());
    let payload = format!(
        concat!(
            "sh -c {escaped}; mriya_status=$?; ",
            "printf '\\n__MRIYA_COMPLETION__:%s:%s\\n' nonce \"$mriya_status\" >&2; ",
            "exit 0"
        ),
        escaped = escaped
    );

    assert_eq!(
        role(&payload, command),
        InvocationRole::RemoteCommand,
        "{payload:?} must be classified as the requested workload"
    );
}
