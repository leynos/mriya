//! Discovery of expired production resources by exact tags.
//!
//! Discovery reads the provider listings through [`SweepProvider`] and
//! delegates every admission decision to the pure rules in `rules.rs`. The
//! module knows how to translate listed resources into identifiers for their
//! family and how to report listing or grouping failures; it makes no
//! deletion or tagging request.

use super::{
    ExpirySweepReport,
    port::{SweepProvider, SweepResult},
    rules::{Candidate, DiscoveryGroups, Family, scope_matches},
};
use crate::scaleway::lifecycle::{
    ListQuery,
    models::{BlockVolumeModel, PublicIpModel, ServerModel, VolumeModel},
};

/// Shared state while discovering expired resources in one zone.
pub(super) struct ZoneDiscovery<'a, P: SweepProvider> {
    /// Provider port used for listings.
    pub(super) provider: &'a P,
    /// Project identifier every listing is scoped to.
    pub(super) project_id: &'a str,
    /// Zone being inspected.
    pub(super) zone: &'a str,
    /// Sweep time in Unix seconds.
    pub(super) now_epoch_secs: u64,
    /// Candidate groups keyed by run tag and zone.
    pub(super) groups: &'a mut DiscoveryGroups,
    /// Report receiving candidates, warnings, and causes.
    pub(super) report: &'a mut ExpirySweepReport,
}

impl<'a, P: SweepProvider> ZoneDiscovery<'a, P> {
    /// Returns the unfiltered listing query for this zone and project.
    const fn query(&self) -> ListQuery<'a> {
        ListQuery {
            zone: self.zone,
            project_id: self.project_id,
            tag: None,
        }
    }

    /// Lists each resource family in the zone and records expired candidates.
    pub(super) async fn run(&mut self) {
        let servers = self.provider.list_servers(self.query()).await;
        self.record_scoped(ScopedListing {
            label: "servers",
            accept: |_| true,
            family: Family::Servers,
            listed: servers,
        });
        let instance_volumes = self.provider.list_instance_volumes(self.query()).await;
        self.record_scoped(ScopedListing {
            label: "instance volumes",
            accept: |_| true,
            family: Family::InstanceVolumes,
            listed: instance_volumes,
        });
        let block_volumes = self.provider.list_block_volumes(self.query()).await;
        self.record_scoped(ScopedListing {
            label: "block volumes",
            accept: |_| true,
            family: Family::BlockVolumes,
            listed: block_volumes,
        });
        let ips = self.provider.list_ips(self.zone, self.project_id).await;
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
            let outcome = self.groups.record_expired(
                Candidate {
                    zone: self.zone,
                    tags: resource.tags(),
                    family: listing.family,
                    id: resource.id(),
                },
                self.now_epoch_secs,
            );
            self.record_warning(outcome);
        }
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
    listed: SweepResult<Vec<T>>,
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
