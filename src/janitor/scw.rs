//! Scaleway CLI invocation, JSON list parsing, and resource deletion for the
//! janitor.

use std::ffi::OsString;

use serde_json::Value;

use super::{Janitor, JanitorError, ResourceType, ScwServer, ScwVolume};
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
    ///
    /// A truncated capture is rejected before parsing: JSON cut off at the
    /// capture limit would otherwise surface as a misleading parse error.
    fn run_scw_json(&self, args: &[&str], resource: ResourceType) -> Result<String, JanitorError> {
        let output = self.run_scw(args, resource)?;
        if output.stdout_truncated {
            return Err(JanitorError::CommandFailure {
                program: self.config.scw_bin.clone(),
                status: output.code,
                status_text: String::from("truncated"),
                stderr: format!(
                    "{}: stdout exceeded the capture limit and was truncated before JSON parsing",
                    resource.as_str()
                ),
            });
        }
        Ok(output.stdout)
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
        let zone_arg = format!("zone={}", server.zone);
        let args = [
            "instance",
            "server",
            "delete",
            server.id.as_str(),
            zone_arg.as_str(),
            "with-ip=true",
            "with-volumes=none",
            "force-shutdown=true",
            "--wait",
        ];
        self.run_scw(&args, ResourceType::Servers)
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
        self.delete_volume_in(["block", "volume"], volume)
    }

    /// Lists the Instances API volumes the janitor may delete.
    ///
    /// An `l_ssd` root volume is not returned by the Block Storage API, so the
    /// janitor inventories both families before deciding where each recorded
    /// root lives.
    pub(super) fn list_instance_volumes(&self) -> Result<Vec<ScwVolume>, JanitorError> {
        self.list_scw_resources(&["instance", "volume"], ResourceType::Volumes)
    }

    /// Deletes an Instances API `volume` in the zone it reports.
    pub(super) fn delete_instance_volume(
        &self,
        volume: &ScwVolume,
    ) -> Result<CommandOutput, JanitorError> {
        self.delete_volume_in(["instance", "volume"], volume)
    }

    /// Deletes `volume` through `family` in the zone the volume reports.
    ///
    /// Both volume families share the same delete shape; only the API family
    /// and the sub-resource differ.
    fn delete_volume_in(
        &self,
        family: [&str; 2],
        volume: &ScwVolume,
    ) -> Result<CommandOutput, JanitorError> {
        let zone_arg = format!("zone={}", volume.zone);
        let args = [
            family[0],
            family[1],
            "delete",
            volume.id.as_str(),
            zone_arg.as_str(),
        ];
        self.run_scw(&args, ResourceType::Volumes)
    }
}
