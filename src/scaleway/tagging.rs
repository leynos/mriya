//! Tag construction shared by Scaleway allocation requests.
//!
//! Every created resource carries the `mriya` and kind base tags, the optional
//! test-run correlation tag, and the optional allocation tag. Production runs
//! additionally carry the exact run identity and absolute expiry tag so an
//! independent expiry sweep can find them.

use super::{RunIdentity, ScalewayBackend, ScalewayBackendError};
use crate::{
    janitor::TEST_RUN_TAG_PREFIX,
    ownership::StorageFamily,
    scaleway::lifecycle::CreatedServer,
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
    /// test-run tag, and then the allocation tag.
    ///
    /// The allocation tag follows the optional test-run tag, matching
    /// [`ScalewayBackend::build_tags`].
    ///
    /// # Examples
    ///
    /// ```ignore
    /// assert_eq!(
    ///     ScalewayBackend::instance_tags(Some("run-1"), Some("mriya-alloc-1")),
    ///     ["mriya", "ephemeral", "mriya-test-run-run-1", "mriya-alloc-1"]
    /// );
    /// ```
    pub(in crate::scaleway) fn instance_tags(
        test_run_id: Option<&str>,
        allocation_tag: Option<&str>,
    ) -> Vec<String> {
        Self::build_tags("ephemeral", test_run_id, allocation_tag)
    }

    /// Tags applied to an instance when a production identity is installed.
    pub(in crate::scaleway) fn instance_tags_with_identity(
        test_run_id: Option<&str>,
        allocation_tag: Option<&str>,
        identity: Option<&RunIdentity>,
    ) -> Vec<String> {
        let mut tags = Self::instance_tags(test_run_id, allocation_tag);
        if let Some(run_identity) = identity {
            append_missing_tags(&mut tags, run_identity.tags());
        }
        tags
    }

    /// Tags applied to a dynamically allocated public IP owned by the run.
    pub(in crate::scaleway) fn public_ip_tags(identity: Option<&RunIdentity>) -> Vec<String> {
        identity.map_or_else(Vec::new, RunIdentity::tags)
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

    /// Tags the server, its owned root, and its dynamic public addresses.
    pub(in crate::scaleway) async fn tag_created_resources(
        &self,
        zone: &str,
        server: &CreatedServer,
        root_identity: Option<&(String, StorageFamily)>,
    ) -> Result<(), ScalewayBackendError> {
        if let Some((volume_id, family)) = root_identity {
            self.record_resource("root volume", volume_id);
            self.tag_owned_root(zone, volume_id, *family).await?;
        }
        self.tag_owned_public_ips(zone, server).await
    }

    /// Tags an owned root volume with the production run identity.
    pub(in crate::scaleway) async fn tag_owned_root(
        &self,
        zone: &str,
        volume_id: &str,
        family: StorageFamily,
    ) -> Result<(), ScalewayBackendError> {
        if self.work_stopped_reason().is_some() {
            return Ok(());
        }
        let Some(identity) = self.run_identity.as_ref() else {
            return Ok(());
        };
        let tags = identity.tags();
        match family {
            StorageFamily::Block => self.tag_block_volume(zone, volume_id, &tags).await,
            StorageFamily::Instance => self.tag_instance_volume(zone, volume_id, &tags).await,
        }
    }

    /// Tags independently billable dynamic public IPs with the production
    /// identity. Static or unproven addresses are never tagged as owned.
    pub(in crate::scaleway) async fn tag_owned_public_ips(
        &self,
        zone: &str,
        server: &CreatedServer,
    ) -> Result<(), ScalewayBackendError> {
        let Some(identity) = self.run_identity.as_ref() else {
            return Ok(());
        };
        let tags = Self::public_ip_tags(Some(identity));
        for ip in server.reconciled_public_ips() {
            if ip.dynamic != Some(true) {
                continue;
            }
            self.record_resource("public ip", ip.id);
            if self.work_stopped_reason().is_some() {
                break;
            }
            self.tag_ip(zone, ip.id, &tags).await?;
        }
        Ok(())
    }
}

/// Appends each tag that is not already present, preserving order.
fn append_missing_tags(tags: &mut Vec<String>, extra: Vec<String>) {
    for tag in extra {
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
}
