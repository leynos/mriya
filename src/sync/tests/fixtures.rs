//! Shared fixtures for sync module tests.
//!
//! These fixtures are used across multiple sync test modules. Keeping them in
//! one place avoids duplication and ensures the test suite stays consistent.

use std::{
    ffi::OsString,
    net::{IpAddr, Ipv4Addr},
};

use rstest::fixture;

use super::super::{util::decode_remote_shell, *};
use crate::backend::InstanceNetworking;

#[fixture]
pub fn base_config() -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote/path"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: Some(String::from("~/.ssh/id_ed25519")),
        volume_mount_path: String::from("/mriya"),
        route_build_caches: true,
        create_cache_directories: true,
        ssh_access: SshAccessSetting::ProjectKey,
        ssh_identities_only: false,
    }
}

#[fixture]
pub fn networking() -> InstanceNetworking {
    InstanceNetworking {
        public_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        ssh_port: 2222,
    }
}

/// Returns the decoded tokens of the `--rsh` value in an rsync argument list.
///
/// The rsync arguments carry the remote shell as one opaque string, so tests
/// that care about what the transport receives decode it with the reference
/// parser rather than matching substrings whose position quoting can move.
///
/// # Panics
///
/// Panics when the list has no `--rsh` value or the value is not valid rsync
/// remote-shell syntax. Both are test-arrangement failures rather than
/// verdicts about production behaviour.
pub fn decoded_remote_shell(args: &[OsString]) -> Vec<String> {
    let position = args
        .iter()
        .position(|arg| arg.to_str() == Some("--rsh"))
        .expect("rsync arguments should contain --rsh");
    let encoded = args
        .get(position + 1)
        .expect("--rsh should be followed by its value")
        .to_string_lossy();

    decode_remote_shell(encoded.as_ref()).expect("the --rsh value should parse")
}
