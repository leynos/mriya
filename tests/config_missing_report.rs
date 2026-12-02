//! Behavioural test for the binary's missing-credential diagnostic.
//!
//! The binary parses no derived CLI flags, so its missing-value report must
//! name only the environment and configuration-file routes it accepts.

use assert_cmd::cargo::cargo_bin_cmd;
use tempfile::{Builder, TempDir};

/// Without credentials, the binary fails before provisioning and prints a
/// report that omits the derived flags its handwritten parser rejects.
#[test]
fn the_binary_advertises_only_routes_it_accepts() {
    let working_directory = TempDir::new().expect("create working directory");
    let home = TempDir::new().expect("create home directory");
    let config_home = TempDir::new().expect("create config home");
    let config_dirs = TempDir::new().expect("create config dirs");
    let config_file = Builder::new()
        .suffix(".toml")
        .tempfile()
        .expect("create config file");

    let output = cargo_bin_cmd!("mriya")
        .env_clear()
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", config_home.path())
        .env("XDG_CONFIG_DIRS", config_dirs.path())
        .env("MRIYA_CONFIG_PATH", config_file.path())
        .current_dir(working_directory.path())
        .args(["run", "--", "echo", "hello"])
        .output()
        .expect("run the binary");

    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("SCW_SECRET_KEY=<value>"), "{stderr}");
    assert!(stderr.contains("secret_key = \"<value>\""), "{stderr}");
    assert!(!stderr.contains("--secret-key"), "{stderr}");
    assert!(!stderr.contains("--default-project-id"), "{stderr}");
    assert!(!stderr.contains("Command-Line Argument"), "{stderr}");
}
