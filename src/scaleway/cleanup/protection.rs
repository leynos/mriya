//! The ownership-aware cleanup pass, parameterized by volume protection.
//!
//! The pass reconciles interrupted creates, tears down every owned server, and
//! deletes owned volumes and IPs through the API that owns each. Volume
//! protection is a parameter so a test can script the configuration guard and
//! the current cache identifier without a real configuration file; production
//! passes [`AmbientProtection`] through the backend's own cleanup entry point.

use crate::{
    cleanup::{CleanupFailure, CleanupReport},
    ownership::{ResourceKind, ResourceLedger},
    scaleway::{
        ScalewayBackend,
        cleanup_support::{CleanupAccumulator, owned_ids},
        cleanup_volumes::VolumeProtection,
    },
};

impl ScalewayBackend {
    /// Removes every owned resource using an injected volume protection.
    ///
    /// Production enters through [`ScalewayBackend::cleanup_ledger`], which
    /// supplies [`AmbientProtection`]. The protection tests supply their own
    /// guard and cache lookup, so the protected-volume branches are driven
    /// without a real configuration file.
    ///
    /// # Errors
    ///
    /// Returns [`CleanupFailure`] naming the residual resources and the causes
    /// that prevented verification.
    pub(in crate::scaleway) async fn cleanup_ledger_with(
        &self,
        ledger: &ResourceLedger,
        protection: &impl VolumeProtection,
    ) -> Result<CleanupReport, CleanupFailure> {
        let mut acc = CleanupAccumulator::new(ledger.scope().project_id);

        self.reconcile_missing_server(ledger, &mut acc).await;
        self.reconcile_missing_volume(ledger, &mut acc).await;

        for server in owned_ids(ledger, ResourceKind::Server) {
            self.clean_owned_server(&server, ledger, &mut acc).await;
        }

        self.clean_owned_volumes(ledger, &mut acc, protection).await;
        self.clean_owned_ips(ledger, &mut acc).await;
        self.verify_preserved(ledger, &mut acc).await;

        acc.report.warnings.extend(ledger.warnings());
        let CleanupAccumulator {
            report, failure, ..
        } = acc;
        if failure.is_empty() {
            return Ok(report);
        }
        Err(failure)
    }
}
