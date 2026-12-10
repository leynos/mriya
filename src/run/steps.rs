//! Cache mount steps for the run workflow.
//!
//! A configured cache is resolved by its `volume-<uuid>` serial, verified as
//! ext4, mounted, and confirmed with `findmnt` before the user command runs.
//! Teardown also flushes and unmounts it before the server is deleted.

use std::fmt::Display;

use shell_escape::unix::escape;

use super::{RunError, RunOrchestrator, StepContext, VerifiedCache};
use crate::{
    backend::InstanceNetworking,
    cache_device::{self, CacheDeviceStatus},
    sync::{
        CommandRunner,
        RemoteCommandOutput,
        SyncDestination,
        Syncer,
        create_cache_directories_command,
    },
    volume::VolumeBackend,
};

/// Verified cache mount and the guest device that must back it.
#[derive(Clone, Copy)]
struct MountTarget<'a> {
    /// Guest directory the cache is mounted at.
    path: &'a str,
    /// Device path the mount was verified against.
    device: &'a str,
}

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

/// A cache setup failure, carried until its observation has finished.
///
/// Teardown runs only after the cache-restore phase is closed, so the phase's
/// duration never includes cleanup attributed to its own phase.
struct MountFailure {
    /// Human-readable description of the failure.
    message: String,
    /// Underlying sync error, when the failure came from the transport.
    source: Option<crate::sync::SyncError>,
}

/// Describes the SSH endpoint a mount call targeted.
///
/// Names the endpoint in a transport failure so the operator can tell which
/// host was being probed when no status line came back.
fn ssh_endpoint(destination: &SyncDestination) -> String {
    match destination {
        SyncDestination::Remote {
            user, host, port, ..
        } => format!("{user}@{host}:{port}"),
        SyncDestination::Local { path } => path.to_string(),
    }
}

/// Describes an SSH exit status for a diagnostic.
fn exit_status_text(status: Option<i32>) -> String {
    status.map_or_else(
        || String::from("no exit status"),
        |code| format!("exit status {code}"),
    )
}

/// Parses the mount report, requiring a successful command, a verified status
/// and a reported device.
///
/// A transport can deliver `MRIYA_CACHE_STATUS=verified` and then fail, so a
/// successful exit status is required before the device is trusted. The parse
/// and refusal diagnostics are kept so a malformed or refusing script still
/// reports why it did not verify the mount.
fn verified_mount_device(
    volume_id: &str,
    destination: &SyncDestination,
    output: &RemoteCommandOutput,
) -> Result<String, MountFailure> {
    // A missing status line usually means the SSH transport itself failed, so
    // name the endpoint the mount never reached.
    let endpoint = ssh_endpoint(destination);
    let status = exit_status_text(output.exit_code);
    let report = cache_device::parse_report(&output.stdout).map_err(|error| MountFailure {
        message: format!(
            "cache mount over {endpoint} produced no usable status ({status}): {error}"
        ),
        source: None,
    })?;

    if report.status() != &CacheDeviceStatus::Verified {
        return Err(MountFailure {
            message: format!(
                "cache volume {volume_id} was not verified: {}",
                report.describe()
            ),
            source: None,
        });
    }
    if output.exit_code != Some(0) {
        return Err(MountFailure {
            message: format!(
                "cache mount over {endpoint} reported a verified mount with {status}; the mount is not trusted without a successful command"
            ),
            source: None,
        });
    }
    let Some(device) = report.device() else {
        return Err(MountFailure {
            message: format!("cache volume {volume_id} was verified without reporting a device"),
            source: None,
        });
    };
    Ok(device.to_owned())
}

impl<B, R> RunOrchestrator<B, R>
where
    B: crate::backend::Backend + VolumeBackend,
    B::Error: Display + Send + Sync + std::error::Error + 'static,
    R: CommandRunner,
{
    /// Mounts the cache volume only when the request attached one.
    ///
    /// The instance context is the single source of the cache volume ID: the
    /// request must agree with it, so mount and teardown can never read
    /// different values. A request without an attached volume is the unchanged
    /// no-cache path.
    ///
    /// For example, a verified ext4 mount returns its device path, while a
    /// volume that did not appear fails the run and tears the instance down.
    pub(super) async fn mount_volume_if_needed(
        &self,
        context: StepContext<'_>,
        request: &crate::backend::InstanceRequest,
    ) -> Result<Option<VerifiedCache>, RunError<B::Error>> {
        let Some(volume_id) = context.instance.volume_id else {
            return Ok(None);
        };
        if request.volume_id.as_deref() != Some(volume_id) {
            return Err(RunError::CacheMount {
                message: String::from(
                    "internal error: the configured volume and the instance context disagree",
                ),
                source: None,
            });
        }
        self.observe_sync_mount(context, volume_id).await
    }

    /// Mounts and verifies the configured cache as the cache-restore phase.
    ///
    /// The observation ends before failure cleanup starts, so teardown is not
    /// attributed to the cache-restore phase.
    async fn observe_sync_mount(
        &self,
        context: StepContext<'_>,
        volume_id: &str,
    ) -> Result<Option<VerifiedCache>, RunError<B::Error>> {
        self.observer
            .observe(crate::bench::observe::Observation::PhaseStarted(
                crate::bench::record::PhaseKind::CacheRestore,
            ));
        let started = std::time::Instant::now();
        let result = self.mount_cache_volume(context, volume_id);
        self.observer
            .observe(crate::bench::observe::Observation::PhaseFinished {
                phase: crate::bench::record::PhaseKind::CacheRestore,
                duration: started.elapsed(),
                succeeded: result.is_ok(),
            });
        match result {
            Ok(device) => Ok(Some(VerifiedCache { device })),
            Err(failure) => Err(self
                .cache_failure(context, failure.message, failure.source)
                .await),
        }
    }

    /// Mounts the configured cache volume and verifies the mount source.
    ///
    /// The script resolves the disk by its `volume-<uuid>` serial, refuses the
    /// root disk, requires an ext4 signature, refuses a different source at the
    /// path, mounts the device and confirms with `findmnt` that the path's
    /// source is that device. Any other outcome fails the run and tears the
    /// instance down: a configured cache is required, not best-effort.
    ///
    /// When `create_cache_directories` is enabled, the cache subdirectories are
    /// created after verification so language toolchains can write
    /// immediately, and their exit status is checked: a missing cache
    /// directory would otherwise surface as a confusing toolchain failure.
    ///
    /// Returns the guest device path reported by the verified mount, which the
    /// remote-command preamble re-checks immediately before the user command.
    fn mount_cache_volume(
        &self,
        context: StepContext<'_>,
        volume_id: &str,
    ) -> Result<String, MountFailure> {
        let config = self.syncer.config();
        let mount_path = config.volume_mount_path.clone();
        let script = cache_device::mount_script(volume_id, &mount_path, &config.ssh_user);
        let destination = self.syncer.destination_for(context.networking);

        let output = self.run_mount_script(context, &script)?;
        let device = verified_mount_device(volume_id, &destination, &output)?;

        if config.create_cache_directories {
            let target = MountTarget {
                path: &mount_path,
                device: &device,
            };
            self.create_cache_directories(context, &target)?;
        }

        Ok(device)
    }

    /// Runs the cache mount script, mapping a transport failure.
    fn run_mount_script(
        &self,
        context: StepContext<'_>,
        script: &str,
    ) -> Result<RemoteCommandOutput, MountFailure> {
        self.syncer
            .run_remote_raw_with_env(context.networking, script, self.env.as_ref())
            .map_err(|err| MountFailure {
                message: err.to_string(),
                source: Some(err),
            })
    }

    /// Tears down after a cache failure and returns the typed error.
    async fn cache_failure(
        &self,
        context: StepContext<'_>,
        failure: String,
        source: Option<crate::sync::SyncError>,
    ) -> RunError<B::Error> {
        let message = self
            .teardown_with_note(context.instance, Some(context.networking), &failure)
            .await;
        RunError::CacheMount { message, source }
    }

    /// Creates the cache subdirectories and requires the remote command to
    /// succeed.
    fn create_cache_directories(
        &self,
        context: StepContext<'_>,
        target: &MountTarget<'_>,
    ) -> Result<(), MountFailure> {
        let MountTarget { path, device } = *target;
        // The cache was verified before this call, so a path that is now
        // unmounted or backed by another device was replaced; fail rather than
        // write cache directories onto a foreign filesystem.
        let command = format!(
            concat!(
                "if [ \"$(findmnt -no SOURCE --mountpoint {path} 2>/dev/null)\" != {device} ]; then ",
                "printf 'mriya: cache mount %s is not %s\n' {path} {device} >&2; exit 1; fi; ",
                "{create}"
            ),
            path = escape(path.into()),
            device = escape(device.into()),
            create = create_cache_directories_command(path, self.syncer.config().ssh_user.as_str())
        );
        let output = match self.syncer.run_remote_raw_with_env(
            context.networking,
            &command,
            self.env.as_ref(),
        ) {
            Ok(output) => output,
            Err(err) => {
                return Err(MountFailure {
                    message: err.to_string(),
                    source: Some(err),
                });
            }
        };
        if output.exit_code == Some(0) {
            return Ok(());
        }
        Err(MountFailure {
            message: format!(
                "creating cache directories under {} exited with {:?}: {}",
                target.path,
                output.exit_code,
                output.stderr.trim()
            ),
            source: None,
        })
    }

    /// Unmounts the cache path when a volume was configured.
    ///
    /// `mount_path` is supplied by the caller rather than read from this
    /// orchestrator's configuration, so a cleanup token can name the path the
    /// original run mounted even when a different orchestrator performs the
    /// cleanup.
    ///
    /// Returns a description of the failure, if any. The caller still requests
    /// the power-off fallback, which teardown performs; this note keeps the
    /// unmount outcome visible when teardown also fails.
    pub(super) fn unmount_cache(
        &self,
        networking: &InstanceNetworking,
        volume_id: Option<&str>,
        mount_path: &str,
    ) -> Option<String> {
        unmount_cache_with(
            &self.syncer,
            self.env.as_ref(),
            UnmountTarget {
                networking,
                volume_id,
                mount_path,
            },
        )
    }
}

/// Unmounts the cache path using `syncer` and describes a failure, if any.
///
/// Split from the orchestrator so a cleanup path can supply its own runner
/// and bound the guest unmount independently of the workload deadline.
///
/// Returns `None` only when the report is `Unmounted` and the command exited
/// zero. An `unmounted` line from an SSH call that failed or reported no status
/// is not proof that the guest flushed and detached the volume, so it stays a
/// note and the caller keeps the provider fallback.
pub(super) fn unmount_cache_with<R: CommandRunner>(
    syncer: &Syncer<R>,
    env: &dyn mockable::Env,
    target: UnmountTarget<'_>,
) -> Option<String> {
    let UnmountTarget {
        networking,
        volume_id,
        mount_path,
    } = target;
    let id = volume_id?;
    let script = cache_device::unmount_script(id, mount_path);

    match syncer.run_remote_raw_with_env(networking, &script, env) {
        Ok(output) => unmount_report_note(&output, id, mount_path),
        Err(error) => Some(format!(
            "unmount request for {mount_path} (volume {id}) failed: {error}"
        )),
    }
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
