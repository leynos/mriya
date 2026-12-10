//! Command-line scanning for configuration flags.

use std::ffi::OsStr;

/// Long CLI flag generated for `default_volume_id`.
const VOLUME_ID_CLI_FLAG: &str = "--default-volume-id";
/// The same flag with an inline value.
const VOLUME_ID_CLI_FLAG_EQ: &str = "--default-volume-id=";

/// Reports whether `args` name the volume ID on the command line.
///
/// Only the presence of the flag matters here; the derived loader has already
/// parsed and validated its value. Arguments after a `--` separator belong to
/// the remote command, so they are not options for this process even when they
/// spell the same flag.
///
/// For example, `["mriya", "run", "--default-volume-id", "id"]` and
/// `["mriya", "run", "--default-volume-id=id"]` both report `true`, while
/// `["mriya", "run", "--", "--default-volume-id", "id"]` reports `false`.
pub(super) fn volume_id_flag_present<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    args.into_iter()
        .skip(1)
        .take_while(|argument| argument.as_ref() != OsStr::new("--"))
        .any(|argument| {
            let flag = argument.as_ref().to_string_lossy();
            flag == VOLUME_ID_CLI_FLAG || flag.starts_with(VOLUME_ID_CLI_FLAG_EQ)
        })
}
