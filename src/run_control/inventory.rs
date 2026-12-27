//! Resource inventory shown when a run must report residual resources.

use std::fmt;

/// A resource the run has learned the provider identifier for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KnownResource {
    /// Short resource kind, for example `instance` or `volume`.
    pub kind: String,
    /// Provider identifier.
    pub id: String,
}

impl fmt::Display for KnownResource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.kind, self.id)
    }
}

/// Inventory shown when the supervisor must report residual resources.
#[derive(Debug, Default)]
pub(super) struct RunInventory {
    /// Production run tag, when one was generated.
    run_tag: Option<String>,
    /// Project identifier the run targets.
    project_id: Option<String>,
    /// Availability zone the run targets.
    zone: Option<String>,
    /// Provider resources whose identifiers are known.
    resources: Vec<KnownResource>,
}

impl RunInventory {
    /// Records the run tag, project, and zone.
    pub(super) fn set_context(
        &mut self,
        run_tag: impl Into<String>,
        project_id: impl Into<String>,
        zone: impl Into<String>,
    ) {
        self.run_tag = Some(run_tag.into());
        self.project_id = Some(project_id.into());
        self.zone = Some(zone.into());
    }

    /// Records a provider resource once.
    pub(super) fn record_resource(&mut self, kind: impl Into<String>, id: impl Into<String>) {
        let resource = KnownResource {
            kind: kind.into(),
            id: id.into(),
        };
        if !self.resources.contains(&resource) {
            self.resources.push(resource);
        }
    }

    /// Returns every known resource.
    pub(super) fn known_resources(&self) -> Vec<KnownResource> { self.resources.clone() }

    /// Returns the production run tag.
    pub(super) fn run_tag(&self) -> Option<String> { self.run_tag.clone() }

    /// Renders the diagnostic summary for `reason`.
    pub(super) fn diagnostic_summary(&self, reason: &str) -> String {
        let resources = if self.resources.is_empty() {
            String::from("none known")
        } else {
            self.resources
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        format!(
            "first stop: {reason}; run tag: {}; project: {}; zone: {}; residual resources: {resources}",
            self.run_tag.as_deref().unwrap_or("unset"),
            self.project_id.as_deref().unwrap_or("unset"),
            self.zone.as_deref().unwrap_or("unset"),
        )
    }
}
