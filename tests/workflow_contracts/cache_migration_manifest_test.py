"""Contract tests for the cache-migration manifest format.

The manifest is NUL-delimited so that every record kind stays distinguishable.
These tests pin the format the guide's transfer blocks compare: regular files,
directories, symbolic links, FIFOs and sockets, the stable sort locale, and the
fail-closed behaviour for an empty or unreadable tree.
"""

from __future__ import annotations

import os
import shutil
import subprocess
from pathlib import Path

import pytest

from cache_migration_support import filesystem_check_script, manifest
from cache_volume_mount_support import GUIDE, SCRIPT

def test_non_regular_entries_are_compared(tmp_path: Path) -> None:
    """A missing symlink or empty directory must change the manifest."""
    tree = tmp_path / "tree"
    tree.mkdir()
    (tree / "cache.bin").write_bytes(b"data")
    (tree / "link").symlink_to("cache.bin")
    (tree / "empty").mkdir()
    before = manifest(tree)
    assert b"l\0./link\0cache.bin\n\0" in before, before
    assert b"d\0./empty\0" in before, before
    (tree / "link").unlink()
    (tree / "empty").rmdir()
    assert manifest(tree) != before


def filesystem_check_script(device_placeholder: str) -> str:
    """Extract one documented superblock check up to, excluding, the mount."""
    lines = GUIDE.read_text(encoding="utf-8").splitlines()
    start = next(
        index
        for index, line in enumerate(lines)
        if f"sudo dumpe2fs -h /dev/disk/by-id/{device_placeholder}" in line
    )
    end = next(
        index
        for index in range(start, len(lines))
        if "sudo mount -o ro,noload" in lines[index]
        or "sudo mkdir" in lines[index]
    )
    block = "\n".join(line.strip() for line in lines[start:end])
    return block.replace(
        f"/dev/disk/by-id/{device_placeholder}", '"$1"'
    ).replace("sudo ", "")


def test_real_ext4_images_are_judged_on_both_paths(tmp_path: Path) -> None:
    """Run each documented superblock check against clean and dirty images."""
    mke2fs = shutil.which("mke2fs") or "/usr/sbin/mke2fs"
    debugfs = shutil.which("debugfs") or "/usr/sbin/debugfs"
    if not all(Path(tool).exists() for tool in (mke2fs, debugfs)):
        pytest.skip("e2fsprogs is not available")

    image = tmp_path / "fs.img"
    image.write_bytes(b"\0" * (16 * 1024 * 1024))
    subprocess.run([mke2fs, "-q", "-t", "ext4", "-F", str(image)], check=True)
    env = dict(os.environ)
    env["PATH"] = "/usr/sbin:" + env.get("PATH", "")

    scripts = {
        name: filesystem_check_script(name)
        for name in ("<legacy-device>", "<replacement-device>")
    }
    for name, script in scripts.items():
        clean = subprocess.run(
            ["bash", "-c", script, "bash", str(image)],
            env=env,
            capture_output=True,
            text=True,
        )
        assert clean.returncode == 0, (name, clean.stderr)

    subprocess.run(
        [debugfs, "-w", "-R", "feature needs_recovery", str(image)],
        check=True,
        capture_output=True,
    )
    for name, script in scripts.items():
        dirty = subprocess.run(
            ["bash", "-c", script, "bash", str(image)],
            env=env,
            capture_output=True,
            text=True,
        )
        assert dirty.returncode == 1, (name, dirty.stdout)
        assert "needs recovery" in dirty.stderr, (name, dirty.stderr)


def test_the_manifest_pins_a_stable_sort_locale(tmp_path: Path) -> None:
    """Both sorts must run under one locale, whatever the caller exports."""
    tree = tmp_path / "tree"
    tree.mkdir()
    (tree / "b").write_text("b\n", encoding="utf-8")
    (tree / "a").write_text("a\n", encoding="utf-8")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    locale_log = tmp_path / "locale"
    sort = bin_dir / "sort"
    sort.write_text(
        "#!/bin/sh\n"
        f"printf '%s\\n' \"$LC_ALL\" >> '{locale_log}'\n"
        "exec /usr/bin/sort \"$@\"\n",
        encoding="utf-8",
    )
    sort.chmod(0o755)
    env = dict(os.environ)
    env["PATH"] = f"{bin_dir}:/usr/bin:/bin"
    env["LC_ALL"] = "fr_FR.UTF-8"

    result = subprocess.run(
        ["bash", str(SCRIPT), str(tree)],
        env=env,
        capture_output=True,
        check=False,
    )

    assert result.returncode == 0, result.stderr
    assert locale_log.read_text().splitlines() == ["C", "C"], locale_log.read_text()


def test_the_manifest_encoding_has_no_separator_collision(tmp_path: Path) -> None:
    """A path and target containing the old separator must not collide."""
    first = tmp_path / "first"
    first.mkdir()
    (first / "a -> b").symlink_to("c")
    second = tmp_path / "second"
    second.mkdir()
    (second / "a").symlink_to("b -> c")
    assert manifest(first) != manifest(second)


def test_a_completely_empty_tree_is_rejected(tmp_path: Path) -> None:
    """An empty tree must fail rather than emit a lone separator."""
    empty = tmp_path / "empty"
    empty.mkdir()
    result = subprocess.run(
        ["bash", str(SCRIPT), str(empty)],
        capture_output=True,
        check=False,
    )
    assert result.returncode != 0, result.stdout
    assert result.stdout == b"", result.stdout


def test_symlink_target_trailing_newlines_are_preserved(tmp_path: Path) -> None:
    """A target ending in a newline must differ from the same target without it."""
    plain = tmp_path / "plain"
    plain.mkdir()
    (plain / "link").symlink_to("target")
    newline = tmp_path / "newline"
    newline.mkdir()
    (newline / "link").symlink_to("target\n")
    assert manifest(plain) != manifest(newline)


def test_special_file_types_are_distinguished(tmp_path: Path) -> None:
    """A FIFO and a socket at the same path must produce different records."""
    import socket

    fifo_tree = tmp_path / "fifo"
    fifo_tree.mkdir()
    os.mkfifo(fifo_tree / "special")
    assert b"p\0./special\0" in manifest(fifo_tree), manifest(fifo_tree)

    socket_tree = tmp_path / "socket"
    socket_tree.mkdir()
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        sock.bind(str(socket_tree / "special"))
        assert b"s\0./special\0" in manifest(socket_tree)
        assert manifest(socket_tree) != manifest(fifo_tree)
    finally:
        sock.close()


def test_an_empty_directory_is_not_an_empty_manifest(tmp_path: Path) -> None:
    """A tree holding only an empty directory still produces a record."""
    tree = tmp_path / "tree"
    (tree / "empty").mkdir(parents=True)
    assert b"d\0./empty\0" in manifest(tree)


def test_an_unreadable_subtree_fails_the_script(tmp_path: Path) -> None:
    """A traversal failure must not produce a partial manifest."""
    if os.geteuid() == 0:
        pytest.skip("root can read every subtree")
    tree = tmp_path / "tree"
    tree.mkdir()
    (tree / "visible").write_text("data\n", encoding="utf-8")
    locked = tree / "locked"
    locked.mkdir()
    (locked / "secret").write_text("hidden\n", encoding="utf-8")
    locked.chmod(0)
    try:
        result = subprocess.run(
            ["bash", str(SCRIPT), str(tree)],
            capture_output=True,
            check=False,
        )
    finally:
        locked.chmod(0o755)
    assert result.returncode != 0, result.stdout
