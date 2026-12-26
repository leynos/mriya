//! Rendering of the key-installation shell script.
//!
//! The live probe for issue #180 showed that a first-boot shell script
//! installing the public key works for both `root` and `ubuntu`, while the
//! cloud-config `ssh_authorized_keys` route failed for `root`. The script is
//! therefore the verified single-part user-data payload, and the same script is
//! rendered here and documented in the user guide.
//!
//! The script is generated from a public key line and a list of accounts. It
//! uses only POSIX `sh` builtins plus `getent`, `mkdir`, `chmod`, `chown`,
//! `grep`, `cut` and `tail`, which every Ubuntu cloud image provides. The
//! `tail -c 1` check detects an `authorized_keys` file whose last line has no
//! trailing newline, so a newly appended key cannot become part of a comment
//! line that OpenSSH ignores.

use std::borrow::Cow;

use shell_escape::unix::escape;

/// Shell name for the script's interpreter line.
const SHELL: &str = "#!/bin/sh";
/// Fail-fast preamble shared by every rendered script.
const PREAMBLE: &str = "set -eu";
/// Marker used to recognize an already-installed key so a re-run is harmless.
const INSTALLED_MARKER: &str = "mriya ephemeral key already installed";

/// Accounts the key script installs the public key for.
///
/// `root` is always included because the default configuration authenticates
/// as `root`; a configured `ssh_user` is added when it differs, so a run
/// configured for `ubuntu` works with the same script. The list keeps
/// duplicates out and is sorted so the rendered script is deterministic.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyAccounts {
    /// Accounts to install the key for, always including `root`.
    accounts: Vec<String>,
}

impl KeyAccounts {
    /// Builds the account list for a configured SSH user.
    ///
    /// For example, `root` yields only `root`, while `ubuntu` yields `root`
    /// and `ubuntu`, in that order.
    #[must_use]
    pub fn for_user(ssh_user: &str) -> Self {
        let mut accounts = vec![String::from("root")];
        let trimmed = ssh_user.trim();
        if !trimmed.is_empty() && trimmed != "root" {
            accounts.push(trimmed.to_owned());
        }
        Self { accounts }
    }

    /// Returns the accounts in installation order.
    #[must_use]
    pub fn accounts(&self) -> &[String] { &self.accounts }
}

/// Renders the key-installation script for `authorized_key` and `accounts`.
///
/// The script:
///
/// - resolves each account's home directory through `getent passwd`;
/// - exits non-zero with a message when an account does not exist;
/// - creates `.ssh` with mode `700`;
/// - appends the public key line only if it is not already present, adding a separating newline
///   first when the file lacks one;
/// - sets `authorized_keys` to mode `600`;
/// - changes the owner of `.ssh` and `authorized_keys` to the account.
///
/// # Examples
///
/// ```
/// use mriya::ssh_access::{KeyAccounts, render_install_script};
///
/// let script = render_install_script(
///     "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExample mriya-ephemeral-1234",
///     &KeyAccounts::for_user("ubuntu"),
/// );
/// assert!(script.starts_with("#!/bin/sh\nset -eu\n"));
/// assert!(script.contains("getent passwd ubuntu"));
/// ```
#[must_use]
pub fn render_install_script(authorized_key: &str, accounts: &KeyAccounts) -> String {
    let mut script = String::new();
    script.push_str(SHELL);
    script.push('\n');
    script.push_str(PREAMBLE);
    script.push('\n');

    let key = escape(Cow::Borrowed(authorized_key.trim()));
    for account in accounts.accounts() {
        script.push_str(&render_account_block(account, key.as_ref()));
    }
    script
}

/// Renders one account's installation block.
fn render_account_block(account: &str, escaped_key: &str) -> String {
    let escaped_account = escape(Cow::Borrowed(account));
    format!(
        concat!(
            "if ! getent passwd {account} >/dev/null 2>&1; then\n",
            "  echo \"mriya: user {account} does not exist on this instance\" >&2\n",
            "  exit 1\n",
            "fi\n",
            "home=$(getent passwd {account} | cut -d: -f6)\n",
            "if [ -z \"$home\" ]; then\n",
            "  echo \"mriya: user {account} has no home directory\" >&2\n",
            "  exit 1\n",
            "fi\n",
            "ssh_dir=\"$home/.ssh\"\n",
            "authorized_keys=\"$ssh_dir/authorized_keys\"\n",
            "mkdir -p \"$ssh_dir\"\n",
            "chmod 700 \"$ssh_dir\"\n",
            "touch \"$authorized_keys\"\n",
            "if ! grep -qxF {key} \"$authorized_keys\"; then\n",
            "  if [ -s \"$authorized_keys\" ] && [ -n \"$(tail -c 1 \"$authorized_keys\")\" ]; then\n",
            "    printf '\\n' >> \"$authorized_keys\"\n",
            "  fi\n",
            "  printf '%s\\n' {key} >> \"$authorized_keys\"\n",
            "else\n",
            "  echo \"mriya: {marker}\"\n",
            "fi\n",
            "chmod 600 \"$authorized_keys\"\n",
            "chown -R {account} \"$ssh_dir\"\n",
        ),
        account = escaped_account,
        key = escaped_key,
        marker = INSTALLED_MARKER,
    )
}

#[cfg(test)]
mod tests {
    //! Unit tests for the key-installation script renderer.

    #[cfg(unix)]
    use proptest::prelude::*;

    use super::*;

    /// The public key line used by the script tests.
    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleKeyMaterial mriya-ephemeral-abc123";

    /// The script starts with the POSIX shell header and fail-fast preamble.
    #[test]
    fn the_script_starts_with_sh_and_set_eu() {
        let script = render_install_script(KEY, &KeyAccounts::for_user("root"));

        assert!(
            script.starts_with("#!/bin/sh\nset -eu\n"),
            "unexpected header: {script}"
        );
    }

    /// A `root`-only configuration renders one account block.
    #[test]
    fn root_only_renders_one_account_block() {
        let accounts = KeyAccounts::for_user("root");
        let script = render_install_script(KEY, &accounts);

        assert_eq!(accounts.accounts(), ["root"]);
        assert_eq!(script.matches("getent passwd").count(), 2, "{script}");
        assert!(script.contains("getent passwd root"), "{script}");
        assert!(!script.contains("getent passwd ubuntu"), "{script}");
    }

    /// A non-root user adds a second block after `root`.
    #[test]
    fn ubuntu_adds_a_second_account_block_after_root() {
        let accounts = KeyAccounts::for_user("ubuntu");
        let script = render_install_script(KEY, &accounts);

        assert_eq!(accounts.accounts(), ["root", "ubuntu"]);
        let root_at = script.find("getent passwd root").expect("root block");
        let ubuntu_at = script.find("getent passwd ubuntu").expect("ubuntu block");
        assert!(root_at < ubuntu_at, "root must come first: {script}");
    }

    /// The block creates and protects `.ssh` and `authorized_keys`, installs
    /// the key idempotently, and sets the owner.
    #[test]
    fn the_block_creates_protects_installs_and_chowns() {
        let script = render_install_script(KEY, &KeyAccounts::for_user("root"));

        for expected in [
            "mkdir -p \"$ssh_dir\"",
            "chmod 700 \"$ssh_dir\"",
            "touch \"$authorized_keys\"",
            "grep -qxF",
            "chmod 600 \"$authorized_keys\"",
            "chown -R root \"$ssh_dir\"",
        ] {
            assert!(script.contains(expected), "missing `{expected}`: {script}");
        }
    }

    /// A missing user exits non-zero with a message.
    #[test]
    fn a_missing_user_exits_non_zero_with_a_message() {
        let script = render_install_script(KEY, &KeyAccounts::for_user("ubuntu"));

        assert!(
            script.contains("if ! getent passwd ubuntu >/dev/null 2>&1; then"),
            "{script}"
        );
        assert!(
            script.contains("echo \"mriya: user ubuntu does not exist on this instance\" >&2"),
            "{script}"
        );
        assert!(script.contains("exit 1"), "{script}");
    }

    /// A key line with shell metacharacters is quoted as one shell word.
    #[test]
    fn a_key_line_with_shell_metacharacters_is_escaped() {
        let hostile = "ssh-ed25519 AAAA;touch /tmp/pwned mriya-ephemeral-abc123";
        let script = render_install_script(hostile, &KeyAccounts::for_user("root"));

        assert!(
            script.contains("'ssh-ed25519 AAAA;touch /tmp/pwned mriya-ephemeral-abc123'"),
            "the key line must be single-quoted: {script}"
        );
        assert!(
            !script.contains(";touch /tmp/pwned >>"),
            "the metacharacter must not become a command separator: {script}"
        );
    }

    // Any key string is escaped into one shell word that round-trips through
    // POSIX `sh` as exactly one argument, including quotes, spaces, `$`,
    // backticks and newlines.
    #[cfg(unix)]
    proptest! {
        #[test]
        fn any_key_string_round_trips_as_one_shell_word(
            key in "[\x20-\x7e\n]{0,200}",
        ) {
            const CHECK_PREFIX: &str = "if ! grep -qxF ";
            const CHECK_SUFFIX: &str = " \"$authorized_keys\"; then\n";
            let trimmed = key.trim();
            let script = render_install_script(&key, &KeyAccounts::for_user("root"));
            let word = script
                .split_once(CHECK_PREFIX)
                .and_then(|(_, rest)| rest.split_once(CHECK_SUFFIX))
                .map(|(word, _)| word)
                .expect("the script contains one key check word");

            let output = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("set -- {word}; printf '%s:%s' \"$#\" \"$1\""))
                .output()
                .expect("sh runs");
            prop_assert!(
                output.status.success(),
                "sh rejected {}: {:?}",
                word,
                output
            );
            prop_assert_eq!(
                String::from_utf8_lossy(&output.stdout).into_owned(),
                format!("1:{trimmed}"),
                "the escaped key word must expand to exactly one shell argument: {}",
                word
            );
        }
    }

    /// An empty configured user renders only `root`.
    #[test]
    fn an_empty_user_renders_only_root() {
        assert_eq!(KeyAccounts::for_user("  ").accounts(), ["root"]);
        assert_eq!(KeyAccounts::for_user("").accounts(), ["root"]);
    }

    /// Runs the rendered script for `root` against a sandboxed home whose
    /// `authorized_keys` starts with `initial` on Unix.
    ///
    /// `getent` and `chown` are stubbed because the test must neither read the
    /// host's account database nor require root; every other command is the
    /// real one, so the shell logic is actually exercised.
    #[cfg(unix)]
    fn run_script_with_authorized_keys(initial: &str) -> (String, String) {
        use std::process::Command;

        use cap_std::{
            ambient_authority,
            fs::{Permissions, PermissionsExt as _},
            fs_utf8::Dir,
        };
        use tempfile::TempDir;

        const GETENT_STUB: &str = concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = passwd ] && [ \"$2\" = root ]; then\n",
            "  printf 'root:x:0:0:root:%s:/bin/sh\\n' \"$MRIYA_TEST_HOME\"\n",
            "  exit 0\n",
            "fi\n",
            "exit 2\n",
        );
        const CHOWN_STUB: &str = "#!/bin/sh\nexit 0\n";

        let sandbox = TempDir::new().expect("sandbox");
        let root = camino::Utf8Path::from_path(sandbox.path()).expect("utf-8 sandbox");
        let dir = Dir::open_ambient_dir(root, ambient_authority()).expect("open sandbox");
        dir.create_dir("bin").expect("bin");
        dir.create_dir_all("home/.ssh").expect("home");
        for (name, body) in [("bin/getent", GETENT_STUB), ("bin/chown", CHOWN_STUB)] {
            dir.write(name, body).expect("write stub");
            dir.set_permissions(name, Permissions::from_mode(0o755))
                .expect("make stub executable");
        }
        dir.write("home/.ssh/authorized_keys", initial)
            .expect("write authorized_keys");
        dir.write(
            "script.sh",
            render_install_script(KEY, &KeyAccounts::for_user("root")),
        )
        .expect("write script");

        let path = format!(
            "{}:{}",
            root.join("bin"),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = Command::new("/bin/sh")
            .arg(root.join("script.sh"))
            .env("PATH", path)
            .env("MRIYA_TEST_HOME", root.join("home"))
            .output()
            .expect("script should run");
        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let contents = dir
            .read_to_string("home/.ssh/authorized_keys")
            .expect("read authorized_keys");
        (
            contents,
            String::from_utf8_lossy(&output.stdout).into_owned(),
        )
    }

    /// An empty `authorized_keys` receives the key with no leading blank line.
    #[cfg(unix)]
    #[test]
    fn an_empty_authorized_keys_gains_only_the_key() {
        let (contents, stdout) = run_script_with_authorized_keys("");

        assert_eq!(contents, format!("{KEY}\n"));
        assert!(!stdout.contains(INSTALLED_MARKER), "{stdout}");
    }

    /// A file whose last entry already has a newline gains a new line, not an
    /// extra separator.
    #[cfg(unix)]
    #[test]
    fn a_newline_terminated_entry_is_followed_by_the_key_on_its_own_line() {
        let (contents, _) = run_script_with_authorized_keys("ssh-ed25519 AAAA existing\n");

        assert_eq!(contents, format!("ssh-ed25519 AAAA existing\n{KEY}\n"));
    }

    /// A file without a final newline gets a separator before the key, so the
    /// key never becomes part of the previous comment line.
    #[cfg(unix)]
    #[test]
    fn a_missing_final_newline_gets_a_separator_before_the_key() {
        let (contents, _) = run_script_with_authorized_keys("# comment without newline");

        assert_eq!(
            contents,
            format!("# comment without newline\n{KEY}\n"),
            "a key appended to a comment line would be ignored by OpenSSH"
        );
    }

    /// Re-running the script on an installed file leaves it unchanged and
    /// reports the marker.
    #[cfg(unix)]
    #[test]
    fn an_already_installed_key_is_not_appended_again() {
        let initial = format!("{KEY}\n");
        let (contents, stdout) = run_script_with_authorized_keys(&initial);

        assert_eq!(contents, initial);
        assert!(stdout.contains(INSTALLED_MARKER), "{stdout}");
    }
}
