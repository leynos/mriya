//! Unit tests for the environment-to-domain volume-ID translation and the
//! `init` configuration overlay.

use std::ffi::OsStr;

use ortho_config::MapEnv;

use super::*;

/// A scanning environment map with `vars` set.
fn volume_env(vars: &[(&str, &OsStr)]) -> MapEnv {
    vars.iter().fold(MapEnv::new(), |env, (key, value)| {
        env.with_var(*key, *value)
    })
}

#[test]
fn environment_volume_id_is_absent_when_unset() {
    let env = volume_env(&[]);

    let source = environment_volume_id(&env).expect("an unset variable should be accepted");

    assert_eq!(source, VolumeIdSource::None);
}

#[test]
fn environment_volume_id_is_trimmed_when_set() {
    let env = volume_env(&[(VOLUME_ID_ENV_VAR, OsStr::new("  volume-123 "))]);

    let source = environment_volume_id(&env).expect("a set variable should be accepted");

    assert_eq!(
        source,
        VolumeIdSource::Environment {
            variable: VOLUME_ID_ENV_VAR,
            value: String::from("volume-123"),
        }
    );
}

/// The loader matches environment keys case-insensitively, so the adapter
/// must too.
#[test]
fn environment_volume_id_matches_a_case_variant_key() {
    let env = volume_env(&[("scw_default_volume_id", OsStr::new("old-id"))]);

    let source = environment_volume_id(&env).expect("a case variant should be accepted");

    assert_eq!(
        source,
        VolumeIdSource::Environment {
            variable: VOLUME_ID_ENV_VAR,
            value: String::from("old-id"),
        }
    );
}

#[test]
fn environment_volume_id_records_a_blank_value() {
    let env = volume_env(&[(VOLUME_ID_ENV_VAR, OsStr::new("   "))]);

    let source = environment_volume_id(&env).expect("a blank value is recorded");

    assert_eq!(
        source,
        VolumeIdSource::Environment {
            variable: VOLUME_ID_ENV_VAR,
            value: String::new(),
        }
    );
}

#[cfg(unix)]
#[test]
fn environment_volume_id_rejects_a_non_utf8_value() {
    use std::os::unix::ffi::OsStrExt as _;

    let env = volume_env(&[(VOLUME_ID_ENV_VAR, OsStr::from_bytes(&[0xff]))]);

    let err = environment_volume_id(&env).expect_err("a non-UTF-8 value must be rejected");

    assert!(
        matches!(err, InitCompositionError::NonUtf8VolumeId { variable } if variable == VOLUME_ID_ENV_VAR),
        "unexpected error: {err}"
    );
}

proptest::proptest! {
    /// Any casing of the canonical spelling is found and trimmed.
    #[test]
    fn environment_volume_id_matches_any_key_casing(
        bits in proptest::collection::vec(
            proptest::prelude::any::<bool>(),
            VOLUME_ID_ENV_VAR.len()..=VOLUME_ID_ENV_VAR.len(),
        ),
        id in "[A-Za-z0-9_-]{1,24}",
        leading in "[ \\t]{0,4}",
        trailing in "[ \\t]{0,4}",
    ) {
        let key: String = VOLUME_ID_ENV_VAR
            .chars()
            .zip(bits.iter())
            .map(|(character, uppercase)| {
                if *uppercase {
                    character.to_ascii_uppercase()
                } else {
                    character.to_ascii_lowercase()
                }
            })
            .collect();
        let value = format!("{leading}{id}{trailing}");
        let env = MapEnv::new().with_var(key.as_str(), value.as_str());

        let source = environment_volume_id(&env).expect("a UTF-8 value should be accepted");

        assert_eq!(
            source,
            VolumeIdSource::Environment {
                variable: VOLUME_ID_ENV_VAR,
                value: id.clone(),
            }
        );
    }
}
