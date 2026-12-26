//! Inspection helpers for requests captured by the loopback HTTP stub.
//!
//! The stub records raw HTTP request text. These helpers expose the method,
//! URL, body and headers without making each lifecycle test re-parse them.

use anyhow::{Context, Result, bail};
use tokio::{io::AsyncReadExt, net::TcpStream};

use super::http_reply::Reply;

/// Returns the single captured request, failing when a call was skipped.
///
/// For example, a script expecting one DELETE yields that request, while an
/// empty or multi-request capture reports the count instead of hiding it.
pub(super) fn only_request(requests: &[String]) -> Result<&String> {
    match requests {
        [request] => Ok(request),
        other => Err(anyhow::anyhow!("expected one request, got {}", other.len())),
    }
}

/// Parses a captured request target so tests can inspect its path and query.
///
/// For example, `GET /instance/v1/zones/zone/servers?id=a HTTP/1.1` yields a
/// URL whose path is `/instance/v1/zones/zone/servers`.
pub(super) fn request_url(request: &str) -> Result<reqwest::Url> {
    let path = request
        .split_whitespace()
        .nth(1)
        .context("request path missing")?;
    reqwest::Url::parse(&format!("http://localhost{path}")).context("invalid request URL")
}

/// Returns the body of a captured request, which follows the blank line that
/// ends its headers.
///
/// For example, a request carrying `{"volumes":{}}` yields that value, while a
/// bodyless request reports the missing body instead of an empty object.
pub(super) fn request_body(request: &str) -> Result<serde_json::Value> {
    let (_, body) = request
        .split_once("\r\n\r\n")
        .context("request body missing")?;
    serde_json::from_str(body).context("request body is not JSON")
}

/// A header the lifecycle tests inspect on captured requests.
#[derive(Clone, Copy, Debug)]
pub(super) enum RequestHeader {
    /// The authentication header, `X-Auth-Token`.
    AuthToken,
    /// The body media type, `Content-Type`.
    ContentType,
}

impl RequestHeader {
    /// The lower-case wire name matched against captured headers.
    const fn name(self) -> &'static str {
        match self {
            Self::AuthToken => "x-auth-token",
            Self::ContentType => "content-type",
        }
    }
}

/// A captured request whose body and headers are inspected as text.
///
/// User-data is sent as plain text, so parsing every body as JSON would fail
/// even when the provider would accept it. The accessors live on this type so
/// the module keeps its helper functions small and strongly typed.
///
/// For example, a `text/plain` PATCH carrying a cloud-config document yields
/// that document byte for byte from [`Self::raw_body`].
pub(super) struct CapturedRequest<'a>(
    /// The complete request text captured by the stub.
    pub(super) &'a str,
);

impl<'a> CapturedRequest<'a> {
    /// Returns the raw body without interpreting it.
    pub(super) fn raw_body(&self) -> Result<&'a str> {
        let (_, body) = self
            .0
            .split_once("\r\n\r\n")
            .context("request body missing")?;
        Ok(body)
    }

    /// Returns a header value, matched case-insensitively.
    ///
    /// For example, a request sent with `X-Auth-Token: secret` yields `secret`
    /// when asked for [`RequestHeader::AuthToken`], while an absent header
    /// yields `None`.
    pub(super) fn header(&self, header: RequestHeader) -> Option<&'a str> {
        let (headers, _) = self.0.split_once("\r\n\r\n")?;
        headers.lines().skip(1).find_map(|line| {
            let (header_name, value) = line.split_once(':')?;
            header_name
                .eq_ignore_ascii_case(header.name())
                .then_some(value.trim())
        })
    }
}

/// Reads one complete HTTP request, rejecting premature close and oversized
/// input.
pub(super) async fn read_request(stream: &mut TcpStream) -> Result<String> {
    let mut buffer = Vec::new();
    loop {
        let mut chunk = [0_u8; 1024];
        let count = stream.read(&mut chunk).await?;
        if count == 0 {
            bail!("connection closed before request completed");
        }
        buffer.extend(chunk.iter().take(count));
        if buffer.len() > 64 * 1024 {
            bail!("HTTP request exceeded fixture limit");
        }
        let request = std::str::from_utf8(&buffer)?;
        if let Some((headers, body)) = request.split_once("\r\n\r\n") {
            let length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then_some(value.trim())
                })
                .map(str::parse::<usize>)
                .transpose()?
                .unwrap_or_default();
            if body.len() >= length {
                return Ok(request.to_owned());
            }
        }
    }
}

/// A teardown read reply reporting `root` at slot `"0"` for `id` in `zone`.
pub(super) fn server_read_with_root(id: &str, zone: &str, root: &str) -> Reply {
    Reply::new(
        200,
        serde_json::json!({
            "server": {
                "id": id,
                "zone": zone,
                "project": "proj",
                "state": "stopped",
                "volumes": {
                    "0": {"id": root, "volume_type": "l_ssd", "zone": zone}
                }
            }
        })
        .to_string(),
    )
}
