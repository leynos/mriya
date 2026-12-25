//! Checks that keep exact transfers from deleting a retained cache or
//! overwriting another comparison arm.
//!
//! An exact rsync transfer deletes destination entries the source does not
//! contain, so a destination that equals the cache mount or lies beneath it
//! would prune the retained cache, and two arms that resolve to one directory
//! would overwrite each other. Lexical comparison catches configured overlap
//! before provisioning; resolving the paths on the guest catches a symlinked
//! destination that only reaches the mount or the other arm remotely.

use std::fmt::Display;

use camino::Utf8Path;

use super::{RunError, RunOrchestrator, RunStop, compare_support::PairedResources};
use crate::{
    backend::{Backend, InstanceNetworking, InstanceRequest},
    sync::{CommandRunner, SyncError, paths_overlap},
};

/// Maps a guest path-resolution failure to the run error it represents.
///
/// A stop at the declared lifetime keeps its expiry classification, so the
/// manifest records `expired` and the provisioned scope tears the instance
/// down; any other failure is an invalid destination naming the problem
/// without quoting command output.
fn resolution_failure<E>(err: SyncError, subject: &str) -> RunError<E>
where
    E: std::error::Error + 'static,
{
    match err {
        SyncError::DeadlineExceeded { .. } => {
            let stage = format!("while resolving {subject}");
            RunStop::Expired.into_error(RunStop::Expired.message(&stage))
        }
        other => RunError::InvalidDestination {
            message: format!(
                "{subject} could not be resolved: {}",
                crate::run::error::sync_problem(&other)
            ),
        },
    }
}

/// A transfer destination and the cache mount it must not reach.
#[derive(Clone, Copy, Debug)]
pub(super) struct DestinationPaths<'a> {
    /// Path the exact transfer writes to.
    pub(super) destination: &'a Utf8Path,
    /// Mounted cache path the transfer must stay outside.
    pub(super) cache_mount: &'a Utf8Path,
}

/// Rejects a staged run whose configured destination overlaps the cache mount.
///
/// This lexical check runs before the instance is created, so an obvious
/// overlap costs no provisioning. A destination that only reaches the mount
/// through a remote symlink is caught later by the guest-side resolution.
///
/// # Errors
///
/// Returns [`RunError::InvalidDestination`] when the request attaches a cache
/// volume and the normalized destination overlaps the mount.
pub(super) fn validate_recorded_destination<E>(
    request: &InstanceRequest,
    config: &crate::sync::SyncConfig,
) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    if request.volume_id.is_none() {
        return Ok(());
    }
    validate_destination_paths(DestinationPaths {
        destination: Utf8Path::new(&config.remote_path),
        cache_mount: Utf8Path::new(&config.volume_mount_path),
    })
}

/// Rejects normalized destination paths that overlap the cache mount.
pub(super) fn validate_destination_paths<E>(paths: DestinationPaths<'_>) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    if paths_overlap(paths.destination, paths.cache_mount) {
        return Err(RunError::InvalidDestination {
            message: format!(
                concat!(
                    "the recorded transfer destination {destination} overlaps the cache mount ",
                    "{mount}; choose a remote path outside the mount"
                ),
                destination = paths.destination,
                mount = paths.cache_mount
            ),
        });
    }
    Ok(())
}

impl<B, R> RunOrchestrator<B, R>
where
    B: Backend + crate::volume::VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Rejects a staged run whose destination reaches the cache through a
    /// remote symlink.
    ///
    /// Runs after readiness and before the mount, and again after the mount
    /// before the exact transfer: mounting the volume can change how a
    /// symlink on the guest resolves. A rejected destination leaves the cache
    /// untouched. A request with no cache volume skips the guest round-trip
    /// entirely.
    ///
    /// # Errors
    ///
    /// Returns [`RunError::InvalidDestination`] when the guest path cannot be
    /// resolved or the resolved destination overlaps the cache mount, and
    /// [`RunError::Expired`] when resolution stopped at the declared lifetime.
    pub(super) fn validate_resolved_destination(
        &self,
        networking: &InstanceNetworking,
        request: &InstanceRequest,
    ) -> Result<(), RunError<B::Error>> {
        if request.volume_id.is_none() {
            return Ok(());
        }
        let config = self.syncer.config();
        let destination = Utf8Path::new(&config.remote_path);
        let cache_mount = Utf8Path::new(&config.volume_mount_path);
        let resolved = self
            .syncer
            .resolve_remote_paths(networking, &[destination, cache_mount], self.env.as_ref())
            .map_err(|err| resolution_failure(err, "the recorded transfer destination"))?;
        let mut resolved_paths = resolved.into_iter();
        let Some(resolved_destination) = resolved_paths.next() else {
            return Err(RunError::InvalidDestination {
                message: String::from(
                    "the recorded transfer destination was not resolved on the guest",
                ),
            });
        };
        let Some(resolved_mount) = resolved_paths.next() else {
            return Err(RunError::InvalidDestination {
                message: String::from("the cache mount was not resolved on the guest"),
            });
        };
        validate_destination_paths(DestinationPaths {
            destination: resolved_destination.as_path(),
            cache_mount: resolved_mount.as_path(),
        })
    }

    /// Rejects comparison arms that reach another arm or the cache through a
    /// remote symlink.
    ///
    /// The lexical check runs before provisioning; this guest-side resolution
    /// runs after readiness and before the cache mount, and again after the
    /// mount before an arm is transferred, because mounting the volume can
    /// change how a symlink on the guest resolves. A symlinked destination
    /// therefore cannot prune the retained cache or overwrite the other arm.
    pub(super) fn validate_comparison_destinations(
        &self,
        resources: &PairedResources<'_>,
        request: &InstanceRequest,
    ) -> Result<(), RunError<B::Error>> {
        let names = resources
            .arms
            .iter()
            .map(|arm| arm.name.as_str())
            .collect::<Vec<_>>();
        self.validate_resolved_arm_destinations(resources.networking, request, &names)
    }

    /// Rejects comparison arms that resolve to one directory or reach the
    /// cache through a remote symlink.
    ///
    /// Each arm directory is resolved on the guest, alongside the cache mount
    /// when the request attaches one, so a symlinked `remote_path` or arm
    /// directory that aliases the other arm or lands in the mount is caught
    /// even when the configured paths look disjoint. Arms are compared with
    /// each other even when no cache is attached, because two exact transfers
    /// to one directory would overwrite each other while the manifest named
    /// two sources. The caller runs it before the mount and again after the
    /// mount before any arm transfer.
    ///
    /// # Errors
    ///
    /// Returns [`RunError::InvalidDestination`] when a guest path cannot be
    /// resolved, two arms overlap, or an arm overlaps the resolved cache mount,
    /// and [`RunError::Expired`] when resolution stopped at the declared
    /// lifetime.
    pub(super) fn validate_resolved_arm_destinations(
        &self,
        networking: &InstanceNetworking,
        request: &InstanceRequest,
        arm_names: &[&str],
    ) -> Result<(), RunError<B::Error>> {
        let config = self.syncer.config();
        let remote_path = Utf8Path::new(&config.remote_path);
        let cache_mount = Utf8Path::new(&config.volume_mount_path);
        let arm_paths = arm_names
            .iter()
            .map(|arm| remote_path.join(arm))
            .collect::<Vec<_>>();
        let has_cache = request.volume_id.is_some();
        let mut guests = Vec::new();
        if has_cache {
            guests.push(cache_mount);
        }
        guests.extend(arm_paths.iter().map(camino::Utf8PathBuf::as_path));
        let resolved = self
            .syncer
            .resolve_remote_paths(networking, &guests, self.env.as_ref())
            .map_err(|err| resolution_failure(err, "the comparison arm destinations"))?;
        let (mount, arms) = if has_cache {
            let Some((mount, arms)) = resolved.split_first() else {
                return Err(RunError::InvalidDestination {
                    message: String::from("the cache mount was not resolved on the guest"),
                });
            };
            (Some(mount.as_path()), arms)
        } else {
            (None, resolved.as_slice())
        };
        validate_arm_pair_overlap(arm_names, arms)?;
        if let Some(resolved_mount) = mount {
            validate_arms_against_mount(arm_names, arms, resolved_mount)?;
        }
        Ok(())
    }
}

/// A comparison's configured arm path root and cache mount.
#[derive(Clone, Copy, Debug)]
pub(super) struct ArmDestinations<'a> {
    /// Remote path each arm directory sits under.
    pub(super) remote_path: &'a Utf8Path,
    /// Mounted cache path the arm directories must not overlap.
    pub(super) cache_mount: &'a Utf8Path,
}

/// Rejects an arm destination that overlaps another arm or the cache mount.
///
/// An exact transfer deletes remote entries the arm does not contain, so an
/// arm directory inside the cache mount would prune the retained cache and two
/// arms on one directory would overwrite each other. Paths are normalized
/// before comparison, so `..` components cannot disguise an overlap; the
/// guest-side resolution checks symlinks later, before the mount.
pub(super) fn validate_arm_destinations<E>(
    destinations: ArmDestinations<'_>,
    request: &InstanceRequest,
    arm_names: &[&str],
) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    let arm_paths = arm_names
        .iter()
        .map(|arm| destinations.remote_path.join(arm))
        .collect::<Vec<_>>();
    validate_arm_pair_overlap(arm_names, &arm_paths)?;
    if request.volume_id.is_none() {
        return Ok(());
    }
    for (arm, destination) in arm_names.iter().zip(arm_paths.iter()) {
        if paths_overlap(destinations.cache_mount, destination.as_path()) {
            return Err(RunError::InvalidDestination {
                message: format!(
                    concat!(
                        "arm `{arm}` would transfer to {destination}, which overlaps the cache ",
                        "mount {mount}; choose a remote path outside the mount"
                    ),
                    arm = arm,
                    destination = destination,
                    mount = destinations.cache_mount
                ),
            });
        }
    }
    Ok(())
}

/// Rejects two arm destinations that equal or contain each other.
fn validate_arm_pair_overlap<E>(
    arm_names: &[&str],
    destinations: &[camino::Utf8PathBuf],
) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    for (index, first_arm) in arm_names.iter().enumerate() {
        let Some(first_destination) = destinations.get(index) else {
            continue;
        };
        let Some(remaining_arms) = arm_names.get(index + 1..) else {
            continue;
        };
        let Some(remaining_destinations) = destinations.get(index + 1..) else {
            continue;
        };
        for (second_arm, second_destination) in remaining_arms.iter().zip(remaining_destinations) {
            if paths_overlap(first_destination.as_path(), second_destination.as_path()) {
                return Err(RunError::InvalidDestination {
                    message: format!(
                        concat!(
                            "arm `{first}` would transfer to {first_destination}, which overlaps ",
                            "arm `{second}` at {second_destination}; choose distinct arm ",
                            "destinations"
                        ),
                        first = first_arm,
                        second = second_arm,
                        first_destination = first_destination,
                        second_destination = second_destination
                    ),
                });
            }
        }
    }
    Ok(())
}

/// Rejects resolved arm destinations that overlap the resolved cache mount.
fn validate_arms_against_mount<E>(
    arm_names: &[&str],
    destinations: &[camino::Utf8PathBuf],
    cache_mount: &Utf8Path,
) -> Result<(), RunError<E>>
where
    E: std::error::Error + 'static,
{
    for (arm, destination) in arm_names.iter().zip(destinations) {
        if paths_overlap(destination.as_path(), cache_mount) {
            return Err(RunError::InvalidDestination {
                message: format!(
                    concat!(
                        "arm `{arm}` would transfer to {destination}, which overlaps the ",
                        "cache mount {mount}; choose a remote path outside the mount"
                    ),
                    arm = arm,
                    destination = destination,
                    mount = cache_mount
                ),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "destination_tests.rs"]
mod tests;
