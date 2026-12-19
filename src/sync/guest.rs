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

/// Prefix the guard uses for its refusal marker.
const GUARD_REFUSAL_PREFIX: &str = "MRIYA_CACHE_GUARD=refused:";
/// Prefix the guard uses once the cache mount has been verified.
const GUARD_STARTED_PREFIX: &str = "MRIYA_CACHE_GUARD=started:";

/// The per-invocation token the verified-cache guard prints.
///
/// The token is random so a workload cannot guess it. The guard prints a
/// refusal marker only when it refuses to run, and a started marker after the
/// mount verification passes and before the workload runs. The started marker
/// is what distinguishes a genuine refusal from a workload that echoes the
/// refusal token from its command line and exits with status 125.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct GuardToken {
    /// Random per-invocation identifier shared by both markers.
    id: String,
}

impl GuardToken {
    /// Generates a fresh token for one remote command.
    pub(super) fn generate() -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
        }
    }

    /// Returns the refusal marker printed when the guard stops the workload.
    pub(super) fn refusal_marker(&self) -> String { format!("{GUARD_REFUSAL_PREFIX}{}", self.id) }

    /// Returns the started marker printed after the guard verifies the mount.
    pub(super) fn started_marker(&self) -> String { format!("{GUARD_STARTED_PREFIX}{}", self.id) }
}
