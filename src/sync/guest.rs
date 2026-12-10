//! Domain values used to build guest-side shell text.
//!
//! A mount directory, a guest user and the per-invocation guard token are all
//! plain strings at the shell boundary, but they are not interchangeable.
//! Wrapping them keeps a token from being passed where a path is expected and
//! stops the command builders from taking a growing list of bare strings.

/// A guest directory the cache volume is mounted at.
///
/// The value is escaped at the point of interpolation, not on construction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct MountPath(String);

impl MountPath {
    /// Returns the guest directory as configured.
    pub(super) fn as_str(&self) -> &str { &self.0 }
}

impl From<&str> for MountPath {
    fn from(path: &str) -> Self { Self(path.to_owned()) }
}

impl From<String> for MountPath {
    fn from(path: String) -> Self { Self(path) }
}

/// A guest user account that receives the created cache directories.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct GuestOwner(String);

impl GuestOwner {
    /// Returns the account name.
    pub(super) fn as_str(&self) -> &str { &self.0 }
}

impl From<&str> for GuestOwner {
    fn from(owner: &str) -> Self { Self(owner.to_owned()) }
}

/// The per-invocation token the verified-cache guard prints when it refuses.
///
/// The token is random so a workload cannot guess it: matching a static marker
/// would misreport a workload that printed that text and exited non-zero as a
/// cache setup failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct GuardToken(String);

impl GuardToken {
    /// Generates a fresh token for one remote command.
    pub(super) fn generate() -> Self {
        let id = uuid::Uuid::new_v4().simple();
        Self(format!("MRIYA_CACHE_GUARD=refused:{id}"))
    }

    /// Returns the token as it is printed by the guard.
    pub(super) fn as_str(&self) -> &str { &self.0 }
}
