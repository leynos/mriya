//! Fake guest utilities for the cache-device shell tests.
//!
//! Each fake logs its arguments to a shared file and reads its state from small
//! files under the sandbox root, so a case can model a filesystem, a
//! partition table, an ambiguous probe, a device-mapper root, a duplicate
//! serial or a failing command without touching the host. [`Fakes`] builds
//! them together against one sandbox root, and each generated script assigns
//! that root to `sandbox_root` with one escaped literal and refers to it inside
//! double quotes, so a temporary directory whose name contains an apostrophe
//! cannot break the script.

use shell_escape::unix::escape;

/// Quotes `value` as one shell word.
fn shell_quote(value: &str) -> String { escape(value.into()).into_owned() }

/// Reads a state file, printing nothing when it is absent.
fn read_state(name: &str) -> String {
    format!(
        concat!(
            "if [ -f \"$sandbox_root/{name}\" ]; then ",
            "while IFS= read -r line; do printf '%s\\n' \"$line\"; done < \"$sandbox_root/{name}\"; fi"
        ),
        name = name,
    )
}

/// Fake guest utilities rooted at one sandbox directory.
/// Whether a fake exits only when its state file exists, or always.
#[derive(Clone, Copy)]
enum StateExit {
    /// Exit only when the fake's state file exists; otherwise fall through.
    WhenConfigured,
    /// Exit with the state file's value, or zero when it is absent.
    Always,
}

struct Fakes<'a> {
    /// Sandbox root holding the state files and the call log.
    root: &'a str,
}

/// Builds the full set of fake tools for `root`.
pub(super) fn fakes(root: &str) -> Vec<(&'static str, String)> { Fakes { root }.all() }

impl Fakes<'_> {
    /// Returns every fake in the order they are written.
    fn all(&self) -> Vec<(&'static str, String)> {
        let assignment = format!("sandbox_root={}\n", shell_quote(self.root));
        [
            ("lsblk", Self::lsblk()),
            ("findmnt", Self::findmnt()),
            ("blkid", Self::blkid()),
            ("mountpoint", Self::mountpoint()),
            ("blockdev", Self::blockdev()),
            ("wipefs", Self::wipefs()),
            ("dd", Self::dd()),
            ("udevadm", Self::logger("udevadm")),
            ("sleep", Self::logger("sleep")),
            ("sync", Self::exit_status(("sync", "sync-exit"))),
            ("mkdir", Self::logger("mkdir")),
            ("chown", Self::exit_status(("chown", "chown-exit"))),
            ("sudo", Self::sudo()),
            ("stat", Self::stat()),
            ("mkfs.ext4", Self::exit_status(("mkfs.ext4", "mkfs-exit"))),
            ("mount", Self::mount()),
            ("umount", Self::umount()),
        ]
        .into_iter()
        .map(|(name, body)| (name, format!("{assignment}{body}")))
        .collect()
    }

    /// Builds the resolver and root-guard `lsblk` fake.
    fn lsblk() -> String {
        format!(
            concat!(
                "printf 'lsblk %s\\n' \"$*\" >> \"$sandbox_root/tools.log\"\n",
                "case \"$*\" in\n",
                "  *PKNAME*)\n",
                "    for arg in \"$@\"; do target=\"$arg\"; done\n",
                "    name=\"${{target##*/}}\"\n",
                "    file=\"$sandbox_root/pkname-$name\"\n",
                "    case \"$*\" in\n",
                "      *--nodeps*) ;;\n",
                "      *)\n",
                // Model the real `lsblk` listing one child row per partition
                // for a whole disk when `--nodeps` is absent.
                "        case \"$name\" in\n",
                "          sd[a-z])\n",
                "            while IFS= read -r line; do printf '%s\\n' \"$line\"; done <<EOF\n",
                "sda1\n",
                "sda2\n",
                "EOF\n",
                "            if [ -f \"$sandbox_root/pkname-exit\" ]; then ",
                "read -r code < \"$sandbox_root/pkname-exit\"; exit \"$code\"; fi\n",
                "            exit 0\n",
                "            ;;\n",
                "        esac\n",
                "        ;;\n",
                "    esac\n",
                "    if [ -f \"$file\" ]; then while IFS= read -r line; do ",
                "printf '%s\\n' \"$line\"; done < \"$file\"; fi\n",
                "    if [ -f \"$sandbox_root/pkname-exit\" ]; then ",
                "read -r code < \"$sandbox_root/pkname-exit\"; exit \"$code\"; fi\n",
                "    exit 0\n",
                "    ;;\n",
                "  *\"-no TYPE\"*)\n",
                "    for arg in \"$@\"; do target=\"$arg\"; done\n",
                "    name=\"${{target##*/}}\"\n",
                "    file=\"$sandbox_root/type-$name\"\n",
                "    if [ -f \"$file\" ]; then cat \"$file\"; else printf 'disk\\n'; fi\n",
                "    exit 0\n",
                "    ;;\n",
                "  *)\n",
                "    {scsi}\n",
                "    if [ -f \"$sandbox_root/lsblk-exit\" ]; then ",
                "read -r code < \"$sandbox_root/lsblk-exit\"; exit \"$code\"; fi\n",
                "    exit 0\n",
                "    ;;\n",
                "esac"
            ),
            scsi = read_state("scsi"),
        )
    }

    /// Builds the `findmnt` fake for root-source and mount-point queries.
    ///
    /// A mount-point query with no source exits 1, as the real `findmnt` does
    /// when the lookup finds nothing, so the script's "not mounted" branch is
    /// exercised rather than masked by a successful empty result. A
    /// `findmnt-exit` state models a failing query.
    fn findmnt() -> String {
        format!(
            concat!(
                "printf 'findmnt %s\\n' \"$*\" >> \"$sandbox_root/tools.log\"\n",
                "case \"$*\" in\n",
                "  *--mountpoint*)\n",
                "    {mount}\n",
                "    if [ -f \"$sandbox_root/findmnt-exit\" ]; then ",
                "read -r findmnt_code < \"$sandbox_root/findmnt-exit\"; exit \"$findmnt_code\"; fi\n",
                "    if [ -s \"$sandbox_root/mount-source\" ]; then exit 0; fi\n",
                "    exit 1\n",
                "    ;;\n",
                "  *)\n",
                "    {root_source}\n",
                "    ;;\n",
                "esac"
            ),
            mount = read_state("mount-source"),
            root_source = read_state("root-source"),
        )
    }

    /// Builds the `blkid` fake, which reports the configured signature.
    ///
    /// The fake distinguishes the `TYPE`, `UUID` and `PTTYPE` probes so a case
    /// can model a filesystem, a partition table, an ambiguous low-level result
    /// or an operational failure independently.
    fn blkid() -> String {
        concat!(
            "printf 'blkid %s\\n' \"$*\" >> \"$sandbox_root/tools.log\"\n",
            "tag='TYPE'\n",
            "prev=''\n",
            "for arg in \"$@\"; do\n",
            "  if [ \"$prev\" = '-s' ]; then tag=\"$arg\"; fi\n",
            "  prev=\"$arg\"\n",
            "done\n",
            "file=\"$sandbox_root/signature-$tag\"\n",
            "if [ -f \"$file\" ]; then\n",
            "  value=''; code=0\n",
            "  while IFS= read -r line; do\n",
            "    case \"$line\" in\n",
            "      code=*) code=\"${line#code=}\" ;;\n",
            "      *) value=\"$line\" ;;\n",
            "    esac\n",
            "  done < \"$file\"\n",
            "  if [ -n \"$value\" ]; then printf '%s\\n' \"$value\"; fi\n",
            "  exit \"$code\"\n",
            "fi\n",
            "exit 2"
        )
        .to_owned()
    }

    /// Logs one call and exits with a configured status when one is set.
    fn log_with_override(fake: (&str, &str)) -> String {
        Self::state_script(fake, StateExit::WhenConfigured)
    }

    /// Builds the privileged `stat` fake used by the absence probe.
    ///
    /// The real `stat -c %F` distinguishes a missing path by exiting 1 with a
    /// diagnostic. A `stat-exit` state models a status override, and
    /// `stat-error` models a diagnostic that is not the missing-path message.
    fn stat() -> String {
        concat!(
            "printf 'stat %s\n' \"$*\" >> \"$sandbox_root/tools.log\"\n",
            "if [ -f \"$sandbox_root/path-exists\" ]; then printf 'directory\\n'; exit 0; fi\n",
            "if [ -f \"$sandbox_root/stat-error\" ]; then\n",
            "  value=''; while IFS= read -r line; do value=\"$line\"; done ",
            "< \"$sandbox_root/stat-error\"; printf '%s\\n' \"$value\" >&2; exit 1; fi\n",
            "if [ -f \"$sandbox_root/stat-exit\" ]; then ",
            "read -r code < \"$sandbox_root/stat-exit\"; exit \"$code\"; fi\n",
            "printf \"stat: cannot statx '/mriya': No such file or directory\\n\" >&2\n",
            "exit 1"
        )
        .to_owned()
    }

    /// Builds the `mountpoint` fake, whose status comes from a state file.
    ///
    /// A fresh guest has no mount-point state, so the fake reports 32 ("not a
    /// mount point") rather than success, matching the real tool for a path
    /// that exists but is not mounted.
    fn mountpoint() -> String {
        format!(
            concat!(
                "{logged}",
                "if [ -f \"$sandbox_root/mount-source\" ] ",
                "&& [ -s \"$sandbox_root/mount-source\" ]; then exit 0; fi\n",
                "exit 32"
            ),
            logged = Self::log_with_override(("mountpoint", "mountpoint-exit")),
        )
    }

    /// Builds the `wipefs` fake, which lists the configured signatures.
    ///
    /// An empty listing is a clean, empty disk; a non-empty listing is a
    /// signature; a `wipefs-exit` state models a failed probe.
    fn wipefs() -> String {
        format!(
            concat!(
                "{logged}",
                "if [ -f \"$sandbox_root/wipefs-output\" ]; then ",
                "while IFS= read -r line; do printf '%s\\n' \"$line\"; done ",
                "< \"$sandbox_root/wipefs-output\"; exit 0; fi\n",
                "exit 0"
            ),
            logged = Self::log_with_override(("wipefs", "wipefs-exit")),
        )
    }

    /// Builds the `blockdev` fake, whose size and status come from state.
    fn blockdev() -> String {
        concat!(
            "printf 'blockdev %s\\n' \"$*\" >> \"$sandbox_root/tools.log\"\n",
            "code=0\n",
            "if [ -f \"$sandbox_root/blockdev-exit\" ]; then ",
            "read -r code < \"$sandbox_root/blockdev-exit\"; fi\n",
            "if [ \"${code:-0}\" -ne 0 ]; then exit \"$code\"; fi\n",
            "size=10485760\n",
            "if [ -f \"$sandbox_root/blockdev-size\" ]; then ",
            "read -r size < \"$sandbox_root/blockdev-size\"; fi\n",
            "printf '%s\\n' \"$size\""
        )
        .to_owned()
    }

    /// Builds the `dd` fake used by the readability probe.
    fn dd() -> String { Self::exit_status(("dd", "dd-exit")) }

    /// Builds a fake that logs its arguments and exits successfully.
    fn logger(name: &str) -> String {
        format!("printf '{name} %s\\n' \"$*\" >> \"$sandbox_root/tools.log\"\nexit 0")
    }

    /// Builds a fake whose exit status comes from `state`.
    fn exit_status(fake: (&str, &str)) -> String { Self::state_script(fake, StateExit::Always) }

    /// Builds the logging and state-file exit fragment for one fake.
    fn state_script(fake: (&str, &str), exit: StateExit) -> String {
        let (name, state) = fake;
        let log = format!("printf '{name} %s\\n' \"$*\" >> \"$sandbox_root/tools.log\"\n");
        match exit {
            StateExit::WhenConfigured => format!(
                concat!(
                    "{log}",
                    "if [ -f \"$sandbox_root/{state}\" ]; then ",
                    "read -r code < \"$sandbox_root/{state}\"; exit \"$code\"; fi\n",
                ),
                log = log,
                state = state,
            ),
            StateExit::Always => format!(
                concat!(
                    "{log}",
                    "code=0\n",
                    "if [ -f \"$sandbox_root/{state}\" ]; then ",
                    "read -r code < \"$sandbox_root/{state}\"; fi\n",
                    "exit \"${{code:-0}}\""
                ),
                log = log,
                state = state,
            ),
        }
    }

    /// Builds the `sudo` fake, which logs and runs the wrapped command.
    fn sudo() -> String {
        String::from("printf 'sudo %s\\n' \"$*\" >> \"$sandbox_root/tools.log\"\nexec \"$@\"")
    }

    /// Builds the `mount` fake, which records the source it was given.
    fn mount() -> String {
        concat!(
            "printf 'mount %s\\n' \"$*\" >> \"$sandbox_root/tools.log\"\n",
            "if [ -f \"$sandbox_root/mount-source-override\" ]; then\n",
            "  while IFS= read -r line; do printf '%s\\n' \"$line\"; done ",
            "< \"$sandbox_root/mount-source-override\" > \"$sandbox_root/mount-source\"\n",
            "else\n",
            "  printf '%s\\n' \"$3\" > \"$sandbox_root/mount-source\"\n",
            "fi\n",
            "exit 0"
        )
        .to_owned()
    }

    /// Builds the `umount` fake, whose exit status comes from a state file.
    fn umount() -> String {
        concat!(
            "printf 'umount %s\\n' \"$*\" >> \"$sandbox_root/tools.log\"\n",
            "code=0\n",
            "if [ -f \"$sandbox_root/umount-exit\" ]; then ",
            "read -r code < \"$sandbox_root/umount-exit\"; fi\n",
            "if [ \"${code:-0}\" -ne 0 ]; then exit \"$code\"; fi\n",
            ": > \"$sandbox_root/mount-source\"\n",
            "exit 0"
        )
        .to_owned()
    }
}
