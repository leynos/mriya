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
import shutil
import subprocess
from pathlib import Path
from typing import NamedTuple

import pytest

DEVICE = "/dev/legacy-dev"
MOUNT = "/mnt/legacy"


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

ROOT = Path(__file__).resolve().parents[2]
GUIDE = ROOT / "docs" / "cache-volume-migration.md"
SCRIPT = ROOT / "scripts" / "cache-manifest.sh"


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


def guide_block(start_marker: str) -> str:
    """Extract the fenced bash block containing ``start_marker``."""
    lines = GUIDE.read_text(encoding="utf-8").splitlines()
    start = next(i for i, line in enumerate(lines) if start_marker in line)
    begin = max(i for i in range(start) if lines[i].strip() == "```bash")
    end = next(
        i for i in range(start + 1, len(lines)) if lines[i].strip() == "```"
    )
    return "\n".join(lines[begin + 1 : end])


class TransferRun(NamedTuple):
    """Outcome of one documented manifest-transfer block."""

    result: subprocess.CompletedProcess[str]
    home: Path
    cmp_log: Path


class TransferCase(NamedTuple):
    """One manifest-transfer case: the block to run and the fake outcomes."""

    start_marker: str
    scp_status: int
    scp_content: str = ""
    old_source: str | None = None


def run_transfer_block(tmp_path: Path, case: TransferCase) -> TransferRun:
    """Run a documented transfer block against a fake ``scp`` and ``cmp``."""
    start_marker = case.start_marker
    home = tmp_path / "home"
    private = home / "mriya-migration"
    private.mkdir(parents=True)
    if case.old_source is not None:
        (private / "source.manifest").write_text(case.old_source, encoding="utf-8")
    bin_dir = tmp_path / "bin"
    bin_dir.mkdir()
    (bin_dir / "scp").write_text(
        "#!/bin/sh\n"
        "for arg in \"$@\"; do last=$arg; done\n"
        f"if [ {case.scp_status} -ne 0 ]; then exit {case.scp_status}; fi\n"
        "printf '%s' \"$FAKE_SCP_CONTENT\" > \"$last\"\n",
        encoding="utf-8",
    )
    cmp_log = tmp_path / "cmp-calls"
    (bin_dir / "cmp").write_text(
        "#!/bin/sh\n"
        "printf 'cmp\\n' >> \"$FAKE_CMP_LOG\"\n"
        "exec /usr/bin/cmp \"$@\"\n",
        encoding="utf-8",
    )
    for tool in ("scp", "cmp"):
        (bin_dir / tool).chmod(0o755)
    env = {
        "HOME": str(home),
        "PATH": f"{bin_dir}:/usr/bin:/bin",
        "FAKE_SCP_CONTENT": case.scp_content,
        "FAKE_CMP_LOG": str(cmp_log),
    }
    script = guide_block(start_marker).replace("<guest>", "test-guest")
    result = subprocess.run(
        ["bash", "-c", script],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    return TransferRun(result, home, cmp_log)


def test_a_failed_source_transfer_leaves_no_source_manifest(tmp_path: Path) -> None:
    """A failed copy must stop before a source manifest is stored."""
    run = run_transfer_block(
        tmp_path,
        TransferCase("source_new=$(mktemp", scp_status=1, old_source="stale\n"),
    )
    assert run.result.returncode == 1
    assert "source manifest could not be copied" in run.result.stderr
    assert (
        run.home / "mriya-migration" / "source.manifest"
    ).read_text() == "stale\n"


def test_a_failed_migrated_transfer_prevents_comparison(tmp_path: Path) -> None:
    """A failed copy must not let an older manifest reach ``cmp``."""
    run = run_transfer_block(
        tmp_path,
        TransferCase("migrated_new=$(mktemp", scp_status=1, old_source="stale\n"),
    )
    assert run.result.returncode == 1
    assert "migrated manifest could not be copied" in run.result.stderr
    assert not run.cmp_log.exists() or run.cmp_log.read_text() == ""


def test_a_successful_transfer_is_compared(tmp_path: Path) -> None:
    """A successful copy must reach ``cmp`` and accept identical data."""
    run = run_transfer_block(
        tmp_path,
        TransferCase(
            "migrated_new=$(mktemp", scp_status=0, scp_content="same\n", old_source="same\n"
        ),
    )
    assert run.result.returncode == 0, run.result.stderr
    assert run.cmp_log.read_text().splitlines() == ["cmp"]


def test_a_different_manifest_is_refused(tmp_path: Path) -> None:
    """A successful copy of different data must fail the comparison."""
    run = run_transfer_block(
        tmp_path,
        TransferCase(
            "migrated_new=$(mktemp",
            scp_status=0,
            scp_content="different\n",
            old_source="same\n",
        ),
    )
    assert run.result.returncode == 1
    assert "the manifests differ" in run.result.stderr


def test_the_guide_checks_the_mount_and_rejects_an_empty_manifest() -> None:
    """The guide must verify the mount and prevent hashing empty stdin."""
    text = GUIDE.read_text(encoding="utf-8")
    for required in (
        "whose UUID matches that recorded",
        "sudo dumpe2fs -h /dev/disk/by-id/<legacy-device>",
        "sudo e2fsck -fn /dev/disk/by-id/<legacy-device>",
        "is not clean",
        "clean) ;;",
        "needs_recovery",
        "sudo mount -o ro,noload /dev/disk/by-id/<legacy-device> /mnt/legacy ||",
        "readlink -f /dev/disk/by-id/<legacy-device>",
        "findmnt -no SOURCE --mountpoint /mnt/legacy",
        "the mounted source is not the intended legacy volume",
        "ro,noload",
        "replay a",
        'sudo bash "$HOME/mriya-migration/cache-manifest.sh" /mnt/legacy',
        'sudo bash "$HOME/mriya-migration/cache-manifest.sh" /mnt/migrated',
        "install -d -m 700",
        "predictable shared path",
        '> "$HOME/mriya-migration/mriya-cache.manifest"',
        '> "$HOME/mriya-migration/mriya-migrated.manifest"',
        'source_new=$(mktemp "$HOME/mriya-migration/source.XXXXXXXX.manifest")',
        'scp <guest>:mriya-migration/mriya-cache.manifest "$source_new"',
        'mv -f "$source_new" "$HOME/mriya-migration/source.manifest"',
        'migrated_new=$(mktemp "$HOME/mriya-migration/migrated.XXXXXXXX.manifest")',
        'scp <guest>:mriya-migration/mriya-migrated.manifest "$migrated_new"',
        'cmp -s "$HOME/mriya-migration/source.manifest" "$migrated_new"',
        "the source manifest could not be copied",
        "the migrated manifest could not be copied",
        "Do not use `mriya run`",
        "test -s \"$HOME/mriya-migration/mriya-cache.manifest\"",
    ):
        assert required in text, required
    assert (ROOT / "scripts" / "cache-manifest.sh").is_file()


def manifest(root: Path) -> bytes:
    """Run the repository manifest script over ``root``."""
    result = subprocess.run(
        ["bash", str(SCRIPT), str(root)],
        capture_output=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    return result.stdout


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


