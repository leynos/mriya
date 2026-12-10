//! Structural teardown for a provisioned instance.
//!
//! Both `mriya run` and `mriya init` allocate an instance that bills until it
//! is deleted. Cleaning up by hand on every failure path is easy to forget and
//! expensive to miss: a leak is a billable virtual machine. This module owns
//! the single place where a provisioned instance is either handed back or torn
//! down, so work added inside a scope cannot skip teardown on a resolved
//! outcome.
//!
//! The work closure borrows the handle; the teardown closure consumes it. A
//! teardown is told whether it is cleaning up after a failed work closure or
//! completing a successful one, because the two policies can differ: `run`
//! detaches a cache volume only on the failure path, and `init` retains the
//! helper when a detach cannot be confirmed after readiness failed.
//!
//! The guarantee covers resolved outcomes only. A future cancelled at an
//! `.await`, a panic, a killed process, a signal, or a provider deleting the
//! resource for its own reasons can all end a scope without the teardown
//! running, and none of them is observable here. Likewise, a teardown that
//! resolves `Ok` is only as strong as the backend's contract that the
//! provider confirmed the resource is gone.

use std::convert::Infallible;

use crate::backend::InstanceHandle;

/// Why a provisioned scope is tearing its instance down.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TeardownCause {
    /// The work closure returned an error; teardown cleans up after failure.
    WorkFailed,
    /// The work closure succeeded; teardown completes the operation.
    WorkSucceeded,
}

/// A failure from a provisioned scope.
///
/// A work failure can additionally carry a teardown failure, and a teardown
/// failure after successful work carries the value that work produced. Keeping
/// the two apart is what lets a caller preserve both the primary error and the
/// completed result.
#[derive(Debug)]
pub(crate) enum ProvisionedFailure<T, WorkError, TeardownError> {
    /// The work closure failed; the teardown may also have failed.
    WorkFailed {
        /// The error the work closure returned.
        error: WorkError,
        /// The teardown outcome, when teardown also failed.
        teardown: Option<TeardownError>,
    },
    /// The work closure succeeded but teardown failed.
    TeardownFailed {
        /// The value the successful work produced.
        completed: T,
        /// The error the teardown closure returned.
        error: TeardownError,
    },
}

impl<T, WorkError, TeardownError> ProvisionedFailure<T, WorkError, TeardownError> {
    /// Converts this failure into the caller's error type.
    ///
    /// `make_work_error` receives the teardown failure, when there was one,
    /// beside the primary error. Neither error type needs to implement
    /// [`std::error::Error`]: an orchestrator rebuilds its own variant and
    /// attaches the shared teardown note from [`crate::teardown`] itself. That
    /// keeps the note on the primary diagnostic rather than on a wrapper that
    /// already carries its own prefix.
    ///
    /// `make_teardown_error` receives the completed work value when only the
    /// teardown failed.
    ///
    /// For example, a work error `"sync failed"` whose teardown also failed
    /// with `"network down"` reaches `make_work_error` as the pair
    /// `(Some("network down"), "sync failed")`.
    pub(crate) fn into_error<Error>(
        self,
        make_work_error: impl FnOnce(Option<&TeardownError>, WorkError) -> Error,
        make_teardown_error: impl FnOnce(T, TeardownError) -> Error,
    ) -> Error {
        match self {
            Self::WorkFailed { error, teardown } => make_work_error(teardown.as_ref(), error),
            Self::TeardownFailed { completed, error } => make_teardown_error(completed, error),
        }
    }
}

impl<WorkError, TeardownError> ProvisionedFailure<Infallible, WorkError, TeardownError> {
    /// Widens a failure from [`run_or_destroy`] to a caller's completed type.
    ///
    /// The completed value is impossible here, because this half never
    /// destroys a successful attempt.
    fn into_composed<T>(self) -> ProvisionedFailure<T, WorkError, TeardownError> {
        match self {
            Self::WorkFailed { error, teardown } => {
                ProvisionedFailure::WorkFailed { error, teardown }
            }
            Self::TeardownFailed { completed, .. } => match completed {},
        }
    }
}

impl<TeardownError> ProvisionedFailure<(), Infallible, TeardownError> {
    /// Adds the completed work value to a failure from [`release`].
    fn with_completed<T, WorkError>(
        self,
        value: T,
    ) -> ProvisionedFailure<T, WorkError, TeardownError> {
        match self {
            Self::WorkFailed { error, .. } => match error {},
            Self::TeardownFailed {
                completed: (),
                error,
            } => ProvisionedFailure::TeardownFailed {
                completed: value,
                error,
            },
        }
    }
}

/// Runs `work` against a provisioned instance, destroying it if the work fails.
///
/// On success the instance is handed back without being destroyed, so a caller
/// with separate work and teardown deadlines owns the teardown. On failure the
/// teardown closure consumes the handle, and its failure is reported beside the
/// work error rather than replacing it.
///
/// # Errors
///
/// Returns [`ProvisionedFailure::WorkFailed`] when `work` fails. The failure
/// carries the teardown error too when teardown also fails.
pub(crate) async fn run_or_destroy<T, WorkError, TeardownError, Work, Teardown>(
    handle: InstanceHandle,
    work: Work,
    teardown: &mut Teardown,
) -> Result<(InstanceHandle, T), ProvisionedFailure<Infallible, WorkError, TeardownError>>
where
    Work: AsyncFnOnce(&InstanceHandle) -> Result<T, WorkError>,
    Teardown: AsyncFnMut(InstanceHandle, TeardownCause) -> Result<(), TeardownError>,
{
    match work(&handle).await {
        Ok(value) => Ok((handle, value)),
        Err(error) => {
            let teardown_error = teardown(handle, TeardownCause::WorkFailed).await.err();
            Err(ProvisionedFailure::WorkFailed {
                error,
                teardown: teardown_error,
            })
        }
    }
}

/// Destroys an instance whose work has already succeeded.
///
/// This is the second half of [`run_or_destroy`], for a caller that bounds the
/// work and the teardown by separate deadlines.
///
/// # Errors
///
/// Returns [`ProvisionedFailure::TeardownFailed`] when the teardown fails.
pub(crate) async fn release<TeardownError, Teardown>(
    handle: InstanceHandle,
    teardown: &mut Teardown,
) -> Result<(), ProvisionedFailure<(), Infallible, TeardownError>>
where
    Teardown: AsyncFnMut(InstanceHandle, TeardownCause) -> Result<(), TeardownError>,
{
    match teardown(handle, TeardownCause::WorkSucceeded).await {
        Ok(()) => Ok(()),
        Err(error) => Err(ProvisionedFailure::TeardownFailed {
            completed: (),
            error,
        }),
    }
}

/// Runs `work` against a provisioned instance and always invokes teardown.
///
/// This composes [`run_or_destroy`] and [`release`] for a caller that does not
/// need the two halves separated. Every resolved outcome invokes the teardown
/// closure; that closure may deliberately retain the instance, and
/// cancellation or a panic can prevent it from running. A teardown failure
/// after successful work preserves the completed value.
///
/// # Errors
///
/// Returns [`ProvisionedFailure::WorkFailed`] when `work` fails, or
/// [`ProvisionedFailure::TeardownFailed`] when only teardown fails.
pub(crate) async fn with_provisioned<T, WorkError, TeardownError, Work, Teardown>(
    handle: InstanceHandle,
    work: Work,
    mut teardown: Teardown,
) -> Result<T, ProvisionedFailure<T, WorkError, TeardownError>>
where
    Work: AsyncFnOnce(&InstanceHandle) -> Result<T, WorkError>,
    Teardown: AsyncFnMut(InstanceHandle, TeardownCause) -> Result<(), TeardownError>,
{
    let (released, value) = match run_or_destroy(handle, work, &mut teardown).await {
        Ok(completed) => completed,
        Err(failure) => return Err(failure.into_composed()),
    };
    match release(released, &mut teardown).await {
        Ok(()) => Ok(value),
        Err(failure) => Err(failure.with_completed(value)),
    }
}

#[cfg(test)]
mod tests;
