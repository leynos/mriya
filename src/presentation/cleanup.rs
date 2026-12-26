//! Operator-facing wording for ownership-aware cleanup failures.
//!
//! The cleanup domain types carry only the residual resources and causes.
//! This module renders them into the sentences operators read and owns the
//! `Display` implementations those error values require.

use std::fmt;

use crate::cleanup::{CleanupFailure, ResidualResource};

/// Renders one residual resource as `kind id@zone (cause)`.
///
/// # Parameters
///
/// - `residual`: the resource that remains and the cause it could not be removed or verified.
///
/// # Returns
///
/// The resource rendered as its kind, identifier, zone, and cause.
///
/// # Examples
///
/// ```
/// use mriya::{
///     cleanup::ResidualResource,
///     ownership::ResourceRef,
///     presentation::cleanup::render_residual_resource,
/// };
///
/// let residual = ResidualResource::new(ResourceRef::server("srv-1", "fr-par-1"), "403 denied");
/// assert_eq!(
///     render_residual_resource(&residual),
///     "server srv-1@fr-par-1 (403 denied)",
/// );
/// ```
#[must_use]
pub fn render_residual_resource(residual: &ResidualResource) -> String {
    format!("{} ({})", residual.resource, residual.cause)
}

/// Renders a cleanup failure into the operator-facing sentence.
///
/// # Parameters
///
/// - `failure`: the residual resources and causes accumulated during cleanup.
///
/// # Returns
///
/// The operator-facing sentence listing every residual resource and cause, or
/// reporting that none was recorded.
///
/// # Examples
///
/// ```
/// use mriya::{
///     cleanup::CleanupFailure,
///     ownership::ResourceRef,
///     presentation::cleanup::render_cleanup_failure,
/// };
///
/// let mut failure = CleanupFailure::new();
/// failure.add_cause("list servers failed");
/// assert_eq!(
///     render_cleanup_failure(&failure),
///     "cleanup failed: list servers failed",
/// );
/// ```
#[must_use]
pub fn render_cleanup_failure(failure: &CleanupFailure) -> String {
    let residual = failure
        .residual
        .iter()
        .map(render_residual_resource)
        .collect::<Vec<_>>()
        .join("; ");
    let causes = failure.causes.join("; ");
    match (residual.is_empty(), causes.is_empty()) {
        (true, true) => String::from("cleanup failed without a reported cause"),
        (false, true) => format!("cleanup could not verify: {residual}"),
        (true, false) => format!("cleanup failed: {causes}"),
        (false, false) => format!("cleanup could not verify: {residual}; {causes}"),
    }
}

impl fmt::Display for ResidualResource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&render_residual_resource(self))
    }
}

impl fmt::Display for CleanupFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&render_cleanup_failure(self))
    }
}

#[cfg(test)]
mod tests {
    //! Rendering tests for cleanup failures and residual resources.

    use rstest::rstest;

    use super::*;
    use crate::ownership::ResourceRef;

    #[rstest]
    fn residual_renders_kind_id_and_zone_with_cause() {
        let mut failure = CleanupFailure::new();
        failure.add(ResourceRef::server("srv-1", "fr-par-1"), "403 denied");
        failure.add(
            ResourceRef::instance_volume("vol-1", "fr-par-1"),
            "still in_use",
        );
        assert_eq!(
            failure.to_string(),
            concat!(
                "cleanup could not verify: server srv-1@fr-par-1 (403 denied); ",
                "instance-volume vol-1@fr-par-1 (still in_use)"
            )
        );
    }

    #[rstest]
    fn causes_render_without_residual_resources() {
        let mut failure = CleanupFailure::new();
        failure.add_cause("list servers failed");
        assert_eq!(failure.to_string(), "cleanup failed: list servers failed");
        assert!(!failure.is_empty());
    }

    #[rstest]
    fn display_covers_an_empty_failure_and_one_with_both_parts() {
        assert_eq!(
            CleanupFailure::new().to_string(),
            "cleanup failed without a reported cause"
        );

        let mut failure = CleanupFailure::new();
        failure.add(ResourceRef::server("srv-1", "fr-par-1"), "403 denied");
        failure.add_cause("list volumes failed");
        assert_eq!(
            failure.to_string(),
            concat!(
                "cleanup could not verify: server srv-1@fr-par-1 (403 denied); ",
                "list volumes failed"
            )
        );
    }
}
