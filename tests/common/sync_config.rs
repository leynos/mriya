//! Shared sync configuration fixture for behavioural tests.

use mriya::sync::SyncConfig;

pub fn sync_config() -> SyncConfig {
    SyncConfig {
        rsync_bin: String::from("rsync"),
        ssh_bin: String::from("ssh"),
        ssh_user: String::from("ubuntu"),
        remote_path: String::from("/remote"),
        ssh_batch_mode: true,
        ssh_strict_host_key_checking: false,
        ssh_known_hosts_file: String::from("/dev/null"),
        ssh_identity_file: Some(String::from("~/.ssh/id_ed25519")),
        volume_mount_path: String::from("/mriya"),
        route_build_caches: true,
        create_cache_directories: true,
        ssh_access: mriya::sync::SshAccessSetting::ProjectKey,
        ssh_identities_only: false,
    }
}
