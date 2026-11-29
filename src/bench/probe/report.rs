//! The combined guest probe and the facts it reports.
//!
//! A single command prints every fact a record needs, so a probe costs one
//! remote round trip. The parser reads `key=value` lines rather than a fixed
//! column order, so a probe that fails on a particular host cannot silently
//! shift every later value into the wrong field.

use super::{
    Allocation,
    CacheObservation,
    GuestArchitecture,
    ProbeError,
    ProbeName,
    ProbeText,
    cache_state,
    parse_digest,
    parse_unsigned,
    truncate,
};
use crate::bench::record::CacheDigest;

/// Builds the shell command that prints every guest fact a record needs.
///
/// A single command keeps the probe cost to one remote round trip, and printing
/// `key=value` lines rather than a fixed column order means a probe that fails
/// on a particular host cannot silently shift every later value into the wrong
/// field. The cache path is the host's configured mount path, so a non-default
/// mount is measured rather than inferred from a guest environment variable.
///
/// # Parameters
///
/// - `mount_path`: the cache mount path from the sync configuration.
///
/// # Returns
///
/// One shell command whose output [`parse_probe_report`] reads.
///
/// # Examples
///
/// ```
/// use mriya::bench::probe::{parse_probe_report, probe_command};
///
/// let command = probe_command("/mriya");
/// assert!(command.contains("cache=/mriya"));
/// assert_eq!(
///     parse_probe_report("arch=x86_64\ncpu=1\nmem=1\ndisk=1\ncache_mounted=0\ncache_bytes=0\ncache_total_bytes=0\ncache_entries=0\ncache_digest=absent\nrustc=unknown\ncargo=unknown\n")
///         .map(|report| report.cpu_count),
///     Ok(1)
/// );
/// ```
#[must_use]
pub fn probe_command(mount_path: &str) -> String {
    let cache = shell_escape::unix::escape(mount_path.into());
    format!(
        concat!(
            "cache={cache}; ",
            "printf 'arch=%s\\n' \"$(uname -m)\"; ",
            "printf 'cpu=%s\\n' \"$(getconf _NPROCESSORS_ONLN)\"; ",
            "printf 'mem=%s\\n' \"$(awk '/^MemTotal:/ {{print $2 * 1024}}' /proc/meminfo)\"; ",
            "printf 'disk=%s\\n' \"$(df -B1 --output=size \"$PWD\" | tail -n 1)\"; ",
            "if mountpoint -q \"$cache\" 2>/dev/null; then ",
            "printf 'cache_mounted=1\\n'; ",
            "printf 'cache_bytes=%s\\n' \"$(du -sb \"$cache\" | cut -f1)\"; ",
            "printf 'cache_total_bytes=%s\\n' \"$(df -B1 --output=size \"$cache\" | tail -n 1)\"; ",
            "if entries=$(find \"$cache\" -type f); then ",
            "printf 'cache_entries=%s\\n' \"$(printf '%s\\n' \"$entries\" | grep -c .)\"; ",
            "else printf 'cache_entries=unreadable\\n'; fi; ",
            "{digest}",
            "else printf 'cache_mounted=0\\ncache_bytes=0\\ncache_total_bytes=0\\ncache_entries=0\\ncache_digest=absent\\n'; fi; ",
            "printf 'rustc=%s\\n' \"$(rustc --version 2>/dev/null || echo unknown)\"; ",
            "printf 'cargo=%s\\n' \"$(cargo --version 2>/dev/null || echo unknown)\""
        ),
        cache = cache,
        digest = CACHE_DIGEST_SCRIPT
    )
}

/// The shell fragment that produces the cache content identity.
///
/// Every listing and hashing step is checked, and the paths are relative to
/// the cache root, so identical contents under two mount paths produce the
/// same digest. A step that cannot read the cache reports `unavailable`
/// rather than a digest of whatever it managed to read.
pub(crate) const CACHE_DIGEST_SCRIPT: &str = concat!(
    "if command -v sha256sum >/dev/null 2>&1 && command -v mktemp >/dev/null 2>&1; then ",
    "if digest=$(tmp=$(mktemp -d) || exit 1; trap 'rm -rf \"$tmp\"' EXIT; ",
    "cd \"$cache\" || exit 1; ",
    "if ! find . -type f -print0 > \"$tmp/files\"; then exit 1; fi; ",
    "if ! LC_ALL=C sort -z \"$tmp/files\" > \"$tmp/sorted\"; then exit 1; fi; ",
    "if ! xargs -0 -r sha256sum < \"$tmp/sorted\" > \"$tmp/hashes\"; then exit 1; fi; ",
    "if ! find . -type l -print0 > \"$tmp/links-list\"; then exit 1; fi; ",
    "if ! TMP_HASH=\"$tmp\" xargs -0 -r -n1 sh -c 'if ! readlink -n \"$1\" > \"$TMP_HASH/target\"; then exit 1; fi; if ! printf \"%s\\0\" \"$1\" > \"$TMP_HASH/pair\"; then exit 1; fi; if ! cat \"$TMP_HASH/target\" >> \"$TMP_HASH/pair\"; then exit 1; fi; if ! printf \"\\0\" >> \"$TMP_HASH/pair\"; then exit 1; fi; if ! sha256sum \"$TMP_HASH/pair\"; then exit 1; fi' sh < \"$tmp/links-list\" > \"$tmp/links-raw\"; then exit 1; fi; ",
    "if ! LC_ALL=C sort \"$tmp/links-raw\" > \"$tmp/links\"; then exit 1; fi; ",
    "if ! cat \"$tmp/hashes\" \"$tmp/links\" > \"$tmp/all\"; then exit 1; fi; ",
    "if ! sha256sum < \"$tmp/all\" > \"$tmp/digest\"; then exit 1; fi; ",
    "cut -d' ' -f1 \"$tmp/digest\"); then ",
    "printf 'cache_digest=%s\\n' \"$digest\"; else printf 'cache_digest=unavailable\\n'; fi; ",
    "else printf 'cache_digest=unavailable\\n'; fi; "
);

/// The guest facts one probe round trip reported.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProbeReport {
    /// Architecture the guest reported.
    pub architecture: GuestArchitecture,
    /// Logical CPUs the guest reported.
    pub cpu_count: u32,
    /// RAM available to the guest, in bytes.
    pub memory_bytes: u64,
    /// Disk available to the workspace, in bytes.
    pub disk_bytes: u64,
    /// Whether the cache path was a mount point.
    pub cache_mounted: bool,
    /// Bytes the cache held.
    pub cache_bytes: u64,
    /// Total size of the cache filesystem, in bytes.
    pub cache_total_bytes: u64,
    /// Entries directly under the cache mount point.
    ///
    /// Used instead of the used-block count to decide whether the cache holds
    /// a previous attempt's artefacts: a freshly formatted filesystem reports
    /// positive usage without holding any.
    pub cache_entries: u64,
    /// Reproducible identity of the cache's contents.
    pub cache_digest: CacheDigest,
    /// The compiler's version banner, or `unknown`.
    pub rustc: String,
    /// The package manager's version banner, or `unknown`.
    pub cargo: String,
}

impl ProbeReport {
    /// Builds the allocation this probe reported.
    ///
    /// # Returns
    ///
    /// The measured allocation. `requested_architecture` is empty because the
    /// probe knows only what the guest reported; the caller must fill it from
    /// the provider request before persisting the allocation.
    #[must_use]
    pub const fn allocation(&self) -> Allocation {
        Allocation {
            // The probe knows only what the guest reported.
            requested_architecture: String::new(),
            cpu_count: self.cpu_count,
            memory_bytes: self.memory_bytes,
            disk_bytes: self.disk_bytes,
            guest_architecture: self.architecture,
        }
    }

    /// Builds the cache observation this probe reported.
    #[must_use]
    pub fn cache(&self) -> CacheObservation {
        CacheObservation {
            state: cache_state(self.cache_mounted, self.cache_entries),
            size_bytes: if self.cache_mounted {
                self.cache_bytes
            } else {
                0
            },
            mounted: self.cache_mounted,
            saved_bytes: 0,
            content_digest: self.cache_digest.clone(),
        }
    }
}

/// Parses the `key=value` lines [`probe_command`] prints.
///
/// # Errors
///
/// Returns [`ProbeError::MissingKey`] naming the first absent fact, so a probe
/// that did not run cannot be mistaken for a guest with no memory.
///
/// # Examples
///
/// ```
/// use mriya::bench::probe::parse_probe_report;
///
/// let report = parse_probe_report(concat!(
///     "arch=x86_64\ncpu=2\nmem=1024\ndisk=2048\n",
///     "cache_mounted=0\ncache_bytes=0\ncache_total_bytes=0\ncache_entries=0\ncache_digest=absent\n",
///     "rustc=rustc 1.93.0\ncargo=cargo 1.93.0\n",
/// ))?;
/// assert_eq!(report.cpu_count, 2);
/// assert_eq!(report.rustc, "rustc 1.93.0");
/// # Ok::<(), mriya::bench::probe::ProbeError>(())
/// ```
pub fn parse_probe_report<'a>(output: impl Into<ProbeText<'a>>) -> Result<ProbeReport, ProbeError> {
    let facts = ProbeFacts::read(output.into());
    Ok(ProbeReport {
        architecture: GuestArchitecture::from_report(facts.required(ProbeName("arch"))?.as_str()),
        cpu_count: parse_u32(ProbeName("cpu"), facts.required(ProbeName("cpu"))?)?,
        memory_bytes: parse_unsigned(ProbeName("mem"), facts.required(ProbeName("mem"))?)?,
        disk_bytes: parse_unsigned(ProbeName("disk"), facts.required(ProbeName("disk"))?)?,
        cache_mounted: match facts.required(ProbeName("cache_mounted"))?.as_str().trim() {
            // Only the two documented answers are accepted; anything else is
            // a probe failure rather than an implied "not mounted".
            "0" => false,
            "1" => true,
            found => {
                return Err(ProbeError::NotANumber {
                    probe: "cache_mounted",
                    found: truncate(ProbeText(found)),
                });
            }
        },
        cache_bytes: parse_unsigned(
            ProbeName("cache_bytes"),
            facts.required(ProbeName("cache_bytes"))?,
        )?,
        cache_total_bytes: parse_unsigned(
            ProbeName("cache_total_bytes"),
            facts.required(ProbeName("cache_total_bytes"))?,
        )?,
        cache_entries: parse_unsigned(
            ProbeName("cache_entries"),
            facts.required(ProbeName("cache_entries"))?,
        )?,
        cache_digest: parse_digest(facts.required(ProbeName("cache_digest"))?)?,
        rustc: facts.required(ProbeName("rustc"))?.as_str().to_owned(),
        cargo: facts.required(ProbeName("cargo"))?.as_str().to_owned(),
    })
}

/// The `key=value` facts a probe report carried.
struct ProbeFacts<'a> {
    /// Pairs in the order they appeared.
    pairs: Vec<(&'a str, &'a str)>,
}

impl<'a> ProbeFacts<'a> {
    /// Reads the report's pairs, ignoring lines without a key.
    fn read(output: ProbeText<'a>) -> Self {
        let pairs = output
            .as_str()
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.trim(), value.trim()))
            .collect();
        Self { pairs }
    }

    /// Returns the value for `key`, or names the missing fact.
    fn required(&self, key: ProbeName) -> Result<ProbeText<'a>, ProbeError> {
        self.pairs
            .iter()
            .find(|(name, _)| *name == key.0)
            .map(|(_, value)| ProbeText(value))
            .ok_or(ProbeError::MissingKey { key: key.0 })
    }
}

/// Reads a `u32` from a probe value, naming the probe and what it printed.
fn parse_u32(probe: ProbeName, value: ProbeText<'_>) -> Result<u32, ProbeError> {
    value
        .as_str()
        .parse::<u32>()
        .map_err(|_| ProbeError::NotANumber {
            probe: probe.0,
            found: truncate(value),
        })
}

#[cfg(all(test, unix))]
mod tests {
    //! Regression tests for the cache content identity's failure handling.

    use std::{path::Path, process::Command};

    use cap_std::{ambient_authority, fs::PermissionsExt, fs_utf8::Dir};
    use tempfile::TempDir;

    use super::CACHE_DIGEST_SCRIPT;

    /// Runs the digest fragment for `cache`, optionally with a different PATH.
    fn digest(cache: &Path, search_path: Option<&Path>) -> Result<String, String> {
        let command = format!("cache='{}'; {CACHE_DIGEST_SCRIPT}", cache.display());
        let mut process = Command::new("sh");
        process.arg("-c").arg(command);
        if let Some(directory) = search_path {
            let existing = std::env::var("PATH").unwrap_or_default();
            process.env("PATH", format!("{}:{existing}", directory.display()));
        }
        let output = process.output().map_err(|err| err.to_string())?;
        let stdout = String::from_utf8(output.stdout).map_err(|err| err.to_string())?;
        stdout
            .lines()
            .find_map(|line| line.strip_prefix("cache_digest="))
            .map(str::to_owned)
            .ok_or_else(|| String::from("the script printed no cache digest"))
    }

    /// Writes `contents` at `relative` under `root`.
    fn write(root: &TempDir, relative: &str, contents: &str) -> Result<(), String> {
        let path = camino::Utf8Path::from_path(root.path())
            .ok_or_else(|| String::from("temp path is not UTF-8"))?;
        let dir =
            Dir::open_ambient_dir(path, ambient_authority()).map_err(|err| err.to_string())?;
        if let Some((parent, _)) = relative.rsplit_once('/') {
            dir.create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        dir.write(relative, contents).map_err(|err| err.to_string())
    }

    /// Creates a symlink `link` with `target` under `root`.
    fn symlink(root: &TempDir, target: &str, link: &str) -> Result<(), String> {
        let path = camino::Utf8Path::from_path(root.path())
            .ok_or_else(|| String::from("temp path is not UTF-8"))?;
        let dir =
            Dir::open_ambient_dir(path, ambient_authority()).map_err(|err| err.to_string())?;
        dir.symlink(target, link).map_err(|err| err.to_string())
    }

    #[test]
    fn the_cache_identity_depends_on_contents_not_the_mount_path() {
        let first = TempDir::new().expect("first temp dir");
        let second = TempDir::new().expect("second temp dir");
        write(&first, "pkg/lib.rs", "same").expect("first file");
        write(&second, "pkg/lib.rs", "same").expect("second file");
        let left = digest(first.path(), None).expect("first digest");
        let right = digest(second.path(), None).expect("second digest");
        assert_eq!(left, right);
        assert_eq!(left.len(), 64);

        write(&second, "pkg/lib.rs", "different").expect("changed second file");
        assert_ne!(
            left,
            digest(second.path(), None).expect("changed second digest")
        );

        // A newline inside a symlink target must not be able to imitate a
        // second record: one link to `b\nlink c -> d` is not the pair
        // `a -> b` and `c -> d`.
        let nested = TempDir::new().expect("nested temp dir");
        let split = TempDir::new().expect("split temp dir");
        symlink(&nested, "b\nlink c -> d", "a").expect("nested link");
        symlink(&split, "b", "a").expect("first split link");
        symlink(&split, "d", "c").expect("second split link");
        assert_ne!(
            digest(nested.path(), None).expect("nested digest"),
            digest(split.path(), None).expect("split digest")
        );

        // Swapping two targets must change the identity: sorting paths and
        // targets separately would lose which target belongs to which path.
        // Both fixtures hold the same two link paths and differ only in their
        // targets.
        let paired = TempDir::new().expect("paired temp dir");
        let swapped = TempDir::new().expect("swapped temp dir");
        symlink(&paired, "left", "x").expect("first paired link");
        symlink(&paired, "right", "y").expect("second paired link");
        symlink(&swapped, "right", "x").expect("first swapped link");
        symlink(&swapped, "left", "y").expect("second swapped link");
        assert_ne!(
            digest(paired.path(), None).expect("paired digest"),
            digest(swapped.path(), None).expect("swapped digest")
        );

        // A trailing newline in a target is part of its bytes and must not be
        // stripped by command substitution.
        let plain = TempDir::new().expect("plain temp dir");
        let newline = TempDir::new().expect("newline temp dir");
        symlink(&plain, "dest", "link").expect("plain link");
        symlink(&newline, "dest\n", "link").expect("newline link");
        assert_ne!(
            digest(plain.path(), None).expect("plain digest"),
            digest(newline.path(), None).expect("newline digest")
        );
    }

    #[test]
    fn a_hashing_failure_reports_unavailable() {
        let cache = TempDir::new().expect("cache dir");
        write(&cache, "file", "data").expect("file");
        let fake = TempDir::new().expect("fake bin");
        let fake_path = camino::Utf8Path::from_path(fake.path()).expect("utf8 temp path");
        let dir = Dir::open_ambient_dir(fake_path, ambient_authority()).expect("fake dir");
        dir.write("sha256sum", "#!/bin/sh\nexit 1\n")
            .expect("fake sha256sum");
        dir.set_permissions("sha256sum", cap_std::fs::Permissions::from_mode(0o755))
            .expect("executable");
        assert_eq!(
            digest(cache.path(), Some(fake.path())).expect("digest"),
            "unavailable"
        );
    }
}
