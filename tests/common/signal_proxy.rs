//! A loopback HTTP proxy that holds the first provider request open.
//!
//! Proxy environment variables let an isolated `mriya run` reach the proxy
//! instead of Scaleway. The proxy accepts the first connection and never
//! replies, so the run is parked inside its first provider request where a
//! real signal or the run deadline can be delivered and observed.

use std::{
    ffi::OsString,
    io,
    net::{SocketAddr, TcpListener},
    os::unix::process::ExitStatusExt as _,
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use rustix::process::Signal;
use tempfile::{NamedTempFile, TempDir};

use super::test_binary;

/// How long to wait for the child to finish after its signals or deadline.
const CHILD_LIMIT: Duration = Duration::from_secs(30);
/// How long to wait between sending two signals.
const SIGNAL_GAP: Duration = Duration::from_millis(150);
/// How long the child may run before the proxy gives up waiting for a stop.
const QUIET_LIMIT: Duration = Duration::from_secs(25);
/// Dummy secret used to build the CLI configuration; no request reaches
/// Scaleway because the proxy intercepts every provider connection.
const DUMMY_SECRET_KEY: &str = "dummy-secret";
/// Dummy project identifier used by the isolated run.
const DUMMY_PROJECT_ID: &str = "11111111-2222-3333-4444-555555555555";
/// Default instance type used by the isolated run.
const DEFAULT_INSTANCE_TYPE: &str = "DEV1-S";
/// Default image label used by the isolated run.
const DEFAULT_IMAGE: &str = "Ubuntu 24.04 Noble Numbat";

/// Captured result of one isolated signal run.
pub struct SignalOutput {
    /// Process exit status code, or the shell-convention signal value.
    pub status_code: i32,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
    /// Whether the proxy held a provider connection before signals were sent.
    pub held_connection: bool,
}

impl SignalOutput {
    /// Converts a completed process output into text and a status code.
    fn from_process_output(output: Output, held_connection: bool) -> Self {
        let Output {
            status,
            stdout,
            stderr,
        } = output;
        Self {
            status_code: status
                .code()
                .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
            stdout: String::from_utf8_lossy(&stdout).into_owned(),
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            held_connection,
        }
    }
}

/// A proxy listening on loopback that accepts and holds connections.
struct HeldProxy {
    /// Address the proxy listens on.
    address: SocketAddr,
    /// Whether any connection was accepted.
    accepted: Arc<AtomicBool>,
}

impl HeldProxy {
    /// Binds a loopback listener and starts accepting in the background.
    fn start() -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let accepted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&accepted);
        let _spawned = thread::Builder::new()
            .name(String::from("signal-proxy"))
            .spawn(move || {
                while let Ok((_connection, _peer)) = listener.accept() {
                    flag.store(true, Ordering::SeqCst);
                    // Hold the connection open without replying so the run's
                    // first provider request stays in flight.
                    thread::sleep(Duration::from_secs(120));
                }
            })?;
        Ok(Self { address, accepted })
    }

    /// Points `command` at this proxy for HTTPS requests.
    fn apply(&self, command: &mut Command) {
        let proxy = format!("http://{}", self.address);
        command.env("HTTPS_PROXY", &proxy);
        command.env("https_proxy", &proxy);
        command.env("HTTP_PROXY", &proxy);
        command.env("http_proxy", &proxy);
        // The isolated command clears its environment, but an explicit
        // removal keeps a caller that does not clear it off a bypass list.
        command.env_remove("NO_PROXY");
        command.env_remove("no_proxy");
    }

    /// Reports whether the proxy has accepted at least one connection.
    fn held_connection(&self) -> bool { self.accepted.load(Ordering::SeqCst) }
}

/// Process-scoped directory handles that keep the isolated run independent of
/// the host and alive for the child's lifetime.
struct Isolation {
    /// Working directory for the child.
    working_directory: TempDir,
    /// Isolated home directory.
    home: TempDir,
    /// Isolated XDG configuration home.
    config_home: TempDir,
    /// Isolated XDG configuration search dirs.
    config_dirs: TempDir,
    /// Empty valid configuration file named by `MRIYA_CONFIG_PATH`.
    config_file: NamedTempFile,
}

impl Isolation {
    /// Creates every temporary location one run needs.
    fn create() -> io::Result<Self> {
        Ok(Self {
            working_directory: TempDir::new()?,
            home: TempDir::new()?,
            config_home: TempDir::new()?,
            config_dirs: TempDir::new()?,
            config_file: tempfile::Builder::new().suffix(".toml").tempfile()?,
        })
    }

    /// Applies the isolated directories as child environment variables.
    fn apply(&self, command: &mut Command) {
        command
            .current_dir(self.working_directory.path())
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.config_home.path())
            .env("XDG_CONFIG_DIRS", self.config_dirs.path())
            .env("MRIYA_CONFIG_PATH", self.config_file.path());
    }
}

/// One isolated `mriya run` prepared against a holding provider proxy.
pub struct SignalRun {
    /// Prepared command; spawned by [`SignalRun::run`].
    command: Command,
    /// Holding proxy intercepting provider connections.
    proxy: HeldProxy,
    /// Isolation directories kept alive for the run.
    _isolation: Isolation,
}

impl SignalRun {
    /// Builds an isolated `mriya run` with `options` before the remote command.
    ///
    /// # Errors
    ///
    /// Returns a message when the binary cannot be built, the proxy cannot
    /// bind, or the isolation directories cannot be created.
    pub fn start(options: &[&str]) -> Result<Self, String> {
        let binary = test_binary::mriya_cmd()
            .map_err(|error| format!("failed to build the mriya binary: {error}"))?;
        let executable: OsString = binary.get_program().to_os_string();
        let isolation = Isolation::create()
            .map_err(|error| format!("failed to create isolation directories: {error}"))?;
        let proxy = HeldProxy::start()
            .map_err(|error| format!("failed to start the holding proxy: {error}"))?;
        let mut command = Command::new(executable);
        command
            .env_clear()
            .env("SCW_SECRET_KEY", DUMMY_SECRET_KEY)
            .env("SCW_DEFAULT_PROJECT_ID", DUMMY_PROJECT_ID)
            .env("SCW_DEFAULT_INSTANCE_TYPE", DEFAULT_INSTANCE_TYPE)
            .env("SCW_DEFAULT_IMAGE", DEFAULT_IMAGE)
            .arg("run");
        isolation.apply(&mut command);
        proxy.apply(&mut command);
        command.args(options);
        command.args(["--", "echo", "hello"]);
        Ok(Self {
            command,
            proxy,
            _isolation: isolation,
        })
    }

    /// Runs the process, waits for the provider connection, sends `signals`,
    /// and collects the bounded output.
    ///
    /// An empty signal list waits for the child to finish on its own, which is
    /// how a run-budget expiry is observed.
    pub fn run(mut self, signals: &[Signal]) -> SignalOutput {
        self.command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = self.command.spawn().expect("the isolated run spawns");
        let started = Instant::now();
        while !self.proxy.held_connection() && started.elapsed() < QUIET_LIMIT {
            thread::sleep(Duration::from_millis(10));
        }
        let held_before_delivery = self.proxy.held_connection();
        for signal in signals {
            let pid = i32::try_from(child.id()).expect("the child pid fits in i32");
            let _sent = rustix::process::kill_process(
                rustix::process::Pid::from_raw(pid).expect("the child pid is valid"),
                *signal,
            );
            thread::sleep(SIGNAL_GAP);
        }
        let deadline = Instant::now() + CHILD_LIMIT;
        loop {
            match child.try_wait() {
                Ok(Some(_status)) => break,
                Ok(None) => {}
                Err(error) => panic!("waiting for the isolated run failed: {error}"),
            }
            if Instant::now() >= deadline {
                let _killed = child.kill();
                panic!("the isolated run did not stop within its limit");
            }
            thread::sleep(Duration::from_millis(10));
        }
        let output = child
            .wait_with_output()
            .expect("the isolated run output is captured");
        SignalOutput::from_process_output(output, held_before_delivery)
    }
}
