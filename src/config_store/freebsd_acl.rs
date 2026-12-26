//! Descriptor-bound FreeBSD ACL preservation.
//!
//! FreeBSD stores access control lists outside the POSIX mode: UFS exposes
//! either POSIX.1e ACLs or NFSv4 ACLs depending on how the filesystem is
//! mounted. `acl_get_fd_np` reads the ACL of the exact open file, so a renamed
//! path or directory swap cannot substitute another object between reading the
//! target and applying the ACL to the replacement. The API has no safe binding
//! in the current dependency surface, so this module is a tightly scoped
//! `unsafe_code` exception beside the macOS reader.
//!
//! The code prefers an NFSv4 ACL and falls back to a POSIX access ACL only
//! when the mount does not support NFSv4 ACLs. If neither type is supported,
//! the caller falls back to its mode check. Any other read or write failure is
//! propagated, so the writer refuses to publish a replacement whose access
//! controls cannot be preserved.

use std::{
    ffi::{c_int, c_uint, c_void},
    io,
    os::fd::{AsRawFd as _, BorrowedFd},
};

/// Opaque `acl_t` from `<sys/acl.h>`.
type Acl = *mut c_void;
/// `acl_type_t` from `<sys/acl.h>` (a 32-bit unsigned value on FreeBSD).
type AclType = c_uint;

/// `ACL_TYPE_ACCESS`: the POSIX.1e access ACL.
const ACL_TYPE_ACCESS: AclType = 0x0000_0002;
/// `ACL_TYPE_NFS4`: the NFSv4 ACL.
const ACL_TYPE_NFS4: AclType = 0x0000_0004;

/// Result of trying to preserve the target's ACL on the replacement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Outcome {
    /// The target's ACL was copied, or no inherited ACL needed clearing.
    Copied,
    /// The filesystem supports neither ACL model, so mode remains the only
    /// access-control state the writer can inspect.
    Unsupported,
}

#[expect(unsafe_code, reason = "the FreeBSD ACL C API has no safe binding")]
unsafe extern "C" {
    /// Returns the ACL of `fd` with `acl_type`, or null with `errno` set.
    fn acl_get_fd_np(fd: c_int, acl_type: AclType) -> Acl;
    /// Replaces the ACL of `fd` with `acl`: zero on success, -1 on failure.
    fn acl_set_fd_np(fd: c_int, acl: Acl, acl_type: AclType) -> c_int;
    /// Sets `trivialp` to whether `acl` has no extended entries.
    fn acl_is_trivial_np(acl: Acl, trivialp: *mut c_int) -> c_int;
    /// Releases an ACL returned by `acl_get_fd_np`.
    fn acl_free(object: *mut c_void) -> c_int;
}

/// Copies the target descriptor's ACL onto the replacement descriptor.
///
/// The replacement may have inherited entries from its parent directory. A
/// trivial target ACL is still applied when the replacement is non-trivial,
/// because setting the trivial ACL is the supported way to remove inherited
/// entries; deleting an access ACL is rejected by the FreeBSD kernel. When
/// both ACLs are trivial the replacement needs no change, so an ACL-free POSIX
/// file does not gain a synthetic extended attribute.
///
/// # Errors
///
/// Returns the OS error when an ACL cannot be read, checked, written, or
/// released. The caller discards the replacement on any error.
#[expect(
    unsafe_code,
    reason = "reads and writes FreeBSD ACLs through descriptors"
)]
pub(super) fn copy_acl(target: BorrowedFd<'_>, replacement: BorrowedFd<'_>) -> io::Result<Outcome> {
    let Some((acl_type, target_acl)) = read_supported_acl(target)? else {
        return Ok(Outcome::Unsupported);
    };
    let outcome = apply_target_acl(replacement, acl_type, target_acl);
    let release = release_acl(target_acl);
    match (outcome, release) {
        (Err(error), _) | (Ok(_), Err(error)) => Err(error),
        (Ok(outcome), Ok(())) => Ok(outcome),
    }
}

/// Applies a target ACL, clearing an inherited replacement ACL when needed.
#[expect(
    unsafe_code,
    reason = "inspects and sets FreeBSD ACLs through descriptors"
)]
fn apply_target_acl(
    replacement: BorrowedFd<'_>,
    acl_type: AclType,
    target_acl: Acl,
) -> io::Result<Outcome> {
    if !is_trivial(target_acl)? {
        set_acl(replacement, target_acl, acl_type)?;
        return Ok(Outcome::Copied);
    }
    let Some(replacement_acl) = get_acl(replacement, acl_type)? else {
        return Ok(Outcome::Copied);
    };
    let replacement_result = is_trivial(replacement_acl);
    let release = release_acl(replacement_acl);
    match (replacement_result, release) {
        (Err(error), _) | (Ok(_), Err(error)) => return Err(error),
        (Ok(true), Ok(())) => return Ok(Outcome::Copied),
        (Ok(false), Ok(())) => {}
    }
    set_acl(replacement, target_acl, acl_type)?;
    Ok(Outcome::Copied)
}

/// Reads an NFSv4 ACL, falling back to the POSIX access ACL.
#[expect(unsafe_code, reason = "queries FreeBSD ACLs through descriptors")]
fn read_supported_acl(fd: BorrowedFd<'_>) -> io::Result<Option<(AclType, Acl)>> {
    if let Some(acl) = get_acl(fd, ACL_TYPE_NFS4)? {
        return Ok(Some((ACL_TYPE_NFS4, acl)));
    }
    match get_acl(fd, ACL_TYPE_ACCESS)? {
        Some(acl) => Ok(Some((ACL_TYPE_ACCESS, acl))),
        None => Ok(None),
    }
}

/// Returns the descriptor's ACL for `acl_type`, or `None` when unsupported.
#[expect(
    unsafe_code,
    reason = "calls the FreeBSD ACL C API through a descriptor"
)]
fn get_acl(fd: BorrowedFd<'_>, acl_type: AclType) -> io::Result<Option<Acl>> {
    // SAFETY: `acl_get_fd_np` reads the ACL of a valid borrowed descriptor and
    // returns either an owned pointer or null; the descriptor stays open for
    // the duration of the call.
    let acl = unsafe { acl_get_fd_np(fd.as_raw_fd(), acl_type) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        return if is_acl_unsupported(&error) {
            Ok(None)
        } else {
            Err(error)
        };
    }
    Ok(Some(acl))
}

/// Applies `acl` to `fd`, requiring the kernel to accept it.
#[expect(
    unsafe_code,
    reason = "calls the FreeBSD ACL C API through a descriptor"
)]
fn set_acl(fd: BorrowedFd<'_>, acl: Acl, acl_type: AclType) -> io::Result<()> {
    // SAFETY: `fd` is a valid borrowed descriptor, and `acl` is a non-null
    // handle returned by `acl_get_fd_np` that remains allocated for this call.
    // `acl_set_fd_np` copies the ACL and does not take ownership of `acl`.
    let status = unsafe { acl_set_fd_np(fd.as_raw_fd(), acl, acl_type) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Reports whether `acl` has no extended entries.
#[expect(unsafe_code, reason = "calls the FreeBSD ACL C API")]
fn is_trivial(acl: Acl) -> io::Result<bool> {
    let mut trivial: c_int = 0;
    // SAFETY: `acl` is a non-null handle owned by the caller, and `trivial`
    // points to a writable local integer.
    let status = unsafe { acl_is_trivial_np(acl, &mut trivial) };
    if status == 0 {
        Ok(trivial != 0)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Releases an ACL returned by `acl_get_fd_np`.
#[expect(unsafe_code, reason = "releases a FreeBSD ACL allocation")]
fn release_acl(acl: Acl) -> io::Result<()> {
    // SAFETY: `acl` is an owned non-null pointer returned by `acl_get_fd_np`
    // and is not used after this call.
    let status = unsafe { acl_free(acl) };
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Reports whether `error` means the mount does not support that ACL type.
fn is_acl_unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(code)
            if code == rustix::io::Errno::INVAL.raw_os_error()
                || code == rustix::io::Errno::OPNOTSUPP.raw_os_error()
                || code == rustix::io::Errno::NOTSUP.raw_os_error()
    )
}
