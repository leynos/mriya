//! Discovery of expired production resources by exact tags.

use std::collections::{BTreeMap, BTreeSet};

use super::ExpirySweepReport;
use crate::scaleway::{
    ScalewayBackend,
    ScalewayBackendError,
    lifecycle::{
        ListQuery,
        models::{BlockVolumeModel, PublicIpModel, ServerModel, VolumeModel},
    },
    run_identity::{EXPIRY_SWEEP_GRACE, RunIdentity, parse_production_tags},
};

/// One expired run's candidate identifiers in a single zone.
pub(super) struct RunGroup {
    /// Exact production identity shared by the group.
    pub(super) identity: RunIdentity,
    /// Candidate server identifiers.
    pub(super) servers: Vec<String>,
    /// Candidate Block Storage volume identifiers.
    pub(super) block_volumes: Vec<String>,
    /// Candidate Instances API volume identifiers.
    pub(super) instance_volumes: Vec<String>,
    /// Candidate public IP identifiers.
    pub(super) public_ips: Vec<String>,
}

/// Shared state while discovering expired resources in one zone.
pub(super) struct ZoneDiscovery<'a> {
    /// Provider backend used for listings.
    pub(super) backend: &'a ScalewayBackend,
    /// Project identifier every listing is scoped to.
    pub(super) project_id: &'a str,
    /// Zone being inspected.
    pub(super) zone: &'a str,
    /// Sweep time in Unix seconds.
    pub(super) now_epoch_secs: u64,
    /// Candidate groups keyed by run tag and zone.
    pub(super) groups: &'a mut BTreeMap<(String, String), RunGroup>,
    /// Keys excluded for the rest of discovery after a tag conflict.
    pub(super) blocked: BTreeSet<(String, String)>,
    /// Report receiving candidates, warnings, and causes.
    pub(super) report: &'a mut ExpirySweepReport,
}

impl ZoneDiscovery<'_> {
    /// Lists each resource family in the zone and records expired candidates.
    pub(super) async fn run(&mut self) {
        let query = ListQuery {
            zone: self.zone,
            project_id: self.project_id,
            tag: None,
        };
        let servers = self.backend.list_servers(query).await;
        self.record_scoped(ScopedListing {
            label: "servers",
            accept: |_| true,
            family: Family::Servers,
            listed: servers,
        });
        let query = ListQuery {
            zone: self.zone,
            project_id: self.project_id,
            tag: None,
        };
        let volumes = self.backend.list_instance_volumes(query).await;
        self.record_scoped(ScopedListing {
            label: "instance volumes",
            accept: |_| true,
            family: Family::InstanceVolumes,
            listed: volumes,
        });
        let query = ListQuery {
            zone: self.zone,
            project_id: self.project_id,
            tag: None,
        };
        let volumes = self.backend.list_block_volumes(query).await;
        self.record_scoped(ScopedListing {
            label: "block volumes",
            accept: |_| true,
            family: Family::BlockVolumes,
            listed: volumes,
        });
        let ips: Result<Vec<PublicIpModel>, ScalewayBackendError> =
            self.backend.list_ips(self.zone, self.project_id).await;
        self.record_scoped(ScopedListing {
            label: "public IPs",
            accept: |ip: &PublicIpModel| ip.dynamic,
            family: Family::PublicIps,
            listed: ips,
        });
    }

    /// Records expired candidates from one listing, reporting a listing failure
    /// as a cause and continuing with the other resource families.
    fn record_scoped<T: ScopedResource>(&mut self, listing: ScopedListing<'_, T>) {
        let listed = match listing.listed {
            Ok(listed) => listed,
            Err(error) => {
                self.report.causes.push(format!(
                    "listing {} in {}: {error}",
                    listing.label, self.zone
                ));
                return;
            }
        };
        for resource in listed {
            if !(listing.accept)(&resource)
                || !scope_matches(
                    resource.project(),
                    resource.zone(),
                    self.project_id,
                    self.zone,
                )
            {
                continue;
            }
            let outcome = self.record_candidate(resource.tags(), |group| {
                listing.family.push(group, resource.id());
            });
            self.record_warning(outcome);
        }
    }

    /// Adds one candidate to its exact run group when its tags are valid and
    /// expired.
    ///
    /// Returns a warning when a valid expired tag conflicts with another expiry
    /// already grouped under the same run tag. The conflicting group is removed
    /// and its key blocked for the rest of discovery, so cleanup never depends
    /// on listing order; groups with consistent tags remain eligible.
    fn record_candidate(
        &mut self,
        tags: &[String],
        push: impl FnOnce(&mut RunGroup),
    ) -> Result<(), String> {
        let Ok(Some(parsed)) = parse_production_tags(tags) else {
            return Ok(());
        };
        if !parsed.is_expired_at(self.now_epoch_secs, EXPIRY_SWEEP_GRACE) {
            return Ok(());
        }
        let zone = self.zone;
        let identity = RunIdentity::from_tags(parsed.run_tag.clone(), parsed.expires_at_epoch_secs)
            .map_err(|error| format!("invalid production identity in zone {zone}: {error}"))?;
        self.add_group_candidate(identity, push)
    }

    /// Adds one expired resource to the group for its identity, blocking a
    /// conflicting group.
    fn add_group_candidate(
        &mut self,
        identity: RunIdentity,
        push: impl FnOnce(&mut RunGroup),
    ) -> Result<(), String> {
        let zone = self.zone;
        let key = (identity.run_tag().to_owned(), zone.to_owned());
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
                "run {} carries conflicting production expiry tags in zone {zone}",
                identity.run_tag()
            ));
        }
        let group = self.groups.entry(key).or_insert_with(|| RunGroup {
            identity,
            servers: Vec::new(),
            block_volumes: Vec::new(),
            instance_volumes: Vec::new(),
            public_ips: Vec::new(),
        });
        push(group);
        Ok(())
    }

    /// Records a discovery warning when candidate grouping found a conflict.
    fn record_warning(&mut self, outcome: Result<(), String>) {
        if let Err(message) = outcome {
            self.report
                .warnings
                .push(format!("{}: {message}", self.zone));
        }
    }
}

/// One provider listing and the rules for recording its candidates.
struct ScopedListing<'a, T> {
    /// Human-readable resource family name for failure causes.
    label: &'a str,
    /// Predicate selecting candidates eligible for the sweep.
    accept: fn(&T) -> bool,
    /// Family whose identifier list receives each candidate.
    family: Family,
    /// Result of the provider listing call.
    listed: Result<Vec<T>, ScalewayBackendError>,
}

/// The resource family a discovered candidate belongs to.
#[derive(Clone, Copy)]
enum Family {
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
    fn push(self, group: &mut RunGroup, id: &str) {
        let target = match self {
            Self::Servers => &mut group.servers,
            Self::InstanceVolumes => &mut group.instance_volumes,
            Self::BlockVolumes => &mut group.block_volumes,
            Self::PublicIps => &mut group.public_ips,
        };
        target.push(id.to_owned());
    }
}

/// Reports whether reported project and zone belong to the sweep's scope.
///
/// An omitted field is not evidence of a mismatch; only a non-blank value that
/// differs from the expected scope rejects the resource.
fn scope_matches(project: &str, zone: &str, expected_project: &str, expected_zone: &str) -> bool {
    let project_ok = project.trim().is_empty() || project == expected_project;
    let zone_ok = zone.trim().is_empty() || zone == expected_zone;
    project_ok && zone_ok
}

/// A listed provider resource carrying the fields discovery reads.
trait ScopedResource {
    /// Returns the provider identifier.
    fn id(&self) -> &str;
    /// Returns the project reported for the resource.
    fn project(&self) -> &str;
    /// Returns the zone reported for the resource.
    fn zone(&self) -> &str;
    /// Returns the resource's tags.
    fn tags(&self) -> &[String];
}

impl ScopedResource for ServerModel {
    fn id(&self) -> &str { &self.id }
    fn project(&self) -> &str { &self.project }
    fn zone(&self) -> &str { &self.zone }
    fn tags(&self) -> &[String] { &self.tags }
}

impl ScopedResource for VolumeModel {
    fn id(&self) -> &str { &self.id }
    fn project(&self) -> &str { &self.project }
    fn zone(&self) -> &str { &self.zone }
    fn tags(&self) -> &[String] { &self.tags }
}

impl ScopedResource for BlockVolumeModel {
    fn id(&self) -> &str { &self.id }
    fn project(&self) -> &str { &self.project_id }
    fn zone(&self) -> &str { &self.zone }
    fn tags(&self) -> &[String] { &self.tags }
}

impl ScopedResource for PublicIpModel {
    fn id(&self) -> &str { &self.id }
    fn project(&self) -> &str { &self.project }
    fn zone(&self) -> &str { &self.zone }
    fn tags(&self) -> &[String] { &self.tags }
}
