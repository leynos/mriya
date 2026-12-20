//! Loopback HTTP scripts for lifecycle boundary tests.
//!
//! Every response closes its connection, and callers await the task with a
//! bounded timeout so skipped delegation cannot leave a test hanging. The
//! request readers live here beside the recorder so each suite asserts the
//! captured text the same way.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

use crate::scaleway::{ScalewayBackend, ScalewayBackendError};

/// Receives each captured request at the moment the stub receives it.
///
/// A test can inspect the ledger from here to prove a resource was recorded
/// before the request that acts on it, rather than only after the whole
/// lifecycle returned.
pub(super) type RequestObserver = Arc<dyn Fn(&str) + Send + Sync>;

pub(super) struct StubApi {
    pub(super) base_url: String,
    /// Base URL for the Block Storage API on the same listener.
    ///
    /// Scripted replies are consumed in order, so a caller that reads a block
    /// volume after the create response reaches the same stub without a second
    /// listener.
    pub(super) block_base_url: String,
    task: JoinHandle<Result<Vec<String>>>,
}

#[derive(Default)]
pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) body: String,
    /// Bytes the stub advertises beyond `body`, so the client sees an
    /// incomplete transfer.
    ///
    /// Zero for every ordinary reply. A positive value is how a case proves
    /// the backend keeps bytes from a body read that fails part-way.
    pub(super) withheld: usize,
    /// How long the stub waits before writing the response.
    ///
    /// Zero for every ordinary reply. A delay lets a reconciliation test hold
    /// a page or match past the caller's deadline.
    pub(super) delay: std::time::Duration,
}

impl Reply {
    /// An ordinary reply carrying `body`.
    pub(super) fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            withheld: 0,
            delay: std::time::Duration::ZERO,
        }
    }

    /// Waits `delay` before writing this response.
    pub(super) fn delayed(mut self, delay: std::time::Duration) -> Self {
        self.delay = delay;
        self
    }

    /// This reply delivered as a body that promises `count` bytes it never
    /// sends, so the client fails mid-body after receiving everything here.
    pub(super) fn interrupted(mut self, count: usize) -> Self {
        self.withheld = count;
        self
    }
}

impl StubApi {
    /// Starts a loopback API returning each scripted response in order.
    ///
    /// For example, two empty-list replies serve exactly two requests, whose
    /// complete request text is returned by `finish` for assertions.
    pub(super) async fn start(replies: Vec<Reply>) -> Result<Self> {
        Self::start_observed(replies, None).await
    }

    /// Starts a loopback API that reports each request to `observer` first.
    ///
    /// The observer runs after the request is read and before its reply is
    /// written, so it sees the state the caller had when it sent the request.
    pub(super) async fn start_observed(
        replies: Vec<Reply>,
        observer: Option<RequestObserver>,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let task = tokio::spawn(async move {
            let mut requests = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().await?;
                let request = read_request(&mut stream).await?;
                report_request(observer.as_ref(), &request);
                requests.push(request);
                delay_before_reply(reply.delay).await;
                let response = format!(
                    "HTTP/1.1 {} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.status,
                    reply.body.len() + reply.withheld,
                    reply.body,
                );
                stream.write_all(response.as_bytes()).await?;
                stream.shutdown().await?;
            }
            Ok(requests)
        });
        Ok(Self {
            base_url: format!("http://{address}/instance/v1"),
            block_base_url: format!("http://{address}/block/v1"),
            task,
        })
    }

    /// Waits for all exchanges, failing if a production call was skipped.
    ///
    /// For example, a script expecting DELETE followed by GET fails after two
    /// seconds if teardown incorrectly returns before its GET request.
    pub(super) async fn finish(self) -> Result<Vec<String>> {
        tokio::time::timeout(Duration::from_secs(2), self.task)
            .await
            .context("lifecycle did not consume the HTTP script")?
            .context("HTTP script task failed")?
    }
}

/// Waits `delay` before writing a scripted response, when one was requested.
async fn delay_before_reply(delay: Duration) {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
}

/// Runs `call` against a loopback API scripting `replies` in order.
///
/// The backend is pointed at the stub before `call` runs, so a wrapper that
/// formats its URL from `instance_api_base` reaches the stub while one that
/// hard-codes the production host fails to connect. Both the call's result and
/// the captured requests are returned, letting each suite assert on what the
/// provider would have received. For example, a single 200 reply around an
/// attachment yields one captured PATCH request and `Ok(())`.
pub(super) async fn with_stub<T, F>(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
    call: F,
) -> Result<(Result<T, ScalewayBackendError>, Vec<String>)>
where
    F: AsyncFnOnce(&ScalewayBackend) -> Result<T, ScalewayBackendError>,
{
    run_with_stub(backend, replies, None, call).await
}

/// Runs `call` against a loopback API that reports each request to `observer`.
///
/// This is [`with_stub`] with a hook at the request boundary, so a test can
/// inspect the ownership ledger when the provider receives a particular call.
pub(super) async fn with_stub_observed<T, F>(
    backend: ScalewayBackend,
    replies: Vec<Reply>,
    observer: RequestObserver,
    call: F,
) -> Result<(Result<T, ScalewayBackendError>, Vec<String>)>
where
    F: AsyncFnOnce(&ScalewayBackend) -> Result<T, ScalewayBackendError>,
{
    run_with_stub(backend, replies, Some(observer), call).await
}

/// Starts the stub, points `backend` at it, and runs `call`.
async fn run_with_stub<T, F>(
    mut backend: ScalewayBackend,
    replies: Vec<Reply>,
    observer: Option<RequestObserver>,
    call: F,
) -> Result<(Result<T, ScalewayBackendError>, Vec<String>)>
where
    F: AsyncFnOnce(&ScalewayBackend) -> Result<T, ScalewayBackendError>,
{
    let stub = StubApi::start_observed(replies, observer).await?;
    backend.instance_api_base.clone_from(&stub.base_url);
    backend.block_api_base.clone_from(&stub.block_base_url);
    let result = call(&backend).await;
    Ok((result, stub.finish().await?))
}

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

/// Reports `request` to `observer` when one is installed.
fn report_request(observer: Option<&RequestObserver>, request: &str) {
    if let Some(notify) = observer {
        notify(request);
    }
}

/// Reads one complete HTTP request, rejecting premature close and oversized
/// input.
async fn read_request(stream: &mut TcpStream) -> Result<String> {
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
