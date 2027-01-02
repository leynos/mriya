//! Shared fixtures and helpers for the Scaleway lifecycle tests.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use rstest::fixture;

use super::super::{
    InstanceSnapshot,
    ResolvedBoot,
    image_model::{Image, ImageRootVolume},
};
use crate::{
    ScalewayConfig,
    backend::{InstanceHandle, InstanceRequest},
    boot_volume::{BootVolumePlan, BootVolumeRequest, ImageStorage},
    scaleway::{
        BootVolumeMismatchDetails,
        DEFAULT_SSH_PORT,
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{
            boot_plan::{ImageFacts, Resolution, resolve_boot_volume},
            products::{
                ConstraintSizes,
                ConstraintsByType,
                ProductCapabilities,
                ProductServerType,
            },
        },
        types::{Action, InstanceId, InstanceState},
    },
};

/// Pairs a create's image and plan as `create_instance_stopped` expects them.
pub(crate) fn resolved_boot(image_id: &str, plan: &BootVolumePlan) -> ResolvedBoot {
    ResolvedBoot {
        image_id: image_id.to_owned(),
        plan: *plan,
    }
}

/// Asserts the identifying tags and exactly one allocation correlation tag.
///
/// The allocation tag is generated per call, so the payload is asserted by
/// shape rather than by value.
pub(crate) fn assert_tagged(tags: &[serde_json::Value], category: &str) {
    let [identity, kind, allocation] = tags else {
        panic!("expected three tags, got {tags:?}");
    };
    assert_eq!(identity.as_str(), Some("mriya"));
    assert_eq!(kind.as_str(), Some(category));
    assert!(
        allocation
            .as_str()
            .is_some_and(|tag| tag.starts_with("mriya-alloc-")),
        "the allocation tag must be recorded: {tags:?}"
    );
}

/// Builds an in-memory ledger for a test that exercises an ownership-aware
/// call.
///
/// The scope matches the request fixtures' `zone` and `proj`, so the
/// create-time scope guard and the tag reconciliation list against the same
/// provider coordinates the request targets.
pub(crate) fn test_ledger() -> crate::ownership::ResourceLedger {
    crate::ownership::ResourceLedger::in_memory(crate::ownership::AllocationScope::new(
        "zone", "proj",
    ))
}

/// Journal sink whose writes always fail.
#[derive(Debug)]
pub(crate) struct FailingSink;

impl crate::ownership::LedgerSink for FailingSink {
    fn persist(
        &self,
        _snapshot: &crate::ownership::LedgerSnapshot,
    ) -> Result<(), crate::ownership::LedgerPersistError> {
        Err(crate::ownership::LedgerPersistError::new("disk full"))
    }

    fn location(&self) -> Option<crate::ownership::JournalRef> {
        crate::ownership::JournalRef::parse("/state/mriya/runs/journal.json")
    }
}

/// Journal sink whose writes can be switched between failing and succeeding.
#[derive(Debug, Default)]
pub(crate) struct ToggleSink {
    /// Whether the next write should fail.
    failing: AtomicBool,
}

impl ToggleSink {
    /// Creates a sink whose writes succeed.
    pub(crate) fn new() -> Self { Self::default() }

    /// Sets whether writes fail.
    pub(crate) fn set_failing(&self, failing: bool) {
        self.failing.store(failing, Ordering::Relaxed);
    }
}

impl crate::ownership::LedgerSink for ToggleSink {
    fn persist(
        &self,
        _snapshot: &crate::ownership::LedgerSnapshot,
    ) -> Result<(), crate::ownership::LedgerPersistError> {
        if self.failing.load(Ordering::Relaxed) {
            Err(crate::ownership::LedgerPersistError::new("disk full"))
        } else {
            Ok(())
        }
    }
}

pub(crate) fn snapshot(
    id: impl Into<InstanceId>,
    state: impl Into<InstanceState>,
    allowed: impl IntoIterator<Item = impl Into<Action>>,
    public_ip: Option<&str>,
) -> InstanceSnapshot {
    InstanceSnapshot {
        id: id.into(),
        state: state.into(),
        allowed_actions: allowed.into_iter().map(Into::into).collect(),
        public_ip: public_ip.map(str::to_owned),
    }
}

#[derive(Copy, Clone)]
pub(crate) struct ImageSpec {
    pub(crate) id: &'static str,
    pub(crate) arch: &'static str,
    pub(crate) state: &'static str,
    pub(crate) creation_date: &'static str,
}

pub(crate) fn image(spec: ImageSpec) -> Image {
    Image {
        id: spec.id.to_owned(),
        arch: spec.arch.to_owned(),
        state: spec.state.to_owned(),
        creation_date: spec.creation_date.to_owned(),
        root_volume: ImageRootVolume {
            size: 10_000_000_000,
            volume_type: String::from("l_ssd"),
        },
    }
}

#[fixture]
pub(crate) fn dummy_config() -> ScalewayConfig {
    ScalewayConfig {
        access_key: None,
        secret_key: String::from("dummy"),
        default_organization_id: None,
        default_project_id: String::from("proj"),
        default_zone: String::from("zone"),
        default_instance_type: String::from("type"),
        default_image: String::from("img"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
    }
}

#[fixture]
pub(crate) fn base_request() -> InstanceRequest {
    InstanceRequest {
        image_label: "label".to_owned(),
        instance_type: "type".to_owned(),
        zone: "zone".to_owned(),
        project_id: "proj".to_owned(),
        organisation_id: None,
        architecture: "x86_64".to_owned(),
        volume_id: None,
        boot_volume: crate::boot_volume::BootVolumeRequest::default(),
        cloud_init_user_data: None,
    }
}

/// Uses short poll settings and a loopback API base to keep lifecycle tests
/// local.
///
/// The wait budget is seconds rather than milliseconds. A few milliseconds is
/// below the scheduling jitter of a loaded test runtime: a scripted rollback
/// that needs three polls could time out mid-script and surface as an
/// unconsumed HTTP reply. Tests that need an expired budget construct
/// `short_wait_backend` explicitly.
#[fixture]
pub(crate) fn backend_fixture() -> ScalewayBackend {
    ScalewayBackend {
        instance_api_base: String::from("http://127.0.0.1:9/instance/v1"),
        block_api_base: String::from("http://127.0.0.1:9/block/v1"),
        config: dummy_config(),
        test_run_id: None,
        ssh_port: DEFAULT_SSH_PORT,
        poll_interval: Duration::from_millis(1),
        wait_timeout: Duration::from_secs(5),
        absolute_wait_deadline: None,
        http_client: super::super::default_http_client(),
        lifecycle_sink: None,
        run_identity: None,
        control: None,
        enforce_work_deadline: true,
    }
}

/// Bounds reconciliation to exactly one listing.
///
/// The window leaves generous slack for the loopback listing to start, and the
/// polling interval is longer than any window so the capped sleep runs until
/// the window closes. The next iteration then returns unresolved without a
/// second listing; a zero window would start no listing at all.
pub(crate) fn one_listing_reconcile_window(backend: &mut ScalewayBackend) {
    backend.wait_timeout = Duration::from_secs(5);
    backend.poll_interval = Duration::from_secs(3_600);
}

/// A backend whose shutdown wait performs one poll and then exceeds its
/// budget, so the timeout branch is deterministic without wall-clock slack.
#[fixture]
pub(crate) fn short_wait_backend(mut backend_fixture: ScalewayBackend) -> ScalewayBackend {
    backend_fixture.poll_interval = Duration::from_millis(100);
    backend_fixture.wait_timeout = Duration::from_millis(50);
    backend_fixture
}

/// Supplies the stable instance identity shared by lifecycle test cases.
#[fixture]
pub(crate) fn handle() -> InstanceHandle {
    InstanceHandle {
        id: String::from("id"),
        zone: String::from("zone"),
        boot_volume: None,
    }
}

/// Reports whether `error` is a root-volume mismatch of the `Differs` kind.
pub(crate) fn is_differing_mismatch(error: &ScalewayBackendError) -> bool {
    match error {
        ScalewayBackendError::BootVolumeMismatch(mismatch) => {
            matches!(**mismatch, BootVolumeMismatchDetails::Differs { .. })
        }
        _ => false,
    }
}

/// A 20–40 GB local range, for types that offer local storage.
pub(crate) fn local_range() -> ConstraintSizes {
    ConstraintSizes {
        min_size: 20_000_000_000,
        max_size: 40_000_000_000,
    }
}

/// A general 10–100 GB range, applied to every volume on the type.
pub(crate) fn general_range() -> ConstraintSizes {
    ConstraintSizes {
        min_size: 10_000_000_000,
        max_size: 100_000_000_000,
    }
}

/// Builds a catalogue entry with the chosen storage support.
pub(crate) fn product(
    arch: &str,
    general: ConstraintSizes,
    local: Option<ConstraintSizes>,
    block_storage: Option<bool>,
) -> ProductServerType {
    ProductServerType {
        volumes_constraint: general,
        per_volume_constraint: local.map(|sizes| ConstraintsByType { l_ssd: Some(sizes) }),
        arch: arch.to_owned(),
        end_of_service: false,
        capabilities: ProductCapabilities { block_storage },
    }
}

/// A type offering both local and Block Storage, with the standard ranges.
pub(crate) fn dual_product() -> ProductServerType {
    product("x86_64", general_range(), Some(local_range()), Some(true))
}

/// Image facts for an image whose root is `size_bytes` and reports
/// `volume_type`.
pub(crate) fn root_image(
    size_bytes: u64,
    storage: ImageStorage,
    volume_type: &'static str,
) -> ImageFacts<'static> {
    ImageFacts {
        size_bytes,
        storage,
        volume_type,
    }
}

/// A 10 GB local-only image.
pub(crate) fn local_image() -> ImageFacts<'static> {
    root_image(10_000_000_000, ImageStorage::new(true, false), "l_ssd")
}

/// A 10 GB Block-Storage-only image.
pub(crate) fn sbs_image() -> ImageFacts<'static> {
    root_image(
        10_000_000_000,
        ImageStorage::new(false, true),
        "sbs_snapshot",
    )
}

/// A 10 GB image that can back either storage type.
pub(crate) fn dual_image() -> ImageFacts<'static> {
    root_image(10_000_000_000, ImageStorage::new(true, true), "unified")
}

/// Resolves with the common architecture and a named instance type.
pub(crate) fn resolve(
    request: BootVolumeRequest,
    product: &ProductServerType,
    image: ImageFacts<'_>,
) -> Result<BootVolumePlan, ScalewayBackendError> {
    resolve_boot_volume(Resolution {
        instance_type: "DEV1-S",
        request: &request,
        product,
        image,
        requested_architecture: "x86_64",
    })
}
