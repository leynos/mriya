//! Tag construction for Scaleway instances and volumes.
//!
//! Tags carry the test-run, allocation, run and expiry identities that let an
//! operator attribute a resource to a manifest or a sweep remove one whose
//! local process never finished.

use super::ScalewayBackend;
use crate::janitor::{
    EXPIRY_TAG_GRACE_SECONDS,
    EXPIRY_TAG_PREFIX,
    RUN_TAG_PREFIX,
    TEST_RUN_TAG_PREFIX,
};

impl ScalewayBackend {
    /// Builds the `mriya`/`kind` base plus the optional correlation tags.
    ///
    /// A trimmed, non-blank test-run tag is appended first, followed by a
    /// trimmed, non-blank allocation tag. The allocation tag rides on every
    /// resource the run creates so an interrupted create can be reconciled by
    /// tag.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// // A blank identifier adds nothing; a real one is appended after a trim.
    /// assert_eq!(
    ///     ScalewayBackend::build_tags("ephemeral", None, None),
    ///     ["mriya", "ephemeral"]
    /// );
    /// assert_eq!(
    ///     ScalewayBackend::build_tags("ephemeral", Some(" abc "), Some(" mriya-alloc-1 ")),
    ///     ["mriya", "ephemeral", "mriya-test-run-abc", "mriya-alloc-1"]
    /// );
    /// ```
    fn build_tags(
        kind: &str,
        test_run_id: Option<&str>,
        allocation_tag: Option<&str>,
    ) -> Vec<String> {
        let mut tags = vec![String::from("mriya"), kind.to_owned()];
        Self::push_trimmed_tag(&mut tags, test_run_id, TEST_RUN_TAG_PREFIX);
        // The allocation tag is the durable correlation an interrupted create
        // is reconciled by, so it must travel on every resource the run makes.
        Self::push_trimmed_tag(&mut tags, allocation_tag, "");
        tags
    }

    /// Appends `value`, trimmed, to `tags` with `prefix`, when non-blank.
    fn push_trimmed_tag(tags: &mut Vec<String>, value: Option<&str>, prefix: &str) {
        if let Some(trimmed) = value
            .map(str::trim)
            .filter(|candidate| !candidate.is_empty())
        {
            tags.push(format!("{prefix}{trimmed}"));
        }
    }

    /// Tags applied to created instances: `mriya`, `ephemeral`, the optional
    /// test-run tag, the allocation tag, and the run and expiry tags the
    /// request carries.
    ///
    /// The allocation tag follows the optional test-run tag, matching
    /// [`ScalewayBackend::build_tags`]. The run tag is what lets an operator
    /// attribute an instance to a manifest; the expiry tag is what lets an
    /// externally scheduled janitor remove an instance whose local process
    /// never finished.
    ///
    /// # Examples
    ///
    /// ```ignore
    /// assert_eq!(
    ///     ScalewayBackend::instance_tags(Some("run-1"), Some("mriya-alloc-1"), None, None),
    ///     ["mriya", "ephemeral", "mriya-test-run-run-1", "mriya-alloc-1"]
    /// );
    /// assert_eq!(
    ///     ScalewayBackend::instance_tags(None, None, Some("run-2"), Some(1_800_000_000)),
    ///     [
    ///         "mriya",
    ///         "ephemeral",
    ///         "mriya-run-run-2",
    ///         "mriya-expires-1800000600",
    ///     ]
    /// );
    /// ```
    pub(in crate::scaleway) fn instance_tags(
        test_run_id: Option<&str>,
        allocation_tag: Option<&str>,
        run_id: Option<&str>,
        expires_at_unix_seconds: Option<u64>,
    ) -> Vec<String> {
        let mut tags = Self::build_tags("ephemeral", test_run_id, allocation_tag);
        if let Some(request_run_id) = run_id.map(str::trim).filter(|value| !value.is_empty()) {
            tags.push(format!("{RUN_TAG_PREFIX}{request_run_id}"));
        }
        if let Some(expires) = expires_at_unix_seconds {
            // The tag trails the local deadline by a grace period, so a sweep
            // cannot race the process's own teardown.
            let swept_after = expires.saturating_add(EXPIRY_TAG_GRACE_SECONDS);
            tags.push(format!("{EXPIRY_TAG_PREFIX}{swept_after}"));
        }
        tags
    }

    /// Tags applied to created cache volumes: `mriya`, `cache`, the optional
    /// test-run tag, and then the allocation tag.
    ///
    /// The allocation tag follows the optional test-run tag, matching
    /// [`ScalewayBackend::build_tags`].
    ///
    /// # Examples
    ///
    /// ```ignore
    /// assert_eq!(
    ///     ScalewayBackend::volume_tags(Some("run-1"), Some("mriya-alloc-1")),
    ///     ["mriya", "cache", "mriya-test-run-run-1", "mriya-alloc-1"]
    /// );
    /// ```
    pub(in crate::scaleway) fn volume_tags(
        test_run_id: Option<&str>,
        allocation_tag: Option<&str>,
    ) -> Vec<String> {
        Self::build_tags("cache", test_run_id, allocation_tag)
    }
}
