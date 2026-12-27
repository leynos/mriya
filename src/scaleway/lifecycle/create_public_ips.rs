//! Reconciliation of the public addresses a create response reports.
//!
//! A provider can report the same address identifier in both the list and the
//! legacy single field, with metadata that does not match. Ownership must not
//! depend on which field appears first: an address is proven dynamic only when
//! every report agrees on the allocation type, and a missing or contradicting
//! type keeps it unproven and unaccounted.

use super::create_models::{CreatedPublicIp, CreatedServer};
use crate::ownership::UnaccountedPublicAddress;

/// A reported public address with its repeated metadata reconciled.
///
/// `dynamic` is `Some` only when every report agrees on the allocation type;
/// a missing or contradictory type leaves it `None`, so no field's ordering
/// can decide ownership.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::scaleway) struct ReconciledPublicIp<'a> {
    /// Trimmed provider identifier of the address allocation.
    pub(in crate::scaleway) id: &'a str,
    /// The allocation type every report agreed on, when it is proven.
    pub(in crate::scaleway) dynamic: Option<bool>,
}

impl CreatedServer {
    /// Returns every reported public address with a usable identifier and its
    /// reconciled allocation type.
    ///
    /// Both the list field and the legacy single field are read, and repeated
    /// identifiers are collapsed into one entry. The allocation type is proven
    /// only when every report of that identifier agrees on it: a report that
    /// omits the type, or two reports that contradict each other, leave it
    /// unproven. Reconciliation is order-independent, so neither field can
    /// decide ownership by appearing first. A missing identifier cannot name an
    /// allocation cleanup could release, so it is omitted; use
    /// [`CreatedServer::has_unaccounted_public_addresses`] to detect it.
    ///
    /// For example, a dynamic address reported in both fields yields one entry
    /// with `dynamic: Some(true)`, while the same address reported as dynamic
    /// in one field and untyped in the other yields `dynamic: None`.
    #[must_use]
    pub(in crate::scaleway) fn reconciled_public_ips(&self) -> Vec<ReconciledPublicIp<'_>> {
        let mut reconciled: Vec<ReconciledPublicIp<'_>> = Vec::new();
        for ip in self.public_ips.iter().chain(self.public_ip.iter()) {
            let Some(id) = ip.id.as_deref().map(str::trim).filter(|id| !id.is_empty()) else {
                continue;
            };
            match reconciled.iter_mut().find(|held| held.id == id) {
                Some(held) => held.dynamic = agreed_dynamic(held.dynamic, ip.dynamic),
                None => reconciled.push(ReconciledPublicIp {
                    id,
                    dynamic: ip.dynamic,
                }),
            }
        }
        reconciled
    }

    /// Returns every reported public address that could not be accounted for
    /// or whose allocation type could not be verified.
    ///
    /// A reported entry without a usable identifier becomes an unidentified
    /// entry; an identified entry whose reconciled allocation type is not
    /// proven becomes an identified entry. Repeated reports of one identifier
    /// yield a single identified entry, because resolving it resolves the
    /// address. Recovered entries retain any unreadable field the per-entry
    /// recovery could not parse. Every entry is returned so an operator can
    /// resolve each one before the guard clears.
    ///
    /// For example, a response carrying one identified dynamic address and one
    /// untyped address yields only the untyped one, and the same identifier
    /// reported as dynamic in one field and untyped in the other yields one
    /// identified entry.
    #[must_use]
    pub(in crate::scaleway) fn unaccounted_public_addresses(
        &self,
    ) -> Vec<UnaccountedPublicAddress> {
        let reconciled = self.reconciled_public_ips();
        let mut addresses = self.unaccounted_addresses.clone();
        for ip in self.public_ips.iter().chain(self.public_ip.iter()) {
            let Some(entry) = unaccounted_entry(ip, &reconciled) else {
                continue;
            };
            let is_duplicate_id = entry
                .id()
                .is_some_and(|id| addresses.iter().any(|held| held.id() == Some(id)));
            if !is_duplicate_id {
                addresses.push(entry);
            }
        }
        addresses
    }

    /// Reports whether any reported public address could not be accounted for
    /// or its allocation type could not be verified.
    ///
    /// A reported entry without a usable identifier leaves cleanup unable to
    /// release that address, and an entry without a known allocation type
    /// cannot be classified as owned without risking a borrowed address. Both
    /// cases keep the allocation unresolved and block server deletion.
    ///
    /// For example, a list entry with no identifier or a malformed `dynamic`
    /// field returns `true`, while a fully identified dynamic or static entry
    /// returns `false`.
    #[must_use]
    pub(in crate::scaleway) fn has_unaccounted_public_addresses(&self) -> bool {
        !self.unaccounted_public_addresses().is_empty()
    }
}

/// Combines two reports of one address's allocation type.
///
/// The result stays `Some` only when both reports state the same type. A
/// report that omits the type or a later disagreement makes the combined type
/// unproven, and a value that is already `None` cannot become proven again.
const fn agreed_dynamic(current: Option<bool>, reported: Option<bool>) -> Option<bool> {
    match (current, reported) {
        (Some(left), Some(right)) if left == right => Some(left),
        _ => None,
    }
}

/// Returns the unaccounted entry one reported address contributes, if any.
///
/// A proven address contributes nothing. An identified address whose
/// reconciled type is unproven contributes an identified entry, and an entry
/// without a usable identifier contributes an unidentified one.
fn unaccounted_entry(
    ip: &CreatedPublicIp,
    reconciled: &[ReconciledPublicIp<'_>],
) -> Option<UnaccountedPublicAddress> {
    let Some(id) = ip.id.as_deref().map(str::trim).filter(|id| !id.is_empty()) else {
        return Some(UnaccountedPublicAddress::unidentified());
    };
    let is_proven = reconciled
        .iter()
        .find(|held| held.id == id)
        .is_some_and(|held| held.dynamic.is_some());
    if is_proven {
        return None;
    }
    Some(UnaccountedPublicAddress::identified(id))
}
