//! Pinning the files an attempt actually transfers.
//!
//! The record must name what the build sees, not only what Git indexes. These
//! helpers ask rsync for the transfer list using the same `.gitignore` filter
//! the real transfer uses, then hash those paths and their contents.

use camino::Utf8PathBuf;

use super::{
    ids::{GitArguments, RemoteUrl},
    scaleway_driver::DriverResult,
    scaleway_facts::redact_remote,
};
use crate::bench::record::TreePin;

/// Builds the tree pin from the repository the campaign runs in.
///
/// # Errors
///
/// Returns a message when the repository state cannot be read, because a record
/// that guessed its revision would be evidence of nothing.
pub(crate) fn tree_pin(source: &Utf8PathBuf, rsync_bin: &str) -> DriverResult<TreePin> {
    let commit = git_output(source, &GitArguments(&["rev-parse", "HEAD"]))?;
    let remote = git_output(
        source,
        &GitArguments(&["config", "--get", "remote.origin.url"]),
    )
    .unwrap_or_default();
    // A status that could not be read is not an empty status: an empty one
    // would claim a clean tree the harness never established.
    let status = git_output(
        source,
        &GitArguments(&["status", "--porcelain", "--untracked-files=all"]),
    )?;
    let transferred = transfer_listing(source, rsync_bin)?;
    let file_count = u64::try_from(transferred.len()).unwrap_or(u64::MAX);
    let size_bytes = transferred
        .iter()
        .fold(0_u64, |total, (_, size, _)| total.saturating_add(*size));
    Ok(TreePin {
        remote: redact_remote(&RemoteUrl(&remote)),
        commit,
        tree_digest: content_digest(source, &transferred)?,
        dirty: !status.trim().is_empty(),
        size_bytes,
        file_count,
    })
}

/// Lists the files rsync would transfer, with their sizes.
///
/// The rsync filter is the same `.gitignore` filter the real transfer uses, so
/// a file excluded only by Git's global or repository excludes is still
/// counted and hashed here.
fn transfer_listing(
    source: &Utf8PathBuf,
    rsync_bin: &str,
) -> DriverResult<Vec<(String, u64, String)>> {
    let destination = format!("{source}/.mriya-bench-transfer-list/");
    let output = std::process::Command::new(rsync_bin)
        .args([
            "-an",
            "--out-format=%n\t%l\t%L",
            "--filter=:- .gitignore",
            "--exclude",
            ".git/",
            &format!("{source}/"),
            &destination,
        ])
        .output()
        .map_err(|err| format!("rsync listing: {err}"))?;
    if !output.status.success() {
        return Err(format!(
            "rsync listing failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(parse_transfer_line)
        .collect())
}

/// Reads one rsync listing line, ignoring directories and unparsable lines.
fn parse_transfer_line(line: &str) -> Option<(String, u64, String)> {
    let mut fields = line.split('\t');
    let raw_name = fields.next()?;
    let raw_size = fields.next()?;
    let link_target = fields.next().unwrap_or_default();
    let name = raw_name.strip_prefix("./").unwrap_or(raw_name);
    let size = raw_size.parse::<u64>().ok()?;
    is_transferable(name).then(|| (name.to_owned(), size, link_target.to_owned()))
}

/// Returns whether a listed path is a transferred file rather than metadata.
fn is_transferable(name: &str) -> bool {
    !name.is_empty() && !name.ends_with('/') && name != ".git" && !name.starts_with(".git/")
}

/// Hashes the paths and contents of the files a transfer would send.
fn content_digest(source: &Utf8PathBuf, files: &[(String, u64, String)]) -> DriverResult<String> {
    let paths = files
        .iter()
        .map(|(name, ..)| name.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let hashes = git_output_with_input(
        source,
        &GitArguments(&["hash-object", "--stdin-paths"]),
        &paths,
    )?;
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for ((name, _, link), blob) in files.iter().zip(hashes.lines()) {
        for byte in name
            .bytes()
            .chain(std::iter::once(0))
            .chain(link.bytes())
            .chain(std::iter::once(0))
            .chain(blob.bytes())
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Ok(format!("content-fnv64:{hash:016x}"))
}

/// Returns one `git` invocation's trimmed standard output.
pub(super) fn git_output(source: &Utf8PathBuf, args: &GitArguments<'_>) -> DriverResult<String> {
    let output = std::process::Command::new("git")
        .args(args.0)
        .current_dir(source.as_std_path())
        .output()
        .map_err(|err| format!("git {}: {err}", args.0.join(" ")))?;
    if !output.status.success() {
        return Err(format!(
            "git {} failed: {}",
            args.0.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Runs one `git` invocation with standard input and returns its trimmed output.
///
/// Standard input is written from a separate thread while the process output
/// is drained. `git hash-object --stdin-paths` streams hashes back as it reads
/// paths; writing the whole path list before reading would fill both pipes and
/// deadlock on a large tree.
fn git_output_with_input(
    source: &Utf8PathBuf,
    args: &GitArguments<'_>,
    input: &str,
) -> DriverResult<String> {
    use std::io::Write as _;
    let mut child = std::process::Command::new("git")
        .args(args.0)
        .current_dir(source.as_std_path())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|err| format!("git {}: {err}", args.0.join(" ")))?;
    let Some(mut stdin) = child.stdin.take() else {
        return Err(format!(
            "git {}: standard input was not piped",
            args.0.join(" ")
        ));
    };
    let payload = input.to_owned();
    let writer = std::thread::spawn(move || stdin.write_all(payload.as_bytes()));
    let output = child
        .wait_with_output()
        .map_err(|err| format!("git {}: {err}", args.0.join(" ")))?;
    let written = writer
        .join()
        .map_err(|_| format!("git {}: stdin writer panicked", args.0.join(" ")))?;
    if !output.status.success() {
        // A git failure may close stdin before reading it, so its status is
        // more informative than the writer's resulting pipe error.
        return Err(format!(
            "git {} failed: {}",
            args.0.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if let Err(err) = written {
        return Err(format!("git {}: {err}", args.0.join(" ")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
#[path = "tree_pin_tests.rs"]
mod tests;
