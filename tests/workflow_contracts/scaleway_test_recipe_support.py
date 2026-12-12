"""Support code for the live-suite recipe contract tests.

The extracted recipe runs against fake tools and a bounded subprocess; these
helpers keep the test module focused on the expected statuses and messages.
"""

from __future__ import annotations

import shutil
import subprocess
from collections.abc import Callable
from typing import NamedTuple
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]

MAKEFILE = ROOT / "Makefile"

TARGET = "scaleway-test"

STANDARD_RUSTFLAGS = "-Zthreads=8 -Clink-arg=-fuse-ld=mold"

FAKE_CARGO = """#!/usr/bin/env bash
set -u
calls="${FAKE_CALLS:?}"
count=0
if [ -f "$calls" ]; then count=$(wc -l < "$calls"); fi
printf '%s | %s\\n' "${RUSTFLAGS:-}" "$*" >> "$calls"
case "$*" in
  *--bin\\ mriya-janitor*)
    if [ "$FAKE_MODE" = "pre-fail" ] && [ "$count" -eq 0 ]; then exit 3; fi
    if [ "$FAKE_MODE" = "post-fail" ] && [ "$count" -ge 2 ]; then exit 4; fi
    if [ "$FAKE_MODE" = "pre-slow" ] && [ "$count" -eq 0 ]; then exec sleep 30; fi
    if [ "$FAKE_MODE" = "post-slow" ] && [ "$count" -eq 2 ]; then exec sleep 30; fi
    if [ "$FAKE_MODE" = "retry-fail" ] && [ "$count" -eq 2 ]; then exec sleep 30; fi
    if [ "$FAKE_MODE" = "retry-fail" ] && [ "$count" -eq 3 ]; then exit 5; fi
    if [ "$FAKE_MODE" = "retry-interrupt" ] && [ "$count" -ge 2 ]; then exec sleep 30; fi
    if [ "$FAKE_MODE" = "test-fail-post-fail" ] && [ "$count" -eq 2 ]; then exit 4; fi
    if [ "$FAKE_MODE" = "interrupt-post-fail" ] && [ "$count" -eq 2 ]; then exit 4; fi
    if [ "$FAKE_MODE" = "resistant-child" ] && [ "$count" -ge 2 ]; then
      child=$(cat "${FAKE_CHILD_PID:?}")
      if kill -0 "$child" 2>/dev/null; then : > "${FAKE_CHILD_ALIVE:?}"; fi
    fi
    exit 0
    ;;
  *test*)
    if [ "$FAKE_MODE" = "test-fail" ]; then exit 7; fi
    if [ "$FAKE_MODE" = "test-fail-post-fail" ]; then exit 7; fi
    if [ "$FAKE_MODE" = "interrupt-post-fail" ]; then exec sleep 30; fi
    if [ "$FAKE_MODE" = "interrupt-test" ]; then exec sleep 30; fi
    if [ "$FAKE_MODE" = "child-test" ]; then
      sleep 30 &
      printf '%s\\n' "$!" > "${FAKE_CHILD_PID:?}"
      exit 0
    fi
    if [ "$FAKE_MODE" = "resistant-child" ]; then
      ( trap '' TERM; sleep 30 ) &
      printf '%s\\n' "$!" > "${FAKE_CHILD_PID:?}"
      exit 0
    fi
    exit 0
    ;;
esac
exit 0
"""

FAKE_KILL = """kill() {
  last=''
  for arg in "$@"; do last=$arg; done
  case "$last" in
    -*)
      case " $* " in
        *" -0 "*) return 0 ;;
      esac
      printf '%s\\n' "${last#-}" >> "${FAKE_KILL_TARGET:?}"
      return 0
      ;;
    *)
      command kill "$@"
      ;;
  esac
}
"""

def posix_shell() -> str:
    """Return a real POSIX shell, preferring dash like the CI ``/bin/sh``."""
    return shutil.which("dash") or "/bin/sh"


def recipe_lines() -> list[str]:
    """Return the recipe body for the live-suite target."""
    lines = MAKEFILE.read_text(encoding="utf-8").splitlines()
    start = next(index for index, line in enumerate(lines) if line.startswith(f"{TARGET}:"))
    recipe: list[str] = []
    for line in lines[start + 1 :]:
        if not line.startswith("\t"):
            break
        recipe.append(line)
    assert recipe, f"{TARGET} has no recipe"
    return recipe

def prepare_recipe(tmp_path: Path, mode: str) -> tuple[Path, dict[str, str], Path]:
    """Write the fake tools and the extracted recipe, and return its paths."""
    fake_dir = tmp_path / "bin"
    fake_dir.mkdir(parents=True)
    cargo = fake_dir / "cargo"
    cargo.write_text(FAKE_CARGO, encoding="utf-8")
    uuidgen = fake_dir / "uuidgen"
    uuidgen.write_text("#!/bin/sh\nprintf 'uuid-1\\n'\n", encoding="utf-8")
    scw = fake_dir / "scw"
    scw.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
    for tool in (cargo, uuidgen, scw):
        tool.chmod(0o755)

    script = tmp_path / "recipe.sh"
    body = "\n".join(recipe_lines())
    body = body.replace("$$", "$")
    body = body.replace("$(STANDARD_RUSTFLAGS)", STANDARD_RUSTFLAGS)
    body = body.replace("$(CARGO)", "cargo")
    body = "\n".join(line.removeprefix("\t").removeprefix("@") for line in body.splitlines())
    script.write_text(body + "\n", encoding="utf-8")
    calls = tmp_path / "calls"
    scratch = tmp_path / ("scratch dir" if mode == "spaced-tmp" else "scratch")
    scratch.mkdir()
    env = {
        "PATH": f"{fake_dir}:/usr/bin:/bin",
        "TMPDIR": str(scratch),
        "FAKE_MODE": mode,
        "FAKE_CALLS": str(calls),
        "FAKE_CHILD_PID": str(tmp_path / "child-pid"),
        "FAKE_CHILD_ALIVE": str(tmp_path / "child-alive"),
    }
    if mode == "no-setsid":
        env["SETSID_BIN"] = "missing-setsid"
    if mode == "mktemp-fail":
        mktemp = fake_dir / "mktemp"
        mktemp.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
        mktemp.chmod(0o755)
    if mode in {"status-write-fail", "status-write-fail-post"}:
        status_path = tmp_path / "missing-dir" / "status"
        fail_at = 1 if mode == "status-write-fail" else 3
        counter = tmp_path / "mktemp-count"
        mktemp = fake_dir / "mktemp"
        mktemp.write_text(
            "#!/bin/sh\n"
            "count_file=$FAKE_MKTEMP_COUNT\n"
            "count=0\n"
            "if [ -f \"$count_file\" ]; then count=$(cat \"$count_file\"); fi\n"
            "count=$((count + 1))\n"
            "printf '%s\\n' \"$count\" > \"$count_file\"\n"
            f"if [ \"$count\" -eq {fail_at} ]; then\n"
            "  printf '%s\\n' \"$FAKE_STATUS_PATH\"\n"
            "  exit 0\n"
            "fi\n"
            "exec /usr/bin/mktemp \"$@\"\n",
            encoding="utf-8",
        )
        mktemp.chmod(0o755)
        env["FAKE_STATUS_PATH"] = str(status_path)
        env["FAKE_MKTEMP_COUNT"] = str(counter)
    if mode == "unconfirmable-stop":
        bash_env = tmp_path / "fake-kill.sh"
        bash_env.write_text(FAKE_KILL, encoding="utf-8")
        env["BASH_ENV"] = str(bash_env)
        env["FAKE_KILL_TARGET"] = str(tmp_path / "kill-target")
    return script, env, calls

def run_recipe(
    tmp_path: Path,
    mode: str,
    shell: str = "/bin/bash",
) -> tuple[subprocess.CompletedProcess[str], list[str]]:
    """Run the extracted recipe with fake tools in ``mode``."""
    script, env, calls = prepare_recipe(tmp_path, mode)
    result = subprocess.run(
        [shell, str(script)],
        env=env,
        capture_output=True,
        text=True,
        check=False,
        timeout=30,
    )
    recorded = calls.read_text(encoding="utf-8").splitlines() if calls.exists() else []
    return result, recorded

def _release_sentinel(tmp_path: Path) -> None:
    """Kill the sentinel group the fake ``kill`` deliberately left alive."""
    import os
    import signal

    target = tmp_path / "kill-target"
    if not target.exists():
        return
    for line in set(target.read_text(encoding="utf-8").split()):
        try:
            os.killpg(int(line), signal.SIGKILL)
        except (ProcessLookupError, ValueError):
            pass

def reap_bounded(process: subprocess.Popen[str], timeout: float = 15.0) -> None:
    """Reap a killed recipe without waiting on its surviving phase sessions.

    A phase runs in its own session and keeps the inherited pipes open, so an
    unbounded ``communicate`` would block until that phase exits. The sentinel
    reaps the phase group; this only collects the recipe process itself.
    """
    try:
        process.communicate(timeout=timeout)
    except subprocess.TimeoutExpired:
        pass


def start_recipe(mode: str, tmp_path: Path) -> tuple[subprocess.Popen[str], Path]:
    """Start the recipe in its own session and return it with the calls file."""
    script, env, calls = prepare_recipe(tmp_path, mode)
    process = subprocess.Popen(
        ["/bin/bash", str(script)],
        env=env,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    return process, calls

def wait_for_calls(
    calls: Path,
    predicate: Callable[[list[str]], bool],
    timeout: float = 10,
) -> list[str]:
    """Poll the calls file until ``predicate`` accepts it, then return its lines."""
    import time

    deadline = time.monotonic() + timeout
    recorded: list[str] = []
    while time.monotonic() < deadline:
        recorded = calls.read_text(encoding="utf-8").splitlines() if calls.exists() else []
        if predicate(recorded):
            return recorded
        time.sleep(0.05)
    return recorded

def stop_recipe(process: subprocess.Popen[str]) -> tuple[int, str]:
    """Terminate the recipe's process group and return status and stderr."""
    import os
    import signal

    os.killpg(process.pid, signal.SIGTERM)
    _stdout, stderr = process.communicate(timeout=15)
    return process.returncode or 0, stderr

class InterruptCase(NamedTuple):
    """One interruption point and the expected cleanup outcome."""

    mode: str
    wait: str
    expected_sweeps: int
    tests_forbidden: bool
    doc: str


def live_test_started(lines: list[str]) -> bool:
    """Report whether the fake Cargo has started the live test command."""
    return any(" test " in f" {line} " for line in lines)


def second_sweep_started(lines: list[str]) -> bool:
    """Report whether the final janitor sweep has started."""
    return sum("--bin mriya-janitor" in line for line in lines) == 2


def interrupt_recipe(
    tmp_path: Path,
    mode: str,
    wait: Callable[[list[str]], bool],
) -> tuple[int, list[str], str]:
    """Run the recipe, wait for ``wait``, then SIGTERM its process group."""
    process, calls = start_recipe(mode, tmp_path)
    try:
        wait_for_calls(calls, wait)
        status, stderr = stop_recipe(process)
    finally:
        if process.poll() is None:
            process.kill()
            reap_bounded(process)
    return status, calls.read_text(encoding="utf-8").splitlines(), stderr

def finished_recipe(tmp_path: Path, mode: str) -> tuple[int, list[str], str]:
    """Run the recipe to completion and return its status, calls and child PID."""
    process, calls = start_recipe(mode, tmp_path)
    try:
        _stdout, _stderr = process.communicate(timeout=20)
    finally:
        if process.poll() is None:
            process.kill()
            reap_bounded(process)
    recorded = calls.read_text(encoding="utf-8").splitlines()
    child_pid = (tmp_path / "child-pid").read_text(encoding="utf-8")
    return process.returncode or 0, recorded, child_pid

def assert_child_stopped(tmp_path: Path, mode: str) -> None:
    """Assert the fake test's child is gone and the sweep saw it gone."""
    import os

    status, recorded, child_pid = finished_recipe(tmp_path, mode)
    assert status == 0, recorded
    assert not (tmp_path / "child-alive").exists(), recorded
    try:
        os.kill(int(child_pid), 0)
    except ProcessLookupError:
        return
    raise AssertionError(f"test child {child_pid} survived the final sweep")

def janitor_count(lines: list[str]) -> int:
    """Return how many janitor invocations the calls file records."""
    return sum("--bin mriya-janitor" in line for line in lines)

def replacement_recipe(
    tmp_path: Path,
    mode: str,
    second_signal: bool,
) -> tuple[int, list[str], str]:
    """Interrupt the final sweep, optionally signal the replacement, and report."""
    import os
    import signal

    process, calls = start_recipe(mode, tmp_path)
    try:
        wait_for_calls(calls, lambda lines: janitor_count(lines) == 2)
        os.killpg(process.pid, signal.SIGTERM)
        wait_for_calls(calls, lambda lines: janitor_count(lines) == 3)
        if second_signal:
            os.killpg(process.pid, signal.SIGTERM)
        _stdout, stderr = process.communicate(timeout=20)
    finally:
        if process.poll() is None:
            process.kill()
            reap_bounded(process)
    return process.returncode or 0, calls.read_text(encoding="utf-8").splitlines(), stderr
