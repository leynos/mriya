//! Pure tag and reference helpers for fresh expiry-sweep re-reads.
//!
//! These decisions depend only on tags, identities, and scope strings, so
//! they are tested directly without a provider or HTTP fake.

use crate::{
    ownership::{AllocationScope, Disposition, ResourceRef},
    scaleway::{
        ParsedRunIdentity,
        lifecycle::models::PublicIpModel,
        run_identity::{RunIdentity, parse_production_tags},
    },
};

/// Human-readable label for the resource whose tags are being parsed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ResourceLabel {
    /// Server root volume.
    RootVolume,
    /// Dynamic public IP attached to a server.
    AttachedPublicIp,
}

impl ResourceLabel {
    /// Returns the label used in diagnostics.
    const fn as_str(self) -> &'static str {
        match self {
            Self::RootVolume => "root volume",
            Self::AttachedPublicIp => "attached public IP",
        }
    }
}

/// Reports whether `tags` carry exactly `identity`'s production tag pair.
///
/// # Parameters
///
/// - `tags`: tags reported for a resource.
/// - `identity`: production identity the resource must carry.
///
/// # Returns
///
/// `true` when the tags parse and match both the run tag and expiry tag.
///
/// # Examples
///
/// ```ignore
/// assert!(identity_matches(&identity.tags(), &identity));
/// ```
#[must_use]
pub(super) fn identity_matches(tags: &[String], identity: &RunIdentity) -> bool {
    matches!(parse_production_tags(tags), Ok(Some(parsed)) if parsed_matches(&parsed, identity))
}

/// Parses production tags for `resource` (described by `label`).
///
/// # Errors
///
/// Returns a diagnostic when a production tag is malformed.
pub(super) fn parse_tags_for(
    resource: &ResourceRef,
    label: ResourceLabel,
    tags: &[String],
) -> Result<Option<ParsedRunIdentity>, String> {
    parse_production_tags(tags).map_err(|error| {
        format!(
            "{} {} tags could not be parsed: {error}",
            label.as_str(),
            resource.id()
        )
    })
}

/// Returns the disposition recorded for a non-root attachment.
///
/// A volume carrying the expired run's own tags is owned and deleted; any
/// other attachment is retained so a preserved cache is never deleted.
///
/// # Parameters
///
/// - `tags`: tags reported for the attachment volume.
/// - `identity`: production identity of the expired run.
///
/// # Returns
///
/// [`Disposition::Owned`] when the attachment carries the run's tags,
/// [`Disposition::Retained`] otherwise.
#[must_use]
pub(super) fn attachment_disposition(tags: &[String], identity: &RunIdentity) -> Disposition {
    if identity_matches(tags, identity) {
        Disposition::Owned
    } else {
        Disposition::Retained
    }
}

/// Reports whether a parsed identity equals `identity`.
#[must_use]
pub(super) fn parsed_matches(parsed: &ParsedRunIdentity, identity: &RunIdentity) -> bool {
    parsed.run_tag == identity.run_tag()
        && parsed.expires_at_epoch_secs == identity.expires_at_epoch_secs()
}

/// Reports whether a resource has no production tags and needs tagging.
///
/// Conflicting tags are an error because the sweep must never overwrite tags
/// that establish a different run's ownership.
///
/// # Errors
///
/// Returns a diagnostic when the tags are malformed or name a different run.
pub(super) fn needs_tagging(
    resource: &ResourceRef,
    label: ResourceLabel,
    tags: &[String],
    identity: &RunIdentity,
) -> Result<bool, String> {
    match parse_tags_for(resource, label, tags)? {
        None => Ok(true),
        Some(parsed) if !parsed_matches(&parsed, identity) => Err(format!(
            "{} {} carries conflicting production tags",
            label.as_str(),
            resource.id()
        )),
        Some(_) => Ok(false),
    }
}

/// Reports whether a re-read public IP is dynamic, in scope, and tagged.
#[must_use]
pub(super) fn ip_owned(
    ip: &PublicIpModel,
    scope: &AllocationScope,
    identity: &RunIdentity,
) -> bool {
    ip.dynamic
        && super::rules::scope_matches(&ip.project, &ip.zone, &scope.project_id, &scope.zone)
        && identity_matches(&ip.tags, identity)
}
