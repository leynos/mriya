//! An unchecked ID cannot reach the signaller.

use mriya_process_group::send_group_kill;

fn main() {
    let unchecked: u32 = u32::MAX;
    drop(send_group_kill(unchecked));
}
