//! Tests for the pure create-response decoder and its cleanup hand-off.
//!
//! Decoding is pure so every outcome can be produced from a byte slice; the
//! one side effect, deleting a server whose id survived an unreadable body,
//! is exercised separately through the loopback stub.

use anyhow::{Context, Result, bail};
use rstest::rstest;
use serde_json::{Value, json};

use super::{
    backend_fixture,
    http_stub::{Reply, only_request, with_stub},
};
use crate::{
    backend::InstanceRequest,
    boot_volume::{BootVolumePlan, BootVolumeType, CompatibilityDefault},
    scaleway::{
        ScalewayBackend,
        ScalewayBackendError,
        lifecycle::{
            create::CreatedServer,
            create_response::{DecodedCreate, decode_created_server},
        },
    },
};

/// A minimal request naming the zone the cleanup delete must use.
fn request() -> InstanceRequest {
    InstanceRequest::builder()
        .image_label("image")
        .instance_type("type")
        .zone("zone")
        .project_id("proj")
        .architecture("x86_64")
        .build()
        .expect("a complete request should build")
}

/// A decode that produced no server, for assertions.
fn unreadable(decoded: DecodedCreate) -> (Option<String>, String) {
    match decoded {
        DecodedCreate::Unreadable { id, message } => (id, message),
        DecodedCreate::Server(server) => {
            panic!("expected an unreadable body, decoded server {}", server.id)
        }
    }
}

/// Loads the recorded SBS-rooted create response for a variation.
fn recorded_response() -> Value {
    serde_json::from_str(include_str!("fixtures/create-server-sbs-recorded.json"))
        .expect("the recorded create fixture should be JSON")
}

/// Decodes one response value through the production decoder.
///
/// # Errors
///
/// Returns the decoder's own failure when the variation does not decode.
fn decoded_server(body: &Value) -> Result<CreatedServer> {
    let encoded = serde_json::to_vec(body).context("the variation should encode")?;
    match decode_created_server(&encoded) {
        DecodedCreate::Server(server) => Ok(server),
        DecodedCreate::Unreadable { message, .. } => {
            bail!("expected a decoded server, got: {message}")
        }
    }
}

/// A 20 GB local plan, used where a capture must fail before choosing storage.
fn local_plan() -> BootVolumePlan {
    BootVolumePlan::new(
        BootVolumeType::Local,
        20_000_000_000,
        CompatibilityDefault::default(),
    )
}

/// Returns the recorded response's `server` object for a variation.
fn server_object(body: &mut Value) -> &mut serde_json::Map<String, Value> {
    body.pointer_mut("/server")
        .and_then(Value::as_object_mut)
        .expect("the recorded fixture should carry a server object")
}

/// Returns the recorded response's `volumes` object for a variation.
fn volumes_object(body: &mut Value) -> &mut serde_json::Map<String, Value> {
    body.pointer_mut("/server/volumes")
        .and_then(Value::as_object_mut)
        .expect("the recorded fixture should carry a volumes object")
}

/// Returns the recorded volume entry at `index`.
fn volume_entry<'a>(body: &'a mut Value, index: &str) -> &'a mut Value {
    volumes_object(body)
        .get_mut(index)
        .expect("the recorded fixture should carry that volume entry")
}

/// Inserts a field into the recorded volume at `index`.
fn insert_volume_field(body: &mut Value, index: &str, field: &str, value: Value) {
    volume_entry(body, index)
        .as_object_mut()
        .expect("the recorded volume should be an object")
        .insert(field.to_owned(), value);
}

/// Replaces the recorded volume entry at `index`.
fn set_volume(body: &mut Value, index: &str, value: Value) { *volume_entry(body, index) = value; }

/// The recorded SBS response decodes with its root `name` absent and its
/// `size` null, which is the shape that broke parsing.
#[test]
fn recorded_sbs_response_decodes_with_missing_name_and_null_size() {
    let server = decoded_server(&recorded_response()).expect("the recorded response should decode");

    assert_eq!(server.id, "srv-sbs-recorded");
    let (index, volume) = server
        .boot_volume()
        .expect("the recorded boot entry should decode")
        .expect("the recorded response should carry a boot volume");
    assert_eq!(index, "0");
    assert_eq!(volume.id, "vol-sbs-root-recorded");
    assert_eq!(volume.volume_type.as_deref(), Some("sbs_volume"));
    assert_eq!(volume.size, None, "the recorded root reports no size");
    assert!(volume.boot);
}

/// Unknown provider fields, at the server and volume level, are ignored.
#[test]
fn unknown_fields_do_not_fail_decoding() {
    let mut body = recorded_response();
    server_object(&mut body).insert(
        String::from("future_top_level"),
        json!({"nested": [1, 2, 3]}),
    );
    insert_volume_field(&mut body, "0", "future_volume_field", json!({"x": true}));

    let server = decoded_server(&body).expect("unknown fields should be ignored");
    let (_, volume) = server
        .boot_volume()
        .expect("the recorded root entry should decode")
        .expect("the recorded response should carry a boot volume");
    assert_eq!(volume.id, "vol-sbs-root-recorded");
}

/// A null action list reads as no permitted actions.
#[test]
fn null_allowed_actions_decodes_as_empty() {
    let mut body = recorded_response();
    server_object(&mut body).insert(String::from("allowed_actions"), Value::Null);

    let server = decoded_server(&body).expect("a null action list should decode");
    assert_eq!(server.allowed_actions, Vec::<String>::new());
    assert_eq!(server.snapshot_ref().allowed_actions, Vec::new());
}

/// A null boot flag reads as false and leaves index `"0"` as the fallback.
#[test]
fn null_boot_falls_back_to_index_zero() {
    let mut body = recorded_response();
    insert_volume_field(&mut body, "0", "boot", Value::Null);

    let server = decoded_server(&body).expect("a null boot flag should decode");
    let (index, volume) = server
        .boot_volume()
        .expect("the root entry should decode")
        .expect("the root entry should be selected");
    assert_eq!(index, "0");
    assert_eq!(volume.id, "vol-sbs-root-recorded");
    assert!(!volume.boot, "a null boot flag reads as false");
}

/// A null public address leaves the snapshot without one, so readiness keeps
/// polling instead of treating null as an address.
#[test]
fn null_public_ip_address_becomes_no_address() {
    let mut body = recorded_response();
    *body
        .pointer_mut("/server/public_ip/address")
        .expect("the recorded fixture should carry a public address") = Value::Null;

    let server = decoded_server(&body).expect("a null address should decode");
    assert_eq!(server.snapshot_ref().public_ip, None);
}

/// A malformed entry the caller never selects does not fail the response.
#[test]
fn a_malformed_non_root_volume_still_decodes() {
    let mut body = recorded_response();
    volumes_object(&mut body).insert(String::from("1"), json!("not a volume object"));

    let server = decoded_server(&body).expect("an unselected malformed entry should not matter");
    let (index, volume) = server
        .boot_volume()
        .expect("the recorded root entry should decode")
        .expect("the recorded response should carry a boot volume");
    assert_eq!(index, "0");
    assert_eq!(volume.id, "vol-sbs-root-recorded");
}

/// Scenario: the selected root entry is malformed.
///
/// Invariant: the response still decodes because volume entries are raw, but
/// root capture reports an invalid boot volume before any Block Storage read.
#[rstest]
#[tokio::test]
async fn a_malformed_root_volume_decodes_then_fails_capture(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    let mut body = recorded_response();
    set_volume(&mut body, "0", json!({"boot": true}));

    let server = decoded_server(&body)?;
    let (result, requests) = with_stub(backend_fixture, vec![], async |backend| {
        backend
            .verify_root_volume(&server, "zone", &local_plan())
            .await
    })
    .await?;

    let error = result.expect_err("a malformed root entry must fail capture");
    assert!(
        matches!(
            error,
            ScalewayBackendError::BootVolumeInvalid { ref message }
                if message.contains("could not be decoded")
        ),
        "{error:?}"
    );
    assert!(
        requests.is_empty(),
        "the malformed root must fail before any API call: {requests:?}"
    );
    Ok(())
}

/// A complete body decodes into the server the create workflow needs.
#[test]
fn a_complete_body_decodes_to_a_server() {
    let decoded = decode_created_server(br#"{"server":{"id":"srv-1","state":"stopped"}}"#);

    match decoded {
        DecodedCreate::Server(server) => {
            assert_eq!(server.id, "srv-1");
            assert_eq!(server.state, "stopped");
        }
        DecodedCreate::Unreadable { message, .. } => {
            panic!("expected a decoded server, got: {message}")
        }
    }
}

/// A body with an unreadable field still exposes the identifier a cleanup
/// delete needs.
#[test]
fn an_unreadable_body_still_yields_its_id() {
    // `state` must be a string; the number makes the model refuse the body
    // while leaving `server.id` readable.
    let decoded = decode_created_server(br#"{"server":{"id":"srv-2","state":42}}"#);
    let (id, message) = unreadable(decoded);

    assert_eq!(id.as_deref(), Some("srv-2"));
    assert!(!message.is_empty(), "the decoding reason must be carried");
}

/// A body that is not JSON yields no identifier, so no delete is attempted.
#[test]
fn a_non_json_body_yields_no_id() {
    let (id, _) = unreadable(decode_created_server(b"<html>bad gateway</html>"));

    assert_eq!(id, None);
}

/// A JSON body without `server.id` yields no identifier either.
#[test]
fn a_body_without_an_id_yields_none() {
    let (id, _) = unreadable(decode_created_server(br#"{"server":{"state":"stopped"}}"#));

    assert_eq!(id, None);
}

/// Scenario: a 2xx body that cannot be decoded but still names its server.
///
/// Invariant: the cleanup issues the DELETE through the substitutable API base
/// and reports both the identifier and the decoding reason, so the operator
/// can see that the server was removed and why the create failed.
#[rstest]
#[tokio::test]
async fn cleanup_deletes_the_recoverable_server(backend_fixture: ScalewayBackend) -> Result<()> {
    let deleted = Reply {
        status: 204,
        body: String::new(),
    };

    let (result, requests) = with_stub(backend_fixture, vec![deleted], async |backend| {
        Ok::<_, ScalewayBackendError>(
            backend
                .clean_up_unreadable_create(&request(), "srv-9", "bad field")
                .await,
        )
    })
    .await?;

    let error = result.expect("cleanup reports the error through its return value");
    let ScalewayBackendError::CreateCleanupFailed { message, source } = &error else {
        panic!("expected a cleanup failure, got {error:?}");
    };
    assert!(message.contains("srv-9"), "{message}");
    assert!(message.contains("bad field"), "{message}");
    assert!(
        matches!(
            &**source,
            ScalewayBackendError::Provider { message: detail } if detail == "bad field"
        ),
        "the decoding failure must be preserved as the source: {source:?}"
    );

    let captured = only_request(&requests)?;
    assert!(captured.starts_with("DELETE "), "{captured}");
    Ok(())
}
