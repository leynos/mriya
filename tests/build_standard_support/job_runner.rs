//! Reads the `runs-on` value of the job that contains a workflow step.
//!
//! The job block is found at the indentation of the first key under `jobs:`,
//! so a macOS exemption is scoped to the job that declares it rather than to
//! the nearest preceding `runs-on:`. The regression tests at the bottom pin
//! the trailing-`runs-on` and commented-header cases that a nearest-above
//! reading gets wrong.

use super::{indent, opens_step};

/// Returns the value of one `runs-on:` line.
fn runs_on_value(line: &str) -> Option<&str> {
    let value = line.trim().strip_prefix("runs-on:")?;
    Some(
        value
            .split('#')
            .next()
            .unwrap_or_default()
            .trim()
            .trim_matches(['\'', '"']),
    )
}

/// Returns whether `line` carries content rather than whitespace or a comment.
fn is_content(line: &str) -> bool { !line.trim().is_empty() && !line.trim_start().starts_with('#') }

/// Returns `line` with a trailing YAML comment removed.
///
/// The job keys in these fixtures are unquoted mapping keys, so the first `#`
/// starts the comment. Comment text must not hide the `jobs:` key or the
/// colon that terminates a job header.
fn key_text(line: &str) -> &str { line.split('#').next().unwrap_or_default().trim_end() }

/// Returns the `runs-on` value of the job containing line `at`, if any.
///
/// The containing job is found first, at the indentation of the first key under
/// `jobs:`, and its own `runs-on` is then read anywhere in that job's block.
/// Key order therefore does not matter, and a `runs-on` nested inside a step
/// cannot be mistaken for the job's own. A snippet without a `jobs:` block
/// keeps the nearest-above reading the small step fixtures rely on.
pub(super) fn runner_for_step<'a>(lines: &[&'a str], at: usize) -> Option<&'a str> {
    let Some(jobs) = lines
        .iter()
        .position(|line| indent(line) == 0 && key_text(line) == "jobs:")
    else {
        let before = lines.get(..at)?;
        return before.iter().rev().find_map(|line| runs_on_value(line));
    };
    let job_indent = lines
        .iter()
        .skip(jobs + 1)
        .find(|line| is_content(line))
        .map(|line| indent(line))?;
    let job_start = (jobs + 1..at).rev().find(|index| {
        lines.get(*index).is_some_and(|line| {
            indent(line) == job_indent && key_text(line).ends_with(':') && !opens_step(line)
        })
    })?;
    let job_end = (job_start + 1..lines.len())
        .find(|index| {
            lines
                .get(*index)
                .is_some_and(|line| is_content(line) && indent(line) <= job_indent)
        })
        .unwrap_or(lines.len());
    // A step outside the selected block must not inherit that job's runner.
    if !(job_start + 1..job_end).contains(&at) {
        return None;
    }
    let block = lines.get(job_start..job_end)?;
    let key_indent = block
        .iter()
        .skip(1)
        .filter(|line| is_content(line))
        .map(|line| indent(line))
        .min()?;
    block
        .iter()
        .filter(|line| indent(line) == key_indent)
        .find_map(|line| runs_on_value(line))
}

#[cfg(test)]
mod tests {
    //! Regression tests for reading a step's containing job.

    use super::super::{Workflow, linker_install_problems};

    /// A Linux job whose `runs-on` follows its steps must not inherit the
    /// preceding macOS job's exemption.
    #[test]
    fn a_trailing_runs_on_belongs_to_its_own_job() {
        let text = concat!(
            "jobs:\n",
            "  macos:\n",
            "    runs-on: macos-15\n",
            "    steps:\n",
            "      - uses: org/shared-actions/.github/actions/setup-rust@abc\n",
            "        with:\n",
            "          install-mold: 'false'\n",
            "  linux:\n",
            "    steps:\n",
            "      - uses: org/shared-actions/.github/actions/setup-rust@abc\n",
            "        with:\n",
            "          install-mold: 'false'\n",
            "    runs-on: ubuntu-latest\n",
        );

        let problems = linker_install_problems(&Workflow {
            file: "fixture.yml",
            text,
        });

        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems
                .first()
                .is_some_and(|problem| problem.contains(":10:")),
            "{problems:?}"
        );
    }

    /// A comment after a job key must not hide the colon that starts its block.
    #[test]
    fn a_commented_job_header_belongs_to_its_own_job() {
        let text = concat!(
            "jobs:\n",
            "  macos:\n",
            "    runs-on: macos-15\n",
            "  linux: # Linux job\n",
            "    steps:\n",
            "      - uses: org/shared-actions/.github/actions/setup-rust@abc\n",
            "        with:\n",
            "          install-mold: 'false'\n",
            "    runs-on: ubuntu-latest\n",
        );

        let problems = linker_install_problems(&Workflow {
            file: "fixture.yml",
            text,
        });

        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems
                .first()
                .is_some_and(|problem| problem.contains(":6:")),
            "{problems:?}"
        );
    }

    /// A comment after the `jobs:` key must not drop the whole job scope.
    #[test]
    fn a_commented_jobs_key_still_scopes_the_job() {
        let text = concat!(
            "jobs: # workflow jobs\n",
            "  macos:\n",
            "    runs-on: macos-15\n",
            "    steps:\n",
            "      - uses: org/shared-actions/.github/actions/setup-rust@abc\n",
            "        with:\n",
            "          install-mold: 'false'\n",
            "  linux:\n",
            "    steps:\n",
            "      - uses: org/shared-actions/.github/actions/setup-rust@abc\n",
            "        with:\n",
            "          install-mold: 'false'\n",
            "    runs-on: ubuntu-latest\n",
        );

        let problems = linker_install_problems(&Workflow {
            file: "fixture.yml",
            text,
        });

        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems
                .first()
                .is_some_and(|problem| problem.contains(":10:")),
            "{problems:?}"
        );
    }
}
