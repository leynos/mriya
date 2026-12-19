//! Cache mount steps for the run workflow.
//!
//! A configured cache is resolved by its `volume-<uuid>` serial, verified as
//! ext4, mounted, and confirmed with `findmnt` before the user command runs.
//! Teardown also flushes and unmounts it before the server is deleted.

use std::fmt::Display;

use shell_escape::unix::escape;

use super::{RunError, RunOrchestrator, StepContext, VerifiedCache, unmount::exit_status_text};
use crate::{
    cache_device::{self, CacheDeviceStatus},
    sync::{
        CommandRunner,
        RemoteCommandOutput,
        SyncDestination,
        create_cache_directories_command,
        normalize_guest_path,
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

/// Builds the mount script with workspace and cache-mount alias checks.
///
/// The checks run in the same SSH call as the mount, so they apply to every
/// attached-cache transfer whether or not cache directory creation is enabled.
/// Both configured guest paths are resolved and compared with their lexically
/// normalized spellings: an aliased workspace or an aliased mount path could
/// otherwise make the lexical cache exclusion miss the mounted cache and let
/// rsync `--delete` remove its contents. Equivalent spellings such as `/work/.`
/// and `/work//` pass. `readlink -m` tolerates components that do not exist
/// yet, because rsync creates the workspace; `-f` is the fallback on guests
/// without `-m`.
pub(super) fn mount_script_with_workspace_guard(
    script: &str,
    remote_path: &str,
    volume_mount_path: &str,
) -> String {
    let workspace = escape(remote_path.into());
    let expected_workspace = escape(normalize_guest_path(remote_path).into());
    let mount = escape(volume_mount_path.into());
    let expected_mount = escape(normalize_guest_path(volume_mount_path).into());
    format!(
        concat!(
            "mriya_workspace={workspace}\n",
            "mriya_resolved=$(readlink -m \"$mriya_workspace\" 2>/dev/null || ",
            "readlink -f \"$mriya_workspace\" 2>/dev/null || true)\n",
            "if [ \"$mriya_resolved\" != {expected_workspace} ]; then\n",
            "  printf 'mriya: workspace %s resolves to %s; refusing to sync into an aliased path\\n' ",
            "\"$mriya_workspace\" \"$mriya_resolved\" >&2\n",
            "  echo \"MRIYA_CACHE_STATUS=workspace-aliased\"\n",
            "  exit 0\n",
            "fi\n",
            "mriya_mount={mount}\n",
            "mriya_mount_resolved=$(readlink -m \"$mriya_mount\" 2>/dev/null || ",
            "readlink -f \"$mriya_mount\" 2>/dev/null || true)\n",
            "if [ \"$mriya_mount_resolved\" != {expected_mount} ]; then\n",
            "  printf 'mriya: cache mount path %s resolves to %s; refusing to sync through an aliased path\\n' ",
            "\"$mriya_mount\" \"$mriya_mount_resolved\" >&2\n",
            "  echo \"MRIYA_CACHE_STATUS=mount-aliased\"\n",
            "  exit 0\n",
            "fi\n",
            "{script}"
        ),
        workspace = workspace,
        expected_workspace = expected_workspace,
        mount = mount,
        expected_mount = expected_mount,
        script = script,
    )
}

/// Builds the guarded mount script from a run's sync configuration.
///
/// Kept separate so the test suite can prove both alias guards are present
/// whether or not `create_cache_directories` is enabled.
pub(super) fn guarded_mount_script(config: &crate::sync::SyncConfig, volume_id: &str) -> String {
    let mount_script =
        cache_device::mount_script(volume_id, &config.volume_mount_path, &config.ssh_user);
    mount_script_with_workspace_guard(
        &mount_script,
        &config.remote_path,
        &config.volume_mount_path,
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
        let stderr = output.stderr.trim();
        let detail = if stderr.is_empty() {
            String::new()
        } else {
            format!("; {stderr}")
        };
        return Err(MountFailure {
            message: format!(
                "cache volume {volume_id} was not verified: {}{detail}",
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
    /// source is that device. It also refuses a configured workspace that
    /// resolves through a symbolic link, because the cache exclusion compares
    /// guest paths lexically. Any other outcome fails the run and tears the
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
        let script = guarded_mount_script(config, volume_id);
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
}
