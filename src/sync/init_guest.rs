//! Sync adapter for the init guest-formatter port.
//!
//! Builds the cache-device format script, runs it over SSH, and parses the
//! single status line. Keeping that work here leaves the init domain with
//! domain-shaped failures and no transport dependency.

use std::{future::Future, pin::Pin};

use mockable::Env;

use super::{CommandRunner, SyncError, Syncer};
use crate::{
    backend::InstanceNetworking,
    cache_device::{self, CacheDeviceReport, CacheDeviceStatus},
    init::{FormatFailure, GuestFormatter},
    readiness::{AccessReadiness, AccessReadinessFailure},
};

/// Converts an SSH spawn or transport failure into a domain format failure.
///
/// The rendered sync error is kept in the message because CLI reporting prints
/// only the outermost display and no cause chain.
fn format_spawn_failure(error: &SyncError) -> FormatFailure {
    FormatFailure::Spawn {
        message: format!("failed to execute format command: {error}"),
    }
}

/// Classifies a non-success format report, keeping its refusal variant.
///
/// The formatter's stderr is appended only for a failed `mkfs.ext4`; a refusal
/// such as `root-disk` keeps the variant the init error maps to a dedicated
/// error.
fn classify_format_failure(report: &CacheDeviceReport, stderr: &str) -> FormatFailure {
    let message = report.describe();
    if report.status() == &CacheDeviceStatus::FormatFailed && !stderr.is_empty() {
        return FormatFailure::Protocol {
            message: format!("format failed: {message}; stderr: {stderr}"),
        };
    }
    match report.status() {
        CacheDeviceStatus::NotFound => FormatFailure::DeviceNotFound { message },
        CacheDeviceStatus::Ambiguous => FormatFailure::DeviceAmbiguous { message },
        CacheDeviceStatus::RootDisk => FormatFailure::RootDisk { message },
        CacheDeviceStatus::RootUnknown => FormatFailure::RootUnknown { message },
        CacheDeviceStatus::SignaturePresent => FormatFailure::SignaturePresent { message },
        _ => FormatFailure::Failed { message },
    }
}

impl<R: CommandRunner> GuestFormatter for Syncer<R> {
    fn wait_for_authentication<'a>(
        &'a self,
        networking: &'a InstanceNetworking,
        readiness: AccessReadiness,
        env: &'a dyn Env,
    ) -> Pin<Box<dyn Future<Output = Result<(), AccessReadinessFailure>> + 'a>> {
        Box::pin(async move {
            self.wait_for_authenticated_ssh_with_env(networking, readiness, env)
                .await
        })
    }

    fn format_volume(
        &self,
        networking: &InstanceNetworking,
        volume_id: &str,
        env: &dyn Env,
    ) -> Result<(), FormatFailure> {
        let script = cache_device::format_script(volume_id);
        let output = self
            .run_remote_raw_with_env(networking, &script, env)
            .map_err(|error| format_spawn_failure(&error))?;
        let report = cache_device::parse_report(&output.stdout).map_err(|error| {
            FormatFailure::Protocol {
                message: format!(
                    "format script produced no usable status: {error}; stderr: {}",
                    output.stderr.trim()
                ),
            }
        })?;
        // Only the formatter's own success token proves a format happened; a
        // verified or unmounted record would come from a different script and
        // must not be accepted here.
        if report.status() == &CacheDeviceStatus::Formatted {
            return Ok(());
        }
        Err(classify_format_failure(&report, output.stderr.trim()))
    }
}

#[cfg(test)]
#[path = "tests/init_guest.rs"]
mod tests;
