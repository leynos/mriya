//! The pre-allocation SSH access gate.
//!
//! Both `mriya run` and `mriya init` call [`check_project_keys`] before the
//! first billable operation. In `project-key` mode it asks the backend for the
//! project's enabled key state and refuses when the provider confirmed there
//! are none, or when it could not confirm the state. In `ephemeral` and
//! `external` modes the backend is not queried at all.

use std::fmt::Display;

use super::{SshAccessMode, SshAccessRefusal, classify_project_key_status};
use crate::backend::ProjectKeyStatus;

/// Runs the pre-allocation project-key check for one workflow.
///
/// `Ok(())` means the configured route is allowed to proceed; `Err` carries
/// the refusal the CLI reports.
///
/// # Errors
///
/// Returns [`SshAccessRefusal::NoProjectKeys`] when the backend confirmed the
/// project has no enabled keys and [`SshAccessRefusal::AccessUnconfirmed`]
/// when the state could not be established.
///
/// # Examples
///
/// ```no_run
/// use mriya::{
///     backend::ProjectKeyStatus,
///     ssh_access::{SshAccessMode, check_project_keys},
/// };
///
/// # async fn demo() -> Result<(), mriya::ssh_access::SshAccessRefusal> {
/// check_project_keys(SshAccessMode::ProjectKey, || async {
///     Ok::<_, std::convert::Infallible>(ProjectKeyStatus::Present { count: 1 })
/// })
/// .await
/// # }
/// ```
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
    let answer = status()
        .await
        .map_err(|error| SshAccessRefusal::AccessUnconfirmed {
            cause: crate::backend::ProjectKeyUnknownCause::Unavailable,
            detail: error.to_string(),
        })?;
    classify_project_key_status(answer)
}

#[cfg(test)]
mod tests {
    //! Unit tests for gate mode handling and outcome mapping.

    use std::cell::Cell;

    use rstest::rstest;

    use super::*;
    use crate::backend::ProjectKeyUnknownCause;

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

    /// `project-key` with an unknown state refuses as `AccessUnconfirmed` with
    /// the backend's cause and detail preserved.
    #[tokio::test]
    async fn project_key_with_unknown_refuses_access_unconfirmed() {
        let result = check_project_keys(SshAccessMode::ProjectKey, || {
            fixed(ProjectKeyStatus::Unknown {
                cause: ProjectKeyUnknownCause::Forbidden,
                detail: String::from("forbidden"),
            })
        })
        .await;

        let refusal = result.expect_err("unknown must refuse");
        assert_eq!(refusal.cause(), Some(ProjectKeyUnknownCause::Forbidden));
        match &refusal {
            SshAccessRefusal::AccessUnconfirmed { detail, .. } => {
                assert_eq!(detail, "forbidden");
            }
            other @ SshAccessRefusal::NoProjectKeys => {
                panic!("expected AccessUnconfirmed, got {other:?}")
            }
        }
        assert!(!refusal.to_string().contains("no project SSH key"));
    }

    /// A backend error is treated as unconfirmed with the `Unavailable` cause.
    #[tokio::test]
    async fn a_backend_error_is_unconfirmed() {
        let result = check_project_keys(SshAccessMode::ProjectKey, || async {
            Err(String::from("provider exploded"))
        })
        .await;

        match result {
            Err(SshAccessRefusal::AccessUnconfirmed { cause, detail }) => {
                assert_eq!(cause, ProjectKeyUnknownCause::Unavailable);
                assert!(detail.contains("provider exploded"), "{detail}");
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
