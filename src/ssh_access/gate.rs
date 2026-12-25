//! The pre-allocation SSH access gate.
//!
//! Both `mriya run` and `mriya init` call [`check_project_keys`] before the
//! first billable operation. In `project-key` mode it asks the backend for the
//! project's enabled key state and refuses when the provider confirmed there
//! are none, or when it could not confirm the state. In `ephemeral` and
//! `external` modes the backend is not queried at all.

use std::fmt::Display;

use mockable::Env;

use super::{SshAccessError, SshAccessRefusal, identity::check_identity_file};
use crate::{
    backend::ProjectKeyStatus,
    sync::{SshAccessMode, SyncConfig},
};

/// Runs the local prerequisite checks and the pre-allocation gate.
///
/// The identity file is checked first, so a missing or unreadable key is
/// reported before any provider query. The project-key gate then runs only in
/// [`SshAccessMode::ProjectKey`] mode; `ephemeral` and `external` skip the
/// provider query entirely.
///
/// # Errors
///
/// Returns [`SshAccessError::IdentityFile`] when a configured identity file is
/// missing or unreadable, and [`SshAccessError::Refused`] when the gate refuses
/// the access route.
///
/// # Examples
///
/// ```no_run
/// # use mriya::{backend::ProjectKeyStatus, ssh_access::enforce_access, sync::{SshAccessMode, SyncConfig}};
/// # async fn demo(config: &SyncConfig) -> Result<(), mriya::ssh_access::SshAccessError> {
/// let env = mockable::DefaultEnv;
/// enforce_access(config, &env, || async {
///     Ok::<_, std::convert::Infallible>(ProjectKeyStatus::Present { count: 1 })
/// })
/// .await?;
/// # Ok(())
/// # }
/// ```
pub async fn enforce_access<F, Fut, E>(
    config: &SyncConfig,
    env: &(impl Env + ?Sized),
    status: F,
) -> Result<(), SshAccessError>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ProjectKeyStatus, E>>,
    E: Display,
{
    check_identity_file(config, env)?;
    check_project_keys(config.ssh_access, status)
        .await
        .map_err(SshAccessError::Refused)
}

/// Result of the pre-allocation access check for one workflow.
///
/// `Ok(())` means the configured route is allowed to proceed; `Err` carries
/// the refusal the CLI reports.
///
/// # Errors
///
/// Returns [`SshAccessRefusal::NoProjectKeys`] when the backend confirmed the
/// project has no enabled keys and [`SshAccessRefusal::AccessUnconfirmed`]
/// when the state could not be established.
pub async fn check_project_keys<F, Fut, E>(
    mode: SshAccessMode,
    status: F,
) -> Result<(), SshAccessRefusal>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<ProjectKeyStatus, E>>,
    E: Display,
{
    if mode != SshAccessMode::ProjectKey {
        // `ephemeral` installs its own key and `external` relies on keys the
        // operator installed; neither depends on the project key listing, so
        // the query is skipped entirely.
        return Ok(());
    }
    match status().await {
        Ok(ProjectKeyStatus::Present { .. }) => Ok(()),
        Ok(ProjectKeyStatus::Empty) => Err(SshAccessRefusal::NoProjectKeys),
        Ok(ProjectKeyStatus::Unknown { reason }) => {
            Err(SshAccessRefusal::AccessUnconfirmed { reason })
        }
        Err(error) => Err(SshAccessRefusal::AccessUnconfirmed {
            reason: error.to_string(),
        }),
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for gate mode handling and outcome mapping.

    use std::cell::Cell;

    use rstest::rstest;

    use super::*;

    /// A future returning a fixed status.
    fn fixed(status: ProjectKeyStatus) -> std::future::Ready<Result<ProjectKeyStatus, String>> {
        std::future::ready(Ok(status))
    }

    /// `project-key` with an enabled key passes.
    #[tokio::test]
    async fn project_key_with_present_passes() {
        let result = check_project_keys(SshAccessMode::ProjectKey, || {
            fixed(ProjectKeyStatus::Present { count: 2 })
        })
        .await;

        assert_eq!(result, Ok(()));
    }

    /// `project-key` with a confirmed empty listing refuses as `NoProjectKeys`.
    #[tokio::test]
    async fn project_key_with_empty_refuses_no_project_keys() {
        let result =
            check_project_keys(SshAccessMode::ProjectKey, || fixed(ProjectKeyStatus::Empty)).await;

        assert_eq!(result, Err(SshAccessRefusal::NoProjectKeys));
    }

    /// `project-key` with an unknown state refuses as `AccessUnconfirmed` and
    /// never claims the project has no keys.
    #[tokio::test]
    async fn project_key_with_unknown_refuses_access_unconfirmed() {
        let result = check_project_keys(SshAccessMode::ProjectKey, || {
            fixed(ProjectKeyStatus::Unknown {
                reason: String::from("forbidden"),
            })
        })
        .await;

        let refusal = result.expect_err("unknown must refuse");
        assert_eq!(
            refusal,
            SshAccessRefusal::AccessUnconfirmed {
                reason: String::from("forbidden")
            }
        );
        assert!(!refusal.to_string().contains("no project keys"));
    }

    /// A backend error is treated as unconfirmed rather than empty.
    #[tokio::test]
    async fn a_backend_error_is_unconfirmed() {
        let result = check_project_keys(SshAccessMode::ProjectKey, || async {
            Err(String::from("provider exploded"))
        })
        .await;

        match result {
            Err(SshAccessRefusal::AccessUnconfirmed { reason }) => {
                assert!(reason.contains("provider exploded"), "{reason}");
            }
            other => panic!("expected AccessUnconfirmed, got {other:?}"),
        }
    }

    /// `ephemeral` and `external` skip the backend query entirely.
    #[rstest]
    #[case::ephemeral(SshAccessMode::Ephemeral)]
    #[case::external(SshAccessMode::External)]
    #[tokio::test]
    async fn non_project_key_modes_skip_the_query(#[case] mode: SshAccessMode) {
        let called = Cell::new(false);
        let result = check_project_keys(mode, || {
            called.set(true);
            fixed(ProjectKeyStatus::Empty)
        })
        .await;

        assert_eq!(result, Ok(()));
        assert!(!called.get(), "the backend must not be queried for {mode}");
    }
}
