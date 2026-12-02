//! Scripted failure paths for ref staging.

use super::{temp_dir, utf8};
use crate::{provenance::stage_ref, test_support::ScriptedRunner};

/// One failing step and the error text that identifies it.
struct FailureCase {
    /// Zero-based index of the command that should fail.
    fail_at: usize,
    /// Step name used in the assertion diagnostic.
    what: &'static str,
    /// Text the reported error must contain.
    expected: &'static str,
}

impl FailureCase {
    /// The five steps staging runs in order.
    const ALL: [Self; 5] = [
        Self {
            fail_at: 0,
            what: "repository root",
            expected: "git rev-parse failed",
        },
        Self {
            fail_at: 1,
            what: "ref lookup",
            expected: "did not resolve to a commit",
        },
        Self {
            fail_at: 2,
            what: "tree listing",
            expected: "git ls-tree failed",
        },
        Self {
            fail_at: 3,
            what: "archive",
            expected: "git archive failed",
        },
        Self {
            fail_at: 4,
            what: "extraction",
            expected: "tar -xf failed",
        },
    ];
}

/// A commit answer the runner can return before extraction begins.
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567\n";

#[test]
fn a_ref_staging_scripted_failure_at_each_step_is_reported() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    for case in FailureCase::ALL {
        let runner = ScriptedRunner::new();
        for step in 0..5 {
            if step == case.fail_at {
                runner.push_failure(1);
            } else if step == 0 {
                // The preliminary calls must succeed with usable answers, or
                // staging stops before the selected failure is reached.
                runner.push_output(Some(0), format!("{repo_path}\n"), String::new());
            } else if step == 1 {
                runner.push_output(Some(0), COMMIT, String::new());
            } else {
                runner.push_success();
            }
        }

        let result = stage_ref(&repo_path, "HEAD", &runner);
        let error = result.expect_err(case.what);
        assert!(
            error.to_string().contains(case.expected),
            "the {} failure must be reported, got: {error}",
            case.what
        );
        assert_eq!(
            runner.invocations().len(),
            case.fail_at + 1,
            "staging must stop at the {} failure",
            case.what
        );
    }
}
