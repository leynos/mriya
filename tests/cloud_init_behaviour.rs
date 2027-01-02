//! Behavioural scenarios for cloud-init user-data configuration.

#[path = "common/test_constants.rs"]
mod test_constants;

#[path = "common/test_binary.rs"]
mod test_binary;

#[path = "common/isolated_binary.rs"]
mod isolated_binary;

#[path = "common/isolated_cli.rs"]
mod isolated_cli;

#[path = "common/cli_support.rs"]
mod cli_support;

mod cloud_init;
