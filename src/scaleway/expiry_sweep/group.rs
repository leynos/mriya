//! Fresh re-read and shared cleanup of one expired production run.

use super::{ExpirySweepReport, FreshResources, discover::RunGroup, fresh};
use crate::{
    ownership::{AllocationScope, Disposition, ResourceLedger, ResourceRef},
    scaleway::{ScalewayBackend, cleanup::cleanup_ledger},
};

/// One expired run's candidate group and the scope needed to re-read it.
pub(super) struct SweepTarget<'a> {
    /// Provider backend used for re-reads and cleanup.
    pub(super) backend: &'a ScalewayBackend,
    /// Project identifier every candidate belongs to.
    pub(super) project_id: &'a str,
    /// Zone containing the candidates.
    pub(super) zone: &'a str,
    /// Candidate identifiers grouped by exact production identity.
    pub(super) group: RunGroup,
}

/// Re-reads one expired run's candidates and runs the shared cleanup.
pub(super) async fn sweep_group(target: SweepTarget<'_>, report: &mut ExpirySweepReport) {
    let SweepTarget {
        backend,
        project_id,
        zone,
        group,
    } = target;
    let scope = AllocationScope::new(zone, project_id);
    let mut resources = re_read_candidates(backend, &scope, &group).await;
    report.warnings.append(&mut resources.warnings);
    report.failures.append(&mut resources.failures);
    if resources.is_empty() {
        return;
    }
    let ledger = ResourceLedger::in_memory(scope);
    record_ledger(&ledger, &resources);
    report.swept_runs.push(group.identity.run_tag().to_owned());
    record_cleanup(backend, &ledger, report).await;
}

/// Re-reads every candidate of one run into a fresh resource set.
async fn re_read_candidates(
    backend: &ScalewayBackend,
    scope: &AllocationScope,
    group: &RunGroup,
) -> FreshResources {
    let reader = fresh::FreshReader::new(backend, scope, &group.identity);
    let mut resources = FreshResources::default();
    for server_id in &group.servers {
        reader.re_read_server(server_id, &mut resources).await;
    }
    for id in &group.block_volumes {
        reader.re_read_block_volume(id, &mut resources).await;
    }
    for id in &group.instance_volumes {
        reader.re_read_instance_volume(id, &mut resources).await;
    }
    for id in &group.public_ips {
        reader.re_read_ip(id, &mut resources).await;
    }
    resources
}

/// Runs the shared cleanup for one run and records its outcome.
async fn record_cleanup(
    backend: &ScalewayBackend,
    ledger: &ResourceLedger,
    report: &mut ExpirySweepReport,
) {
    match cleanup_ledger(backend, ledger).await {
        Ok(cleanup) => {
            report.removed.extend(cleanup.removed);
            report.preserved.extend(cleanup.preserved);
            report.warnings.extend(cleanup.warnings);
        }
        Err(failure) => {
            report.removed.extend(failure.report.removed);
            report.preserved.extend(failure.report.preserved);
            report.warnings.extend(failure.report.warnings);
            report.failures.extend(failure.residual);
            report.causes.extend(failure.causes);
        }
    }
}

/// Records the fresh resources in `ledger`.
fn record_ledger(ledger: &ResourceLedger, resources: &FreshResources) {
    let zone = ledger.scope().zone;
    for server in &resources.servers {
        ledger.record_tolerant(
            ResourceRef::server(server, zone.clone()),
            Disposition::Owned,
        );
    }
    for (resource, disposition) in resources.volumes.iter().chain(resources.ips.iter()) {
        ledger.record_tolerant(resource.clone(), *disposition);
    }
}
