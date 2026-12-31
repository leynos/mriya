//! An unchecked ID cannot reach the signaller.

use mriya_process_group::send_group_kill;

fn main() {
    drop(send_group_kill(u32::MAX));
}
