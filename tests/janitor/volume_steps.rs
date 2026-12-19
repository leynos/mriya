//! Given steps for volume listings in the janitor scenarios.

use mriya::test_support::{
    json_servers,
    json_volume_attached_untagged,
    json_volume_without_references,
};
use rstest_bdd_macros::given;

use super::{bdd_steps::StepError, test_helpers::JanitorContext};

#[given("scw lists a tagged volume without attachment state")]
fn scw_lists_volume_without_state(
    janitor_context: JanitorContext,
) -> Result<JanitorContext, StepError> {
    let Some(config) = janitor_context.config.as_ref() else {
        return Err(StepError::Assertion(String::from(
            "test setup requires configured janitor",
        )));
    };
    let tag = config.test_run_tag();
    Ok(push_listings(
        janitor_context,
        (
            json_servers(&[]),
            json_volume_without_references(("vol-a", "fr-par-1", tag.as_str())),
        ),
    ))
}

/// Queues a server listing followed by a volume listing.
fn push_listings(janitor_context: JanitorContext, listings: (String, String)) -> JanitorContext {
    janitor_context.runner.push_output(Some(0), listings.0, "");
    janitor_context.runner.push_output(Some(0), listings.1, "");
    janitor_context
}

#[given("scw lists a tagged server with an untagged attached volume")]
fn scw_lists_tagged_server_with_untagged_volume(
    janitor_context: JanitorContext,
) -> Result<JanitorContext, StepError> {
    let Some(config) = janitor_context.config.as_ref() else {
        return Err(StepError::Assertion(String::from(
            "test setup requires configured janitor",
        )));
    };
    let tag = config.test_run_tag();
    Ok(push_listings(
        janitor_context,
        (
            json_servers(&[("srv-a", "fr-par-1", &[tag.as_str()])]),
            json_volume_attached_untagged(("vol-a", "fr-par-1", "srv-a")),
        ),
    ))
}
