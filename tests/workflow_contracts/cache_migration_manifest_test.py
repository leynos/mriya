"""Contract tests for the cache-migration manifest commands.

The commands live in the user-facing migration guide, so these tests pin the
safety properties the guide relies on: the source mount is checked, an empty
enumeration produces no checksum, a failed traversal fails the pipeline, and
the filter that removes Mriya's status lines keeps every checksum record,
including GNU's escaped form for unusual filenames.
"""

from __future__ import annotations

import os
import shlex
import subprocess
from pathlib import Path
from typing import NamedTuple

import pytest

DEVICE = "/dev/legacy-dev"
MOUNT = "/mnt/legacy"


class MountCase(NamedTuple):
    """Fake mount outcomes used by one mount-check case."""

    mount_status: int = 0
    findmnt_status: int = 0
    source: str = "/dev/sdb"
    resolved: str = "/dev/sdb"

ROOT = Path(__file__).resolve().parents[2]
GUIDE = ROOT / "docs" / "cache-volume-migration.md"


def run(command: str, *, stdin: str | None = None) -> subprocess.CompletedProcess[str]:
    """Run one documented shell fragment."""
    return subprocess.run(
        ["bash", "-o", "pipefail", "-c", command],
        input=stdin,
        capture_output=True,
        text=True,
        check=False,
    )


def mount_check_script() -> str:
    """Extract the documented mount-and-source checks without the manifest run."""
    lines = GUIDE.read_text(encoding="utf-8").splitlines()
    start = next(
        index for index, line in enumerate(lines) if "sudo mount -o ro" in line
    )
    end = next(
        index
        for index in range(start, len(lines))
        if "bash -o pipefail" in lines[index]
    )
    block = "\n".join(line.strip() for line in lines[start:end])
    block = block.replace("sudo mount", "mount")
    block = block.replace("/dev/disk/by-id/<legacy-device>", DEVICE)
    return block + "\necho mount-check-passed\n"


def run_mount_check(
    tmp_path: Path,
    case: MountCase = MountCase(),
) -> subprocess.CompletedProcess[str]:
    """Run the documented checks against fake mount, findmnt and readlink."""
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    tools = {
        "mount": f"#!/bin/sh\nexit {case.mount_status}\n",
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
    return subprocess.run(
        ["bash", "-c", mount_check_script()],
        env={"PATH": f"{bin_dir}:/usr/bin:/bin"},
        capture_output=True,
        text=True,
        check=False,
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


def test_the_guide_checks_the_mount_and_rejects_an_empty_manifest() -> None:
    """The guide must verify the mount and prevent hashing empty stdin."""
    text = GUIDE.read_text(encoding="utf-8")
    for required in (
        "whose UUID matches that recorded",
        "sudo mount -o ro /dev/disk/by-id/<legacy-device> /mnt/legacy ||",
        "readlink -f /dev/disk/by-id/<legacy-device>",
        "findmnt -no SOURCE --mountpoint /mnt/legacy",
        "the mounted source is not the intended legacy volume",
        "xargs -0 -r sha256sum",
        '! -type f -printf "%y %p -> %l\\n"',
        "test -s mriya-cache.manifest",
    ):
        assert required in text, required


def test_an_empty_traversal_produces_no_checksum(tmp_path: Path) -> None:
    """xargs -r must not hash empty standard input for an empty directory."""
    result = run(
        f"find {tmp_path} -type f -print0 | sort -z | xargs -0 -r sha256sum"
    )
    assert result.returncode == 0, result.stderr
    assert result.stdout == "", result.stdout


def test_an_unreadable_subtree_fails_the_pipeline(tmp_path: Path) -> None:
    """pipefail must turn a failed traversal into a failed command."""
    if os.geteuid() == 0:
        pytest.skip("root can read every subtree")
    locked = tmp_path / "locked"
    locked.mkdir()
    (locked / "secret").write_text("visible to nobody\n", encoding="utf-8")
    locked.chmod(0)
    try:
        result = run(
            f"find {tmp_path} -type f -print0 | sort -z | xargs -0 -r sha256sum"
        )
    finally:
        locked.chmod(0o755)
    assert result.returncode != 0, result.stdout


def tree_manifest(root: Path) -> str:
    """Build a manifest with the documented file and non-file commands."""
    command = (
        f"cd {shlex.quote(str(root))} && "
        "{ find . -type f -print0 | sort -z | xargs -0 -r sha256sum ; } && "
        '{ find . -mindepth 1 ! -type f -printf "%y %p -> %l\\n" | LC_ALL=C sort ; }'
    )
    result = run(command)
    assert result.returncode == 0, result.stderr
    return result.stdout


def test_non_regular_entries_are_compared(tmp_path: Path) -> None:
    """A missing symlink or empty directory must change the manifest."""
    tree = tmp_path / "tree"
    tree.mkdir()
    (tree / "cache.bin").write_bytes(b"data")
    (tree / "link").symlink_to("cache.bin")
    (tree / "empty").mkdir()
    before = tree_manifest(tree)
    assert "l ./link -> cache.bin" in before, before
    assert "d ./empty -> " in before, before
    (tree / "link").unlink()
    (tree / "empty").rmdir()
    after = tree_manifest(tree)
    assert before != after, after


def test_an_empty_directory_is_not_an_empty_manifest(tmp_path: Path) -> None:
    """A tree holding only an empty directory still produces a record."""
    tree = tmp_path / "tree"
    (tree / "empty").mkdir(parents=True)
    assert "d ./empty -> " in tree_manifest(tree)


def test_the_status_filter_keeps_escaped_checksum_records() -> None:
    """The documented filter removes only Mriya's status lines."""
    normal = "a" * 64 + "  normal\n"
    escaped = "\\" + "b" * 64 + "  escaped-name\n"
    sample = "MRIYA_CACHE_STATUS=verified DEVICE=/dev/sdb\n"
    sample += "MRIYA_CACHE_PATH=/mriya\n"
    sample += normal + escaped
    result = run("grep -v -E '^MRIYA_CACHE_(STATUS|PATH)='", stdin=sample)
    assert result.returncode == 0, result.stderr
    assert result.stdout == normal + escaped, result.stdout


def test_sha256sum_escapes_a_filename_with_a_backslash(tmp_path: Path) -> None:
    """The filter preserves the record GNU writes for an escaped filename."""
    unusual = tmp_path / "back\\slash.txt"
    unusual.write_text("cache data\n", encoding="utf-8")
    checksum = run(f"sha256sum {shlex.quote(str(unusual))}")
    assert checksum.returncode == 0, checksum.stderr
    assert checksum.stdout.startswith("\\"), checksum.stdout
    filtered = run("grep -v -E '^MRIYA_CACHE_(STATUS|PATH)='", stdin=checksum.stdout)
    assert filtered.stdout == checksum.stdout, filtered.stdout