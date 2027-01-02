//! Guest digest command construction and staging cleanup.
//!
//! The guest produces one NUL-delimited SHA-256 listing per declared path by
//! walking from a descriptor-anchored workspace root and hashing each regular
//! file through a no-follow descriptor. The workspace wrapper anchors the shell
//! to the opened workspace root and rejects a symlink or replaced root before
//! this command runs. The walk starts at that root and never follows symlinks:
//! an uncleared component is detected as a symlink before any file beneath it
//! is hashed, and a symlink that appears during hashing is rejected with
//! [`SYMLINK_COMPONENT_STATUS`](super::precheck::SYMLINK_COMPONENT_STATUS). The
//! walk is pruned to the declared path's subtree, so unrelated workspace
//! directories are not traversed and the boundary decision is part of the same
//! command that hashes the files.
//!
//! Every collection run owns a unique guest directory under `/tmp`, created
//! exclusively before any listing is written and removed after the run. A
//! listing therefore cannot collide with a declared path, even when the remote
//! workspace is `/tmp` itself. The listing is fetched into a hidden staging
//! directory below the collection destination, read back and parsed, and the
//! staging directory is removed before the declared-path transfer starts.

use std::time::Duration;

use camino::Utf8Path;
use cap_std::{ambient_authority, fs_utf8::Dir};
use shell_escape::unix::escape;
use uuid::Uuid;

use super::{CollectPath, precheck, spec::STAGING_DIRECTORY_NAME};

/// Returns a fresh guest directory path for one collection run.
///
/// The random suffix makes the path unguessable, so a declared path relative
/// to `/tmp` cannot resolve to a listing location.
pub(super) fn guest_directory() -> String {
    format!("/tmp/mriya-collect-{}", Uuid::new_v4().simple())
}

/// Builds the guest command that creates `directory` exclusively.
///
/// `mkdir` without `-p` fails when the path already exists, so a collision
/// cannot silently reuse another run's directory.
pub(super) fn setup_command(directory: &str) -> String {
    format!("mkdir -- {}", escape(directory.into()))
}

/// Builds the guest command that removes `directory` and its listings.
///
/// Cleanup is best-effort: the run has already produced its report, so a
/// failure to remove the temporary directory must not change the outcome.
pub(super) fn cleanup_command(directory: &str) -> String {
    format!("rm -rf -- {}", escape(directory.into()))
}

/// Returns the guest digest file path for the path at `index`.
pub(super) fn digest_file_path(directory: &str, index: usize) -> String {
    format!("{directory}/{index}.sha256")
}

/// Shell program run by `find -execdir` to hash each regular file through a
/// no-follow descriptor and report symlinks that appear during the walk.
///
/// `find` physically traverses directories (opening them with `O_NOFOLLOW`)
/// and starts `-execdir` children in a directory descriptor it still holds.
/// The script resolves its inherited cwd against the guard's `/proc/self/fd/9`
/// root, rejects a cwd outside that root, streams each file with
/// `dd iflag=nofollow,nonblock` directly into `sha256sum` through a pipe, and
/// checks the leaf again after hashing, so a symlink swapped in before or
/// during hashing cannot redirect a read. Streaming avoids a file-sized
/// temporary copy in the guest temporary directory, which matters for large
/// profiler outputs. The `dd` exit status is reported on descriptor 3 because
/// the shell's pipeline status is `sha256sum`'s; output is NUL-delimited so
/// names with spaces, quotes or newlines stay literal.
const DIGEST_EXEC_SCRIPT: &str = concat!(
    "marker=$1; shift; ",
    "if cwd=$(realpath --relative-to=/proc/self/fd/9 -- /proc/self/cwd 2>/dev/null); then :; ",
    "else printf 'unknown\\n' >> \"$marker\"; exit 42; fi; ",
    "case \"$cwd\" in \"\"|/|..|../*) printf '%s\\n' \"$cwd\" >> \"$marker\"; exit 42;; esac; ",
    "if [ \"$cwd\" = \".\" ]; then prefix=.; else prefix=\"./$cwd\"; fi; ",
    "for f in \"$@\"; do name=${f#./}; ",
    "if [ \"$name\" = .. ] || [ \"$name\" = . ]; then continue; fi; ",
    "if [ -L \"$f\" ]; then printf '%s\\n' \"$prefix/$name\" >> \"$marker\"; exit 42; fi; ",
    "result=$( { { if dd if=\"$f\" iflag=nofollow,nonblock bs=1048576 status=none; ",
    "then printf 'ok\\n' >&3; else status=$?; printf 'fail:%s\\n' \"$status\" >&3; fi; } ",
    "| sha256sum; } 3>&1 ) || { ",
    "if [ -L \"$f\" ]; then printf '%s\\n' \"$prefix/$name\" >> \"$marker\"; exit 42; fi; ",
    "exit 1; }; ",
    "nl='\n'; status=; digest=; old_ifs=$IFS; IFS=$nl; ",
    "for line in $result; do case \"$line\" in ",
    "ok) status=ok;; fail:*) status=fail;; *) digest=${line%% *};; esac; done; IFS=$old_ifs; ",
    "if [ \"$status\" != ok ] || [ -z \"$digest\" ]; then ",
    "if [ -L \"$f\" ]; then printf '%s\\n' \"$prefix/$name\" >> \"$marker\"; exit 42; fi; ",
    "exit 1; fi; ",
    "if [ -L \"$f\" ]; then printf '%s\\n' \"$prefix/$name\" >> \"$marker\"; exit 42; fi; ",
    "printf '%s  %s/%s\\0' \"$digest\" \"$prefix\" \"$name\"; done"
);

/// Builds the guest command that writes the SHA-256 listing to `remote_digest`.
///
/// The command walks from the workspace root without following symlinks,
/// pruning everything outside the declared path. Every cumulative prefix of
/// the path is checked with `-type l` during that walk, and the first symlink
/// writes its path to a marker file and stops with
/// [`SYMLINK_COMPONENT_STATUS`](super::precheck::SYMLINK_COMPONENT_STATUS).
/// Regular files are hashed by a `find -execdir` shell program that verifies
/// its directory descriptor is inside the guarded root, opens each file with a
/// no-follow descriptor and rechecks for a leaf replacement. The `find`
/// expression escapes the path patterns so names with spaces, quotes, wildcard
/// characters and leading dashes stay literal.
pub(super) fn digest_command(path: &CollectPath, remote_digest: &str) -> String {
    let digest = escape(remote_digest.into());
    let marker = escape(format!("{remote_digest}.symlink").into());
    let expression = find_expression(path);
    format!(
        concat!(
            "marker={marker}; rm -f -- \"$marker\"; ",
            "{expression} > {digest}; ",
            "status=$?; ",
            "if [ -s \"$marker\" ]; then ",
            "printf 'mriya: symbolic link component: ' >&2; ",
            "cat -- \"$marker\" >&2; ",
            "exit {status}; ",
            "fi; ",
            "exit \"$status\""
        ),
        marker = marker,
        expression = expression,
        digest = digest,
        status = precheck::SYMLINK_COMPONENT_STATUS,
    )
}

/// Builds the `find` expression that hashes `path` or records a symlink.
///
/// The expression prunes every entry outside the declared subtree, checks
/// every cumulative prefix for a symbolic link before hashing anything below
/// it, and hashes only regular files inside the subtree using the
/// no-follow `-execdir` script.
fn find_expression(path: &CollectPath) -> String {
    let path_pattern = find_path_escape(path.as_str());
    let subtree = escape(format!("./{path_pattern}").into());
    let subtree_children = escape(format!("./{path_pattern}/*").into());
    let prefixes: Vec<String> = precheck::cumulative_prefixes(path)
        .into_iter()
        .map(|prefix| {
            format!(
                "-path {}",
                escape(format!("./{}", find_path_escape(&prefix)).into())
            )
        })
        .collect();
    let prefix_branches = prefixes.join(" -o ");
    let mut traverse = prefixes.clone();
    traverse.push(format!("-path {subtree_children}"));
    let traverse_branches = traverse.join(" -o ");
    let script = escape(DIGEST_EXEC_SCRIPT.into());
    format!(
        concat!(
            "find . -mindepth 1 ",
            "\\( \\( {prefix_branches} \\) -type l -fprint \"$marker\" -quit \\) -o ",
            "\\( ! \\( {traverse_branches} \\) -prune \\) -o ",
            "\\( \\( -path {subtree} -o -path {subtree_children} \\) -type f ",
            "-execdir sh -c {script} sh \"$marker\" {{}} + \\)"
        ),
        prefix_branches = prefix_branches,
        traverse_branches = traverse_branches,
        subtree = subtree,
        subtree_children = subtree_children,
        script = script,
    )
}

/// Escapes a relative path for GNU `find`'s `-path` pattern.
///
/// `find` treats `*`, `?` and `[` as pattern metacharacters and a backslash as
/// the escape. [`CollectPath`] rejects backslashes, so escaping the
/// metacharacters yields one literal path pattern.
fn find_path_escape(path: &str) -> String {
    let mut escaped = String::with_capacity(path.len());
    for character in path.chars() {
        if matches!(character, '*' | '?' | '[' | ']') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// Removes the staging directory, tolerating its absence.
pub(super) fn remove_staging(destination: &Utf8Path) -> std::io::Result<()> {
    let root = Dir::open_ambient_dir(destination, ambient_authority())?;
    match root.remove_dir_all(STAGING_DIRECTORY_NAME) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Converts a duration to nanoseconds, saturating at `u64::MAX`.
pub(super) fn elapsed_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    //! Command construction tests for the guest digest step.

    use super::{digest_command, digest_file_path, setup_command};
    use crate::collect::CollectPath;

    /// The digest redirect target is shell-escaped when it contains spaces.
    #[test]
    fn digest_command_escapes_the_redirect_target() {
        let path = CollectPath::parse("results dir").expect("valid path");

        let command = digest_command(&path, "/tmp/collect dir/0.sha256");

        assert!(
            command.contains("> '/tmp/collect dir/0.sha256'"),
            "the redirect target must be one quoted operand: {command}"
        );
    }

    /// The digest walks from the workspace root and rejects symlink components.
    #[test]
    fn digest_command_walks_from_the_root_and_checks_every_prefix() {
        let path = CollectPath::parse("results/link/file.txt").expect("valid path");

        let command = digest_command(&path, "/tmp/collect/0.sha256");

        assert!(command.contains("find . -mindepth 1"), "{command}");
        assert!(command.contains("-path ./results -o"), "{command}");
        assert!(command.contains("-path ./results/link -o"), "{command}");
        assert!(command.contains("-type l -fprint"), "{command}");
        assert!(command.contains("-execdir sh -c"), "{command}");
        assert!(command.contains("iflag=nofollow,nonblock"), "{command}");
        assert!(command.contains("exit 42"), "{command}");
    }

    /// A per-index path keeps the digest listings under the run directory.
    #[test]
    fn digest_paths_are_placed_under_the_run_directory() {
        assert_eq!(
            digest_file_path("/tmp/mriya-collect-abc", 2),
            "/tmp/mriya-collect-abc/2.sha256"
        );
    }

    /// The setup command refuses to reuse an existing directory.
    #[test]
    fn setup_command_uses_exclusive_mkdir() {
        assert_eq!(
            setup_command("/tmp/mriya-collect-abc"),
            "mkdir -- /tmp/mriya-collect-abc"
        );
    }
}
