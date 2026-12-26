//! Project SSH-key status classification for the Scaleway backend.
//!
//! The gate needs a three-state answer. `Present` is reported as soon as one
//! enabled key is seen on a consistent page; `Empty` is reported only after
//! every page decoded and no enabled key exists; a forbidden, unavailable,
//! undecodable or inconsistent response becomes `Unknown`. Key material never
//! leaves the HTTP decoder, so a reason can carry only the provider's error
//! text.

use crate::{
    backend::ProjectKeyStatus,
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
    /// filtering out entries whose `disabled` flag is true. Returns
    /// [`ProjectKeyStatus::Empty`] only when every page decoded with a
    /// consistent total and no enabled key was seen; an enabled key on a page
    /// that exceeds `total_count` is still inconsistent and yields `Unknown`.
    /// Any forbidden, unavailable, undecodable or inconsistent response yields
    /// [`ProjectKeyStatus::Unknown`].
    pub(in crate::scaleway) async fn project_key_status(
        &self,
        project_id: &str,
    ) -> ProjectKeyStatus {
        let mut collected: u64 = 0;
        let mut enabled: usize = 0;
        let mut page_number: u32 = 1;
        let mut expected_total: Option<u64> = None;

        loop {
            let page = match self.list_project_ssh_keys(project_id, page_number).await {
                Ok(page) => page,
                Err(error) => {
                    return ProjectKeyStatus::Unknown {
                        reason: error.reason(),
                    };
                }
            };
            let total = match consistent_total(expected_total, &page, page_number) {
                Ok(total) => total,
                Err(reason) => return ProjectKeyStatus::Unknown { reason },
            };
            expected_total = Some(total);

            // Validate the page's size against `total_count` before an enabled
            // key can satisfy the gate, so a contradictory listing such as one
            // enabled key with `total_count: 0` is still `Unknown`.
            let page_len = page.ssh_keys.len() as u64;
            let next_collected = collected + page_len;
            if let Err(reason) = validate_page_size(next_collected, total) {
                return ProjectKeyStatus::Unknown { reason };
            }

            enabled += page.ssh_keys.iter().filter(|key| !key.disabled).count();
            if enabled > 0 {
                // Once one enabled key is seen the gate is satisfied; there is
                // no need to read further pages.
                return ProjectKeyStatus::Present { count: enabled };
            }

            match classify_progress(&ListingCursor {
                collected,
                page: &page,
                page_number,
                total,
            }) {
                PageProgress::Continue => {
                    collected = next_collected;
                    page_number += 1;
                }
                PageProgress::Empty => return ProjectKeyStatus::Empty,
                PageProgress::Unknown(reason) => return ProjectKeyStatus::Unknown { reason },
            }
        }
    }
}

/// What one disabled-only page implies for the rest of the listing.
enum PageProgress {
    /// More keys may follow on the next page.
    Continue,
    /// The listing is complete with no enabled key.
    Empty,
    /// The listing cannot be trusted to reach a consistent end.
    Unknown(String),
}

/// Checks `page`'s total against the first page's total and returns the
/// agreed total.
///
/// A provider that changes `total_count` between pages is inconsistent, so
/// the listing yields `Unknown` rather than `Empty`.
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

/// One page's position in the paged listing.
struct ListingCursor<'a> {
    /// Keys collected before this page.
    collected: u64,
    /// The page being classified.
    page: &'a SshKeyPage,
    /// One-based page number.
    page_number: u32,
    /// Agreed total count from the first page.
    total: u64,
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

/// Classifies a page whose entries were all disabled.
///
/// An empty page before the total, a page beyond the page budget, or a short
/// page that claims more keys all make the listing inconsistent and yield
/// `Unknown`. A listing reaching its agreed total with no enabled key yields
/// `Empty`. The caller has already checked the page does not exceed the total.
fn classify_progress(cursor: &ListingCursor<'_>) -> PageProgress {
    let ListingCursor {
        collected,
        page,
        page_number,
        total,
    } = *cursor;
    let page_size = PAGE_SIZE;
    let page_len = page.ssh_keys.len() as u64;
    if page_len == 0 {
        return if total > 0 {
            PageProgress::Unknown(format!(
                concat!(
                    "the project SSH key listing returned an empty page {} ",
                    "before reaching total_count {}"
                ),
                page_number, total
            ))
        } else {
            PageProgress::Empty
        };
    }
    let next_collected = collected + page_len;
    if next_collected == total {
        return PageProgress::Empty;
    }
    if page_number >= MAX_PAGES {
        return PageProgress::Unknown(format!(
            concat!(
                "the project SSH key listing exceeded {} pages without ",
                "reaching total_count {}"
            ),
            MAX_PAGES, total
        ));
    }
    if page_len < u64::from(page_size) {
        return PageProgress::Unknown(format!(
            concat!(
                "the project SSH key listing returned a short page {} ",
                "before reaching total_count {}"
            ),
            page_number, total
        ));
    }
    PageProgress::Continue
}
