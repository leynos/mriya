//! Discovery of expired production resources by exact tags.

use std::collections::BTreeMap;

use super::ExpirySweepReport;
use crate::scaleway::{
    ScalewayBackend,
    ScalewayBackendError,
    lifecycle::ListQuery,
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

/// One resource carrying candidate tags.
struct TaggedResource<'a> {
    /// Resource tags.
    tags: &'a [String],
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
    /// Report receiving candidates, warnings, and causes.
    pub(super) report: &'a mut ExpirySweepReport,
}

impl ZoneDiscovery<'_> {
    /// Lists each resource family in the zone and records expired candidates.
    pub(super) async fn run(&mut self) {
        if let Err(error) = self.discover_servers().await {
            self.report
                .causes
                .push(format!("listing servers in {}: {error}", self.zone));
        }
        self.discover_instance_volumes().await;
        self.discover_block_volumes().await;
        self.discover_ips().await;
    }

    /// Lists servers in the zone and records expired tagged candidates.
    async fn discover_servers(&mut self) -> Result<(), ScalewayBackendError> {
        let query = ListQuery {
            zone: self.zone,
            project_id: self.project_id,
            tag: None,
        };
        for server in self.backend.list_servers(query).await? {
            if !server.is_in_zone(self.zone) || !server.is_in_project(self.project_id) {
                continue;
            }
            let outcome = self.record_candidate(&TaggedResource { tags: &server.tags }, |group| {
                group.servers.push(server.id.clone());
            });
            self.record_warning(outcome);
        }
        Ok(())
    }

    /// Lists Instances API volumes in the zone and records candidates.
    async fn discover_instance_volumes(&mut self) {
        let query = ListQuery {
            zone: self.zone,
            project_id: self.project_id,
            tag: None,
        };
        let volumes = match self.backend.list_instance_volumes(query).await {
            Ok(volumes) => volumes,
            Err(error) => {
                self.report.causes.push(format!(
                    "listing instance volumes in {}: {error}",
                    self.zone
                ));
                return;
            }
        };
        for volume in volumes {
            if !volume.project.trim().is_empty() && volume.project != self.project_id {
                continue;
            }
            if !volume.zone.trim().is_empty() && volume.zone != self.zone {
                continue;
            }
            let outcome = self.record_candidate(&TaggedResource { tags: &volume.tags }, |group| {
                group.instance_volumes.push(volume.id.clone());
            });
            self.record_warning(outcome);
        }
    }

    /// Lists Block Storage volumes in the zone and records candidates.
    async fn discover_block_volumes(&mut self) {
        let query = ListQuery {
            zone: self.zone,
            project_id: self.project_id,
            tag: None,
        };
        let volumes = match self.backend.list_block_volumes(query).await {
            Ok(volumes) => volumes,
            Err(error) => {
                self.report
                    .causes
                    .push(format!("listing block volumes in {}: {error}", self.zone));
                return;
            }
        };
        for volume in volumes {
            if !volume.project_id.trim().is_empty() && volume.project_id != self.project_id {
                continue;
            }
            if !volume.zone.trim().is_empty() && volume.zone != self.zone {
                continue;
            }
            let outcome = self.record_candidate(&TaggedResource { tags: &volume.tags }, |group| {
                group.block_volumes.push(volume.id.clone());
            });
            self.record_warning(outcome);
        }
    }

    /// Lists public IPs in the zone and records tagged dynamic candidates.
    async fn discover_ips(&mut self) {
        let ips = match self.backend.list_ips(self.zone, self.project_id).await {
            Ok(ips) => ips,
            Err(error) => {
                self.report
                    .causes
                    .push(format!("listing public IPs in {}: {error}", self.zone));
                return;
            }
        };
        for ip in ips {
            if !ip.dynamic {
                continue;
            }
            if !ip.project.trim().is_empty() && ip.project != self.project_id {
                continue;
            }
            if !ip.zone.trim().is_empty() && ip.zone != self.zone {
                continue;
            }
            let outcome = self.record_candidate(&TaggedResource { tags: &ip.tags }, |group| {
                group.public_ips.push(ip.id.clone());
            });
            self.record_warning(outcome);
        }
    }

    /// Adds one candidate to its exact run group when its tags are valid and
    /// expired.
    ///
    /// Returns a warning when a valid expired tag conflicts with another expiry
    /// already grouped under the same run tag, so conflicting resources are left
    /// untouched.
    fn record_candidate(
        &mut self,
        candidate: &TaggedResource<'_>,
        push: impl FnOnce(&mut RunGroup),
    ) -> Result<(), String> {
        let Ok(Some(parsed)) = parse_production_tags(candidate.tags) else {
            return Ok(());
        };
        if !parsed.is_expired_at(self.now_epoch_secs, EXPIRY_SWEEP_GRACE) {
            return Ok(());
        }
        let zone = self.zone;
        let identity = RunIdentity::from_tags(parsed.run_tag.clone(), parsed.expires_at_epoch_secs)
            .map_err(|error| format!("invalid production identity in zone {zone}: {error}"))?;
        let key = (identity.run_tag().to_owned(), zone.to_owned());
        if let Some(existing) = self.groups.get(&key)
            && existing.identity != identity
        {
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
