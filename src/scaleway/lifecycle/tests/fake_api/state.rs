//! State and failure knobs held by the fake provider.

use std::collections::BTreeMap;

/// Scripted provider failures.
///
/// Each switch injects one independent fault, so they do not form a state
/// machine that a single enum could express.
#[expect(
    clippy::struct_excessive_bools,
    reason = "each switch injects one independent provider fault"
)]
#[derive(Clone, Debug, Default)]
pub(crate) struct Knobs {
    /// Accept a create, apply it, then close without a response.
    pub(crate) drop_create_response: bool,
    /// Delay before closing a dropped create response, so a test can stop the
    /// run while the create is ambiguous.
    pub(crate) delay_drop_response: Option<std::time::Duration>,
    /// Answer every server delete with 403.
    pub(crate) deny_server_delete: bool,
    /// Answer the volume attachment PATCH with 403.
    pub(crate) deny_volume_attach: bool,
    /// Answer a volume PATCH with a 400 client rejection, which the create path
    /// treats as a rejected attachment rather than an uncertain outcome.
    pub(crate) reject_volume_attach: bool,
    /// Answer the cloud-init user-data upload with 400.
    pub(crate) deny_user_data: bool,
    /// Create the root volume with a capacity that differs from the request.
    pub(crate) wrong_root_size: bool,
    /// Answer a volume PATCH with 503 and retain it as pending so a test can
    /// commit it after later reads.
    pub(crate) defer_volume_attach: bool,
    /// Answer the power-on action with 400.
    pub(crate) fail_power_on: bool,
    /// Reject deleting a server that is not stopped, as the provider does.
    pub(crate) delete_requires_stopped: bool,
    /// Create servers without a root volume.
    pub(crate) omit_root_volume: bool,
    /// Allocate the root volume but omit it from the create response.
    pub(crate) omit_root_from_response: bool,
    /// Create the root volume through the Block Storage API (`sbs_volume`)
    /// instead of the Instances API (`b_ssd`).
    pub(crate) sbs_root_volume: bool,
    /// Keep attached Block Storage volumes when their server is deleted.
    ///
    /// Models an SBS root surviving a server delete, so a failed create that
    /// deletes the server without recording the root leaks the volume.
    pub(crate) block_volume_survives_server_delete: bool,
    /// Keep a server's dynamic public IPs when the server is deleted.
    ///
    /// Models an address that outlives its server, so cleanup must release the
    /// owned allocation explicitly instead of relying on the server delete.
    pub(crate) dynamic_ip_survives_server_delete: bool,
    /// Items per list page; zero returns everything on one page.
    pub(crate) page_size: usize,
    /// Return a server whose identifier differs from the stored server.
    pub(crate) wrong_list_id: bool,
    /// Answer the Block Storage volume GET with 404 while listings still
    /// include the stored volume.
    pub(crate) hide_block_get: bool,
    /// Answer the Block Storage volume GET with 500 while listings still
    /// include the stored volume.
    pub(crate) fail_get_block_volume: bool,
    /// Answer a Block Storage tag PATCH with 503.
    pub(crate) fail_patch_block_volume: bool,
    /// Answer the server GET with 404 while listings still include it.
    pub(crate) hide_server_get: bool,
    /// Answer the server GET with 500.
    pub(crate) fail_get_server: bool,
    /// Answer the Instances API volume GET with 404 while listings still
    /// include it.
    pub(crate) hide_get_instance_volume: bool,
    /// Answer the Instances API volume GET with 500.
    pub(crate) fail_get_instance_volume: bool,
    /// Answer an Instances API volume tag PATCH with 503.
    pub(crate) fail_patch_instance_volume: bool,
    /// Answer the public IP GET with 404 while listings still include it.
    pub(crate) hide_get_ip: bool,
    /// Answer the public IP GET with 500.
    pub(crate) fail_get_ip: bool,
    /// Answer a public IP tag PATCH with 503.
    pub(crate) fail_patch_ip: bool,
    /// Answer an Instances API volume delete with 403.
    pub(crate) deny_instance_volume_delete: bool,
    /// Answer a Block Storage volume delete with 403.
    pub(crate) deny_block_volume_delete: bool,
    /// Answer a root-volume tag PATCH with 503.
    pub(crate) fail_root_tag: bool,
    /// Answer a root-volume tag PATCH with 404 while the volume remains.
    pub(crate) not_found_root_tag: bool,
    /// Answer a public IP delete with 403.
    pub(crate) deny_ip_delete: bool,
}

/// One server held by the fake.
#[derive(Clone, Debug)]
pub(crate) struct FakeServer {
    /// Provider identifier.
    pub(crate) id: String,
    /// Zone the server belongs to.
    pub(crate) zone: String,
    /// Project that owns the server.
    pub(crate) project: String,
    /// Current state.
    pub(crate) state: String,
    /// Provider tags.
    pub(crate) tags: Vec<String>,
    /// Attached volumes keyed by index.
    pub(crate) volumes: BTreeMap<String, FakeVolume>,
    /// Attached public IPs.
    pub(crate) ips: Vec<FakeIp>,
}

/// One Instances API volume held by the fake.
#[derive(Clone, Debug)]
pub(crate) struct FakeVolume {
    /// Provider identifier.
    pub(crate) id: String,
    /// Zone the volume belongs to.
    pub(crate) zone: String,
    /// Provider volume type.
    pub(crate) volume_type: String,
    /// Capacity the provider reports, in bytes.
    pub(crate) size: u64,
    /// Server the volume is attached to.
    pub(crate) attached_to: Option<String>,
    /// Provider tags.
    pub(crate) tags: Vec<String>,
    /// Project that owns the volume, when reported.
    pub(crate) project: String,
}

/// A volume PATCH that failed ambiguously and may still commit.
#[derive(Clone, Debug)]
pub(crate) struct PendingAttachment {
    /// Server the PATCH targeted.
    pub(crate) server_id: String,
    /// Replacement volume map the PATCH requested.
    pub(crate) volumes: BTreeMap<String, FakeVolume>,
}

/// One public IP held by the fake.
#[derive(Clone, Debug)]
pub(crate) struct FakeIp {
    /// Provider identifier.
    pub(crate) id: String,
    /// Dotted address.
    pub(crate) address: String,
    /// Whether the address is dynamic.
    pub(crate) dynamic: bool,
    /// Provider tags.
    pub(crate) tags: Vec<String>,
    /// Project that owns the address, when reported.
    pub(crate) project: String,
    /// Zone that holds the address, when reported.
    pub(crate) zone: String,
}

/// One tag update PATCH observed by the fake.
#[derive(Clone, Debug)]
pub(crate) struct TagUpdate {
    /// HTTP method of the update.
    pub(crate) method: String,
    /// Request path of the update.
    pub(crate) path: String,
    /// Replacement tags sent in the request body.
    pub(crate) tags: Vec<String>,
}

/// One request body observed by the fake, with its method and path.
#[derive(Clone, Debug)]
pub(crate) struct RecordedRequest {
    /// HTTP method.
    pub(crate) method: String,
    /// Request path.
    pub(crate) path: String,
    /// JSON request body, or null when absent.
    pub(crate) body: serde_json::Value,
}

/// Entire fake provider state.
#[derive(Clone, Debug, Default)]
pub(crate) struct FakeState {
    /// Servers by identifier.
    pub(crate) servers: BTreeMap<String, FakeServer>,
    /// Instances API volumes by identifier.
    pub(crate) instance_volumes: BTreeMap<String, FakeVolume>,
    /// Block Storage volumes by identifier.
    pub(crate) block_volumes: BTreeMap<String, FakeVolume>,
    /// Public IPs by identifier.
    pub(crate) ips: BTreeMap<String, FakeIp>,
    /// A volume PATCH that was answered ambiguously and may still commit.
    pub(crate) pending_attachment: Option<PendingAttachment>,
    /// Request lines observed, as `METHOD /path`.
    pub(crate) requests: Vec<String>,
    /// Tag replacement payloads observed in PATCH requests.
    pub(crate) tag_updates: Vec<TagUpdate>,
    /// Request bodies observed in call order.
    pub(crate) recorded_bodies: Vec<RecordedRequest>,
    /// Identifier counter.
    pub(crate) next_id: u32,
    /// Scripted failures.
    pub(crate) knobs: Knobs,
}

impl FakeState {
    /// Returns the next identifier with `prefix`.
    pub(crate) fn next_id(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        format!("{prefix}-{}", self.next_id)
    }

    /// Records `method` and `path` for later assertions.
    pub(crate) fn record(&mut self, method: &str, path: &str) {
        self.requests.push(format!("{method} {path}"));
    }
}

/// Returns the items for one page.
pub(crate) fn page_items<T>(items: &[T], page: usize, page_size: usize) -> Vec<&T> {
    if page_size == 0 {
        return if page == 1 {
            items.iter().collect()
        } else {
            Vec::new()
        };
    }
    let start = (page.saturating_sub(1)).saturating_mul(page_size);
    items.iter().skip(start).take(page_size).collect()
}
