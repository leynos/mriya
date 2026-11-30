"""Contract tests for the live-suite janitor sweeps in the Makefile.

The ``scaleway-test`` recipe runs a pre-test sweep, the live suite and a final
sweep. These tests extract that recipe, run it against fake ``uuidgen``,
``scw`` and ``cargo`` executables, and assert that a failed sweep or test is
reported without hiding the other.

Run via ``make test-workflow-contracts``.
"""

from __future__ import annotations

import subprocess
from collections.abc import Callable
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[2]
MAKEFILE = ROOT / "Makefile"
TARGET = "scaleway-test"
STANDARD_RUSTFLAGS = "-Zthreads=8 -Clink-arg=-fuse-ld=mold"

#: A fake ``cargo`` that records its environment and fails on request.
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


#: A ``kill`` function that never confirms the group is gone. The real
#: ``SIGKILL`` still releases the sentinel, so the test leaves no orphan.
FAKE_KILL = """kill() {
  case " $* " in
    *" -0 "*) return 0 ;;
  esac
  case " $* " in
    *" -KILL "*)
      last=''
      for arg in "$@"; do last=$arg; done
      command kill -KILL -- "$last" 2>/dev/null || true
      ;;
  esac
  return 0
}
"""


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
    scratch = tmp_path / "scratch"
    scratch.mkdir()
    env = {
        "PATH": f"{fake_dir}:/usr/bin:/bin",
        "TMPDIR": str(scratch),
        "FAKE_MODE": mode,
        "FAKE_CALLS": str(calls),
        "FAKE_CHILD_PID": str(tmp_path / "child-pid"),
        "FAKE_CHILD_ALIVE": str(tmp_path / "child-alive"),
    }
    if mode == "unconfirmable-stop":
        bash_env = tmp_path / "fake-kill.sh"
        bash_env.write_text(FAKE_KILL, encoding="utf-8")
        env["BASH_ENV"] = str(bash_env)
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


@pytest.mark.parametrize(
    ("mode", "status", "expected_calls"),
    [
        ("success", 0, 3),
        ("pre-fail", 3, 1),
        ("test-fail", 7, 3),
        ("post-fail", 4, 3),
    ],
)
def test_live_suite_recipe_statuses(
    tmp_path: Path,
    mode: str,
    status: int,
    expected_calls: int,
) -> None:
    """A failing sweep or test decides the status without hiding the other."""
    result, calls = run_recipe(tmp_path, mode)
    assert result.returncode == status, result.stderr
    assert len(calls) == expected_calls, calls
    assert all(call.startswith(f"{STANDARD_RUSTFLAGS} | ") for call in calls), calls
    if mode == "pre-fail":
        assert not any(" test " in f" {call} " for call in calls), calls
    # The Makefile runs recipes with its shell; exercise /bin/sh as well.
    sh_result, sh_calls = run_recipe(tmp_path / "sh", mode, "/bin/sh")
    assert sh_result.returncode == status, sh_result.stderr
    assert len(sh_calls) == expected_calls, sh_calls

def test_the_phase_leader_stays_alive_until_the_group_signal(tmp_path: Path) -> None:
    """The phase subshell is a sentinel, so the saved group ID stays valid.

    A leader that exited before the recipe signalled the group would let the
    shell reap it and could reuse its numeric group ID. The sentinel exits on
    the group's TERM, which also means no shell job-control notice is printed.
    """
    result, calls = run_recipe(tmp_path, "success")
    assert result.returncode == 0, result.stderr
    assert len(calls) == 3, calls
    assert "Terminated" not in result.stderr, result.stderr
    assert "Killed" not in result.stderr, result.stderr
    leftovers = list((tmp_path / "scratch").glob("mriya-phase.*"))
    assert not leftovers, leftovers


def test_an_unconfirmed_stop_reports_cleanup_without_waiting(tmp_path: Path) -> None:
    """An unconfirmed stop must not block the recipe on an unbounded wait."""
    result, calls = run_recipe(tmp_path, "unconfirmable-stop")
    assert result.returncode == 1, result.stderr
    assert "cleanup remains incomplete" in result.stderr, result.stderr
    assert len(calls) == 1, calls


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
            process.communicate()
    return status, calls.read_text(encoding="utf-8").splitlines(), stderr


def test_interrupt_runs_the_final_sweep(tmp_path: Path) -> None:
    """SIGTERM stops the test process and still sweeps before exiting."""
    status, recorded, stderr = interrupt_recipe(
        tmp_path,
        "interrupt-test",
        lambda lines: any(" test " in f" {line} " for line in lines),
    )
    assert status == 143, recorded
    assert sum("--bin mriya-janitor" in line for line in recorded) == 2, recorded
    assert "cleanup remains incomplete" not in stderr, stderr


def test_interrupt_during_the_pre_sweep_skips_the_tests(tmp_path: Path) -> None:
    """SIGTERM during the pre-sweep prevents the test command from starting."""
    status, recorded, stderr = interrupt_recipe(tmp_path, "pre-slow", bool)
    assert status == 143, recorded
    assert not any(" test " in f" {line} " for line in recorded), recorded
    assert sum("--bin mriya-janitor" in line for line in recorded) == 2, recorded
    assert "cleanup remains incomplete" not in stderr, stderr


def test_interrupt_during_the_final_sweep_is_reported(tmp_path: Path) -> None:
    """SIGTERM during the final sweep is not masked by an earlier success."""
    status, recorded, stderr = interrupt_recipe(
        tmp_path,
        "post-slow",
        lambda lines: sum("--bin mriya-janitor" in line for line in lines) == 2,
    )
    assert status == 143, recorded
    assert sum("--bin mriya-janitor" in line for line in recorded) == 3, recorded
    assert "cleanup remains incomplete" not in stderr, stderr


def finished_recipe(tmp_path: Path, mode: str) -> tuple[int, list[str], str]:
    """Run the recipe to completion and return its status, calls and child PID."""
    process, calls = start_recipe(mode, tmp_path)
    try:
        _stdout, _stderr = process.communicate(timeout=20)
    finally:
        if process.poll() is None:
            process.kill()
            process.communicate()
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


def test_child_process_tree_is_stopped_before_the_sweep(tmp_path: Path) -> None:
    """A test executable left behind by cargo is killed before the final sweep."""
    assert_child_stopped(tmp_path, "child-test")


def test_a_sigterm_resistant_child_is_killed_before_the_sweep(tmp_path: Path) -> None:
    """The post-sweep sees no surviving child, so SIGKILL escalation works."""
    assert_child_stopped(tmp_path, "resistant-child")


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
            process.communicate()
    return process.returncode or 0, calls.read_text(encoding="utf-8").splitlines(), stderr


def test_failed_replacement_sweep_reports_manual_cleanup(tmp_path: Path) -> None:
    """An interrupted final sweep whose replacement fails still reports cleanup."""
    status, recorded, stderr = replacement_recipe(tmp_path, "retry-fail", False)
    assert status == 143, recorded
    assert "cleanup remains incomplete" in stderr, stderr
    assert janitor_count(recorded) == 3, recorded


def test_second_interrupt_reports_manual_cleanup(tmp_path: Path) -> None:
    """A second signal during the replacement sweep leaves cleanup incomplete."""
    status, recorded, stderr = replacement_recipe(tmp_path, "retry-interrupt", True)
    assert status == 143, recorded
    assert "cleanup remains incomplete" in stderr, stderr
    assert janitor_count(recorded) == 3, recorded


def test_failed_final_sweep_after_a_failed_test_reports_cleanup(tmp_path: Path) -> None:
    """The test failure is preserved, but the failed sweep is still reported."""
    process, calls = start_recipe("test-fail-post-fail", tmp_path)
    try:
        _stdout, stderr = process.communicate(timeout=20)
    finally:
        if process.poll() is None:
            process.kill()
            process.communicate()
    recorded = calls.read_text(encoding="utf-8").splitlines()
    assert process.returncode == 7, recorded
    assert "post-test janitor sweep failed" in stderr, stderr
    assert "cleanup remains incomplete" in stderr, stderr


def test_failed_final_sweep_after_an_interrupted_test_reports_cleanup(
    tmp_path: Path,
) -> None:
    """The interruption status is preserved, but the failed sweep is reported."""
    process, calls = start_recipe("interrupt-post-fail", tmp_path)
    try:
        wait_for_calls(calls, lambda lines: any(" test " in f" {line} " for line in lines))
        import os
        import signal

        os.killpg(process.pid, signal.SIGTERM)
        _stdout, stderr = process.communicate(timeout=20)
    finally:
        if process.poll() is None:
            process.kill()
            process.communicate()
    recorded = calls.read_text(encoding="utf-8").splitlines()
    assert process.returncode == 143, recorded
    assert "post-test janitor sweep failed" in stderr, stderr
    assert "cleanup remains incomplete" in stderr, stderr