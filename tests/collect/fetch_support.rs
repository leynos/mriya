//! Shared setup for reverse-transfer argument and filter-rule tests.

use std::ffi::OsString;

use camino::{Utf8Path, Utf8PathBuf};
use cap_std::{ambient_authority, fs_utf8::Dir};
use mriya::{InstanceNetworking, sync::SyncConfig};
use tempfile::TempDir;

/// A base configuration with no identity file, keeping the remote shell
/// independent of the caller's `HOME`.
pub(super) fn config() -> SyncConfig {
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
pub(super) fn networking() -> InstanceNetworking {
    InstanceNetworking {
        public_ip: std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        ssh_port: 2222,
    }
}

/// Builds a temporary destination directory that stays alive with its path.
pub(super) fn temp_destination() -> (TempDir, Utf8PathBuf) {
    let temp = TempDir::new().expect("temp dir");
    let path = Utf8PathBuf::from_path_buf(temp.path().to_path_buf()).expect("UTF-8 path");
    (temp, path)
}

/// Reads the string arguments of one recorded invocation.
pub(super) fn string_args(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
}

/// Returns the sorted entries remaining in `destination`.
pub(super) fn destination_entries(destination: &Utf8Path) -> Vec<String> {
    let directory =
        Dir::open_ambient_dir(destination, ambient_authority()).expect("destination opens");
    let mut names: Vec<String> = directory
        .entries()
        .expect("entries read")
        .map(|entry| entry.expect("entry reads").file_name().expect("UTF-8 name"))
        .collect();
    names.sort();
    names
}
