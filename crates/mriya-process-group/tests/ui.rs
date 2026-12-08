//! Compile-time contract tests for the process-group guard.
//!
//! Each case compiles as an external crate, which is exactly the position of
//! every other caller:
//!
//! - `pass/admitted_group.rs` obtains a group through `SignallableGroup::new` and builds its `kill`
//!   arguments. It never runs `kill`.
//! - `fail/raw_u32.rs` hands an unchecked `u32` to `send_group_kill`.
//! - `fail/private_field.rs` builds a `SignallableGroup` without the guard.
//!
//! The two failures are the guarantee: no code outside this crate can signal a
//! process group without passing the guard.

#[test]
fn signallable_group_contract() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass/admitted_group.rs");
    cases.compile_fail("tests/ui/fail/raw_u32.rs");
    cases.compile_fail("tests/ui/fail/private_field.rs");
}
