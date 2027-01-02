//! The whole `recover` command driven through its injected seams.
//!
//! Each case supplies an environment, a configuration loader and a writer, so
//! no test reads the process environment or contacts a provider.

use mriya::{
    AllocationTag,
    Cancellation,
    JournalStore,
    presentation::recovery::render_recovery_event,
};
use tempfile::TempDir;

use super::{
    super::{RecoverError, RecoverInputs, recover_command},
    write_empty_journal,
};
use crate::cli::{UnaccountedAddressResolution, UnprovenRootResolution};

/// Renders a typed report as the binary presentation boundary does.
fn render_report(report: &mriya::recovery::RecoveryReport) -> String {
    report
        .events
        .iter()
        .map(render_recovery_event)
        .collect::<String>()
}

/// Loader that yields the injected configuration, as the binary's loader
/// yields the merged one.
///
/// The `Result` is required: this function is used as the [`ConfigLoader`]
/// function pointer, whose signature is fallible even though this fixture
/// always succeeds.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the fallible signature is the ConfigLoader function-pointer type this test supplies"
)]
fn load_injected() -> Result<mriya::ScalewayConfig, mriya::config::ConfigError> {
    Ok(injected_config())
}

/// Builds a valid configuration without reading the process environment.
fn injected_config() -> mriya::ScalewayConfig {
    mriya::ScalewayConfig {
        access_key: None,
        secret_key: String::from("test-secret"),
        default_organization_id: None,
        default_project_id: String::from("test-project"),
        default_zone: String::from("fr-par-1"),
        default_instance_type: String::from("DEV1-S"),
        default_image: String::from("Ubuntu 24.04 Noble Numbat"),
        default_architecture: String::from("x86_64"),
        default_volume_id: None,
        boot_volume_type: None,
        boot_volume_size_gb: None,
        cloud_init_user_data: None,
        cloud_init_user_data_file: None,
        max_lifetime_minutes: 120,
    }
}

/// An environment whose state directory is the temporary `base`.
fn state_environment(base: &camino::Utf8Path) -> mockable::MockEnv {
    let for_raw = base.to_string();
    let for_string = for_raw.clone();
    let mut env = mockable::MockEnv::new();
    env.expect_raw().returning(move |key| {
        if key == mriya::recovery::STATE_DIR_ENV {
            Ok(for_raw.clone())
        } else {
            Err(std::env::VarError::NotPresent)
        }
    });
    env.expect_string().returning(move |key| {
        if key == mriya::recovery::STATE_DIR_ENV {
            Some(for_string.clone())
        } else {
            None
        }
    });
    env
}

/// An empty state directory resolves to a clean run: the command writes what
/// it found to the injected writer and exits 0, without building a backend.
#[tokio::test]
async fn the_command_reports_no_journals_through_the_injected_writer() -> Result<(), String> {
    let temp = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let base = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| format!("the temporary path must be UTF-8: {path:?}"))?;
    let env = state_environment(&base);

    let report = recover_command(RecoverInputs {
        env: &env,
        load_config: load_injected,
        cancellation: &Cancellation::never(),
        force: false,
        root_resolutions: &[],
        address_resolutions: &[],
    })
    .await
    .map_err(|failure| match failure {
        RecoverError::Cli(error) => error.to_string(),
        RecoverError::Conflict(conflict) => format!("{conflict:?}"),
    })?;

    let status = crate::cli_state::recover_exit_code(&report.outcomes);
    if status != 0 {
        return Err(format!("a clean state directory must exit 0, got {status}"));
    }
    let rendered = render_report(&report);
    if !rendered.contains("no recovery journals found in") {
        return Err(format!(
            "the command must report the empty store: {rendered}"
        ));
    }
    Ok(())
}

/// A journal present in the injected state directory is kept without force,
/// so the command exits 1 without contacting the provider.
///
/// This runs the whole workflow through its seams: the injected environment
/// resolves the journal, the injected configuration builds the backend, and
/// the injected writer receives the report.
#[tokio::test]
async fn the_command_keeps_an_ownerless_journal_and_exits_one() -> Result<(), String> {
    let temp = TempDir::new().map_err(|error| format!("tempdir: {error}"))?;
    let base = camino::Utf8PathBuf::from_path_buf(temp.path().to_path_buf())
        .map_err(|path| format!("the temporary path must be UTF-8: {path:?}"))?;
    let store = JournalStore::at_root(base.join("mriya").join("runs"));
    let path = write_empty_journal(&store)?;
    let env = state_environment(&base);

    let report = recover_command(RecoverInputs {
        env: &env,
        load_config: load_injected,
        cancellation: &Cancellation::never(),
        force: false,
        root_resolutions: &[],
        address_resolutions: &[],
    })
    .await
    .map_err(|error| format!("{error:?}"))?;

    let status = crate::cli_state::recover_exit_code(&report.outcomes);
    if status != 1 {
        return Err(format!("a kept journal must exit 1, got {status}"));
    }
    let rendered = render_report(&report);
    if !rendered.contains("journal kept at") {
        return Err(format!("the kept journal must be named: {rendered}"));
    }
    if !path.exists() {
        return Err(String::from("the kept journal must remain on disk"));
    }
    Ok(())
}

/// An environment with no state directory is a configuration failure rather
/// than a silent clean run.
#[tokio::test]
async fn an_unresolvable_state_directory_is_a_configuration_failure() -> Result<(), String> {
    let mut env = mockable::MockEnv::new();
    env.expect_raw()
        .returning(|_| Err(std::env::VarError::NotPresent));
    env.expect_string().returning(|_| None);
    let Err(error) = recover_command(RecoverInputs {
        env: &env,
        load_config: load_injected,
        cancellation: &Cancellation::never(),
        force: false,
        root_resolutions: &[],
        address_resolutions: &[],
    })
    .await
    else {
        return Err(String::from(
            "a missing state directory must fail the command",
        ));
    };

    if !matches!(error, RecoverError::Cli(crate::CliError::Config(_))) {
        return Err(format!(
            "the failure must be a configuration error: {error:?}"
        ));
    }
    Ok(())
}

/// Settlement re-reads the configuration through the loader on every read, so
/// a cache recorded after the command started is seen.
///
/// A reader that captured the first value would return `None` here, and the
/// retained volume would keep the journal. The counter proves the loader ran
/// more than once rather than being consulted once at start.
#[test]
fn the_volume_reader_consults_the_loader_on_each_read() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::cli_state::recovery::{EffectiveVolumeId as _, LiveVolumeId};

    static READS: AtomicUsize = AtomicUsize::new(0);
    // The fallible signature is the ConfigLoader type the reader stores.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the fallible signature is the ConfigLoader type the reader stores"
    )]
    fn counting_loader() -> Result<mriya::ScalewayConfig, mriya::config::ConfigError> {
        let mut config = injected_config();
        if READS.fetch_add(1, Ordering::SeqCst) > 0 {
            config.default_volume_id = Some(String::from("vol-cache"));
        }
        Ok(config)
    }

    READS.store(0, Ordering::SeqCst);
    let reader = LiveVolumeId::with_loader(counting_loader);

    let first = reader.effective_volume_id().expect("the loader succeeds");
    let second = reader.effective_volume_id().expect("the loader succeeds");

    assert_eq!(first, None, "the first read sees no configured cache");
    assert_eq!(
        second.as_deref(),
        Some("vol-cache"),
        "a later read must see the value recorded since"
    );
    assert_eq!(
        READS.load(Ordering::SeqCst),
        2,
        "the loader must be invoked for each read"
    );
}

/// Two resolutions for one tag are contradictory and rejected before the
/// environment or journal store is consulted.
#[tokio::test]
async fn duplicate_unproven_root_resolutions_are_rejected() -> Result<(), String> {
    let tag = AllocationTag::parse("mriya-alloc-one").expect("the fixture tag parses");
    let resolutions = vec![
        (tag.clone(), UnprovenRootResolution::Removed),
        (
            tag,
            UnprovenRootResolution::RootId(String::from("vol-root")),
        ),
    ];
    // No expectations are installed: any environment read would panic.
    let env = mockable::MockEnv::new();

    let Err(error) = recover_command(RecoverInputs {
        env: &env,
        load_config: load_injected,
        cancellation: &Cancellation::never(),
        force: false,
        root_resolutions: &resolutions,
        address_resolutions: &[],
    })
    .await
    else {
        return Err(String::from(
            "conflicting resolutions must fail the command",
        ));
    };

    match error {
        RecoverError::Conflict(mriya::recovery::OverrideConflict::DuplicateUnprovenRoot {
            tag: conflict_tag,
        }) => {
            if conflict_tag.is_empty() {
                return Err(String::from("the conflict must name the tag"));
            }
        }
        other => {
            return Err(format!(
                "the failure must be a duplicate unproven-root conflict: {other:?}"
            ));
        }
    }
    Ok(())
}

/// A removal and an identifier for one tag are contradictory and rejected
/// before the environment or journal store is consulted.
#[tokio::test]
async fn conflicting_unaccounted_address_resolutions_are_rejected() -> Result<(), String> {
    let tag = AllocationTag::parse("mriya-alloc-one").expect("the fixture tag parses");
    let resolutions = vec![
        (tag.clone(), UnaccountedAddressResolution::Removed),
        (
            tag,
            UnaccountedAddressResolution::AddressId(String::from("ip-orphan")),
        ),
    ];
    // No expectations are installed: any environment read would panic.
    let env = mockable::MockEnv::new();

    let Err(error) = recover_command(RecoverInputs {
        env: &env,
        load_config: load_injected,
        cancellation: &Cancellation::never(),
        force: false,
        root_resolutions: &[],
        address_resolutions: &resolutions,
    })
    .await
    else {
        return Err(String::from(
            "conflicting resolutions must fail the command",
        ));
    };

    match error {
        RecoverError::Conflict(
            mriya::recovery::OverrideConflict::DuplicateUnaccountedAddress { tag: conflict_tag },
        ) => {
            if conflict_tag.is_empty() {
                return Err(String::from("the conflict must name the tag"));
            }
        }
        other => {
            return Err(format!(
                "the failure must be a duplicate unaccounted-address conflict: {other:?}"
            ));
        }
    }
    Ok(())
}
