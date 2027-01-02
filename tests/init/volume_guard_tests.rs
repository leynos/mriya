//! Connected tests for the volume-ID guard.
//!
//! These drive the real loader, the composition-root request builder, and the
//! mocked-backend orchestrator together, so the environment provenance and the
//! malformed file source are exercised end to end.

use mriya::{InitOrchestrator, sync::Syncer};
use tokio::runtime::Runtime;

use super::{bdd_steps::StepError, test_helpers::ledger_for};

/// Loads a real configuration from an injected file and environment, then
/// builds the init request the composition root would use.
fn loaded_request_with_environment(
    key: &str,
    value: &str,
) -> Result<mriya::InitRequest, StepError> {
    use std::sync::Arc;

    use mriya::{InitConfig, ScalewayConfig, request_from_loaded_config};
    use ortho_config::{MapEnv, OrthoConfig as _};

    let tmp = tempfile::TempDir::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let root = camino::Utf8Path::from_path(tmp.path())
        .ok_or_else(|| StepError::Assertion(String::from("temp path should be UTF-8")))?;
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(root, cap_std::ambient_authority())
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    dir.write(
        "mriya.toml",
        concat!(
            "secret_key = \"secret\"\n",
            "default_project_id = \"project\"\n",
            "default_volume_id = \"file-volume\"\n"
        ),
    )
    .map_err(|err| StepError::Assertion(err.to_string()))?;
    let file = root.join("mriya.toml");
    let env = MapEnv::new()
        .with_current_dir(root)
        .with_var("MRIYA_CONFIG_PATH", file.as_str())
        .with_var(key, value);
    let shared = Arc::new(env);
    let scaleway =
        ScalewayConfig::load_from_iter_with_sources(["mriya"], shared.clone(), shared.clone())
            .map_err(|err| StepError::Assertion(err.to_string()))?;

    request_from_loaded_config(
        mriya::InitRequestInputs {
            scaleway: &scaleway,
            init_config: &InitConfig { volume_size_gb: 20 },
            project_name: "project",
            overwrite_existing_volume_id: true,
        },
        shared.as_ref(),
    )
    .map_err(|err| StepError::Assertion(err.to_string()))
}

/// The init configuration every connected case uses.
const INIT_CONFIG: mriya::InitConfig = mriya::InitConfig { volume_size_gb: 20 };

/// Builds the loaded-configuration inputs a request constructor takes.
fn request_inputs(
    scaleway: &mriya::ScalewayConfig,
    overwrite_existing_volume_id: bool,
) -> mriya::InitRequestInputs<'_> {
    mriya::InitRequestInputs {
        scaleway,
        init_config: &INIT_CONFIG,
        project_name: "project",
        overwrite_existing_volume_id,
    }
}

/// The refusal a connected case must observe.
#[derive(Clone, Copy, Debug)]
enum ExpectedRefusal {
    /// A non-blank environment value with this trimmed ID.
    Environment(&'static str),
    /// A present blank value under the canonical variable name.
    Blank,
}

/// The whole composition root over a real load: configuration comes from an
/// injected file and environment, the scan source supplies the volume-ID
/// provenance, and the mocked backend must record no volume creation. Covers
/// a case-variant key and a present but blank value.
#[rstest::rstest]
#[case::case_variant(
    "scw_default_volume_id",
    "old-id",
    ExpectedRefusal::Environment("old-id")
)]
#[case::blank("SCW_DEFAULT_VOLUME_ID", "   ", ExpectedRefusal::Blank)]
fn init_refuses_an_environment_volume_id(
    #[case] key: &str,
    #[case] value: &str,
    #[case] expected: ExpectedRefusal,
) -> Result<(), StepError> {
    use mriya::InitError;

    use super::{
        memory_config_store::MemoryConfigStore,
        test_doubles::ScriptedVolumeBackend,
        test_helpers::InitTestError,
    };
    use crate::sync_config::sync_config;

    let request = loaded_request_with_environment(key, value)?;
    let backend = ScriptedVolumeBackend::new();
    let runner = mriya::test_support::ScriptedRunner::new();
    let syncer = Syncer::new(sync_config(), runner).map_err(InitTestError::from)?;
    let store = MemoryConfigStore::with_existing("file-volume");
    let orchestrator = InitOrchestrator::new(backend.clone(), syncer, store);
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;

    let result = runtime.block_on(async {
        orchestrator
            .execute(
                &request,
                &ledger_for(&request),
                &mriya::Cancellation::never(),
            )
            .await
    });

    let refused = match (expected, &result) {
        (
            ExpectedRefusal::Environment(id),
            Err(InitError::EnvironmentVolumeIdSource {
                value: supplied, ..
            }),
        ) => supplied == id,
        (ExpectedRefusal::Blank, Err(InitError::BlankVolumeIdSource { variable })) => {
            *variable == "SCW_DEFAULT_VOLUME_ID"
        }
        _ => false,
    };
    if !refused {
        return Err(StepError::Assertion(format!(
            "expected {expected:?} refusal, got {result:?}"
        )));
    }
    assert_no_volume_created(&backend)
}

/// Fails the test when the backend recorded any volume creation, proving the
/// guard refused before allocating.
fn assert_no_volume_created(
    backend: &super::test_doubles::ScriptedVolumeBackend,
) -> Result<(), StepError> {
    let calls = backend.create_volume_calls();
    if calls != 0 {
        return Err(StepError::Assertion(format!(
            "the guard must refuse before creating a volume, calls={calls}"
        )));
    }
    Ok(())
}

/// Builds an orchestrator over the scripted backend and a store holding
/// `existing`, or an empty store when it is `None`.
fn orchestrator_with_store(
    existing: Option<&str>,
) -> Result<
    (
        InitOrchestrator<
            super::test_doubles::ScriptedVolumeBackend,
            mriya::test_support::ScriptedRunner,
            super::memory_config_store::MemoryConfigStore,
        >,
        super::test_doubles::ScriptedVolumeBackend,
    ),
    StepError,
> {
    use super::{
        memory_config_store::MemoryConfigStore,
        test_doubles::ScriptedVolumeBackend,
        test_helpers::InitTestError,
    };
    use crate::sync_config::sync_config;

    let backend = ScriptedVolumeBackend::new();
    let runner = mriya::test_support::ScriptedRunner::new();
    let syncer = Syncer::new(sync_config(), runner).map_err(InitTestError::from)?;
    let store = existing.map_or_else(MemoryConfigStore::new, MemoryConfigStore::with_existing);
    Ok((
        InitOrchestrator::new(backend.clone(), syncer, store),
        backend,
    ))
}

/// Executes `request` over a fresh scripted backend and the store holding
/// `existing`, returning the orchestrator result and the backend for
/// call-count assertions.
fn execute_with_store(
    request: &mriya::InitRequest,
    existing: Option<&str>,
) -> Result<
    (
        Result<
            mriya::InitOutcome,
            mriya::InitError<super::test_doubles::ScriptedVolumeBackendError>,
        >,
        super::test_doubles::ScriptedVolumeBackend,
    ),
    StepError,
> {
    let (orchestrator, backend) = orchestrator_with_store(existing)?;
    let runtime = Runtime::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let result = runtime.block_on(async {
        orchestrator
            .execute(request, &ledger_for(request), &mriya::Cancellation::never())
            .await
    });
    Ok((result, backend))
}

/// A valid Scaleway configuration that carries `volume_id`, if any.
fn scaleway_with_volume_id(volume_id: Option<&str>) -> mriya::ScalewayConfig {
    mriya::ScalewayConfig {
        access_key: None,
        secret_key: String::from("secret"),
        default_organization_id: None,
        default_project_id: String::from("project"),
        default_zone: String::from("fr-par-1"),
        default_instance_type: String::from(crate::test_constants::DEFAULT_INSTANCE_TYPE),
        default_image: String::from("ubuntu"),
        default_architecture: String::from("x86_64"),
        boot_volume_type: None,
        boot_volume_size_gb: None,
        default_volume_id: volume_id.map(str::to_owned),
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
        max_lifetime_minutes: 120,
    }
}

/// The public constructor records a file source; without `--force` the
/// orchestrator refuses it even when the store holds no ID yet, as happens
/// when the value is inherited through `extends`.
#[test]
fn file_source_refuses_without_force_when_the_store_is_empty() -> Result<(), StepError> {
    use mriya::{InitRequest, VolumeIdSource};

    let scaleway = scaleway_with_volume_id(Some("inherited-volume"));
    let request = InitRequest::from_config_with_source(
        request_inputs(&scaleway, false),
        VolumeIdSource::None,
    )
    .map_err(|err| StepError::Assertion(err.to_string()))?;
    if request.volume_id_source() != &VolumeIdSource::File {
        return Err(StepError::Assertion(String::from(
            "a configured ID should produce a File source",
        )));
    }
    let (result, backend) = execute_with_store(&request, None)?;

    if !matches!(
        result,
        Err(mriya::InitError::FileVolumeAlreadyConfigured { .. })
    ) {
        return Err(StepError::Assertion(format!(
            "expected a file-backed refusal, got {result:?}"
        )));
    }
    assert_no_volume_created(&backend)
}

/// The public constructor with an explicit environment source refuses it even
/// with `--force`, with no store entry to compare against.
#[test]
fn environment_source_refuses_with_force_through_the_public_constructor() -> Result<(), StepError> {
    use mriya::{InitRequest, VolumeIdSource};

    let scaleway = scaleway_with_volume_id(None);
    let configured =
        InitRequest::from_config_with_source(request_inputs(&scaleway, true), VolumeIdSource::None)
            .map_err(|err| StepError::Assertion(err.to_string()))?;
    let request = InitRequest::new(
        configured.volume.clone(),
        configured.instance_request.clone(),
        true,
        VolumeIdSource::Environment {
            variable: mriya::VOLUME_ID_ENV_VAR,
            value: String::from("env-volume"),
        },
    );
    let (result, backend) = execute_with_store(&request, None)?;

    if !matches!(
        result,
        Err(mriya::InitError::EnvironmentVolumeIdSource { .. })
    ) {
        return Err(StepError::Assertion(format!(
            "expected the environment guard, got {result:?}"
        )));
    }
    assert_no_volume_created(&backend)
}

/// The public constructor accepts a file source with no recorded ID, so the
/// orchestrator must refuse that malformed request before creating a volume,
/// whatever the store holds. `--force` is set because it would otherwise let a
/// well-formed file source through, and the stored-ID case must still report
/// the malformed source rather than the overwrite refusal.
#[rstest::rstest]
#[case::empty_store(None)]
#[case::stored_id(Some("stored-volume"))]
fn file_source_without_a_configured_id_is_refused_before_creating_anything(
    #[case] stored: Option<&str>,
) -> Result<(), StepError> {
    use mriya::{InitError, InitRequest, VolumeIdSource};

    let scaleway = scaleway_with_volume_id(None);
    let parts =
        InitRequest::from_config_with_source(request_inputs(&scaleway, true), VolumeIdSource::None)
            .map_err(|err| StepError::Assertion(err.to_string()))?;
    let request = InitRequest::new(
        parts.volume,
        parts.instance_request,
        true,
        VolumeIdSource::File,
    );
    let (result, backend) = execute_with_store(&request, stored)?;

    if !matches!(result, Err(InitError::FileVolumeIdSourceWithoutId)) {
        return Err(StepError::Assertion(format!(
            "expected the malformed-source refusal with stored={stored:?}, got {result:?}"
        )));
    }
    assert_no_volume_created(&backend)
}

/// An inherited file ID is refused without `--force` when the selected child
/// file holds no ID and the environment supplies none. The composition path
/// must preserve the file provenance the constructor derives.
#[test]
fn inherited_file_id_is_refused_through_the_composition_path() -> Result<(), StepError> {
    use std::sync::Arc;

    use mriya::{
        InitConfig,
        InitError,
        ScalewayConfig,
        VolumeIdSource,
        request_from_loaded_config,
    };
    use ortho_config::{MapEnv, OrthoConfig as _};

    let tmp = tempfile::TempDir::new().map_err(|err| StepError::Assertion(err.to_string()))?;
    let root = camino::Utf8Path::from_path(tmp.path())
        .ok_or_else(|| StepError::Assertion(String::from("temp path should be UTF-8")))?;
    let child = root.join("mriya.toml");
    let dir = cap_std::fs_utf8::Dir::open_ambient_dir(root, cap_std::ambient_authority())
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    dir.write(
        "parent.toml",
        concat!(
            "secret_key = \"secret\"\n",
            "default_project_id = \"project\"\n",
            "default_volume_id = \"inherited-volume\"\n"
        ),
    )
    .map_err(|err| StepError::Assertion(err.to_string()))?;
    dir.write("mriya.toml", "extends = \"parent.toml\"\n")
        .map_err(|err| StepError::Assertion(err.to_string()))?;
    let env = MapEnv::new()
        .with_current_dir(root)
        .with_var("MRIYA_CONFIG_PATH", child.as_str());
    let shared = Arc::new(env);
    let scaleway =
        ScalewayConfig::load_from_iter_with_sources(["mriya"], shared.clone(), shared.clone())
            .map_err(|err| StepError::Assertion(err.to_string()))?;
    let request = request_from_loaded_config(
        mriya::InitRequestInputs {
            scaleway: &scaleway,
            init_config: &InitConfig { volume_size_gb: 20 },
            project_name: "project",
            overwrite_existing_volume_id: false,
        },
        shared.as_ref(),
    )
    .map_err(|err| StepError::Assertion(err.to_string()))?;
    if request.volume_id_source() != &VolumeIdSource::File {
        return Err(StepError::Assertion(format!(
            "inherited ID should keep a File source, got {:?}",
            request.volume_id_source()
        )));
    }
    let (result, backend) = execute_with_store(&request, None)?;

    if !matches!(result, Err(InitError::FileVolumeAlreadyConfigured { .. })) {
        return Err(StepError::Assertion(format!(
            "expected a file-backed refusal, got {result:?}"
        )));
    }
    assert_no_volume_created(&backend)
}
