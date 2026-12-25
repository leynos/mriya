//! Loopback HTTP scripts for lifecycle boundary tests.
//!
//! Each reply describes either a complete response, a truncated body that
//! advertises more bytes than it sends, or a withheld response that sends no
//! headers until the stub is dropped. The listener keeps accepting requests
//! after its script is exhausted so an observation window can prove that no
//! further request, such as a cleanup DELETE, arrived.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::Notify,
    task::{JoinError, JoinHandle, JoinSet},
};

use super::{http_request::read_request, http_runner::BaseStyle};
pub(super) use super::{
    http_request::{CapturedRequest, RequestHeader, only_request, request_body, request_url},
    http_runner::{with_stub, with_stub_trailing_slash},
};

/// State shared between the test and the stub's connection tasks.
struct StubState {
    /// Every complete request read from a connection, in arrival order.
    requests: Mutex<Vec<String>>,
    /// Wakes `finish` and the observation window when a request arrives.
    notify: Notify,
    /// Replies still to be served, in script order.
    script: Mutex<VecDeque<Reply>>,
    /// First connection-task failure, reported by `finish`.
    error: Mutex<Option<String>>,
}

impl StubState {
    /// Returns the requests captured so far.
    fn requests(&self) -> Vec<String> {
        self.requests
            .lock()
            .expect("stub request lock should not be poisoned")
            .clone()
    }

    /// Records a connection-task failure once.
    fn record_error(&self, message: String) {
        let mut slot = self
            .error
            .lock()
            .expect("stub error lock should not be poisoned");
        if slot.is_none() {
            *slot = Some(message);
        }
    }
}

pub(super) struct StubApi {
    pub(super) base_url: String,
    /// Base URL for the Block Storage API on the same listener.
    ///
    /// Scripted replies are consumed in order, so a caller that reads a block
    /// volume after the create response reaches the same stub without a second
    /// listener.
    pub(super) block_base_url: String,
    /// Base URL for the IAM API on the same listener.
    ///
    /// The IAM base carries no path prefix, because the listing path starts
    /// with `/iam/v1alpha1`.
    pub(super) iam_base_url: String,
    state: Arc<StubState>,
    /// Number of replies in the original script, so `finish` can require every
    /// exchange without depending on the now-empty queue.
    script_len: usize,
    task: Option<JoinHandle<Result<()>>>,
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
    /// True when the connection should stay open without sending headers.
    withhold_headers: bool,
}

impl Reply {
    /// An ordinary reply carrying `body`.
    pub(super) fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            withheld: 0,
            withhold_headers: false,
        }
    }

    /// This reply delivered as a body that promises `count` bytes it never
    /// sends, so the client fails mid-body after receiving everything here.
    pub(super) fn interrupted(mut self, count: usize) -> Self {
        self.withheld = count;
        self
    }

    /// A reply that reads the request but sends no headers until the stub ends.
    ///
    /// Production sees its per-request timeout expire. The connection is held
    /// open so the test can assert the status before the stub is dropped.
    pub(super) const fn withheld() -> Self {
        Self {
            status: 200,
            body: String::new(),
            withheld: 0,
            withhold_headers: true,
        }
    }
}

impl StubApi {
    /// Starts a loopback API returning each scripted response in order.
    ///
    /// For example, two empty-list replies serve exactly two requests, whose
    /// complete request text is returned by `finish` for assertions.
    pub(super) async fn start(replies: Vec<Reply>) -> Result<Self> {
        Self::start_with_style(replies, BaseStyle::Plain).await
    }

    /// Starts a loopback API whose injected bases use `style`.
    pub(super) async fn start_with_style(replies: Vec<Reply>, style: BaseStyle) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let script_len = replies.len();
        let state = Arc::new(StubState {
            requests: Mutex::new(Vec::new()),
            notify: Notify::new(),
            script: Mutex::new(VecDeque::from(replies)),
            error: Mutex::new(None),
        });
        let task_state = Arc::clone(&state);
        let task = tokio::spawn(async move { serve(listener, task_state).await });
        let suffix = style.suffix();
        Ok(Self {
            base_url: format!("http://{address}/instance/v1{suffix}"),
            block_base_url: format!("http://{address}/block/v1{suffix}"),
            iam_base_url: format!("http://{address}{suffix}"),
            state,
            script_len,
            task: Some(task),
        })
    }

    /// Returns the requests captured so far without stopping the listener.
    pub(super) fn requests(&self) -> Vec<String> { self.state.requests() }

    /// Waits until at least `count` requests have arrived, bounded to two
    /// seconds.
    ///
    /// For example, a withheld-response test waits for the production call to
    /// reach the stub before pausing Tokio time and advancing its deadline.
    pub(super) async fn wait_for_requests(&self, count: usize) -> Result<()> {
        let state = &self.state;
        wait_for_request_count(state, count)
            .await
            .context("timed out waiting for the stub to receive a request")?;
        Ok(())
    }

    /// Waits for all exchanges, failing if a production call was skipped.
    ///
    /// For example, a script expecting DELETE followed by GET fails after two
    /// seconds if teardown incorrectly returns before its GET request.
    pub(super) async fn finish(mut self) -> Result<Vec<String>> {
        let script_len = self.script_len;
        let exchanged = wait_for_request_count(&self.state, script_len).await;
        self.abort_and_join().await;
        exchanged.context("lifecycle did not consume the HTTP script")?;
        if let Some(message) = self
            .state
            .error
            .lock()
            .expect("stub error lock should not be poisoned")
            .take()
        {
            bail!(message);
        }
        let requests = self.requests();
        if requests.len() > script_len {
            bail!(
                "expected {script_len} request(s), observed {}: {requests:?}",
                requests.len()
            );
        }
        Ok(requests)
    }

    /// Waits for a bounded window and fails if any request arrives in it.
    ///
    /// This proves a cleanup path did not issue a request such as DELETE. The
    /// listener remains alive throughout the window, so an unexpected attempt
    /// is accepted and reported instead of failing to connect.
    pub(super) async fn observe_no_further_requests(
        &self,
        window: Duration,
    ) -> Result<Vec<String>> {
        let before = self.requests();
        tokio::time::sleep(window).await;
        let after = self.requests();
        if after.len() != before.len() {
            let extra = after.get(before.len()..).unwrap_or(&[]);
            bail!("unexpected request(s) during the observation window: {extra:?}");
        }
        Ok(after)
    }

    /// Aborts the stub task and awaits its cancellation.
    pub(super) async fn shutdown(mut self) { self.abort_and_join().await; }

    /// Aborts the stub task and awaits it when called from `finish` or `shutdown`.
    async fn abort_and_join(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            drop(task.await);
        }
    }
}

impl Drop for StubApi {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            reap_aborted_task(task);
        }
    }
}

/// Spawns a joiner for an aborted stub task so the runtime reaps it while the
/// test finishes, since `Drop` cannot await.
fn reap_aborted_task(task: JoinHandle<Result<()>>) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        return;
    };
    handle.spawn(async move { drop(task.await) });
}

/// Waits until the stub has captured at least `count` requests, bounded to two
/// seconds.
async fn wait_for_request_count(state: &StubState, count: usize) -> Result<()> {
    let wait = async {
        loop {
            // Register interest before checking the count so a request that
            // arrives between the check and the wait cannot be lost.
            let notified = state.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if state.requests().len() >= count {
                return;
            }
            notified.await;
        }
    };
    tokio::time::timeout(Duration::from_secs(2), wait).await?;
    Ok(())
}

/// Serves scripted replies and keeps accepting connections until aborted.
async fn serve(listener: TcpListener, state: Arc<StubState>) -> Result<()> {
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                spawn_connection(&mut connections, Arc::clone(&state), stream);
            }
            Some(joined) = connections.join_next(), if !connections.is_empty() => {
                record_connection_join(&state, joined);
            }
        }
    }
}

/// Spawns one connection task that records any handling error on the stub.
fn spawn_connection(connections: &mut JoinSet<()>, state: Arc<StubState>, stream: TcpStream) {
    connections.spawn(async move {
        if let Err(error) = handle_connection(stream, &state).await {
            state.record_error(error.to_string());
        }
    });
}

/// Records a connection task that panicked or was cancelled.
fn record_connection_join(state: &StubState, joined: Result<(), JoinError>) {
    if let Err(error) = joined {
        state.record_error(format!("stub connection task failed: {error}"));
    }
}

/// Reads one request and serves the next scripted reply, if any.
async fn handle_connection(mut stream: TcpStream, state: &StubState) -> Result<()> {
    let request = read_request(&mut stream).await?;
    {
        let mut requests = state
            .requests
            .lock()
            .expect("stub request lock should not be poisoned");
        requests.push(request);
    }
    state.notify.notify_waiters();
    let scripted = state
        .script
        .lock()
        .expect("stub script lock should not be poisoned")
        .pop_front();
    let Some(reply) = scripted else {
        return Ok(());
    };
    if reply.withhold_headers {
        // Hold the connection open without sending headers until the test
        // drops or shuts down the stub task.
        std::future::pending::<()>().await;
        return Ok(());
    }
    let content_length = reply.body.len() + reply.withheld;
    let response = format!(
        "HTTP/1.1 {} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        reply.status, content_length, reply.body,
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}
