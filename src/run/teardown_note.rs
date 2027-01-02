//! Reporting a raw teardown failure to the operator.

/// Reports a raw teardown failure to standard error.
///
/// The manifest records only a fixed note, so this is the operator's only
/// view of why the instance may remain.
pub(super) fn report_teardown_failure<E: std::fmt::Display>(error: &E) {
    use std::io::Write as _;

    drop(writeln!(
        std::io::stderr(),
        "mriya: instance teardown failed: {error}"
    ));
}
