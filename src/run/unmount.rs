//! Guest cache unmount cleanup for a run.
//!
//! The helper attempts a guest flush and unmount before the backend detaches
//! the cache volume from the provider. The ordinary cleanup path and the
//! benchmark's deadline-bounded cleanup share it, so an unverified guest
//! unmount is reported the same way and never skips provider teardown. The
//! provider teardown still runs for an unverified unmount; a failed provider
//! detach may leave the instance attached.

use std::time::{Duration, Instant};

use crate::{
    backend::InstanceNetworking,
    cache_device::{self, CacheDeviceStatus},
    provisioning::{CacheUnmount, ProvisioningReporter},
    sync::{BoundedRemoteCommand, CommandRunner, RemoteCommandOutput, SyncError, Syncer},
};

/// Time allowed for the guest cache unmount during cleanup.
///
/// A hung `sync -f` or `umount` would otherwise block provider teardown
/// indefinitely and leave a billable instance running. When the budget expires
/// the unmount is reported as unverified and the provider teardown still runs.
/// The value mirrors the benchmark campaign's teardown grace.
pub(crate) const UNMOUNT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(300);

/// The cache mount one cleanup step must unmount.
///
/// Grouped so the unmount helper stays within the argument budget while
/// naming every part of the target it acts on.
#[derive(Clone, Copy)]
pub(super) struct UnmountTarget<'a> {
    /// SSH endpoint details of the instance.
    pub(super) networking: &'a InstanceNetworking,
    /// Cache volume identifier, when one was attached.
    pub(super) volume_id: Option<&'a str>,
    /// Guest path the cache was mounted at.
    pub(super) mount_path: &'a str,
}

/// Outcome and duration of one guest unmount attempt.
#[derive(Clone, Debug)]
pub(super) struct UnmountReport {
    /// Failure note, or `None` when the unmount was verified or no attempt was
    /// made; [`Self::attempted`] distinguishes skipped from verified.
    pub(super) note: Option<String>,
    /// Time spent in the guest unmount call.
    pub(super) elapsed: Duration,
    /// Whether a volume was configured and an unmount attempted.
    pub(super) attempted: bool,
}

/// Unmounts the cache path using `syncer` and describes a failure, if any.
///
/// Split from the orchestrator so a cleanup path can supply its own runner.
/// The guest unmount is bounded by [`UNMOUNT_CLEANUP_TIMEOUT`] only when the
/// runner honours the deadline passed through `run_until`; a runner keeping the
/// default `run_until` ignores it, so a hung `sync -f` or `umount` can delay
/// provider teardown until it returns. A deadline failure is reported as an
/// unverified unmount, not as proof that the cache was flushed.
///
/// `note` is `None` when the report is `Unmounted` and the command exited
/// zero, or when no volume was configured and no attempt was made. An `unmounted` line from an SSH
/// call that failed or reported no status is not proof that the guest flushed and detached the
/// volume, so it stays a note and the caller keeps the provider fallback.
pub(super) fn unmount_cache_with<R: CommandRunner>(
    syncer: &Syncer<R>,
    env: &dyn mockable::Env,
    target: UnmountTarget<'_>,
) -> UnmountReport {
    let started = Instant::now();
    let UnmountTarget {
        networking,
        volume_id,
        mount_path,
    } = target;
    let Some(id) = volume_id else {
        return UnmountReport {
            note: None,
            elapsed: started.elapsed(),
            attempted: false,
        };
    };
    let script = cache_device::unmount_script(id, mount_path);
    let call = BoundedRemoteCommand {
        command: &script,
        deadline: Instant::now() + UNMOUNT_CLEANUP_TIMEOUT,
    };

    let note = match syncer.run_remote_raw_until_with_env(networking, &call, env) {
        Ok(output) => unmount_report_note(&output, id, mount_path),
        Err(error @ SyncError::DeadlineExceeded { .. }) => Some(format!(
            "unmount of {mount_path} for volume {id} was not verified before the cleanup deadline; the provider teardown still runs: {error}"
        )),
        Err(error) => Some(format!(
            "unmount request for {mount_path} (volume {id}) failed: {error}"
        )),
    };
    UnmountReport {
        note,
        elapsed: started.elapsed(),
        attempted: true,
    }
}

/// Reports one guest unmount and whether provider teardown followed it.
///
/// `provider_teardown_succeeded` is `Some` when provider teardown followed the
/// unmount attempt; `None` records that no teardown was attempted.
pub(super) fn record_unmount(
    reporter: Option<&dyn ProvisioningReporter>,
    target: UnmountTarget<'_>,
    report: &UnmountReport,
    provider_teardown_succeeded: Option<bool>,
) {
    let (Some(report_sink), Some(volume_id)) = (reporter, target.volume_id) else {
        return;
    };
    if !report.attempted {
        return;
    }
    report_sink.cache_unmounted(&CacheUnmount {
        volume_id: volume_id.to_owned(),
        mount_path: target.mount_path.to_owned(),
        verified: report.note.is_none(),
        provider_teardown_followed: provider_teardown_succeeded.is_some(),
        provider_teardown_succeeded,
        elapsed: report.elapsed,
    });
}

/// Describes why an unmount report is not verified, if it is not.
fn unmount_report_note(
    output: &RemoteCommandOutput,
    volume_id: &str,
    mount_path: &str,
) -> Option<String> {
    let report = match cache_device::parse_report(&output.stdout) {
        Ok(report) => report,
        Err(error) => {
            return Some(format!(
                "unmount of {mount_path} for volume {volume_id} produced no usable status: {error}"
            ));
        }
    };
    if report.status() == &CacheDeviceStatus::Unmounted && output.exit_code == Some(0) {
        return None;
    }
    if report.status() == &CacheDeviceStatus::Unmounted {
        return Some(format!(
            "unmount of {mount_path} for volume {volume_id} reported {} but the command returned {}",
            report.describe(),
            exit_status_text(output.exit_code)
        ));
    }
    Some(format!(
        "unmount of {mount_path} for volume {volume_id} reported {}",
        report.describe()
    ))
}

/// Describes an SSH exit status for a diagnostic.
pub(super) fn exit_status_text(status: Option<i32>) -> String {
    status.map_or_else(
        || String::from("no exit status"),
        |code| format!("exit status {code}"),
    )
}
