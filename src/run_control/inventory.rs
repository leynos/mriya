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

    /// Captures the inventory facts for diagnostic rendering.
    pub(super) fn snapshot(
        &self,
        stop_reason: Option<crate::run_control::StopReason>,
    ) -> DiagnosticSnapshot {
        DiagnosticSnapshot {
            run_tag: self.run_tag.clone(),
            project_id: self.project_id.clone(),
            zone: self.zone.clone(),
            resources: self.resources.clone(),
            stop_reason,
        }
    }
}

/// Facts rendered into the forced-exit diagnostic summary.
///
/// The domain keeps only the facts; the presentation layer renders the
/// operator-facing text so Scaleway vocabulary such as project and zone
/// never leaks into domain wording.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiagnosticSnapshot {
    /// Production run tag, when one was generated.
    pub run_tag: Option<String>,
    /// Project identifier the run targets.
    pub project_id: Option<String>,
    /// Availability zone the run targets.
    pub zone: Option<String>,
    /// Provider resources whose identifiers are known.
    pub resources: Vec<KnownResource>,
    /// First stop reason recorded, when any.
    pub stop_reason: Option<crate::run_control::StopReason>,
}
