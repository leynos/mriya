//! A group obtained through the guard reaches the argument builder.

use mriya_process_group::{SignallableGroup, group_kill_args};

fn main() {
    let Some(group) = SignallableGroup::new(4_242) else {
        return;
    };
    let [signal, target] = group_kill_args(group);
    assert_eq!(signal, "-KILL");
    assert_eq!(target, "-4242");
}
