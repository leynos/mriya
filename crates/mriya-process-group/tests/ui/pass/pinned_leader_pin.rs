//! A pinned leader obtained through `pin` reaches the signalling API.

use std::process::Child;

use mriya_process_group::PinnedLeader;

fn main() {
    let _pin: fn(&Child) -> Option<PinnedLeader> = PinnedLeader::pin;
    let _group_kill: fn(&PinnedLeader, &Child) -> std::io::Result<()> = PinnedLeader::kill_group;
    let _leader_kill: fn(&PinnedLeader) -> std::io::Result<()> = PinnedLeader::kill_leader;
}
