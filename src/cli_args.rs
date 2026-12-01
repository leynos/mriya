//! Helpers that turn command-line arguments into values the run workflow uses.
//!
//! Three concerns live here: trimming an override before it reaches a request,
//! rejecting arguments that are unsafe to send over SSH, and joining the rest
//! into one remote command line. They are separate from [`crate::CliError`]
//! because each is a pure function of its arguments, with no state and no I/O,
//! so they can be tested without constructing a backend.

use camino::Utf8PathBuf;
use shell_escape::unix::escape;

use crate::{CliError, cli::OrderedArm};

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

/// One named source a comparison runs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompareArmSpec {
    /// Arm name, used as its remote directory and manifest label.
    pub(crate) name: String,
    /// Where the arm's tree comes from.
    pub(crate) source: CompareArmSource,
}

/// Where a comparison arm's tree comes from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CompareArmSource {
    /// A committed ref, resolved and materialized by the library.
    Ref(String),
    /// A working tree, staged through the syncer.
    WorkingTree(Utf8PathBuf),
}

/// Parses the repeatable `--ref NAME=REF` and `--source NAME=PATH` flags into
/// exactly two uniquely named arms.
///
/// Both flag families are merged by the position each value was declared at,
/// because that order defines which arm is A and which is B for the schedule.
///
/// # Errors
///
/// Returns [`CliError::InvalidOverride`] when an entry is not `NAME=VALUE`, a
/// name is empty or contains a character that is unsafe in a remote directory,
/// a ref is empty or begins with `-`, or the total is not exactly two.
pub(crate) fn parse_compare_arms(
    refs: &[OrderedArm],
    sources: &[OrderedArm],
) -> Result<Vec<CompareArmSpec>, CliError> {
    let mut declared = refs
        .iter()
        .map(|arm| (arm.order, DeclaredKind::Ref, arm.text.as_str()))
        .chain(
            sources
                .iter()
                .map(|arm| (arm.order, DeclaredKind::Source, arm.text.as_str())),
        )
        .collect::<Vec<_>>();
    declared.sort_by_key(|(order, ..)| *order);

    let mut arms = Vec::with_capacity(declared.len());
    for (_, kind, text) in declared {
        let field = kind.field();
        let (name, value) = split_named_arm(field, text)?;
        let source = match kind {
            DeclaredKind::Ref => {
                if value.starts_with('-') {
                    return Err(CliError::InvalidOverride {
                        field: "--ref",
                        message: String::from("the ref must not begin with '-'"),
                    });
                }
                CompareArmSource::Ref(value)
            }
            DeclaredKind::Source => CompareArmSource::WorkingTree(Utf8PathBuf::from(value)),
        };
        arms.push(CompareArmSpec { name, source });
    }

    if arms.len() != 2 {
        return Err(CliError::InvalidOverride {
            field: "compare",
            message: format!(
                "exactly two arms are required (one --ref or --source entry each), got {}",
                arms.len()
            ),
        });
    }
    let first = arms.first().map(|arm| arm.name.as_str());
    let second = arms.get(1).map(|arm| arm.name.as_str());
    if first == second {
        return Err(CliError::InvalidOverride {
            field: "compare",
            message: format!(
                "arm names must be unique, got `{}` twice",
                first.unwrap_or_default()
            ),
        });
    }
    Ok(arms)
}

/// Which arm flag a declaration used, before its value is validated.
#[derive(Clone, Copy)]
enum DeclaredKind {
    /// A `--ref NAME=REF` declaration.
    Ref,
    /// A `--source NAME=PATH` declaration.
    Source,
}

impl DeclaredKind {
    /// Returns the flag name used in validation messages.
    const fn field(self) -> &'static str {
        match self {
            Self::Ref => "--ref",
            Self::Source => "--source",
        }
    }
}

/// Splits one `NAME=VALUE` arm entry and validates the name.
fn split_named_arm(field: &'static str, entry: &str) -> Result<(String, String), CliError> {
    let Some((raw_name, raw_value)) = entry.split_once('=') else {
        return Err(CliError::InvalidOverride {
            field,
            message: format!("expected NAME=VALUE, got `{entry}`"),
        });
    };
    let name = raw_name.trim();
    if name.is_empty() {
        return Err(CliError::InvalidOverride {
            field,
            message: String::from("the arm name must not be empty"),
        });
    }
    if !name
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
    {
        return Err(CliError::InvalidOverride {
            field,
            message: format!(
                "arm name `{name}` must contain only ASCII letters, digits, '-' or '_'"
            ),
        });
    }
    if raw_value.trim().is_empty() {
        return Err(CliError::InvalidOverride {
            field,
            message: format!("the value for arm `{name}` must not be empty"),
        });
    }
    // A working-tree path may legitimately end in whitespace, so only the
    // emptiness check trims; the value the caller supplied is preserved.
    Ok((name.to_owned(), raw_value.to_owned()))
}

/// Validates the pair count.
///
/// # Errors
///
/// Returns [`CliError::InvalidOverride`] when fewer than five pairs were
/// requested: the measurement contract requires five alternating repetitions
/// before a comparison is considered evidence.
pub(crate) fn validate_compare_pairs(pairs: u32) -> Result<u32, CliError> {
    if pairs < 5 {
        return Err(CliError::InvalidOverride {
            field: "--pairs",
            message: format!("at least five alternating pairs are required, got {pairs}"),
        });
    }
    Ok(pairs)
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
