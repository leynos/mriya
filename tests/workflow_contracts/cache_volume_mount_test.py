"""Contract tests for the cache-migration mount and source checks.

The migration guide mounts both the legacy and replacement volumes read-only,
so these tests pin the superblock, fsck and mount-source checks it relies on:
a failed read, a missing features field, an unclean state or a pending journal
stops before any tool touches the data, and a mount whose resolved source is
not the intended device is refused.
"""

from __future__ import annotations

import subprocess
from pathlib import Path
from typing import NamedTuple

from cache_volume_mount_support import GUIDE, ROOT, SCRIPT

DEVICE = "/dev/legacy-dev"


class MountCase(NamedTuple):
    """Fake mount outcomes used by one mount-check case."""

    filesystem_state: str = "clean"
    needs_recovery: bool = False
    include_features: bool = True
    dumpe2fs_status: int = 0
    fsck_status: int = 0
    mount_status: int = 0
    findmnt_status: int = 0
    source: str = "/dev/sdb"
    resolved: str = "/dev/sdb"



def run(command: str, *, stdin: str | None = None) -> subprocess.CompletedProcess[str]:
    """Run one documented shell fragment."""
    return subprocess.run(
        ["bash", "-o", "pipefail", "-c", command],
        input=stdin,
        capture_output=True,
        text=True,
        check=False,
    )


def mount_check_script(placeholder: str = "<legacy-device>") -> str:
    """Extract one documented mount-and-source check without the manifest run."""
    lines = GUIDE.read_text(encoding="utf-8").splitlines()
    start = next(
        index
        for index, line in enumerate(lines)
        if f"sudo dumpe2fs -h /dev/disk/by-id/{placeholder}" in line
    )
    end = next(
        index
        for index in range(start, len(lines))
        if "cache-manifest.sh" in lines[index]
    )
    block = "\n".join(line.strip() for line in lines[start:end])
    block = (
        block.replace("sudo dumpe2fs", "dumpe2fs")
        .replace("sudo e2fsck", "e2fsck")
        .replace("sudo mkdir", "mkdir")
        .replace("sudo mount", "mount")
    )
    for placeholder in ("<legacy-device>", "<replacement-device>"):
        block = block.replace(f"/dev/disk/by-id/{placeholder}", DEVICE)
    return block + "\necho mount-check-passed\n"


def run_mount_check(
    tmp_path: Path,
    case: MountCase = MountCase(),
    placeholder: str = "<legacy-device>",
) -> subprocess.CompletedProcess[str]:
    """Run the documented checks against fake mount, findmnt and readlink."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    tools = {
        "dumpe2fs": (
            "#!/bin/sh\n"
            f"if [ {case.dumpe2fs_status} -ne 0 ]; then exit {case.dumpe2fs_status}; fi\n"
            f"printf 'Filesystem state:         {case.filesystem_state}\\n'\n"
            + (
                "printf 'Filesystem features:      has_journal ext_attr dir_index "
                "filetype extent 64bit metadata_csum"
                + (" needs_recovery" if case.needs_recovery else "")
                + "\\n'\n"
                if case.include_features
                else ""
            )
        ),
        "mkdir": "#!/bin/sh\nexit 0\n",
        "e2fsck": (
            "#!/bin/sh\n"
            "printf 'e2fsck\\n' >> \"$FAKE_TOOL_LOG\"\n"
            f"exit {case.fsck_status}\n"
        ),
        "mount": (
            "#!/bin/sh\n"
            "printf 'mount\\n' >> \"$FAKE_TOOL_LOG\"\n"
            f"exit {case.mount_status}\n"
        ),
        "findmnt": (
            "#!/bin/sh\n"
            f"printf '%s\\n' '{case.source}'\n"
            f"exit {case.findmnt_status}\n"
        ),
        "readlink": (
            "#!/bin/sh\n"
            "for arg in \"$@\"; do last=$arg; done\n"
            f"if [ \"$last\" = {DEVICE} ]; then printf '%s\\n' '{case.resolved}'; "
            "else printf '%s\\n' \"$last\"; fi\n"
        ),
    }
    for name, body in tools.items():
        tool = bin_dir / name
        tool.write_text(body, encoding="utf-8")
        tool.chmod(0o755)
    tool_log = tmp_path / "tool-calls"
    return subprocess.run(
        ["bash", "-c", mount_check_script(placeholder)],
        env={
            "PATH": f"{bin_dir}:/usr/bin:/bin",
            "FAKE_TOOL_LOG": str(tool_log),
        },
        capture_output=True,
        text=True,
        check=False,
    )


def assert_both_paths_refuse(
    tmp_path: Path,
    case: MountCase,
    needle: str,
    expected_calls: tuple[str, ...] = (),
) -> None:
    """Both documented paths must stop with ``needle`` after ``expected_calls``."""
    placeholders = ("<legacy-device>", "<replacement-device>")
    for index, placeholder in enumerate(placeholders):
        path = tmp_path / f"case-{index}"
        path.mkdir()
        result = run_mount_check(path, case, placeholder)
        assert result.returncode == 1, (placeholder, result.stderr)
        assert needle in result.stderr, (placeholder, result.stderr)
        tool_log = path / "tool-calls"
        calls = tool_log.read_text().splitlines() if tool_log.exists() else []
        assert calls == list(expected_calls), (placeholder, calls)


def test_an_unclean_superblock_is_refused(tmp_path: Path) -> None:
    """A filesystem whose state is not clean must stop before mounting."""
    assert_both_paths_refuse(
        tmp_path, MountCase(filesystem_state="not clean"), "is not clean"
    )


def test_a_superblock_read_failure_is_refused(tmp_path: Path) -> None:
    """A failed dumpe2fs must stop before any feature check or mount."""
    assert_both_paths_refuse(tmp_path, MountCase(dumpe2fs_status=1), "cannot read")


def test_missing_features_are_refused(tmp_path: Path) -> None:
    """A superblock without a features field must not be accepted."""
    assert_both_paths_refuse(
        tmp_path, MountCase(include_features=False), "features are missing"
    )


def test_a_pending_journal_is_refused(tmp_path: Path) -> None:
    """A clean state with the needs_recovery feature must be refused."""
    assert_both_paths_refuse(
        tmp_path, MountCase(needs_recovery=True), "journal needs recovery"
    )


def test_clean_with_errors_is_not_accepted(tmp_path: Path) -> None:
    """The exact state must be clean, not a longer string starting with it."""
    assert_both_paths_refuse(
        tmp_path, MountCase(filesystem_state="clean with errors"), "is not clean"
    )


def test_a_dirty_filesystem_is_refused(tmp_path: Path) -> None:
    """A filesystem needing recovery must stop before any manifest read."""
    assert_both_paths_refuse(
        tmp_path, MountCase(fsck_status=4), "needs recovery", ("e2fsck",)
    )


def test_a_failed_mount_is_refused(tmp_path: Path) -> None:
    """A failed mount must stop before reading any manifest."""
    result = run_mount_check(tmp_path, MountCase(mount_status=1))
    assert result.returncode == 1
    assert "did not mount" in result.stderr, result.stderr


def test_a_different_source_is_refused(tmp_path: Path) -> None:
    """A mount whose source is not the legacy device must be refused."""
    result = run_mount_check(tmp_path, MountCase(source="/dev/sdc"))
    assert result.returncode == 1
    assert "not the intended legacy volume" in result.stderr, result.stderr


def test_an_unidentifiable_source_is_refused(tmp_path: Path) -> None:
    """A source that findmnt cannot report must stop the procedure."""
    result = run_mount_check(tmp_path, MountCase(findmnt_status=1))
    assert result.returncode == 1
    assert "cannot identify the mounted source" in result.stderr, result.stderr


def test_the_intended_source_is_accepted(tmp_path: Path) -> None:
    """The intended device resolves to the mounted source and passes."""
    result = run_mount_check(tmp_path, MountCase())
    assert result.returncode == 0, result.stderr
    assert "mount-check-passed" in result.stdout, result.stdout


