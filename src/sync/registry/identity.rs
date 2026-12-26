//! Spawn-time leader identity pinning for registration.
//!
//! Linux pidfds pin the original leader so group and direct-child signals
//! remain directed at that process even when another reaper or automatic child
//! reaping collects the leader. The pin must be bound to the original child at
//! spawn time: a pidfd opened later from the numeric PID could name a
//! replacement child if the original was reaped and its PID reused first.
//! [`pin_leader`] therefore takes only the child's spawn-time pidfd, and
//! refuses the pin when that pidfd is unavailable or names a different
//! process. Signalling is then refused with a survivor warning.

use std::process::Child;

use mriya_process_group::PinnedLeader;

/// Pins `child`'s leader identity from its spawn-time pidfd.
///
/// Returns `None` when the child was not spawned with a pidfd, on platforms
/// without pidfds, or when the pin cannot be matched to the spawn-time
/// identity. Callers must refuse signalling in that case rather than fall back
/// to a numeric PID or process-group ID.
pub(super) fn pin_leader(child: &Child) -> Option<PinnedLeader> { PinnedLeader::pin(child) }
