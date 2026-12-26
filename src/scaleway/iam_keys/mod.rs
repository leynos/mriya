//! Project SSH-key status classification for the Scaleway backend.
//!
//! `Present` is reported only after every page up to `total_count` was read
//! consistently and at least one enabled key was seen; `Empty` only after the
//! same read found no enabled key; a forbidden, unavailable, undecodable or
//! inconsistent response becomes `Unknown`. Key material never leaves the HTTP
//! decoder, so a status carries only the provider's error text.

use crate::{
    backend::{ProjectKeyStatus, ProjectKeyUnknownCause},
    scaleway::{
        ScalewayBackend,
        lifecycle::{PAGE_SIZE, SshKeyPage},
    },
};

/// Upper bound on pages followed before the listing is declared inconsistent.
///
/// A project with more than 100 keys per page is unusual; following a
/// reasonable number of pages guards against a provider that keeps returning a
/// non-empty page while its `total_count` never matches what was collected.
const MAX_PAGES: u32 = 100;

impl ScalewayBackend {
    /// Classifies the enabled SSH keys of `project_id` for the pre-allocation gate.
    ///
    /// Follows pages until the number of keys collected reaches `total_count`,
    /// filtering out entries whose `disabled` flag is true. Every page's total
    /// and size are checked before any enabled key can satisfy the gate, so a
    /// contradictory listing such as one enabled key with `total_count: 0` or
    /// on a short page is `Unknown`, never `Present`. Returns
    /// [`ProjectKeyStatus::Present`] when the complete listing is consistent
    /// and holds at least one enabled key, and [`ProjectKeyStatus::Empty`] only
    /// when every page decoded with a consistent total and no enabled key was
    /// seen. Any forbidden, unavailable, undecodable or inconsistent response
    /// yields [`ProjectKeyStatus::Unknown`].
    pub(in crate::scaleway) async fn project_key_status(
        &self,
        project_id: &str,
    ) -> ProjectKeyStatus {
        let mut state = ListingState::new();
        loop {
            let page = match self
                .list_project_ssh_keys(project_id, state.page_number())
                .await
            {
                Ok(page) => page,
                Err(error) => {
                    return ProjectKeyStatus::Unknown {
                        cause: error.cause(),
                        detail: error.detail(),
                    };
                }
            };
            match state.accept(&page) {
                PageVerdict::Continue => {}
                PageVerdict::Present { count } => return ProjectKeyStatus::Present { count },
                PageVerdict::Empty => return ProjectKeyStatus::Empty,
                PageVerdict::Inconsistent { detail } => {
                    return ProjectKeyStatus::Unknown {
                        cause: ProjectKeyUnknownCause::Inconsistent,
                        detail,
                    };
                }
            }
        }
    }
}

/// What accepting one page implies for the rest of the listing.
#[derive(Clone, Debug, Eq, PartialEq)]
enum PageVerdict {
    /// More pages must be read to reach the agreed total.
    Continue,
    /// The listing is complete and at least one enabled key was found.
    Present {
        /// Number of enabled keys across every page read.
        count: usize,
    },
    /// The listing is complete and no enabled key was found.
    Empty,
    /// The listing cannot be trusted to reach a consistent end.
    Inconsistent {
        /// Why the listing was rejected.
        detail: String,
    },
}

/// Paged-listing state carried between page requests.
///
/// The state owns every consistency check, so the HTTP loop only requests the
/// next page and maps the verdict. Keeping it independent of the transport lets
/// the listing invariants be tested directly.
#[derive(Clone, Debug)]
struct ListingState {
    /// Keys collected from fully consumed pages before the current page.
    collected: u64,
    /// Enabled keys seen across the pages accepted so far.
    enabled: usize,
    /// One-based page number the next request asks for.
    page_number: u32,
    /// Total agreed with the first page, if one has been read.
    expected_total: Option<u64>,
}

impl ListingState {
    /// Starts a listing at page 1 with nothing collected.
    const fn new() -> Self {
        Self {
            collected: 0,
            enabled: 0,
            page_number: 1,
            expected_total: None,
        }
    }

    /// Returns the one-based page number the next request should ask for.
    const fn page_number(&self) -> u32 { self.page_number }

    /// Accepts one decoded page and returns what it implies for the listing.
    ///
    /// Every consistency check runs before a completed listing reports
    /// `Present`, so an enabled key on a contradictory page is still
    /// `Unknown`, and an enabled key on an earlier page does not skip the
    /// checks on later pages.
    fn accept(&mut self, page: &SshKeyPage) -> PageVerdict {
        let total = match consistent_total(self.expected_total, page, self.page_number) {
            Ok(total) => total,
            Err(detail) => return PageVerdict::Inconsistent { detail },
        };
        self.expected_total = Some(total);

        let page_len = page.ssh_keys.len() as u64;
        let next_collected = self.collected.saturating_add(page_len);
        if let Err(detail) = validate_page_size(next_collected, total) {
            return PageVerdict::Inconsistent { detail };
        }

        self.enabled += page.ssh_keys.iter().filter(|key| !key.disabled).count();
        if next_collected == total {
            return if self.enabled > 0 {
                PageVerdict::Present {
                    count: self.enabled,
                }
            } else {
                PageVerdict::Empty
            };
        }

        match self.classify_incomplete_page(page_len, total) {
            Ok(()) => {
                self.collected = next_collected;
                self.page_number += 1;
                PageVerdict::Continue
            }
            Err(detail) => PageVerdict::Inconsistent { detail },
        }
    }

    /// Classifies a page that claims fewer keys than the agreed total remain.
    ///
    /// An empty page before the total, a page beyond the page budget, or a
    /// short page that claims more keys all make the listing inconsistent.
    fn classify_incomplete_page(&self, page_len: u64, total: u64) -> Result<(), String> {
        if page_len == 0 {
            return Err(format!(
                concat!(
                    "the project SSH key listing returned an empty page {} ",
                    "before reaching total_count {}"
                ),
                self.page_number, total
            ));
        }
        if self.page_number >= MAX_PAGES {
            return Err(format!(
                concat!(
                    "the project SSH key listing exceeded {} pages without ",
                    "reaching total_count {}"
                ),
                MAX_PAGES, total
            ));
        }
        if page_len < u64::from(PAGE_SIZE) {
            return Err(format!(
                concat!(
                    "the project SSH key listing returned a short page {} ",
                    "before reaching total_count {}"
                ),
                self.page_number, total
            ));
        }
        Ok(())
    }
}

/// Checks `page`'s total against the first page's total and returns the
/// agreed total.
///
/// A provider that changes `total_count` between pages is inconsistent, so
/// the listing yields `Unknown` rather than `Empty` or `Present`.
fn consistent_total(
    expected_total: Option<u64>,
    page: &SshKeyPage,
    page_number: u32,
) -> Result<u64, String> {
    match expected_total {
        Some(total) if page.total_count != total => Err(format!(
            concat!(
                "the project SSH key listing changed total_count from {} to {} ",
                "on page {}"
            ),
            total, page.total_count, page_number
        )),
        Some(total) => Ok(total),
        None => Ok(page.total_count),
    }
}

/// Rejects a page whose collected count already exceeds `total`.
fn validate_page_size(next_collected: u64, total: u64) -> Result<(), String> {
    if next_collected > total {
        return Err(format!(
            concat!(
                "the project SSH key listing returned {} keys across pages ",
                "for a total_count of {}"
            ),
            next_collected, total
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
