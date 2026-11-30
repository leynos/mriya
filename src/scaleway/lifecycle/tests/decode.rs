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
        UnreadableCreateResponseDetails,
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

/// A tolerated variation of the recorded response and what it must still yield.
#[derive(Clone, Copy)]
enum Tolerated {
    /// Unknown fields, at the server and volume level.
    UnknownFields,
    /// A null action list.
    NullActions,
    /// A null boot flag.
    NullBoot,
    /// A null public address.
    NullAddress,
    /// A malformed entry the caller never selects.
    UnselectedMalformed,
}

impl Tolerated {
    /// Applies this variation to the recorded response.
    fn apply(self, body: &mut Value) {
        match self {
            Self::UnknownFields => {
                server_object(body).insert(
                    String::from("future_top_level"),
                    json!({"nested": [1, 2, 3]}),
                );
                insert_volume_field(body, "0", "future_volume_field", json!({"x": true}));
            }
            Self::NullActions => {
                server_object(body).insert(String::from("allowed_actions"), Value::Null);
            }
            Self::NullBoot => insert_volume_field(body, "0", "boot", Value::Null),
            Self::NullAddress => {
                *body
                    .pointer_mut("/server/public_ip/address")
                    .expect("the recorded fixture should carry a public address") = Value::Null;
            }
            Self::UnselectedMalformed => {
                volumes_object(body).insert(String::from("1"), json!("not a volume object"));
            }
        }
    }

    /// Asserts what the decoded server must show for this variation.
    fn assert_decoded(self, server: &CreatedServer) {
        let (index, volume) = server
            .boot_volume()
            .expect("the recorded root entry should decode")
            .expect("the recorded response should carry a boot volume");
        assert_eq!(index, "0");
        assert_eq!(volume.id, "vol-sbs-root-recorded");
        match self {
            Self::NullActions => {
                assert_eq!(server.allowed_actions, Vec::<String>::new());
                assert_eq!(server.snapshot_ref().allowed_actions, Vec::new());
            }
            Self::NullBoot => assert!(!volume.boot, "a null boot flag reads as false"),
            Self::NullAddress => assert_eq!(server.snapshot_ref().public_ip, None),
            Self::UnknownFields | Self::UnselectedMalformed => {}
        }
    }
}

/// Scenario: provider data this client does not need, or a defaulted field set
/// to null.
///
/// Invariant: the response still decodes, the root entry is still selected, and
/// a null value takes its safe default rather than failing the whole body.
#[rstest]
#[case::unknown_fields(Tolerated::UnknownFields)]
#[case::null_actions(Tolerated::NullActions)]
#[case::null_boot(Tolerated::NullBoot)]
#[case::null_address(Tolerated::NullAddress)]
#[case::unselected_malformed(Tolerated::UnselectedMalformed)]
fn tolerated_variations_still_decode(#[case] variation: Tolerated) {
    let mut body = recorded_response();
    variation.apply(&mut body);

    let server = decoded_server(&body).expect("a tolerated variation should decode");
    variation.assert_decoded(&server);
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

/// A blank identifier is not a usable identifier: a delete aimed at it would
/// address no server, so it must be reported as absent.
#[rstest]
#[case::empty(br#"{"server":{"id":"","state":42}}"#)]
#[case::blank(br#"{"server":{"id":"   ","state":42}}"#)]
fn a_blank_id_yields_none(#[case] body: &[u8]) {
    let (recovered, _) = unreadable(decode_created_server(body));

    assert_eq!(recovered, None);
}

/// Scenario: a 2xx body that cannot be decoded but still names its server.
///
/// Invariant: the cleanup issues the DELETE at the request zone, and the
/// returned variant carries the identifier, the zone, the decoding reason and
/// the decoding failure as its source, so a caller can still find the server.
#[rstest]
#[case::successful_delete(204, None)]
#[case::failed_delete(500, Some("provider error: Request: "))]
#[tokio::test]
async fn cleanup_deletes_the_recoverable_server(
    backend_fixture: ScalewayBackend,
    #[case] status: u16,
    #[case] expected_teardown: Option<&str>,
) -> Result<()> {
    let deleted = Reply {
        status,
        body: if status == 500 {
            String::from(r#"{"message":"boom"}"#)
        } else {
            String::new()
        },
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
    let ScalewayBackendError::UnreadableCreateResponse(details) = &error else {
        panic!("expected an unreadable-response failure, got {error:?}");
    };
    let UnreadableCreateResponseDetails {
        server_id,
        zone,
        message,
        teardown_failure,
        source,
    } = &**details;
    assert_eq!(server_id, "srv-9");
    assert_eq!(zone, "zone");
    assert_eq!(message, "bad field");
    assert_eq!(teardown_failure.is_some(), expected_teardown.is_some());
    if let (Some(prefix), Some(failure)) = (expected_teardown, teardown_failure) {
        assert!(
            failure.starts_with(prefix),
            "unexpected teardown failure: {failure}"
        );
    }
    assert!(
        matches!(
            &**source,
            ScalewayBackendError::Provider { message: detail } if detail == "bad field"
        ),
        "the decoding failure must be preserved as the source: {source:?}"
    );

    let captured = only_request(&requests)?;
    assert!(
        captured.starts_with("DELETE /instance/v1/zones/zone/servers/srv-9 "),
        "{captured}"
    );
    Ok(())
}

/// A decoded server with a blank identifier fails before any handle exists and
/// sends no DELETE for an addressless server.
#[rstest]
#[tokio::test]
async fn a_blank_decoded_id_is_not_turned_into_a_handle(
    backend_fixture: ScalewayBackend,
) -> Result<()> {
    // `finish_create_response` decodes the body it is given, so the stub is
    // unused: no request may follow a blank identifier.
    let (result, requests) = with_stub(backend_fixture, vec![], async |backend| {
        backend
            .finish_create_response(&request(), br#"{"server":{"id":"   ","state":"stopped"}}"#)
            .await
            .map(drop)
    })
    .await?;

    let error = result.expect_err("a blank identifier cannot produce a handle");
    assert!(
        matches!(
            error,
            ScalewayBackendError::Provider { ref message } if message.contains("blank id")
        ),
        "{error:?}"
    );
    assert!(requests.is_empty(), "no DELETE may follow a blank id");
    Ok(())
}
