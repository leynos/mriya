//! Expiry-sweep discovery rules and candidate grouping.
//!
//! The sweep validates its scope, lists resources in each configured zone,
//! admits only in-scope resources carrying a valid expired production tag,
//! and groups candidates by exact run identity. A conflicting expiry identity
//! under the same run tag blocks that run for the rest of discovery, so
//! cleanup never depends on listing order. Nothing here performs provider I/O
//! or refers to a concrete backend.

use std::collections::{BTreeMap, BTreeSet};

use super::super::{EXPIRY_SWEEP_GRACE, RunIdentity, parse_production_tags};

/// Explicit project and zones the production expiry sweep may inspect.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExpirySweepScope {
    /// Project every listing is scoped to.
    pub project_id: String,
    /// Zones the sweep may inspect, at least one.
    pub zones: Vec<String>,
}

impl ExpirySweepScope {
    /// Validates that the scope names a project and at least one zone.
    ///
    /// # Returns
    ///
    /// `Ok(())` when the scope is usable for discovery.
    ///
    /// # Errors
    ///
    /// Returns a message naming the missing configuration.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// let scope = ExpirySweepScope {
    ///     project_id: String::from("project-1"),
    ///     zones: vec![String::from("fr-par-1")],
    /// };
    /// assert!(scope.validate().is_ok());
    /// ```
    pub fn validate(&self) -> Result<(), String> {
        if self.project_id.trim().is_empty() {
            return Err(String::from("production sweep requires a project id"));
        }
        if self.zones.iter().all(|zone| zone.trim().is_empty()) {
            return Err(String::from(
                "production sweep requires at least one configured zone",
            ));
        }
        Ok(())
    }

    /// Returns the usable zones after trimming and removing blanks.
    #[must_use]
    pub fn usable_zones(&self) -> Vec<String> {
        let mut zones: Vec<String> = self
            .zones
            .iter()
            .map(|zone| zone.trim().to_owned())
            .filter(|zone| !zone.is_empty())
            .collect();
        zones.sort();
        zones.dedup();
        zones
    }
}

/// One expired run's candidate identifiers in a single zone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RunGroup {
    /// Exact production identity shared by the group.
    pub identity: RunIdentity,
    /// Candidate server identifiers.
    pub servers: Vec<String>,
    /// Candidate Block Storage volume identifiers.
    pub block_volumes: Vec<String>,
    /// Candidate Instances API volume identifiers.
    pub instance_volumes: Vec<String>,
    /// Candidate public IP identifiers.
    pub public_ips: Vec<String>,
}

impl RunGroup {
    /// Creates an empty group for `identity`.
    #[must_use]
    pub const fn new(identity: RunIdentity) -> Self {
        Self {
            identity,
            servers: Vec::new(),
            block_volumes: Vec::new(),
            instance_volumes: Vec::new(),
            public_ips: Vec::new(),
        }
    }
}

/// Reports whether reported project and zone belong to the sweep's scope.
///
/// An omitted field is not evidence of a mismatch; only a non-blank value that
/// differs from the expected scope rejects the resource.
///
/// # Parameters
///
/// - `project`: project reported by the provider, possibly blank.
/// - `zone`: zone reported by the provider, possibly blank.
/// - `expected_project`: project the sweep is scoped to.
/// - `expected_zone`: zone the sweep is scoped to.
///
/// # Returns
///
/// `true` when the reported fields are blank or match the scope.
///
/// # Examples
///
/// ```ignore
/// assert!(scope_matches("proj", "fr-par-1", "proj", "fr-par-1"));
/// assert!(!scope_matches("other", "fr-par-1", "proj", "fr-par-1"));
/// ```
#[must_use]
pub fn scope_matches(
    project: &str,
    zone: &str,
    expected_project: &str,
    expected_zone: &str,
) -> bool {
    field_matches(project, expected_project) && field_matches(zone, expected_zone)
}

/// Reports whether a reported field is absent or equals the expected value.
///
/// # Parameters
///
/// - `reported`: field value reported by the provider, possibly blank.
/// - `expected`: value the scope expects.
///
/// # Returns
///
/// `true` when the field is blank or equals `expected`.
#[must_use]
pub fn field_matches(reported: &str, expected: &str) -> bool {
    reported.trim().is_empty() || reported == expected
}

/// Accumulates expired candidate runs discovered across zones.
#[derive(Debug, Default)]
pub struct DiscoveryGroups {
    /// Candidate groups keyed by run tag and zone.
    groups: BTreeMap<(String, String), RunGroup>,
    /// Keys excluded for the rest of discovery after a tag conflict.
    blocked: BTreeSet<(String, String)>,
}

impl DiscoveryGroups {
    /// Consumes the groups in deterministic run-tag and zone order.
    ///
    /// # Returns
    ///
    /// Pairs of `(run tag, zone)` keys and their candidate groups.
    #[must_use]
    pub fn into_groups(self) -> Vec<((String, String), RunGroup)> {
        self.groups.into_iter().collect()
    }

    /// Adds one listed resource to its run group when its tags are valid and
    /// expired.
    ///
    /// Returns a warning when a valid expired tag conflicts with another
    /// expiry already grouped under the same run tag. The conflicting group is
    /// removed and its key blocked for the rest of discovery, so cleanup never
    /// depends on listing order; groups with consistent tags remain eligible.
    ///
    /// # Parameters
    ///
    /// - `candidate`: in-scope resource tags, its zone, and its identifier.
    /// - `now_epoch_secs`: sweep time in Unix seconds.
    ///
    /// # Returns
    ///
    /// A warning when a conflicting identity blocked the run tag.
    pub fn record_expired(
        &mut self,
        candidate: Candidate<'_>,
        now_epoch_secs: u64,
    ) -> Result<(), String> {
        let Ok(Some(parsed)) = parse_production_tags(candidate.tags) else {
            return Ok(());
        };
        if !parsed.is_expired_at(now_epoch_secs, EXPIRY_SWEEP_GRACE) {
            return Ok(());
        }
        let identity = RunIdentity::from_tags(parsed.run_tag.clone(), parsed.expires_at_epoch_secs)
            .map_err(|error| {
                format!(
                    "invalid production identity in zone {}: {error}",
                    candidate.zone
                )
            })?;
        self.add_group_candidate(identity, candidate)
    }

    /// Adds one expired resource to the group for its identity, blocking a
    /// conflicting group.
    fn add_group_candidate(
        &mut self,
        identity: RunIdentity,
        candidate: Candidate<'_>,
    ) -> Result<(), String> {
        let key = (identity.run_tag().to_owned(), candidate.zone.to_owned());
        if self.blocked.contains(&key) {
            return Ok(());
        }
        if self
            .groups
            .get(&key)
            .is_some_and(|existing| existing.identity != identity)
        {
            self.groups.remove(&key);
            self.blocked.insert(key);
            return Err(format!(
                "run {} carries conflicting production expiry tags in zone {}",
                identity.run_tag(),
                candidate.zone
            ));
        }
        let group = self
            .groups
            .entry(key)
            .or_insert_with(|| RunGroup::new(identity));
        candidate.family.push(group, candidate.id);
        Ok(())
    }
}

/// One in-scope listed resource being considered for expiry grouping.
#[derive(Clone, Copy)]
pub struct Candidate<'a> {
    /// Zone reported for the resource.
    pub zone: &'a str,
    /// Tags reported for the resource.
    pub tags: &'a [String],
    /// Resource family receiving the identifier.
    pub family: Family,
    /// Provider identifier of the resource.
    pub id: &'a str,
}

/// The resource family a discovered candidate belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Family {
    /// Instances API server.
    Servers,
    /// Instances API volume.
    InstanceVolumes,
    /// Block Storage volume.
    BlockVolumes,
    /// Dynamic public IP address.
    PublicIps,
}

impl Family {
    /// Records one candidate identifier on its run group.
    ///
    /// # Parameters
    ///
    /// - `group`: run group receiving the identifier.
    /// - `id`: provider identifier of the candidate.
    pub fn push(self, group: &mut RunGroup, id: &str) {
        let target = match self {
            Self::Servers => &mut group.servers,
            Self::InstanceVolumes => &mut group.instance_volumes,
            Self::BlockVolumes => &mut group.block_volumes,
            Self::PublicIps => &mut group.public_ips,
        };
        target.push(id.to_owned());
    }
}
