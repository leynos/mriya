"""Contract tests for the documented cache-migration transfers.

The guide copies each manifest into a private directory before comparing, so
these tests pin the fail-closed transfer commands: a failed copy never reaches
`cmp`, an older manifest cannot stand in for the current one, and the
documented retry wording is present.
"""

from __future__ import annotations

import subprocess
from pathlib import Path

from cache_migration_support import (
    TransferCase,
    guide_block,
    make_fake_tools,
    run_transfer_block,
    transfer_env,
)
from cache_volume_mount_support import GUIDE, ROOT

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


def test_a_failed_source_transfer_stops_the_whole_sequence(tmp_path: Path) -> None:
    """The documented source and migrated blocks chain: a failed copy ends it."""
    home = tmp_path / "home"
    private = home / "mriya-migration"
    private.mkdir(parents=True)
    (private / "source.manifest").write_text("stale\n", encoding="utf-8")
    bin_dir = make_fake_tools(tmp_path, TransferCase("", scp_status=1))
    script = "\n".join(
        guide_block(marker).replace("<guest>", "test-guest")
        for marker in ("source_new=$(mktemp", "migrated_new=$(mktemp")
    )
    result = subprocess.run(
        ["bash", "-c", script],
        env=transfer_env(bin_dir, home, ""),
        capture_output=True,
        text=True,
        check=False,
    )
    assert result.returncode == 1, result.stderr
    assert "source manifest could not be copied" in result.stderr
    assert "migrated manifest could not be copied" not in result.stderr
    assert (private / "source.manifest").read_text() == "stale\n"
    cmp_log = tmp_path / "cmp-calls"
    assert not cmp_log.exists() or cmp_log.read_text() == ""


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
        'scp user@<guest>:mriya-migration/mriya-cache.manifest "$source_new"',
        'mv -f "$source_new" "$HOME/mriya-migration/source.manifest"',
        'migrated_new=$(mktemp "$HOME/mriya-migration/migrated.XXXXXXXX.manifest")',
        'scp user@<guest>:mriya-migration/mriya-migrated.manifest "$migrated_new"',
        'cmp -s "$HOME/mriya-migration/source.manifest" "$migrated_new"',
        "the source manifest could not be copied",
        "Repeat the copy into a new temporary file until it succeeds",
        "the migrated manifest could not be copied",
        "Do not use `mriya run`",
        "test -s \"$HOME/mriya-migration/mriya-cache.manifest\"",
    ):
        assert required in text, required
    assert (ROOT / "scripts" / "cache-manifest.sh").is_file()
