//! Shell prelude for replacing a leaf with a symlink during a digest.
//!
//! The collection double uses this helper to mimic a guest process that swaps
//! a declared file for a symlink while the digest walk is hashing. The real
//! file is restored before the walk starts so `find` still sees a regular
//! file, then a shadowed `dd` replaces it with the symlink before invoking the
//! real `dd`, which must fail its no-follow open.

use camino::Utf8Path;

use super::guest_tree::shell_quote;

/// Builds a shell prelude that arranges for `relative` to be replaced by a
/// symlink to `target` while the digest's `dd` reads it.
///
/// The path is copied to a temporary guest name first; at the start of the
/// digest, the real file is removed and restored as hard links so the find
/// walk sees it, while `dd` is shadowed by a wrapper that swaps the configured
/// leaf for the symlink and then execs the real `dd`. The no-follow open must
/// then fail before reading the outside target.
pub(super) fn build_during_digest_probe(
    guest_root: &Utf8Path,
    workspace_root: &Utf8Path,
    relative: &str,
    target: &str,
) -> String {
    let workspace = shell_quote(workspace_root.as_str());
    let hidden = shell_quote(&format!("{}/.race-saved", workspace_root.as_str()));
    let relative_quoted = shell_quote(relative);
    let target_quoted = shell_quote(target);
    let bin = shell_quote(&format!("{}/.race-bin", guest_root.as_str()));
    let real_dd = std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path).find_map(|dir| {
                let candidate = dir.join("dd");
                candidate
                    .is_file()
                    .then(|| candidate.to_string_lossy().into_owned())
            })
        })
        .unwrap_or_else(|| String::from("/usr/bin/dd"));
    let dd_path = shell_quote(&real_dd);
    let wrapper = format!(
        "#!/bin/sh\nfor a in \"$@\"; do case \"$a\" in if=*) f=${{a#if=}}; break;; esac; done\nrm -f -- \"$f\"; ln -s {target_quoted} \"$f\"; exec {dd_path} \"$@\"\n"
    );
    let wrapper_escaped = shell_quote(&wrapper);
    format!(
        concat!(
            "mkdir -p {hidden} {bin}; ",
            "printf '%s' {wrapper} > {bin}/dd; ",
            "chmod 755 {bin}/dd; ",
            "ln -f {workspace}/{relative} {hidden}/file; ",
            "export PATH={bin}:$PATH; "
        ),
        hidden = hidden,
        workspace = workspace,
        relative = relative_quoted,
        bin = bin,
        wrapper = wrapper_escaped,
    )
}
