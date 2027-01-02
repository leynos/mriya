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

    /// An over-count listing across generated pages is inconsistent, even
    /// when enabled keys were seen on earlier pages.
    #[test]
    fn an_over_count_listing_is_inconsistent(
        full_pages in 1usize..=4,
        last_len in 2usize..=PAGE_SIZE as usize,
        over in 1u64..=u64::from(PAGE_SIZE),
        full_enabled in any::<bool>(),
        last_enabled in any::<bool>(),
    ) {
        prop_assume!(over < last_len as u64);
        let total = full_pages as u64 * u64::from(PAGE_SIZE)
            + last_len as u64
            - over;
        let mut state = ListingState::new();
        let full_flags = vec![full_enabled; PAGE_SIZE as usize];
        for _ in 0..full_pages {
            let verdict = state.accept(&page_keys(&full_flags, total));
            prop_assert_eq!(verdict, PageVerdict::Continue);
        }
        let last_flags = vec![last_enabled; last_len];
        let verdict = state.accept(&page_keys(&last_flags, total));
        prop_assert!(
            matches!(verdict, PageVerdict::Inconsistent { ref detail } if detail.contains("across pages")),
            "an over-count listing must be Unknown, got {verdict:?}"
        );
    }

    /// An incomplete listing stops at the page budget and is inconsistent
    /// rather than requesting one more page.
    #[test]
    fn an_incomplete_listing_stops_at_the_page_budget(
        extra in 1u64..=1_000,
        enabled_page in 0u32..MAX_PAGES,
    ) {
        let total = u64::from(MAX_PAGES) * u64::from(PAGE_SIZE) + extra;
        let mut state = ListingState::new();
        for page_number in 1..=MAX_PAGES {
            let flags: Vec<bool> = (0..PAGE_SIZE as usize)
                .map(|index| index == 0 && page_number == enabled_page + 1)
                .collect();
            let verdict = state.accept(&page_keys(&flags, total));
            if page_number == MAX_PAGES {
                prop_assert!(
                    matches!(verdict, PageVerdict::Inconsistent { ref detail } if detail.contains("exceeded 100 pages")),
                    "an incomplete listing must be Unknown at the page budget, got {verdict:?}"
                );
            } else {
                prop_assert_eq!(verdict, PageVerdict::Continue);
            }
        }
        prop_assert_eq!(state.page_number(), MAX_PAGES);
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

/// A listing that completes exactly on the last allowed page is classified
/// normally; the page budget rejects only an incomplete listing.
#[test]
fn a_listing_completing_on_the_last_allowed_page_is_classified() {
    let total = usize::try_from(u64::from(MAX_PAGES) * u64::from(PAGE_SIZE))
        .expect("the page budget fits in usize on this host");
    let mut flags = vec![false; total];
    if let Some(last) = flags.last_mut() {
        *last = true;
    }

    assert_eq!(last_verdict(&flags), PageVerdict::Present { count: 1 });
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
