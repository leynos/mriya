//! Tests for reading and validating a campaign plan.

use super::{super::campaign::CampaignPlan, support::EXAMPLE_CAMPAIGN};

#[test]
fn the_example_campaign_plan_loads_and_validates() {
    let text = EXAMPLE_CAMPAIGN;
    let plan = CampaignPlan::from_toml(text).expect("the example plan should load");
    assert_eq!(plan.campaign_id, "example-2026-11-26");
    assert_eq!(plan.attempts.len(), 4);
    assert_eq!(
        plan.attempts
            .iter()
            .map(|attempt| attempt.workload_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            "cold-build",
            "warm-incremental",
            "link-heavy",
            "test-execution",
        ]
    );
}

#[test]
fn a_plan_with_a_repetition_of_zero_is_refused() {
    let text = EXAMPLE_CAMPAIGN.replace("repetition = 1", "repetition = 0");
    let error = CampaignPlan::from_toml(&text).expect_err("repetitions start at one");
    assert!(error.contains("repetition zero"), "{error}");
}

#[test]
fn an_attempt_on_an_undeclared_provider_is_refused() {
    let text = EXAMPLE_CAMPAIGN.replace("provider = \"scaleway\"", "provider = \"hetzner\"");
    let error = CampaignPlan::from_toml(&text).expect_err("the provider must be declared");
    assert!(error.contains("does not declare"), "{error}");
}

#[test]
fn a_plan_with_no_providers_is_refused() {
    let text = EXAMPLE_CAMPAIGN.replace("providers = [\"scaleway\"]", "providers = []");
    let error = CampaignPlan::from_toml(&text).expect_err("a comparison needs providers");
    assert!(error.contains("must declare the providers"), "{error}");
}

#[test]
fn a_plan_with_a_blank_identifier_is_refused() {
    let text = EXAMPLE_CAMPAIGN.replace("id = \"example-2026-11-26\"", "id = \"   \"");
    let error = CampaignPlan::from_toml(&text).expect_err("a campaign needs an identifier");
    assert!(error.contains("needs an identifier"), "{error}");
}

#[test]
fn a_plan_with_a_zero_limit_is_refused() {
    let text = EXAMPLE_CAMPAIGN.replace("max_spend_micros = 5000000", "max_spend_micros = 0");
    let error = CampaignPlan::from_toml(&text).expect_err("every limit must be positive");
    assert!(error.contains("greater than zero"), "{error}");
}

#[test]
fn a_plan_listing_more_attempts_than_its_limit_is_refused() {
    let text = EXAMPLE_CAMPAIGN.replace("max_attempts = 40", "max_attempts = 2");
    let error = CampaignPlan::from_toml(&text).expect_err("the attempts exceed the limit");
    assert!(error.contains("the limit is 2"), "{error}");
}

#[test]
fn two_attempts_with_one_identity_are_refused() {
    let text = EXAMPLE_CAMPAIGN.replace(
        "workload_id = \"warm-incremental\"",
        "workload_id = \"cold-build\"",
    );
    let error = CampaignPlan::from_toml(&text).expect_err("attempt identities must be unique");
    assert!(error.contains("two attempts share"), "{error}");
}

#[test]
fn an_attempt_estimating_zero_is_refused() {
    let text = EXAMPLE_CAMPAIGN.replace("estimated_micros = 8980", "estimated_micros = 0");
    let error = CampaignPlan::from_toml(&text).expect_err("a zero estimate cannot cover a charge");
    assert!(error.contains("estimates zero"), "{error}");
}

#[test]
fn an_estimate_below_the_sheets_minimum_is_refused() {
    let sheet = super::support::example_sheet().expect("the example sheet parses");
    let mut plan = CampaignPlan::from_toml(EXAMPLE_CAMPAIGN).expect("the example plan loads");
    if let Some(attempt) = plan.attempts.first_mut() {
        attempt.estimated_micros = 1;
    }
    let error = plan
        .check_estimates(&sheet)
        .expect_err("the estimate is below the minimum");
    assert!(error.to_string().contains("minimum charge"), "{error}");
}

#[test]
fn an_estimate_covering_the_sheets_minimum_is_accepted() {
    let sheet = super::support::example_sheet().expect("the example sheet parses");
    let plan = CampaignPlan::from_toml(EXAMPLE_CAMPAIGN).expect("the example plan loads");
    plan.check_estimates(&sheet)
        .expect("the example estimates cover the minimum charge");
}

#[test]
fn an_estimate_is_checked_against_the_planned_lifetime() {
    let sheet = super::support::example_sheet().expect("the example sheet parses");
    let mut plan = CampaignPlan::from_toml(EXAMPLE_CAMPAIGN).expect("the example plan loads");
    if let Some(attempt) = plan.attempts.first_mut() {
        // Two hours of an hourly product costs two hourly units, not one.
        attempt.planned_lifetime_nanos = 7_200_000_000_000;
    }
    let error = plan
        .check_estimates(&sheet)
        .expect_err("the estimate covers only one hour");
    assert!(error.to_string().contains("minimum charge"), "{error}");
}
