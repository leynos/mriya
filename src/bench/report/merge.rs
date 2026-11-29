//! Combining separately produced campaigns for one comparison.

use std::collections::BTreeSet;

use super::ReportError;
use crate::bench::{
    record::{CampaignHeader, PhaseRecord, RecordKind, RunRecord, SCHEMA_VERSION},
    validate::Campaign,
};

/// Combines separately validated campaign files for one comparison.
///
/// Each provider's campaign is produced by its own paid run, so a cross-provider
/// comparison has to read more than one file. The records keep their own phase
/// and subscription identity; only the header is replaced with a merged one, so
/// no run is relabelled as belonging to another campaign.
///
/// # Parameters
///
/// - `campaigns`: the validated campaigns to combine, in the order they should be reported.
///
/// # Returns
///
/// A campaign whose header names the merged set and whose runs and phases are
/// the concatenation of the inputs. A single input is returned unchanged.
///
/// # Errors
///
/// Returns [`ReportError::Billing`] when no campaign is supplied, or when two
/// campaigns use the same run identifier, because a phase could then be
/// attributed to the wrong run.
///
/// # Examples
///
/// An empty request is refused rather than producing an empty report:
///
/// ```
/// use mriya::bench::report::merge_campaigns;
///
/// let error = merge_campaigns(&[]).expect_err("there is nothing to merge");
/// assert!(error.to_string().contains("no campaign files"), "{error}");
/// ```
pub fn merge_campaigns(campaigns: &[Campaign]) -> Result<Campaign, ReportError> {
    let Some(first) = campaigns.first() else {
        return Err(ReportError::Billing(String::from(
            "no campaign files were supplied",
        )));
    };
    if let [only] = campaigns {
        return Ok(only.clone());
    }
    check_disjoint_providers(campaigns)?;
    let records = collect_records(campaigns)?;
    Ok(Campaign {
        header: merged_header(campaigns, first),
        runs: records.runs,
        phases: records.phases,
        partial_failures: campaigns
            .iter()
            .flat_map(|campaign| campaign.partial_failures.iter().cloned())
            .collect(),
    })
}

/// Refuses a merge in which one provider appears in more than one campaign.
fn check_disjoint_providers(campaigns: &[Campaign]) -> Result<(), ReportError> {
    let mut seen = BTreeSet::new();
    for campaign in campaigns {
        for provider in &campaign.header.providers {
            if !seen.insert(provider.as_str()) {
                return Err(ReportError::Billing(format!(
                    "provider {provider:?} appears in more than one campaign, so its plan and \
                     allowance cannot be attributed unambiguously"
                )));
            }
        }
    }
    Ok(())
}

/// Concatenates the runs and phases, refusing a reused run identifier.
fn collect_records(campaigns: &[Campaign]) -> Result<MergedRecords, ReportError> {
    let mut runs = Vec::new();
    let mut phases = Vec::new();
    let mut seen = BTreeSet::new();
    for campaign in campaigns {
        for (line, run) in &campaign.runs {
            if !seen.insert(run.run_id.as_str()) {
                return Err(ReportError::Billing(format!(
                    "run identifier {:?} appears in more than one campaign",
                    run.run_id
                )));
            }
            runs.push((*line, run.clone()));
        }
        phases.extend(campaign.phases.iter().cloned());
    }
    Ok(MergedRecords { runs, phases })
}

/// The runs and phases taken from every merged campaign.
struct MergedRecords {
    /// Run records with their source lines.
    runs: Vec<(usize, RunRecord)>,
    /// Phase records with their source lines.
    phases: Vec<(usize, PhaseRecord)>,
}

/// Builds the header that governs a merged comparison.
fn merged_header(campaigns: &[Campaign], first: &Campaign) -> CampaignHeader {
    let providers = campaigns
        .iter()
        .flat_map(|campaign| campaign.header.providers.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    CampaignHeader {
        schema: SCHEMA_VERSION,
        kind: RecordKind::CampaignHeader,
        campaign_id: String::from("merged"),
        limits: None,
        price_sheet: first.header.price_sheet.clone(),
        providers,
    }
}
