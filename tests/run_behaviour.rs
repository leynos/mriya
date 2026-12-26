//! Behavioural scenarios for `mriya run`.

#[path = "common/operand_source.rs"]
mod operand_source;
#[path = "common/run_access_support.rs"]
mod run_access_support;
#[path = "common/ssh_access_support.rs"]
mod ssh_access_support;
#[path = "common/sync_config.rs"]
mod sync_config;
#[path = "common/test_constants.rs"]
mod test_constants;

mod run;
