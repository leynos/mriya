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

/// What a volume command does to the addressed volume.
#[derive(Clone, Copy)]
enum VolumeAction<'a> {
    /// Delete the volume.
    Delete,
    /// Replace the volume's tags.
    Update(&'a [String]),
}

/// One volume command.
#[derive(Clone, Copy)]
struct VolumeCommand<'a> {
    /// Provider command path before the action.
    prefix: &'static [&'static str],
    /// Resource the error names.
    resource: ResourceType,
    /// Volume to address.
    volume: &'a ScwVolume,
    /// What to do with it.
    action: VolumeAction<'a>,
}

impl<'a> VolumeCommand<'a> {
    /// Addresses a Block Storage volume.
    const fn block(volume: &'a ScwVolume, action: VolumeAction<'a>) -> Self {
        Self {
            prefix: &["block", "volume"],
            resource: ResourceType::Volumes,
            volume,
            action,
        }
    }

    /// Addresses an instance (local) volume.
    const fn local(volume: &'a ScwVolume, action: VolumeAction<'a>) -> Self {
        Self {
            prefix: &["instance", "volume"],
            resource: ResourceType::LocalVolumes,
            volume,
            action,
        }
    }
}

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
        self.run_volume(VolumeCommand::block(volume, VolumeAction::Delete))
    }

    /// Applies ownership tags to one Block Storage volume.
    pub(in crate::janitor) fn tag_block_volume(
        &self,
        volume: &ScwVolume,
        tags: &[String],
    ) -> Result<CommandOutput, JanitorError> {
        self.run_volume(VolumeCommand::block(volume, VolumeAction::Update(tags)))
    }

    /// Applies ownership tags to one instance (local) volume.
    pub(in crate::janitor) fn tag_local_volume(
        &self,
        volume: &ScwVolume,
        tags: &[String],
    ) -> Result<CommandOutput, JanitorError> {
        self.run_volume(VolumeCommand::local(volume, VolumeAction::Update(tags)))
    }

    /// Deletes one instance (local) volume by the zone it reports.
    pub(in crate::janitor) fn delete_instance_volume(
        &self,
        volume: &ScwVolume,
    ) -> Result<CommandOutput, JanitorError> {
        self.run_volume(VolumeCommand::local(volume, VolumeAction::Delete))
    }

    /// Lists the instance (local) volumes the sweep may still find.
    ///
    /// A local root volume is not a Block Storage volume, so an expired sweep
    /// checks both listings before declaring its root volumes gone.
    pub(in crate::janitor) fn list_instance_volumes(&self) -> Result<Vec<ScwVolume>, JanitorError> {
        self.list_scw_resources(&["instance", "volume"], ResourceType::LocalVolumes)
    }

    /// Runs one delete or tag command against a volume.
    fn run_volume(&self, command: VolumeCommand<'_>) -> Result<CommandOutput, JanitorError> {
        let VolumeCommand {
            prefix,
            resource,
            volume,
            action,
        } = command;
        let zone_arg = format!("zone={}", volume.zone);
        let mut args = prefix
            .iter()
            .map(|part| (*part).to_owned())
            .collect::<Vec<_>>();
        match action {
            VolumeAction::Delete => args.push(String::from("delete")),
            VolumeAction::Update(_) => args.push(String::from("update")),
        }
        args.push(volume.id.clone());
        args.push(zone_arg);
        if let VolumeAction::Update(tags) = action {
            args.extend(
                tags.iter()
                    .enumerate()
                    .map(|(index, tag)| format!("tags.{index}={tag}")),
            );
        }
        let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
        self.run_scw(&refs, resource)
    }
}
