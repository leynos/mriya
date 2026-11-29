//! Combining separately produced campaigns for one comparison.

use std::collections::BTreeSet;

use super::ReportError;
use crate::bench::{
    record::{CampaignHeader, RecordKind, SCHEMA_VERSION},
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
        for (line, phase) in &campaign.phases {
            phases.push((*line, phase.clone()));
        }
    }
    let providers = campaigns
        .iter()
        .flat_map(|campaign| campaign.header.providers.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    Ok(Campaign {
        header: CampaignHeader {
            schema: SCHEMA_VERSION,
            kind: RecordKind::CampaignHeader,
            campaign_id: String::from("merged"),
            limits: None,
            price_sheet: first.header.price_sheet.clone(),
            providers,
        },
        runs,
        phases,
    })
}
