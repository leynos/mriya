//! The request that describes a cache-volume preparation.
//!
//! Building the request catches an invalid configuration, and the
//! orchestrator's guard refuses a configured volume ID before `create_volume`.
//! A run that would replace a volume the user did not offer to replace
//! therefore stops before any billable resource is created, even though the
//! binary constructs its backend handle first.

use crate::{
    ScalewayConfig,
    backend::InstanceRequest,
    init::{
        InitConfig,
        InitRequestError,
        helpers::{volume_name_for_project, volume_size_bytes},
    },
    volume::VolumeRequest,
};

/// Where the volume ID that `init` must respect comes from.
///
/// The orchestrator matches on this value instead of inferring a source from
/// two optional fields, so the environment case cannot be lost by a caller
/// forgetting to record it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum VolumeIdSource {
    /// No volume ID is configured.
    #[default]
    None,
    /// A usable ID in the configuration file the store edits or inherits.
    File,
    /// An ID supplied by the environment.
    ///
    /// `variable` names the source so the orchestrator can tell the user what
    /// to unset; an empty `value` records a present but blank variable, which
    /// the orchestrator refuses.
    Environment {
        /// Environment variable that supplied the value.
        variable: &'static str,
        /// Trimmed value; empty for a present blank variable.
        value: String,
    },
}

/// The loaded configuration an init request is built from.
#[derive(Clone, Copy)]
pub struct InitRequestInputs<'a> {
    /// Scaleway configuration resolved from defaults, files, and environment.
    pub scaleway: &'a ScalewayConfig,
    /// Init-specific configuration.
    pub init_config: &'a InitConfig,
    /// Project name used for the volume name.
    pub project_name: &'a str,
    /// Whether a configured volume ID may be replaced.
    pub overwrite_existing_volume_id: bool,
}

/// Inputs required to prepare a cache volume.
#[derive(Clone, Debug)]
pub struct InitRequest {
    /// Volume creation parameters.
    pub volume: VolumeRequest,
    /// Instance request used to format the volume.
    pub instance_request: InstanceRequest,
    /// Whether to overwrite any existing configured volume ID.
    pub overwrite_existing_volume_id: bool,
    /// Volume ID the resolved configuration supplied, if any.
    configured_volume_id: Option<String>,
    /// The source of the volume ID the run must respect.
    volume_id_source: VolumeIdSource,
}

impl InitRequest {
    /// Builds a request from its parts, with no configured volume ID.
    ///
    /// Prefer [`Self::from_config_with_source`] when configuration is
    /// available; this constructor exists for callers that already hold the
    /// request parts and already know the volume-ID source.
    ///
    /// A [`VolumeIdSource::File`] source here claims an ID the request does not
    /// carry. The orchestrator refuses that malformed combination with
    /// [`crate::InitError::FileVolumeIdSourceWithoutId`] before creating
    /// anything, so a caller cannot smuggle a file-backed replacement past the
    /// overwrite guard that way.
    #[must_use]
    pub const fn new(
        volume: VolumeRequest,
        instance_request: InstanceRequest,
        overwrite_existing_volume_id: bool,
        volume_id_source: VolumeIdSource,
    ) -> Self {
        Self {
            volume,
            instance_request,
            overwrite_existing_volume_id,
            configured_volume_id: None,
            volume_id_source,
        }
    }

    /// Builds an init request from configuration, the project name, and the
    /// volume-ID source the caller established.
    ///
    /// The source is explicit, so a caller that has just scanned the
    /// environment passes the scan result rather than having it applied after
    /// construction. [`crate::request_from_loaded_config`] is that path for the
    /// binary. When the source is [`VolumeIdSource::None`] and the resolved
    /// configuration carries a usable ID, the constructor records
    /// [`VolumeIdSource::File`]: an absent environment variable means the value
    /// came from the configuration layer. Any other source is kept as given,
    /// including a `File` source with no recorded ID, which the orchestrator
    /// refuses as malformed.
    ///
    /// # Parameters
    ///
    /// - `inputs`: the loaded configuration and the overwrite flag.
    /// - `volume_id_source`: the scan result or explicit source to record.
    ///
    /// # Returns
    ///
    /// A request whose configured ID is the usable resolved value, with a
    /// `File` source when the caller passed `None` and an ID exists.
    ///
    /// # Errors
    ///
    /// Returns [`InitRequestError`] when configuration or validation fails.
    pub fn from_config_with_source(
        inputs: InitRequestInputs<'_>,
        volume_id_source: VolumeIdSource,
    ) -> Result<Self, InitRequestError> {
        inputs.init_config.validate()?;
        let volume_name = volume_name_for_project(inputs.project_name);
        if volume_name.trim().is_empty() {
            return Err(InitRequestError::InvalidVolumeName);
        }
        let size_bytes = volume_size_bytes(inputs.init_config.volume_size_gb)
            .ok_or(InitRequestError::SizeOverflow)?;

        inputs.scaleway.validate()?;
        let configured_volume_id = usable_volume_id(inputs.scaleway);
        let source = if matches!(&volume_id_source, VolumeIdSource::None)
            && configured_volume_id.is_some()
        {
            VolumeIdSource::File
        } else {
            volume_id_source
        };
        let instance_request = InstanceRequest::builder()
            .image_label(&inputs.scaleway.default_image)
            .instance_type(&inputs.scaleway.default_instance_type)
            .zone(&inputs.scaleway.default_zone)
            .project_id(&inputs.scaleway.default_project_id)
            .organisation_id(inputs.scaleway.default_organization_id.clone())
            .architecture(&inputs.scaleway.default_architecture)
            .boot_volume(inputs.scaleway.resolve_boot_volume()?)
            .cloud_init_user_data(None)
            .build()
            .map_err(|err| InitRequestError::RequestBuild(err.to_string()))?;

        let volume = VolumeRequest::new(
            volume_name,
            size_bytes,
            inputs.scaleway.default_zone.clone(),
            inputs.scaleway.default_project_id.clone(),
        )
        .organisation_id(inputs.scaleway.default_organization_id.clone());

        Ok(Self {
            volume,
            instance_request,
            overwrite_existing_volume_id: inputs.overwrite_existing_volume_id,
            configured_volume_id,
            volume_id_source: source,
        })
    }

    /// The source of the volume ID the run must respect.
    #[must_use]
    pub const fn volume_id_source(&self) -> &VolumeIdSource { &self.volume_id_source }

    /// The usable ID the resolved configuration supplied, if any.
    #[must_use]
    pub fn configured_volume_id(&self) -> Option<&str> { self.configured_volume_id.as_deref() }

    /// The environment-supplied volume ID, when the environment is the source.
    ///
    /// A blank value is returned unchanged so the caller refuses it rather
    /// than treating it as absent.
    #[must_use]
    pub const fn environment_volume_id(&self) -> Option<&str> {
        match &self.volume_id_source {
            VolumeIdSource::Environment { value, .. } => Some(value.as_str()),
            _ => None,
        }
    }

    /// The merged configured volume ID, when present.
    #[must_use]
    pub fn effective_volume_id(&self) -> Option<&str> { self.configured_volume_id() }
}

/// The volume ID the resolved configuration supplies, if it is usable.
///
/// A blank value records nothing and is ignored.
fn usable_volume_id(scaleway: &ScalewayConfig) -> Option<String> {
    scaleway
        .default_volume_id
        .as_deref()
        .map(str::trim)
        .filter(|volume_id| !volume_id.is_empty())
        .map(str::to_owned)
}
