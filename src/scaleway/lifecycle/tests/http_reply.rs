//! Scripted HTTP replies for the loopback lifecycle stub.
//!
//! A reply can carry an ordinary status and body, advertise more bytes than it
//! sends so a body read fails part-way, withhold headers until the stub is
//! dropped, delay its response, or hold until the test releases it. Keeping the
//! reply type apart from the listener keeps both modules below the file-size
//! budget.

use std::time::Duration;

use tokio::sync::oneshot;

/// One scripted HTTP response served by [`super::http_stub::StubApi`].
#[derive(Default)]
pub(super) struct Reply {
    /// HTTP status line code.
    pub(super) status: u16,
    /// Response body text.
    pub(super) body: String,
    /// Bytes the stub advertises beyond `body`, so the client sees an
    /// incomplete transfer.
    ///
    /// Zero for every ordinary reply. A positive value is how a case proves
    /// the backend keeps bytes from a body read that fails part-way.
    pub(super) withheld: usize,
    /// True when the connection should stay open without sending headers.
    pub(super) withhold_headers: bool,
    /// How long the stub waits before writing the response.
    ///
    /// Zero for every ordinary reply. A delay lets a reconciliation test hold
    /// a page or match past the caller's deadline.
    pub(super) delay: Duration,
    /// Signals the test once the stub has received the request and is about
    /// to wait before replying.
    ///
    /// Zero for every ordinary reply. A gated reply lets a test advance a
    /// paused clock across the caller's deadline while the response is still
    /// held back.
    pub(super) hold_signal: Option<oneshot::Sender<()>>,
    /// Held until the test releases it before writing the response.
    pub(super) release: Option<oneshot::Receiver<()>>,
}

impl Reply {
    /// An ordinary reply carrying `body`.
    pub(super) fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            withheld: 0,
            withhold_headers: false,
            delay: Duration::ZERO,
            hold_signal: None,
            release: None,
        }
    }

    /// Waits `delay` before writing this response.
    pub(super) fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Signals `held` once the request arrived, then waits for `release`.
    pub(super) fn gated(
        mut self,
        held: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
    ) -> Self {
        self.hold_signal = Some(held);
        self.release = Some(release);
        self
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
            delay: Duration::ZERO,
            hold_signal: None,
            release: None,
        }
    }
}

/// Signals that a gated request arrived and waits for its release.
pub(super) async fn hold_reply(
    hold_signal: Option<oneshot::Sender<()>>,
    release: Option<oneshot::Receiver<()>>,
) {
    if let Some(signal) = hold_signal {
        let _sent = signal.send(());
    }
    if let Some(waiter) = release {
        let _released = waiter.await;
    }
}

/// Waits `delay` before writing a scripted response, when one was requested.
pub(super) async fn delay_before_reply(delay: Duration) {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
}
