//! A pinned leader cannot be built without the spawn-time pidfd guard.

// The field type is private along with the field, so any literal value here
// diverges; the warning is noise beside the privacy error under test.
#![allow(unreachable_code)]

use mriya_process_group::PinnedLeader;

fn main() {
    let leader = PinnedLeader {
        anchor: unimplemented!(),
    };
    drop(leader);
}
