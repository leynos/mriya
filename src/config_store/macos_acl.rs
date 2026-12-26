//! Descriptor-bound macOS ACL inspection.
//!
//! macOS keeps access ACLs outside the POSIX mode and exposes them through a C
//! API. `acl_get_fd_np` reads the ACL of the exact open file, with no pathname
//! between the check and the object the writer holds, which is what makes the
//! check immune to a directory or path swap. The API has no safe binding in the
//! current dependency surface, so this module is the crate's single, tightly
//! scoped `unsafe_code` exception.
//!
//! `acl_get_fd_np` returns `NULL` with `errno == ENOENT` for a file with no
//! extended ACL, which is treated as "no ACL" here. Any other error fails
//! closed. When a non-null ACL is returned, `acl_get_entry` reports a first
//! entry with `0` and a failure with `-1`; a zero-entry ACL reports `EINVAL`,
//! which is also treated as "no ACL". The non-null ACL is freed before
//! returning, including when constructing an error.

use std::{
    ffi::{c_int, c_void},
    io,
    os::fd::{AsRawFd as _, BorrowedFd},
};

/// Opaque `acl_t` from `<sys/acl.h>`.
type Acl = *mut c_void;
/// Opaque `acl_entry_t` from `<sys/acl.h>`.
type AclEntry = *mut c_void;

/// `ACL_TYPE_EXTENDED`: the macOS access ACL, including inherited entries.
const ACL_TYPE_EXTENDED: c_int = 0x100;
/// `ACL_FIRST_ENTRY`: ask `acl_get_entry` for the first entry.
const ACL_FIRST_ENTRY: c_int = 0;

#[expect(unsafe_code, reason = "the macOS ACL C API has no safe binding")]
unsafe extern "C" {
    /// Returns the extended ACL of `fd`, or null with `errno` set.
    fn acl_get_fd_np(fd: c_int, acl_type: c_int) -> Acl;
    /// Writes the first entry to `entry`: 0 when present, -1 on failure.
    fn acl_get_entry(acl: Acl, entry_id: c_int, entry: *mut AclEntry) -> c_int;
    /// Releases an ACL returned by `acl_get_fd_np`.
    fn acl_free(object: *mut c_void) -> c_int;
}

/// Reports whether the open file has at least one extended ACL entry.
///
/// # Errors
///
/// Returns the OS error when the ACL cannot be read, so the caller can refuse
/// the write instead of treating an unknown state as safe.
#[expect(unsafe_code, reason = "calls the macOS ACL C API through a descriptor")]
pub(super) fn has_acl(fd: BorrowedFd<'_>) -> io::Result<bool> {
    // SAFETY: `acl_get_fd_np` reads the ACL of a valid borrowed descriptor and
    // returns either an owned pointer or null; the descriptor stays open for
    // the duration of the call.
    let acl = unsafe { acl_get_fd_np(fd.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        // A file with no extended ACL reports ENOENT on macOS; every other
        // failure is still refused.
        return if error.kind() == io::ErrorKind::NotFound {
            Ok(false)
        } else {
            Err(error)
        };
    }
    let result = first_entry_present(acl);
    // SAFETY: `acl` is the non-null pointer returned by `acl_get_fd_np`, is
    // not used after this point, and `acl_free` releases exactly that
    // allocation. Freeing before interpreting the result also keeps the
    // allocation from leaking if an error is constructed.
    let freed = unsafe { acl_free(acl) };
    if freed != 0 {
        return Err(io::Error::last_os_error());
    }
    result
}

/// Reports whether a non-null extended ACL holds at least one entry.
///
/// macOS reports success from `acl_get_entry` with `0`; any other value is a
/// failure. The caller owns `acl` and frees it after this call returns.
#[expect(unsafe_code, reason = "calls the macOS ACL C API through a descriptor")]
fn first_entry_present(acl: Acl) -> io::Result<bool> {
    let mut entry: AclEntry = std::ptr::null_mut();
    // SAFETY: `acl` is a non-null pointer returned by `acl_get_fd_np`, and
    // `entry` points to a writable local. `acl_get_entry` stores one borrowed
    // entry pointer and does not take ownership of the ACL.
    let status = unsafe { acl_get_entry(acl, ACL_FIRST_ENTRY, &mut entry) };
    if status == 0 {
        return Ok(true);
    }
    let error = io::Error::last_os_error();
    // A non-null ACL with no entries is reported as EINVAL on macOS. Other
    // EINVAL causes are an invalid ACL handle or entry selector; this call
    // uses the non-null handle returned by `acl_get_fd_np`, the fixed
    // ACL_FIRST_ENTRY selector, and a non-null local entry slot, so those
    // causes cannot arise here. Every other failure is still refused.
    if is_acl_absent_error(&error) {
        return Ok(false);
    }
    Err(error)
}

/// Reports whether `error` means the ACL has no entries.
///
/// `acl_get_entry` returns `EINVAL` for a zero-entry ACL; the other `EINVAL`
/// cases are invalid arguments that `first_entry_present` cannot supply.
fn is_acl_absent_error(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
        || error.raw_os_error() == Some(rustix::io::Errno::INVAL.raw_os_error())
}

/// Counts ACL reads before injecting a failure, for the macOS tests.
#[cfg(test)]
mod failure_injection {
    //! Test-only countdown that injects a failure into a future ACL read.

    use std::cell::Cell;

    thread_local! {
        /// Reads still to succeed before the next one fails, or `None`.
        static SKIP: Cell<Option<usize>> = const { Cell::new(None) };
    }

    /// Makes the ACL read after `successes` successful reads fail.
    pub(super) fn fail_after(successes: usize) { SKIP.with(|skip| skip.set(Some(successes))); }

    /// Returns whether this read should be failed, consuming the request.
    pub(super) fn take_failure() -> bool {
        SKIP.with(|skip| match skip.get() {
            Some(0) => {
                skip.set(None);
                true
            }
            Some(remaining) => {
                skip.set(Some(remaining - 1));
                false
            }
            None => false,
        })
    }
}

/// Returns whether this ACL read is a test-injected failure.
#[cfg(test)]
pub(super) fn take_forced_failure() -> bool { failure_injection::take_failure() }

/// Makes the ACL read after `successes` successful reads fail, for tests.
#[cfg(test)]
pub(super) fn fail_after(successes: usize) { failure_injection::fail_after(successes); }
