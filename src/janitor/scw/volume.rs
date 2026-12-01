//! Volume operations for the janitor.
//!
//! Kept beside the server operations so each file covers one provider
//! resource. These methods address a volume by the zone it reports, which is
//! what lets a sweep remove a volume that outlived its server.

use super::{
    super::{JanitorError, ResourceType},
    Janitor,
};
use crate::{
    janitor::ScwVolume,
    sync::{CommandOutput, CommandRunner},
};

impl<R: CommandRunner> Janitor<R> {
    /// Lists the Block Storage volumes the janitor may sweep in its zone.
    ///
    /// Volumes are listed separately from servers because a leaked volume can
    /// outlive the instance that held it.
    pub(in crate::janitor) fn list_volumes(&self) -> Result<Vec<ScwVolume>, JanitorError> {
        self.list_scw_resources(&["block", "volume"], ResourceType::Volumes)
    }

    /// Deletes `volume` in the zone the volume itself reports.
    ///
    /// Sending the volume's own zone is what lets a sweep remove a volume that
    /// was attached to an instance before the instance was destroyed.
    pub(in crate::janitor) fn delete_volume(
        &self,
        volume: &ScwVolume,
    ) -> Result<CommandOutput, JanitorError> {
        let zone_arg = format!("zone={}", volume.zone);
        let args = [
            "block",
            "volume",
            "delete",
            volume.id.as_str(),
            zone_arg.as_str(),
        ];
        self.run_scw(&args, ResourceType::Volumes)
    }

    /// Applies ownership tags to one Block Storage volume.
    pub(in crate::janitor) fn tag_block_volume(
        &self,
        volume: &ScwVolume,
        tags: &[String],
    ) -> Result<CommandOutput, JanitorError> {
        self.update_volume_tags(VolumeTagCommand {
            prefix: &["block", "volume"],
            volume,
            tags,
            resource: ResourceType::Volumes,
        })
    }

    /// Applies ownership tags to one instance (local) volume.
    pub(in crate::janitor) fn tag_local_volume(
        &self,
        volume: &ScwVolume,
        tags: &[String],
    ) -> Result<CommandOutput, JanitorError> {
        self.update_volume_tags(VolumeTagCommand {
            prefix: &["instance", "volume"],
            volume,
            tags,
            resource: ResourceType::LocalVolumes,
        })
    }

    /// Replaces one volume's tags through the provider's update command.
    fn update_volume_tags(
        &self,
        command: VolumeTagCommand<'_>,
    ) -> Result<CommandOutput, JanitorError> {
        let zone_arg = format!("zone={}", command.volume.zone);
        let mut args = command.prefix.to_vec();
        args.extend(["update", command.volume.id.as_str(), zone_arg.as_str()]);
        let tag_args = command
            .tags
            .iter()
            .enumerate()
            .map(|(index, tag)| format!("tags.{index}={tag}"))
            .collect::<Vec<_>>();
        args.extend(tag_args.iter().map(String::as_str));
        self.run_scw(&args, command.resource)
    }

    /// Deletes one instance (local) volume by the zone it reports.
    pub(in crate::janitor) fn delete_local_volume(
        &self,
        volume: &ScwVolume,
    ) -> Result<CommandOutput, JanitorError> {
        let zone_arg = format!("zone={}", volume.zone);
        let args = [
            "instance",
            "volume",
            "delete",
            volume.id.as_str(),
            zone_arg.as_str(),
        ];
        self.run_scw(&args, ResourceType::LocalVolumes)
    }

    /// Lists the instance (local) volumes the sweep may still find.
    ///
    /// A local root volume is not a Block Storage volume, so an expired sweep
    /// checks both listings before declaring its root volumes gone.
    pub(in crate::janitor) fn list_local_volumes(&self) -> Result<Vec<ScwVolume>, JanitorError> {
        self.list_scw_resources(&["instance", "volume"], ResourceType::LocalVolumes)
    }
}

/// One volume tag update.
#[derive(Clone, Copy)]
struct VolumeTagCommand<'a> {
    /// Provider command path before `update`.
    prefix: &'a [&'a str],
    /// Volume to update.
    volume: &'a ScwVolume,
    /// Replacement tags.
    tags: &'a [String],
    /// Resource the error names.
    resource: ResourceType,
}
