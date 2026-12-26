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
mod tests {
    //! Unit and property tests for paged listing classification.
    //!
    //! The state machine is driven directly with generated page sequences, so
    //! the invariants hold over a range of totals, page sizes and enabled-key
    //! positions without one HTTP server per generated case.

    use proptest::prelude::*;

    use super::*;
    use crate::scaleway::lifecycle::ProjectSshKey;

    /// Builds one page with `enabled` enabled keys and the rest disabled.
    fn page_keys(flags: &[bool], total: u64) -> SshKeyPage {
        SshKeyPage {
            ssh_keys: flags
                .iter()
                .map(|enabled| ProjectSshKey { disabled: !enabled })
                .collect(),
            total_count: total,
        }
    }

    /// Runs `pages` through a fresh state machine and returns every verdict.
    fn run_pages(pages: &[SshKeyPage]) -> Vec<PageVerdict> {
        let mut state = ListingState::new();
        pages.iter().map(|page| state.accept(page)).collect()
    }

    /// A consistent complete listing of `flags` split into full pages.
    fn consistent_pages(flags: &[bool]) -> Vec<SshKeyPage> {
        let total = flags.len() as u64;
        if flags.is_empty() {
            return vec![page_keys(&[], 0)];
        }
        flags
            .chunks(PAGE_SIZE as usize)
            .map(|chunk| page_keys(chunk, total))
            .collect()
    }

    /// The verdict after the final page of a complete listing.
    fn last_verdict(flags: &[bool]) -> PageVerdict {
        let verdicts = run_pages(&consistent_pages(flags));
        verdicts
            .last()
            .cloned()
            .expect("a listing always asks for at least one page")
    }

    proptest! {
        /// Any consistent listing is classified by its enabled keys, and every
        /// page is read before a verdict is reached.
        #[test]
        fn consistent_listings_are_classified_by_enabled_keys(flags in prop::collection::vec(any::<bool>(), 0..=450)) {
            let expected_enabled = flags.iter().filter(|&&enabled| enabled).count();
            let pages = consistent_pages(&flags);
            let verdicts = run_pages(&pages);
            prop_assert_eq!(verdicts.len(), pages.len(), "every page is read before a verdict");
            let (last, earlier) = verdicts
                .split_last()
                .expect("a listing always asks for at least one page");
            for verdict in earlier {
                prop_assert_eq!(verdict, &PageVerdict::Continue);
            }
            let expected = if expected_enabled > 0 {
                PageVerdict::Present { count: expected_enabled }
            } else {
                PageVerdict::Empty
            };
            prop_assert_eq!(last, &expected);
        }

        /// An enabled key on a short page before `total_count` is
        /// inconsistent, never `Present`.
        #[test]
        fn enabled_key_on_a_short_page_is_unknown(
            flags in prop::collection::vec(any::<bool>(), 1..PAGE_SIZE as usize),
            extra_total in 1u64..=100,
        ) {
            prop_assume!(flags.iter().any(|&enabled| enabled));
            let page_len = flags.len() as u64;
            let verdict = ListingState::new()
                .accept(&page_keys(&flags, page_len + extra_total));
            prop_assert!(
                matches!(verdict, PageVerdict::Inconsistent { ref detail } if detail.contains("short page")),
                "an inconsistent listing with an enabled key must be Unknown, got {verdict:?}"
            );
        }

        /// An enabled key does not hide an inconsistent later page.
        #[test]
        fn enabled_key_does_not_skip_later_page_checks(
            first_total in (u64::from(PAGE_SIZE) + 1)..=400,
            enabled_on_first in 1usize..=PAGE_SIZE as usize,
        ) {
            let first_flags: Vec<bool> = (0..PAGE_SIZE as usize)
                .map(|index| index < enabled_on_first)
                .collect();
            let first = page_keys(&first_flags, first_total);
            let mut state = ListingState::new();
            prop_assert_eq!(state.accept(&first), PageVerdict::Continue);

            let changed = page_keys(&[false], first_total - 1);
            let verdict = state.accept(&changed);
            prop_assert!(
                matches!(verdict, PageVerdict::Inconsistent { ref detail } if detail.contains("changed total_count")),
                "the later page must still be checked, got {verdict:?}"
            );
        }
    }

    /// Returns the verdict after an enabled first page and `second`, asserting continuation.
    fn verdict_after_enabled_first_page(first_total: u64, second: &SshKeyPage) -> PageVerdict {
        let mut flags = vec![true];
        flags.resize(PAGE_SIZE as usize, false);
        let mut state = ListingState::new();
        assert_eq!(
            state.accept(&page_keys(&flags, first_total)),
            PageVerdict::Continue
        );
        state.accept(second)
    }

    /// An enabled key on a full page is reported with every page's count once
    /// the listing reaches its total.
    #[test]
    fn enabled_key_on_an_earlier_page_is_counted_after_completion() {
        let mut flags = vec![true];
        flags.resize(PAGE_SIZE as usize + 50, false);

        assert_eq!(last_verdict(&flags), PageVerdict::Present { count: 1 });
    }

    /// A total of zero with an empty page is a valid empty listing.
    #[test]
    fn zero_total_empty_page_is_empty() {
        assert_eq!(
            ListingState::new().accept(&page_keys(&[], 0)),
            PageVerdict::Empty
        );
    }

    /// A later page that returns a short page is rejected even after an
    /// enabled key was seen.
    #[test]
    fn short_later_page_after_an_enabled_key_is_unknown() {
        let verdict = verdict_after_enabled_first_page(150, &page_keys(&[false; 10], 150));

        assert!(
            matches!(&verdict, PageVerdict::Inconsistent { detail } if detail.contains("short page")),
            "unexpected verdict: {verdict:?}"
        );
    }

    /// A page whose total changes on a later page is rejected even after an
    /// enabled key was seen.
    #[test]
    fn changed_total_after_an_enabled_key_is_unknown() {
        let verdict = verdict_after_enabled_first_page(101, &page_keys(&[false], 100));

        assert!(
            matches!(&verdict, PageVerdict::Inconsistent { detail } if detail.contains("changed total_count")),
            "unexpected verdict: {verdict:?}"
        );
    }
}
