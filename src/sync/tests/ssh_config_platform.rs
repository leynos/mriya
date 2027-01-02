//! Platform-independent construction tests for the generated SSH config tree.
//!
//! These tests run on every target, including Windows, and verify the tree is
//! created below the platform temporary directory rather than a hard-coded
//! `/tmp`.

use camino::Utf8PathBuf;

use super::{
    super::{SyncConfig, Syncer},
    fixtures::base_config,
};
use crate::test_support::ScriptedRunner;

/// A syncer constructs its private configuration below the platform temporary
/// directory and creates the generated file.
#[test]
fn syncer_construction_uses_the_platform_temporary_directory() {
    let config = SyncConfig {
        ssh_identity_file: None,
        ..base_config()
    };
    let syncer = Syncer::new(config, ScriptedRunner::new()).expect("the syncer should construct");
    let path = syncer.ssh_config_path();
    let temp = Utf8PathBuf::from_path_buf(std::env::temp_dir())
        .expect("the platform temporary directory should be UTF-8");
    assert!(
        path.starts_with(&temp),
        "the generated config {path} must sit under the platform temp directory {temp}"
    );
    assert!(path.exists(), "the generated config file {path} must exist");
}
