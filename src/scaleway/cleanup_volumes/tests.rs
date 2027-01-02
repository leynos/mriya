//! Unit tests for volume protection during cleanup.
//!
//! The cleanup-time volume override must match the loader's own reading.

use std::collections::HashMap;

use mockable::MockEnv;

use super::volume_id_from_environment;
use crate::init_composition::VOLUME_ID_ENV_VAR;

/// Builds an environment whose case-insensitive map holds `pairs`.
fn env_with(pairs: &[(&str, &str)]) -> MockEnv {
    let all: HashMap<String, String> = pairs
        .iter()
        .map(|(key, value)| (String::from(*key), String::from(*value)))
        .collect();
    let for_raw = all.clone();
    let mut env = MockEnv::new();
    env.expect_all().returning(move || all.clone());
    env.expect_raw().returning(move |key| {
        for_raw
            .get(key)
            .cloned()
            .ok_or(std::env::VarError::NotPresent)
    });
    env
}

#[test]
fn a_mixed_case_override_is_honoured() {
    let env = env_with(&[("scw_default_volume_id", "vol-cache")]);

    assert_eq!(
        volume_id_from_environment(&env),
        Ok(Some(String::from("vol-cache"))),
        "the loader matches keys case-insensitively, so cleanup must too"
    );
}

#[test]
fn an_absent_override_falls_through_to_the_file() {
    let env = env_with(&[]);

    assert_eq!(volume_id_from_environment(&env), Ok(None));
}

#[test]
fn an_empty_override_falls_through_to_the_file() {
    let env = env_with(&[(VOLUME_ID_ENV_VAR, "   ")]);

    assert_eq!(volume_id_from_environment(&env), Ok(None));
}

#[test]
fn an_undecodable_override_is_an_error_not_a_fallthrough() {
    let mut env = MockEnv::new();
    env.expect_all()
        .returning(|| HashMap::from([(String::from(VOLUME_ID_ENV_VAR), String::new())]));
    env.expect_raw().returning(|_key| {
        Err(std::env::VarError::NotUnicode(std::ffi::OsString::from(
            "x",
        )))
    });

    let error = volume_id_from_environment(&env)
        .expect_err("an unreadable override must not fall through to the file");

    assert!(error.contains(VOLUME_ID_ENV_VAR), "{error}");
}
