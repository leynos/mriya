//! The notes a report prints before its figures.
//!
//! A report has to say why two numbers may not be comparable, which totals are
//! incomplete, and which components are only upper bounds. Those statements are
//! built from the same campaign and sheet as the figures, but keeping them in
//! one module makes the policy reviewable apart from the pricing.

use std::collections::{BTreeMap, BTreeSet};

use super::WorkloadResult;
use crate::bench::{billing::PriceSheet, record::RunRecord, validate::Campaign};

/// Records each workload's capability differences and comparability problems.
pub(super) fn note_workload_differences(
    workloads: &BTreeMap<String, Vec<WorkloadResult>>,
    by_workload: &BTreeMap<&str, Vec<&RunRecord>>,
    capability: &mut Vec<String>,
    comparability: &mut Vec<String>,
) {
    for (workload_id, results) in workloads {
        let attempts = by_workload
            .get(workload_id.as_str())
            .cloned()
            .unwrap_or_default();
        let mut notes = super::rules::DifferenceNotes {
            capability,
            comparability,
        };
        super::rules::note_differences(workload_id, results, &attempts, &mut notes);
        super::rules::note_repetition_shortfall(results, capability);
    }
}

/// States every charge a used provider bills that the sheet does not price.
///
/// The price path can only charge resources a record names. A provider that
/// bills something the record format has no unit for — an attached public
/// address, for example — would otherwise be silently understated, so the
/// report records why its totals are incomplete.
pub(super) fn note_unpriced_extras(
    campaign: &Campaign,
    sheet: &PriceSheet,
    notes: &mut Vec<String>,
) {
    let providers: BTreeSet<&str> = campaign
        .runs
        .iter()
        .map(|(_, run)| run.provider.provider.as_str())
        .collect();
    for provider in providers {
        let Some(rules) = sheet.providers.get(provider) else {
            continue;
        };
        if rules.unpriced_extras.is_empty() {
            continue;
        }
        notes.push(format!(
            "{provider}: every total below excludes {}, which the price sheet does not price",
            rules.unpriced_extras.join(", ")
        ));
    }
}

/// States every used provider component whose price the sheet can only
/// overstate.
pub(super) fn note_upper_bounds(campaign: &Campaign, sheet: &PriceSheet, notes: &mut Vec<String>) {
    let providers: BTreeSet<&str> = campaign
        .runs
        .iter()
        .map(|(_, run)| run.provider.provider.as_str())
        .collect();
    for provider in providers {
        let Some(rules) = sheet.providers.get(provider) else {
            continue;
        };
        for note in &rules.upper_bound_notes {
            notes.push(format!("{provider}: {note}"));
        }
    }
}

/// States that retained storage is priced only for each attempt's lifetime.
pub(super) fn note_retained_scope(campaign: &Campaign, notes: &mut Vec<String>) {
    let providers: BTreeSet<&str> = campaign
        .runs
        .iter()
        .filter(|(_, run)| !run.retained.is_empty())
        .map(|(_, run)| run.provider.provider.as_str())
        .collect();
    for provider in providers {
        notes.push(format!(
            "{provider}: retained storage is priced for each attempt's lifetime only; time \
             between attempts and after teardown is not included"
        ));
    }
}

/// States that partial failures are not priced.
pub(super) fn note_partial_failures(campaign: &Campaign, notes: &mut Vec<String>) {
    let count = campaign.partial_failures.len();
    if count == 0 {
        return;
    }
    notes.push(format!(
        "{count} attempt(s) failed before a complete record could be written; their available \
         costs are not priced in these totals"
    ));
}
