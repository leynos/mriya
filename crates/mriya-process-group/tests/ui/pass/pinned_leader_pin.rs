//! A pinned leader obtained through `pin` reaches the signalling API.
//!
//! The helper type-checks obtaining a value with `PinnedLeader::pin` and
//! calling each signalling method on it. It is only ever referenced, never
//! called, so the compiled fixture sends no signal; trybuild runs `main`, and
//! a real signal would be an unwanted side effect.

use std::process::Child;

use mriya_process_group::PinnedLeader;

fn signal_pinned(child: &Child) -> std::io::Result<()> {
    let Some(pin) = PinnedLeader::pin(child) else {
        return Ok(());
    };
    pin.kill_group(child)?;
    pin.kill_leader()
}

fn main() {
    let _pin: fn(&Child) -> Option<PinnedLeader> = PinnedLeader::pin;
    let _signal: fn(&Child) -> std::io::Result<()> = signal_pinned;
    let _group_kill: fn(&PinnedLeader, &Child) -> std::io::Result<()> = PinnedLeader::kill_group;
    let _leader_kill: fn(&PinnedLeader) -> std::io::Result<()> = PinnedLeader::kill_leader;
}
