//! Owner-permission policy for `mriya recover`.
//!
//! A journal records the process that wrote it. Replay is permitted when that
//! process provably exited, and when no owner was recorded only if the
//! operator asserted with `--force` that no run owns the journal. A live owner
//! always excludes replay, and an owner whose liveness cannot be read is
//! treated as unidentified: a permission problem must not make a running owner
//! look dead.

use camino::Utf8Path;
use mriya::recovery::{Liveness, ProcessIdentity};

/// How a journal's recorded owner permits replay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReplayPermission {
    /// The recorded owner is not running, or no override was needed.
    Allowed,
    /// The recorded owner is still running; the journal is in use.
    Live,
    /// No owner could be recorded or classified, so the journal may belong to
    /// a live run.
    Unidentified,
}

/// Decides whether a journal's owner permits replay.
///
/// A journal without an owner cannot distinguish a live run from an abandoned
/// one on hosts where `/proc` is unavailable, so it is replayed only when the
/// operator asserted with `force` that no run owns it. A journal whose owner is
/// demonstrably alive is skipped even then.
pub(crate) fn replay_permission(owner: Option<ProcessIdentity>, force: bool) -> ReplayPermission {
    permission_for(owner.map(|identity| identity.liveness()), force)
}

/// Maps a classified owner liveness to the replay permission.
const fn permission_for(liveness: Option<Liveness>, force: bool) -> ReplayPermission {
    match liveness {
        Some(Liveness::Alive) => ReplayPermission::Live,
        Some(Liveness::Exited) => ReplayPermission::Allowed,
        Some(Liveness::Unidentified) | None if force => ReplayPermission::Allowed,
        Some(Liveness::Unidentified) | None => ReplayPermission::Unidentified,
    }
}

/// Builds the diagnostic for an ownerless journal kept without `--force`.
pub(crate) fn ownerless_journal_diagnostic(path: &Utf8Path) -> String {
    format!(
        "keeping {path}: its owning process could not be identified, so it may belong to a \
         live run; confirm no run owns it and rerun `mriya recover --force`"
    )
}

#[cfg(test)]
mod tests {
    //! Permission decisions for every liveness class.

    use mriya::recovery::{Liveness, ProcessIdentity};
    use rstest::rstest;

    use super::{
        ReplayPermission,
        ownerless_journal_diagnostic,
        permission_for,
        replay_permission,
    };

    #[test]
    fn the_refusal_names_the_journal_and_the_force_flag() {
        let path = camino::Utf8Path::new("/state/mriya/runs/a.json");

        let diagnostic = ownerless_journal_diagnostic(path);

        assert!(diagnostic.contains(path.as_str()), "{diagnostic}");
        assert!(diagnostic.contains("mriya recover --force"), "{diagnostic}");
    }

    #[rstest]
    #[case::alive(Liveness::Alive, false, ReplayPermission::Live)]
    #[case::alive_with_force(Liveness::Alive, true, ReplayPermission::Live)]
    #[case::exited(Liveness::Exited, false, ReplayPermission::Allowed)]
    #[case::exited_with_force(Liveness::Exited, true, ReplayPermission::Allowed)]
    #[case::unreadable(Liveness::Unidentified, false, ReplayPermission::Unidentified)]
    #[case::unreadable_with_force(Liveness::Unidentified, true, ReplayPermission::Allowed)]
    fn each_liveness_class_has_its_permission(
        #[case] liveness: Liveness,
        #[case] force: bool,
        #[case] expected: ReplayPermission,
    ) {
        assert_eq!(permission_for(Some(liveness), force), expected);
    }

    #[rstest]
    #[case::without_force(None, false, ReplayPermission::Unidentified)]
    #[case::with_force(None, true, ReplayPermission::Allowed)]
    fn an_ownerless_journal_is_replayed_only_with_force(
        #[case] owner: Option<ProcessIdentity>,
        #[case] force: bool,
        #[case] expected: ReplayPermission,
    ) {
        assert_eq!(replay_permission(owner, force), expected);
    }

    /// A recorded owner whose liveness is `Exited` is replayed without
    /// `--force`; an owner whose liveness cannot be read is not.
    ///
    /// The owner is probed against the host, so on a host without `/proc` its
    /// liveness is `Unidentified` rather than `Exited`. That host-dependent
    /// case is asserted explicitly against the policy, mirroring the
    /// live-owner test, and the parameterized cases above remain the primary
    /// assertion of the replay policy.
    #[test]
    fn a_dead_owner_is_replayed_without_force() {
        let owner = ProcessIdentity {
            pid: u32::MAX,
            start_time: 0,
        };

        match owner.liveness() {
            Liveness::Exited => assert_eq!(
                replay_permission(Some(owner), false),
                ReplayPermission::Allowed,
                "a provably exited owner must be replayed without force"
            ),
            Liveness::Unidentified => assert_eq!(
                replay_permission(Some(owner), false),
                ReplayPermission::Unidentified,
                "an unreadable owner must be kept until --force"
            ),
            Liveness::Alive => {
                panic!("a pid the kernel cannot match must never read as alive")
            }
        }
    }

    #[test]
    fn a_live_owner_is_skipped_even_with_force() {
        let Some(owner) = ProcessIdentity::current() else {
            // A host without /proc cannot identify any owner; the ownerless
            // cases above cover the policy that applies there.
            return;
        };
        assert_eq!(replay_permission(Some(owner), true), ReplayPermission::Live);
    }
}
