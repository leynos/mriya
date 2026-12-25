//! Rendering of the key-installation shell script.
//!
//! The live probe for issue #180 showed that a first-boot shell script
//! installing the public key works for both `root` and `ubuntu`, while the
//! cloud-config `ssh_authorized_keys` route failed for `root`. The script is
//! therefore the verified single-part user-data payload, and the same script is
//! rendered here and documented in the user guide.
//!
//! The script is generated from a public key line and a list of accounts. It
//! uses only POSIX `sh` builtins plus `getent`, `mkdir`, `chmod`, `chown` and
//! `grep`, which every Ubuntu cloud image provides.

use std::borrow::Cow;

use shell_escape::unix::escape;

/// Shell name for the script's interpreter line.
const SHELL: &str = "#!/bin/sh";
/// Fail-fast preamble shared by every rendered script.
const PREAMBLE: &str = "set -eu";
/// Marker used to recognise an already-installed key so a re-run is harmless.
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
/// - appends the public key line only if it is not already present;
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

    /// An empty configured user renders only `root`.
    #[test]
    fn an_empty_user_renders_only_root() {
        assert_eq!(KeyAccounts::for_user("  ").accounts(), ["root"]);
        assert_eq!(KeyAccounts::for_user("").accounts(), ["root"]);
    }
}
