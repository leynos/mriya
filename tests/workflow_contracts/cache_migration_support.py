"""Shared helpers for the cache-migration contract tests.

The manifest-format cases and the documented-transfer cases both run the
repository's manifest script or an extracted guide block, so the extraction,
fake tools and manifest runner live here rather than being duplicated.
"""

from __future__ import annotations

import subprocess
from pathlib import Path
from typing import NamedTuple

from cache_volume_mount_support import GUIDE, SCRIPT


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


def make_fake_tools(tmp_path: Path, case: TransferCase) -> Path:
    """Create the fake ``scp`` and ``cmp`` a transfer block calls."""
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
    return bin_dir


def transfer_env(bin_dir: Path, home: Path, scp_content: str) -> dict[str, str]:
    """Build the environment a documented transfer block runs under."""
    return {
        "HOME": str(home),
        "PATH": f"{bin_dir}:/usr/bin:/bin",
        "FAKE_SCP_CONTENT": scp_content,
        "FAKE_CMP_LOG": str(home.parent / "cmp-calls"),
    }


def run_transfer_block(tmp_path: Path, case: TransferCase) -> TransferRun:
    """Run a documented transfer block against a fake ``scp`` and ``cmp``."""
    home = tmp_path / "home"
    private = home / "mriya-migration"
    private.mkdir(parents=True)
    if case.old_source is not None:
        (private / "source.manifest").write_text(case.old_source, encoding="utf-8")
    bin_dir = make_fake_tools(tmp_path, case)
    cmp_log = tmp_path / "cmp-calls"
    env = transfer_env(bin_dir, home, case.scp_content)
    script = guide_block(case.start_marker).replace("<guest>", "test-guest")
    result = subprocess.run(
        ["bash", "-c", script],
        env=env,
        capture_output=True,
        text=True,
        check=False,
    )
    return TransferRun(result, home, cmp_log)


def manifest(root: Path) -> bytes:
    """Run the repository manifest script over ``root``."""
    result = subprocess.run(
        ["bash", str(SCRIPT), str(root)],
        capture_output=True,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    return result.stdout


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
