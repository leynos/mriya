//! Pure tag and reference helpers for fresh expiry-sweep re-reads.

use crate::{
    ownership::{Disposition, ResourceRef, StorageFamily},
    scaleway::{
        ParsedRunIdentity,
        lifecycle::models::VolumeModel,
        run_identity::{RunIdentity, parse_production_tags},
    },
};

/// Reports whether tags carry exactly `identity`'s production tag pair.
pub(super) fn identity_matches(tags: &[String], identity: &RunIdentity) -> bool {
    matches!(parse_production_tags(tags), Ok(Some(parsed)) if parsed_matches(&parsed, identity))
}

/// Parses production tags for `label` `id`, reporting malformed tags as a cause.
pub(super) fn parse_tags_for(
    tags: &[String],
    id: &str,
    label: &str,
) -> Result<Option<ParsedRunIdentity>, String> {
    parse_production_tags(tags)
        .map_err(|error| format!("{label} {id} tags could not be parsed: {error}"))
}

/// Returns the disposition recorded for a non-root attachment.
pub(super) fn attachment_disposition(volume: &VolumeModel, identity: &RunIdentity) -> Disposition {
    if identity_matches(&volume.tags, identity) {
        Disposition::Owned
    } else {
        Disposition::Retained
    }
}

/// Reports whether a parsed identity equals `identity`.
pub(super) fn parsed_matches(parsed: &ParsedRunIdentity, identity: &RunIdentity) -> bool {
    parsed.run_tag == identity.run_tag()
        && parsed.expires_at_epoch_secs == identity.expires_at_epoch_secs()
}

/// Reports whether a reported field is absent or equals the expected value.
pub(super) fn field_matches(reported: &str, expected: &str) -> bool {
    reported.trim().is_empty() || reported == expected
}

/// Builds a volume reference for `id` in `zone` under `family`.
pub(super) fn volume_ref(id: &str, zone: &str, family: StorageFamily) -> ResourceRef {
    match family {
        StorageFamily::Block => ResourceRef::block_volume(id, zone),
        StorageFamily::Instance => ResourceRef::instance_volume(id, zone),
    }
}
