//! Scaleway CLI invocation, JSON list parsing, and resource deletion for the
//! janitor.

use std::ffi::OsString;

use serde_json::Value;

use super::{
    Janitor,
    JanitorError,
    ResourceType,
    ScwServer,
    ScwVolume,
    types::{ServerDetail, ServerVolumes, WrappedServer},
};
use crate::sync::{CommandOutput, CommandRunner};

impl<R: CommandRunner> Janitor<R> {
    /// Runs `scw` with `args`, blaming `resource` when it cannot be started.
    fn run_scw(
        &self,
        args: &[&str],
        resource: ResourceType,
    ) -> Result<CommandOutput, JanitorError> {
        let os_args = args.iter().map(OsString::from).collect::<Vec<_>>();
        let output = self.runner.run(&self.config.scw_bin, &os_args)?;

        if output.is_success() {
            return Ok(output);
        }

        let status_text = output
            .code
            .map_or_else(|| String::from("unknown"), |code| code.to_string());
        Err(JanitorError::CommandFailure {
            program: self.config.scw_bin.clone(),
            status: output.code,
            status_text,
            stderr: format!("{}: {}", resource.as_str(), output.stderr),
        })
    }

    /// Runs `scw` with `args` and returns only its standard output.
    fn run_scw_json(&self, args: &[&str], resource: ResourceType) -> Result<String, JanitorError> {
        self.run_scw(args, resource).map(|out| out.stdout)
    }

    /// Parses a `scw ... list -o json` payload into typed items.
    fn parse_scw_list<T>(stdout: &str, resource: ResourceType) -> Result<Vec<T>, JanitorError>
    where
        T: serde::de::DeserializeOwned,
    {
        let resource_name = resource.as_str();
        let payload = serde_json::from_str::<Value>(stdout).map_err(|err| JanitorError::Parse {
            resource: resource_name.to_owned(),
            message: err.to_string(),
        })?;

        let items = Self::unwrap_scw_list_items(payload, resource_name)?;

        serde_json::from_value::<Vec<T>>(items).map_err(|err| JanitorError::Parse {
            resource: resource_name.to_owned(),
            message: err.to_string(),
        })
    }

    /// Lists Scaleway resources of a specific type using the scw CLI.
    fn list_scw_resources<T>(
        &self,
        subcommand_path: &[&str],
        resource: ResourceType,
    ) -> Result<Vec<T>, JanitorError>
    where
        T: serde::de::DeserializeOwned,
    {
        let project_arg = format!("project-id={}", self.config.project_id);

        // Capacity: `subcommand_path` + ["list", project_arg, "zone=all", "-o", "json"].
        let mut args = Vec::with_capacity(subcommand_path.len() + 5);
        args.extend_from_slice(subcommand_path);
        args.extend_from_slice(&["list", project_arg.as_str(), "zone=all", "-o", "json"]);

        let stdout = self.run_scw_json(&args, resource)?;
        Self::parse_scw_list(&stdout, resource)
    }

    /// Accepts either a bare array or the object that wraps one.
    fn unwrap_scw_list_items(payload: Value, resource_name: &str) -> Result<Value, JanitorError> {
        match payload {
            Value::Array(items) => Ok(Value::Array(items)),
            Value::Object(map) => Self::extract_scw_list_field(map, resource_name),
            other => Err(JanitorError::Parse {
                resource: resource_name.to_owned(),
                message: format!("unexpected JSON shape: {other}"),
            }),
        }
    }

    /// Removes and returns the `resource_name` field of a list object.
    fn extract_scw_list_field(
        mut map: serde_json::Map<String, Value>,
        resource_name: &str,
    ) -> Result<Value, JanitorError> {
        map.remove(resource_name)
            .ok_or_else(|| JanitorError::Parse {
                resource: resource_name.to_owned(),
                message: format!("missing '{resource_name}' field"),
            })
    }

    /// Lists the servers the janitor may sweep in its zone.
    ///
    /// A parse failure names `Servers`, so a caller reporting the error can
    /// tell a malformed server list from a malformed volume list.
    pub(super) fn list_servers(&self) -> Result<Vec<ScwServer>, JanitorError> {
        self.list_scw_resources(&["instance", "server"], ResourceType::Servers)
    }

    /// Deletes `server`, leaving its IP and volumes to the provider's sweep.
    ///
    /// The zone comes from the listed server rather than from config, so a
    /// server discovered in another zone is still deleted in its own zone.
    pub(super) fn delete_server(&self, server: &ScwServer) -> Result<CommandOutput, JanitorError> {
        self.server_action(
            server,
            "delete",
            &["with-ip=true", "with-volumes=none", "force-shutdown=true"],
        )
    }

    /// Lists the Block Storage volumes the janitor may sweep in its zone.
    ///
    /// Volumes are listed separately from servers because a leaked volume can
    /// outlive the instance that held it.
    pub(super) fn list_volumes(&self) -> Result<Vec<ScwVolume>, JanitorError> {
        self.list_scw_resources(&["block", "volume"], ResourceType::Volumes)
    }

    /// Deletes `volume` in the zone the volume itself reports.
    ///
    /// Sending the volume's own zone is what lets a sweep remove a volume that
    /// was attached to an instance before the instance was destroyed.
    pub(super) fn delete_volume(&self, volume: &ScwVolume) -> Result<CommandOutput, JanitorError> {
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

    /// Deletes one instance (local) volume by the zone it reports.
    pub(super) fn delete_local_volume(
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
    pub(super) fn list_local_volumes(&self) -> Result<Vec<ScwVolume>, JanitorError> {
        self.list_scw_resources(&["instance", "volume"], ResourceType::LocalVolumes)
    }

    /// Reads the volumes attached to one server.
    pub(super) fn server_volumes(&self, server: &ScwServer) -> Result<ServerVolumes, JanitorError> {
        let zone_arg = format!("zone={}", server.zone);
        let args = [
            "instance",
            "server",
            "get",
            server.id.as_str(),
            zone_arg.as_str(),
            "-o",
            "json",
        ];
        let stdout = self.run_scw_json(&args, ResourceType::Servers)?;
        decode_server_volumes(&stdout)
    }

    /// Detaches one non-root volume so it survives the server's deletion.
    pub(super) fn detach_volume(
        &self,
        server: &ScwServer,
        volume_id: &str,
    ) -> Result<CommandOutput, JanitorError> {
        let server_arg = format!("server-id={}", server.id);
        let volume_arg = format!("volume-id={volume_id}");
        let zone_arg = format!("zone={}", server.zone);
        let args = [
            "instance",
            "server",
            "detach-volume",
            server_arg.as_str(),
            volume_arg.as_str(),
            zone_arg.as_str(),
        ];
        self.run_scw(&args, ResourceType::Servers)
    }

    /// Stops an expired server and waits for shutdown.
    ///
    /// Detaching a volume from a running guest risks data loss, so the sweep
    /// quiesces the guest before it detaches retained volumes.
    pub(super) fn stop_expired_server(
        &self,
        server: &ScwServer,
    ) -> Result<CommandOutput, JanitorError> {
        self.server_action(server, "stop", &[])
    }

    /// Deletes an expired server and the volumes still attached to it.
    ///
    /// Non-root volumes are detached before this runs, so `with-volumes=all`
    /// removes only the root disk. The retained caches are already detached and
    /// therefore survive.
    pub(super) fn delete_expired_server(
        &self,
        server: &ScwServer,
    ) -> Result<CommandOutput, JanitorError> {
        self.server_action(
            server,
            "delete",
            &["with-ip=true", "with-volumes=all", "force-shutdown=true"],
        )
    }

    /// Runs one `instance server <subcommand>` action against `server`.
    ///
    /// Every server action addresses the server's own zone and waits for the
    /// provider to report completion, so those two facts live in one place.
    fn server_action(
        &self,
        server: &ScwServer,
        subcommand: &str,
        extras: &[&str],
    ) -> Result<CommandOutput, JanitorError> {
        let zone_arg = format!("zone={}", server.zone);
        let mut args = vec![
            "instance",
            "server",
            subcommand,
            server.id.as_str(),
            zone_arg.as_str(),
        ];
        args.extend_from_slice(extras);
        args.push("--wait");
        self.run_scw(&args, ResourceType::Servers)
    }
}

/// Decodes a server-detail response and partitions its volumes.
///
/// A body with a `server` key is the wrapped API shape and its errors are
/// propagated; anything else is the CLI's direct shape. This selection avoids
/// an untagged fallback that could turn a malformed wrapped body into an empty
/// attachment list.
pub(super) fn decode_server_volumes(stdout: &str) -> Result<ServerVolumes, JanitorError> {
    let value: serde_json::Value =
        serde_json::from_str(stdout).map_err(|err| JanitorError::Parse {
            resource: String::from("server"),
            message: err.to_string(),
        })?;
    let detail: ServerDetail = if value.get("server").is_some() {
        serde_json::from_value::<WrappedServer>(value)
            .map(|wrapped| wrapped.server)
            .map_err(|err| JanitorError::Parse {
                resource: String::from("server"),
                message: err.to_string(),
            })?
    } else {
        serde_json::from_value(value).map_err(|err| JanitorError::Parse {
            resource: String::from("server"),
            message: err.to_string(),
        })?
    };
    let Some(volume_set) = detail.volumes else {
        return Err(JanitorError::Parse {
            resource: String::from("server"),
            message: String::from(
                "the server detail carried no volumes field, so detachment cannot be verified",
            ),
        });
    };
    Ok(partition_volumes(volume_set))
}

/// Splits a server's volume map into its root and non-root volumes.
///
/// The provider's `boot` flag is preferred; index `"0"` is the documented
/// fallback when no entry carries the flag.
fn partition_volumes(volume_set: super::types::VolumeSet) -> ServerVolumes {
    match volume_set {
        super::types::VolumeSet::Map(by_index) => partition_volume_map(by_index),
        super::types::VolumeSet::List(list) => {
            let root = list
                .iter()
                .find(|volume| volume.boot)
                .map(|volume| volume.id.clone());
            let non_root = list
                .into_iter()
                .filter(|volume| Some(&volume.id) != root.as_ref())
                .map(|volume| volume.id)
                .collect();
            ServerVolumes { root, non_root }
        }
    }
}

/// Partitions the API's keyed-by-index volume map.
fn partition_volume_map(
    volumes: std::collections::HashMap<String, super::types::VolumeRef>,
) -> ServerVolumes {
    let mut entries: Vec<(String, super::types::VolumeRef)> = volumes.into_iter().collect();
    entries.sort_by(|left, right| compare_indexes(&left.0, &right.0));
    let root = entries
        .iter()
        .find(|(_, volume)| volume.boot)
        .or_else(|| entries.iter().find(|(index, _)| index == "0"))
        .map(|(_, volume)| volume.id.clone());
    let non_root = entries
        .into_iter()
        .filter(|(_, volume)| Some(&volume.id) != root.as_ref())
        .map(|(_, volume)| volume.id)
        .collect();
    ServerVolumes { root, non_root }
}

/// Orders attachment indexes numerically, with non-numeric keys last.
fn compare_indexes(left_index: &str, right_index: &str) -> std::cmp::Ordering {
    match (left_index.parse::<u64>(), right_index.parse::<u64>()) {
        (Ok(left), Ok(right)) => left.cmp(&right),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => left_index.cmp(right_index),
    }
}
