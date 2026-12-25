//! Helpers that turn command-line arguments into values the run workflow uses.
//!
//! Three concerns live here: trimming an override before it reaches a request,
//! rejecting arguments that are unsafe to send over SSH, and joining the rest
//! into one remote command line. They are separate from [`crate::CliError`]
//! because each is a pure function of its arguments, with no state and no I/O,
//! so they can be tested without constructing a backend.

use shell_escape::unix::escape;

use crate::{CliError, cli::RunCommand};

/// Trims `value`, rejecting it when nothing remains.
///
/// For example, `" DEV1-M "` becomes `DEV1-M` and `"  "` is rejected for
/// `field`.
pub(crate) fn parse_override(field: &'static str, value: &str) -> Result<String, CliError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CliError::InvalidOverride {
            field,
            message: String::from("must not be empty or whitespace"),
        });
    }
    Ok(trimmed.to_owned())
}

/// Joins `args` into one shell command, quoting each argument with
/// `shell_escape` so the remote shell sees the original words.
///
/// For example, `["echo", "a b"]` becomes `echo 'a b'`.
pub(crate) fn render_remote_command(args: &[String]) -> String {
    let mut result = String::new();
    let mut first = true;

    for arg in args {
        if first {
            first = false;
        } else {
            result.push(' ');
        }

        let escaped = escape(arg.as_str().into());
        result.push_str(escaped.as_ref());
    }

    result
}

/// Rejects arguments containing ASCII control characters (0x00-0x1F and
/// 0x7F), which are not safe to send in the remote command line.
///
/// For example, `["echo", "ok"]` passes while `["echo", "a\nb"]` returns
/// [`CliError::InvalidCommand`], because a newline would let a caller inject a
/// second command into the remote shell line.
pub(crate) fn validate_command_args(args: &[String]) -> Result<(), CliError> {
    for arg in args {
        if arg
            .chars()
            .any(|ch| matches!(ch, '\u{0000}'..='\u{001F}' | '\u{007F}'))
        {
            return Err(CliError::InvalidCommand(String::from(concat!(
                "command arguments must not contain control characters (ASCII ",
                "0x00-0x1F or 0x7F, e.g. newline, carriage return, tab, NUL)"
            ))));
        }
    }
    Ok(())
}

/// Applies `--instance-type`, `--image`, and cloud-init flags to `request`.
///
/// Only flags that were supplied change the request. The cloud-init flags
/// replace any user-data from configuration.
///
/// For example, passing only `--image` changes the image label and leaves the
/// instance type untouched, while `--instance-type "  "` returns
/// [`CliError::InvalidOverride`] naming that flag.
pub(crate) fn apply_instance_overrides_with(
    request: &mut mriya::InstanceRequest,
    args: &RunCommand,
    env: &impl mockable::Env,
) -> Result<(), CliError> {
    if let Some(instance_type) = args.instance_type.as_deref() {
        request.instance_type = parse_override("--instance-type", instance_type)?;
    }

    if let Some(image) = args.image.as_deref() {
        request.image_label = parse_override("--image", image)?;
    }

    if args.cloud_init.is_some() || args.cloud_init_file.is_some() {
        request.cloud_init_user_data = resolve_cloud_init_for_run_with(args, env)?;
    }

    Ok(())
}

/// Resolves the cloud-init flags into user-data, rewording each failure in
/// terms of the CLI flag names.
///
/// A `~/` path expands through `env`, so the caller controls where `HOME`
/// comes from. For example, `--cloud-init "#cloud-config"` yields that
/// payload, while passing both `--cloud-init` and `--cloud-init-file` returns
/// [`CliError::InvalidCloudInit`] naming both flags.
fn resolve_cloud_init_for_run_with(
    args: &RunCommand,
    env: &impl mockable::Env,
) -> Result<Option<String>, CliError> {
    mriya::cloud_init::resolve_cloud_init_user_data_with_env(
        args.cloud_init.as_deref(),
        args.cloud_init_file.as_deref(),
        env,
    )
    .map_err(|err| match err {
        mriya::cloud_init::CloudInitError::BothProvided => CliError::InvalidCloudInit(
            String::from("provide only one of --cloud-init or --cloud-init-file"),
        ),
        mriya::cloud_init::CloudInitError::InlineEmpty => {
            CliError::InvalidCloudInit(String::from("--cloud-init must not be empty or whitespace"))
        }
        mriya::cloud_init::CloudInitError::FilePathEmpty => CliError::InvalidCloudInit(
            String::from("--cloud-init-file must not be empty or whitespace"),
        ),
        mriya::cloud_init::CloudInitError::FileEmpty => {
            CliError::InvalidCloudInit(String::from("--cloud-init-file must not be empty"))
        }
        mriya::cloud_init::CloudInitError::FileRead { path, message } => {
            CliError::InvalidCloudInit(format!(
                "failed to read --cloud-init-file {path}: {message}"
            ))
        }
        mriya::cloud_init::CloudInitError::HomeUnavailable { path } => {
            CliError::InvalidCloudInit(format!(
                concat!(
                    "cannot expand --cloud-init-file {path}: HOME is set to a value that is ",
                    "not valid UTF-8; set HOME to a UTF-8 directory or pass an absolute path"
                ),
                path = path
            ))
        }
    })
}
