//! SSH command execution for the syncer.
//!
//! The remote-command surface lives here so the synchronizer module stays
//! focused on rsync and destination selection.

use std::{ffi::OsString, time::Duration};

use mockable::DefaultEnv;

use super::{CacheRouting, CommandRunner, RemoteCommandOutput, SyncError, Syncer};
use crate::backend::InstanceNetworking;

/// Formats a remaining duration as the argument GNU `timeout` accepts.
///
/// The value is truncated to milliseconds so rounding can never grant more
/// time than remains. A sub-millisecond remainder becomes 1 ms, because
/// `timeout 0` disables the timeout entirely rather than expiring at once.
fn timeout_seconds(limit: Duration) -> String {
    // GNU `timeout` accepts fractional seconds, so a positive remainder keeps
    // its own precision; only a spent budget is special-cased by the caller.
    let seconds = limit.as_secs();
    let millis = limit.subsec_millis();
    let micros = limit.subsec_micros();
    if seconds == 0 && millis == 0 {
        // Sub-millisecond budgets are expressed in microseconds so the bound
        // is never rounded up past the deadline.
        return format!("0.{micros:06}");
    }
    format!("{seconds}.{millis:03}")
}

impl<R: CommandRunner> Syncer<R> {
    /// Executes `remote_command` over SSH and returns the remote exit code.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command from the
    /// configured [`CommandRunner`].
    ///
    /// # Security
    ///
    /// `remote_command` is not escaped; only the working directory component is
    /// shell-escaped. Ensure any caller-provided arguments are validated or
    /// quoted upstream.
    pub fn run_remote(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.run_remote_with_cache(networking, remote_command, &CacheRouting::Unconfigured)
    }

    /// Executes `remote_command` over SSH with the requested cache routing.
    ///
    /// A caller that attached a configured cache passes
    /// [`CacheRouting::Required`] with the device it verified. The preamble
    /// then fails closed when the path's source is no longer that device, so
    /// build output cannot be silently redirected onto the root filesystem. A
    /// run without a configured cache keeps the guarded historical preamble.
    ///
    /// # Parameters
    ///
    /// - `networking`: public address and SSH port of the instance.
    /// - `remote_command`: command to execute after the optional cache prefix.
    /// - `routing`: whether the command requires a verified cache mount.
    ///
    /// # Returns
    ///
    /// The remote exit code and captured streams.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command.
    ///
    /// # Security
    ///
    /// `remote_command` is not escaped; only the working directory component is
    /// shell-escaped. Ensure any caller-provided arguments are validated or
    /// quoted upstream.
    pub fn run_remote_with_cache(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        routing: &CacheRouting,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let remote_cmd_wrapped = self.build_remote_command(remote_command, routing);
        self.execute_ssh(networking, &remote_cmd_wrapped)
    }

    /// Executes `remote_command` over SSH, killing the local client after
    /// `limit`.
    ///
    /// `timeout` prefixes the SSH invocation, so a session that stays
    /// responsive while the remote shell never runs the command cannot block
    /// the caller past the limit. A killed session reports status 124.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the bounded command.
    ///
    /// # Security
    ///
    /// `remote_command` is not escaped; only the working directory component is
    /// shell-escaped.
    pub fn run_remote_with_timeout(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
        limit: Duration,
    ) -> Result<RemoteCommandOutput, SyncError> {
        if limit.as_micros() == 0 {
            // The deadline has passed (or is below `timeout`'s resolution);
            // report a timeout-shaped result rather than launching a process
            // that can only overrun it.
            return Ok(RemoteCommandOutput {
                exit_code: Some(124),
                stdout: String::new(),
                stderr: String::new(),
            });
        }
        let args = self.build_ssh_args(networking, remote_command, &DefaultEnv)?;
        // A fractional bound preserves the remaining budget; rounding up to a
        // whole second would let a call overrun its deadline by up to a second.
        let seconds = timeout_seconds(limit);
        let mut bounded = Vec::with_capacity(args.len() + 2);
        bounded.push(OsString::from(seconds));
        bounded.push(OsString::from(&self.config.ssh_bin));
        bounded.extend(args);
        let output = self.runner.run("timeout", &bounded)?;
        Ok(RemoteCommandOutput {
            exit_code: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    /// Executes `remote_command` over SSH without applying the working
    /// directory prefix or cache routing preamble.
    ///
    /// # Errors
    ///
    /// Propagates any failure to spawn or execute the SSH command from the
    /// configured [`CommandRunner`].
    ///
    /// # Security
    ///
    /// `remote_command` is passed verbatim to the SSH client. Ensure any
    /// caller-provided arguments are validated or quoted upstream.
    pub fn run_remote_raw(
        &self,
        networking: &InstanceNetworking,
        remote_command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        self.execute_ssh(networking, remote_command)
    }

    /// Runs `command` over ssh and captures its output.
    fn execute_ssh(
        &self,
        networking: &InstanceNetworking,
        command: &str,
    ) -> Result<RemoteCommandOutput, SyncError> {
        let args = self.build_ssh_args(networking, command, &DefaultEnv)?;
        let output = self.runner.run(&self.config.ssh_bin, &args)?;

        Ok(RemoteCommandOutput {
            exit_code: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

#[cfg(test)]
mod timeout_tests {
    //! Unit tests for the fractional timeout argument.

    use std::time::Duration;

    use super::timeout_seconds;

    #[test]
    fn sub_millisecond_budgets_keep_their_precision() {
        assert_eq!(timeout_seconds(Duration::from_micros(100)), "0.000100");
        assert_eq!(timeout_seconds(Duration::from_micros(999)), "0.000999");
    }

    #[test]
    fn millisecond_budgets_are_truncated_not_rounded_up() {
        // 1.9 ms must not become 2 ms; the bound never exceeds the deadline.
        assert_eq!(timeout_seconds(Duration::from_micros(1_900)), "0.001");
        assert_eq!(timeout_seconds(Duration::from_millis(250)), "0.250");
    }
}
