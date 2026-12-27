//! Compile-time contract tests for the process-group guard.
//!
//! Each case compiles as an external crate, which is exactly the position of
//! every other caller:
//!
//! - `pass/admitted_group.rs` obtains a group through `SignallableGroup::new` and builds its `kill`
//!   arguments. It never runs `kill`.
//! - `fail/raw_u32.rs` hands an unchecked `u32` to `send_group_kill`.
//! - `fail/private_field.rs` builds a `SignallableGroup` without the guard.
//! - `pass/pinned_leader_pin.rs` type-checks obtaining a `PinnedLeader` through `pin` and calling
//!   the signalling methods on that value without sending a signal.
//! - `fail/pinned_leader_private_field.rs` builds a `PinnedLeader` without the spawn-time pidfd
//!   guard.
//!
//! The failure cases are the guarantee: no code outside this crate can build a
//! signalling guard without passing its constructor.

#[test]
fn signallable_group_contract() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass/admitted_group.rs");
    cases.compile_fail("tests/ui/fail/raw_u32.rs");
    cases.compile_fail("tests/ui/fail/private_field.rs");
}

#[test]
fn pinned_leader_contract() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass/pinned_leader_pin.rs");
    // Only the Linux `PinnedLeader` carries the private spawn-time pidfd; on
    // other platforms the struct has no fields to protect.
    #[cfg(target_os = "linux")]
    cases.compile_fail("tests/ui/fail/pinned_leader_private_field.rs");
}
