"""Shared locations for the cache-migration contract tests."""

from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
GUIDE = ROOT / "docs" / "cache-volume-migration.md"
SCRIPT = ROOT / "scripts" / "cache-manifest.sh"
