//! SSH access route selection.
//!
//! [`SshAccessMode`] is the domain vocabulary for the three routes Mriya
//! understands. The serialized configuration spelling lives with the
//! configuration layer, which maps its own representation onto this type so
//! the domain never depends on serde.

use std::fmt;

/// How Mriya establishes SSH access to a provisioned instance.
///
/// The mode selects which route Mriya relies on and which pre-allocation check
/// it runs. It never changes silently: an operator who configured an identity
/// file keeps that identity in every mode except `ephemeral`, and the
/// combination of `ephemeral` with an identity file is refused.
///
/// # Examples
///
/// ```
/// use mriya::ssh_access::SshAccessMode;
///
/// assert_eq!(SshAccessMode::default(), SshAccessMode::ProjectKey);
/// assert_eq!(SshAccessMode::Ephemeral.as_str(), "ephemeral");
/// assert_eq!(SshAccessMode::External.to_string(), "external");
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SshAccessMode {
    /// Authenticate with a project-registered SSH key and the matching local
    /// key or agent.
    ///
    /// Mriya lists the project's enabled keys before any billable operation.
    #[default]
    ProjectKey,
    /// Generate a per-invocation Ed25519 key, install it through cloud-init,
    /// and delete the private key after teardown.
    Ephemeral,
    /// The operator installs keys another way, such as a custom image or their
    /// own user-data. Mriya skips the project-key listing.
    External,
}

impl SshAccessMode {
    /// Returns the configuration spelling of the mode.
    ///
    /// For example, [`SshAccessMode::ProjectKey`] renders as `project-key`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ProjectKey => "project-key",
            Self::Ephemeral => "ephemeral",
            Self::External => "external",
        }
    }
}

impl fmt::Display for SshAccessMode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    //! Unit tests for the mode vocabulary and its configuration mapping.

    use rstest::rstest;

    use super::*;
    use crate::sync::SshAccessSetting;

    /// `SshAccessMode` and the serialized setting agree on every value.
    #[rstest]
    #[case::project_key(SshAccessSetting::ProjectKey, SshAccessMode::ProjectKey, "project-key")]
    #[case::ephemeral(SshAccessSetting::Ephemeral, SshAccessMode::Ephemeral, "ephemeral")]
    #[case::external(SshAccessSetting::External, SshAccessMode::External, "external")]
    fn setting_maps_onto_the_domain_mode(
        #[case] setting: SshAccessSetting,
        #[case] mode: SshAccessMode,
        #[case] spelling: &str,
    ) {
        assert_eq!(setting.mode(), mode);
        assert_eq!(SshAccessMode::from(setting), mode);
        assert_eq!(setting.as_str(), spelling);
        assert_eq!(mode.as_str(), spelling);
    }
}
