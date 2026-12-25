//! Project SSH-key status classification for the Scaleway backend.
//!
//! The gate needs a three-state answer. `Present` is reported as soon as one
//! enabled key is seen; `Empty` is reported only after every page decoded and
//! no enabled key exists; every failure or inconsistency becomes `Unknown`.
//! Key material never leaves the HTTP decoder, so a reason can carry only the
//! provider's error text.

use crate::{
    backend::ProjectKeyStatus,
    scaleway::{ScalewayBackend, lifecycle::PAGE_SIZE},
};

/// Upper bound on pages followed before the listing is declared inconsistent.
///
/// A project with more than 100 keys per page is unusual; following a
/// reasonable number of pages guards against a provider that keeps returning a
/// non-empty page while its `total_count` never matches what was collected.
const MAX_PAGES: u32 = 100;

impl ScalewayBackend {
    /// Classifies the project's enabled SSH keys for the pre-allocation gate.
    ///
    /// Follows pages until the number of keys collected reaches `total_count`,
    /// filtering out entries whose `disabled` flag is true. Returns
    /// [`ProjectKeyStatus::Empty`] only when every page decoded and no enabled
    /// key was seen. Any forbidden, unavailable, undecodable or inconsistent
    /// response yields [`ProjectKeyStatus::Unknown`].
    pub(in crate::scaleway) async fn project_key_status(&self) -> ProjectKeyStatus {
        let project_id = self.config.default_project_id.as_str();
        let mut collected: u64 = 0;
        let mut enabled: usize = 0;
        let mut page_number: u32 = 1;

        loop {
            let page = match self.list_project_ssh_keys(project_id, page_number).await {
                Ok(page) => page,
                Err(error) => {
                    return ProjectKeyStatus::Unknown {
                        reason: error.reason(),
                    };
                }
            };

            let enabled_on_page = page.ssh_keys.iter().filter(|key| !key.disabled).count();
            enabled += enabled_on_page;
            if enabled > 0 {
                // Once one enabled key is seen the gate is satisfied; there is
                // no need to read further pages.
                return ProjectKeyStatus::Present { count: enabled };
            }

            // An empty page before `total_count` was reached is inconsistent;
            // no further page can carry the keys the provider counted.
            if page.ssh_keys.is_empty() && page.total_count > 0 {
                return ProjectKeyStatus::Unknown {
                    reason: format!(
                        "the project SSH key listing returned an empty page {page_number} \
                         before reaching total_count {}",
                        page.total_count
                    ),
                };
            }
            if page.ssh_keys.is_empty() {
                return ProjectKeyStatus::Empty;
            }

            collected += page.ssh_keys.len() as u64;
            if collected >= page.total_count {
                return ProjectKeyStatus::Empty;
            }
            if page_number >= MAX_PAGES {
                return ProjectKeyStatus::Unknown {
                    reason: format!(
                        "the project SSH key listing exceeded {MAX_PAGES} pages without \
                         reaching total_count {}",
                        page.total_count
                    ),
                };
            }
            // A page that held fewer entries than requested while the provider
            // still claims more keys cannot be followed to a consistent end.
            if page.ssh_keys.len() < PAGE_SIZE as usize {
                return ProjectKeyStatus::Unknown {
                    reason: format!(
                        "the project SSH key listing returned a short page {page_number} \
                         before reaching total_count {}",
                        page.total_count
                    ),
                };
            }
            page_number += 1;
        }
    }
}
