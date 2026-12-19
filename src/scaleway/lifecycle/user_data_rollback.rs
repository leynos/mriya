//! User-data upload and rollback helpers for a created server.
//!
//! Uploading cloud-init data while the server is stopped keeps the create
//! cleanup simple: a failure can delete a server that holds nothing
//! persistent. These helpers live apart from the port implementation to keep
//! that module within its size budget.

use super::{
    super::{ScalewayBackend, ScalewayBackendError, backend_impl::PROVIDER_NAME},
    CreatedServer,
    ShutdownOutcome,
};
use crate::backend::InstanceHandle;

impl ScalewayBackend {
    /// Checks that the created server is stopped, then uploads its user-data.
    ///
    /// The state check is strict because an upload after boot would not affect
    /// the running instance's cloud-init. A server that is already running is
    /// therefore rolled back rather than allowed to continue without the
    /// payload the caller asked for.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A stopped server accepts the upload.
    /// backend
    ///     .apply_user_data_before_boot(&stopped, &handle, "#cloud-config\n")
    ///     .await?;
    ///
    /// // A running server is refused before any upload.
    /// let err = backend
    ///     .apply_user_data_before_boot(&running, &handle, "#cloud-config\n")
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::UserDataFailed { .. }));
    /// ```
    pub(in crate::scaleway) async fn apply_user_data_before_boot(
        &self,
        server: &CreatedServer,
        handle: &InstanceHandle,
        user_data: &str,
    ) -> Result<(), ScalewayBackendError> {
        if server.state != "stopped" {
            let failure = ScalewayBackendError::UserDataFailed {
                instance_id: server.id.clone(),
                message: format!(
                    concat!(
                        "cloud-init user-data requires a stopped instance, but the provider ",
                        "reported state '{}'"
                    ),
                    server.state
                ),
            };
            return Err(self
                .roll_back_user_data_failure(handle, server, failure)
                .await);
        }

        if let Err(failure) = self.set_cloud_init_user_data(handle, user_data).await {
            return Err(self
                .roll_back_user_data_failure(handle, server, failure)
                .await);
        }

        Ok(())
    }

    /// Destroys a server whose user-data step failed, preserving both errors.
    ///
    /// No cache volume is attached at this point, so the server can be stopped
    /// and deleted without risking persistent storage. The create response is
    /// passed through because its state and permitted actions decide whether a
    /// shutdown is needed before the delete. A failed rollback reports both
    /// failures rather than hiding the original one.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A successful rollback returns the original user-data failure.
    /// let err = backend
    ///     .roll_back_user_data_failure(&handle, &stopped, user_error)
    ///     .await;
    /// assert!(matches!(err, ScalewayBackendError::UserDataFailed { .. }));
    ///
    /// // A failed rollback preserves both errors.
    /// let err = backend
    ///     .roll_back_user_data_failure(&handle, &running, user_error)
    ///     .await;
    /// assert!(matches!(err, ScalewayBackendError::UserDataRollbackFailed { .. }));
    /// ```
    async fn roll_back_user_data_failure(
        &self,
        handle: &InstanceHandle,
        created: &CreatedServer,
        failure: ScalewayBackendError,
    ) -> ScalewayBackendError {
        match self.stop_and_delete_for_rollback(handle, created).await {
            Ok(()) => failure,
            Err(cleanup) => ScalewayBackendError::UserDataRollbackFailed {
                primary: Box::new(failure),
                cleanup: Box::new(cleanup),
            },
        }
    }

    /// Stops a server that is still running, then deletes it and confirms it
    /// is gone.
    ///
    /// The raw delete used by teardown is rejected while a server is running
    /// (the probe in issue #154 saw `precondition_failed`), so the rollback
    /// uses the create response's permitted actions to power the server off
    /// and waits for the `stopped` state before deleting. A state that offers
    /// no stop action is reported rather than deleting blindly.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A stopped server is deleted directly.
    /// backend.stop_and_delete_for_rollback(&handle, &stopped).await?;
    ///
    /// // A running server is powered off and confirmed stopped first.
    /// backend.stop_and_delete_for_rollback(&handle, &running).await?;
    ///
    /// // No advertised stop action leaves the server in place.
    /// let err = backend
    ///     .stop_and_delete_for_rollback(&handle, &unstoppable)
    ///     .await
    ///     .unwrap_err();
    /// assert!(matches!(err, ScalewayBackendError::PowerOffNotAllowed { .. }));
    /// ```
    async fn stop_and_delete_for_rollback(
        &self,
        handle: &InstanceHandle,
        created: &CreatedServer,
    ) -> Result<(), ScalewayBackendError> {
        use crate::bench::lifecycle::LifecycleEvent;

        if created.state != "stopped" {
            let action = Self::stop_action(&created.allowed_actions).ok_or_else(|| {
                ScalewayBackendError::PowerOffNotAllowed {
                    instance_id: handle.id.clone(),
                    state: created.state.clone(),
                }
            })?;
            self.send_instance_action(handle, action).await?;
            if self.wait_until_stopped(handle).await? == ShutdownOutcome::Gone {
                // No delete was issued, so there is no teardown to report.
                return Ok(());
            }
        }

        self.notify_lifecycle(&LifecycleEvent::TeardownRequested {
            provider: String::from(PROVIDER_NAME),
            resource_id: handle.id.clone(),
        });
        if let Err(error) = self.delete_instance(handle).await {
            self.notify_lifecycle(&LifecycleEvent::TeardownUnverified {
                provider: String::from(PROVIDER_NAME),
                resource_id: handle.id.clone(),
                reason: error.to_string(),
            });
            return Err(error);
        }
        match self.wait_until_gone(handle).await {
            Ok(()) => {
                self.notify_lifecycle(&LifecycleEvent::TeardownVerified {
                    provider: String::from(PROVIDER_NAME),
                    resource_id: handle.id.clone(),
                });
                Ok(())
            }
            Err(error) => {
                self.notify_lifecycle(&LifecycleEvent::TeardownUnverified {
                    provider: String::from(PROVIDER_NAME),
                    resource_id: handle.id.clone(),
                    reason: error.to_string(),
                });
                Err(error)
            }
        }
    }

    /// Picks the provider action that stops a server, preferring immediate
    /// power-off over the graceful stop.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // The immediate power-off is preferred when both are advertised.
    /// let actions = vec![String::from("stop"), String::from("poweroff")];
    /// assert_eq!(ScalewayBackend::stop_action(&actions), Some("poweroff"));
    ///
    /// // A server with no advertised stop action yields none.
    /// assert_eq!(ScalewayBackend::stop_action(&[]), None);
    /// ```
    pub(in crate::scaleway) fn stop_action(allowed_actions: &[String]) -> Option<&'static str> {
        ["poweroff", "stop"].into_iter().find(|candidate| {
            allowed_actions
                .iter()
                .any(|allowed| allowed.as_str() == *candidate)
        })
    }
}
