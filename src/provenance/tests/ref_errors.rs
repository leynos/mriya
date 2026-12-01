//! Scripted failure paths for ref staging.

use super::{temp_dir, utf8};
use crate::{provenance::stage_ref, test_support::ScriptedRunner};

#[test]
fn a_ref_staging_scripted_failure_at_each_step_is_reported() {
    let repo = temp_dir();
    let repo_path = utf8(&repo);
    let cases = [
        (1, "repository root"),
        (2, "ref lookup"),
        (3, "tree listing"),
        (4, "archive"),
        (5, "extraction"),
    ];
    for (fail_at, what) in cases {
        let runner = ScriptedRunner::new();
        for step in 0..5 {
            if step == fail_at {
                runner.push_failure(1);
            } else {
                runner.push_success();
            }
        }

        let result = stage_ref(&repo_path, "HEAD", &runner);

        assert!(result.is_err(), "the {what} failure must be reported");
    }
}
