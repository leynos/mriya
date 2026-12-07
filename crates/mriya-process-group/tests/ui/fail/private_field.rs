//! A group cannot be built without the guard.

use mriya_process_group::SignallableGroup;

fn main() {
    let group = SignallableGroup(u32::MAX);
    drop(group);
}
