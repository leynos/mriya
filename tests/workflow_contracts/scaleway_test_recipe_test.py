"""Contract tests for the live-suite janitor sweeps in the Makefile.

The ``scaleway-test`` recipe runs a pre-test sweep, the live suite and a final
sweep. These tests run the extracted recipe against fake tools and assert that
a failed sweep or test is reported without hiding the other.

Run via ``make test-workflow-contracts``.
"""

from __future__ import annotations

import subprocess
from pathlib import Path

import pytest

from scaleway_test_recipe_support import (
    InterruptCase,
    ROOT,
    MAKEFILE,
    TARGET,
    STANDARD_RUSTFLAGS,
    FAKE_CARGO,
    FAKE_KILL,
    recipe_lines,
    prepare_recipe,
    run_recipe,
    _release_sentinel,
    start_recipe,
    wait_for_calls,
    stop_recipe,
    reap_bounded,
    interrupt_recipe,
    finished_recipe,
    assert_child_stopped,
    janitor_count,
    posix_shell,
    replacement_recipe,
    second_sweep_started,
    live_test_started,
)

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
    sh_result, sh_calls = run_recipe(tmp_path / "sh", mode, posix_shell())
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

def test_an_unconfirmed_stop_reports_safe_cleanup_guidance(tmp_path: Path) -> None:
    """An unconfirmed stop must fail fast and name the group still alive."""
    import os

    try:
        result, calls = run_recipe(tmp_path, "unconfirmable-stop")
        assert result.returncode == 1, result.stderr
        assert "cleanup remains incomplete" in result.stderr, result.stderr
        assert len(calls) == 1, calls
        target = tmp_path / "kill-target"
        assert target.exists(), result.stderr
        pgid = int(target.read_text(encoding="utf-8").split()[0])
        assert f"process group {pgid}" in result.stderr, result.stderr
        assert "confirm they have exited" in result.stderr, result.stderr
        os.kill(pgid, 0)
        os.killpg(pgid, 0)
        state = subprocess.run(
            ["ps", "-o", "stat=", "-p", str(pgid)],
            capture_output=True,
            text=True,
            check=False,
        ).stdout.strip()
        assert state and not state.startswith("Z"), state
    finally:
        _release_sentinel(tmp_path)


def test_a_mktemp_failure_reports_manual_cleanup(tmp_path: Path) -> None:
    """A phase that cannot create its status file must not start."""
    result, calls = run_recipe(tmp_path, "mktemp-fail")
    assert result.returncode == 1, result.stderr
    assert "cleanup remains incomplete" in result.stderr, result.stderr
    assert not calls, calls


def test_a_status_write_failure_after_the_live_suite_is_bounded(tmp_path: Path) -> None:
    """A failed write after the tests must still reach the final sweep."""
    result, calls = run_recipe(tmp_path, "status-write-fail-post")
    assert result.returncode == 1, result.stderr
    assert len(calls) == 3, calls


def test_a_status_write_failure_is_bounded(tmp_path: Path) -> None:
    """A sentinel that cannot write its status must exit, not linger."""
    result, calls = run_recipe(tmp_path, "status-write-fail")
    assert result.returncode == 1, result.stderr
    assert (
        "pre-test janitor sweep failed" in result.stderr
        or "cleanup remains incomplete" in result.stderr
    ), result.stderr
    assert len(calls) == 1, calls


def test_a_spaced_tmpdir_still_delivers_the_phase_status(tmp_path: Path) -> None:
    """The phase status path must survive spaces instead of being word-split."""
    result, calls = run_recipe(tmp_path, "spaced-tmp")
    assert result.returncode == 0, result.stderr
    assert len(calls) == 3, calls


def test_the_phase_launcher_checks_for_an_interrupt_before_starting() -> None:
    """An interrupt recorded during setup must stop the command before it runs."""
    text = MAKEFILE.read_text(encoding="utf-8")
    assert "phase_interrupt_baseline" in text
    assert 'sleep 0.2 ; if [ -e "$$stop_file" ]' in text


def test_the_recipe_requires_setsid(tmp_path: Path) -> None:
    """A missing setsid must fail before any phase can be started."""
    result, calls = run_recipe(tmp_path, "no-setsid")
    assert result.returncode != 0
    assert "setsid is required" in result.stderr, result.stderr
    assert not calls, calls

@pytest.mark.parametrize(
    "case",
    [
        InterruptCase(
            "interrupt-test",
            "test-started",
            2,
            False,
            "SIGTERM stops the test process and still sweeps before exiting",
        ),
        InterruptCase(
            "pre-slow",
            "any",
            2,
            True,
            "SIGTERM during the pre-sweep prevents the test command from starting",
        ),
        InterruptCase(
            "post-slow",
            "second-sweep",
            3,
            False,
            "SIGTERM during the final sweep is not masked by an earlier success",
        ),
    ],
)
def test_interruptions_run_the_expected_sweeps(tmp_path: Path, case: InterruptCase) -> None:
    """Check the status, sweep count and stderr for one interruption point."""
    status, recorded, stderr = interrupt_recipe(
        tmp_path,
        case.mode,
        {
            "any": any,
            "test-started": live_test_started,
            "second-sweep": second_sweep_started,
        }[case.wait],
    )
    assert status == 143, (case.doc, recorded)
    assert (
        sum("--bin mriya-janitor" in line for line in recorded)
        == case.expected_sweeps
    ), (case.doc, recorded)
    if case.tests_forbidden:
        assert not any(" test " in f" {line} " for line in recorded), recorded
    assert "cleanup remains incomplete" not in stderr, stderr

def test_child_process_tree_is_stopped_before_the_sweep(tmp_path: Path) -> None:
    """A test executable left behind by cargo is killed before the final sweep."""
    assert_child_stopped(tmp_path, "child-test")

def test_a_sigterm_resistant_child_is_killed_before_the_sweep(tmp_path: Path) -> None:
    """The post-sweep sees no surviving child, so SIGKILL escalation works."""
    assert_child_stopped(tmp_path, "resistant-child")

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

@pytest.mark.parametrize("subdirectory", ["plain", "quote's dir"])
def test_reap_bounded_returns_when_a_grandchild_holds_the_pipes(
    tmp_path: Path,
    subdirectory: str,
) -> None:
    """A surviving phase must not keep the helper waiting after a kill."""
    import os
    import signal
    import time

    ready = tmp_path / subdirectory / "grandchild"
    ready.parent.mkdir(parents=True)
    # The path is a positional argument, not interpolated shell source, so a
    # directory name containing an apostrophe cannot break the command.
    process = subprocess.Popen(
        ["bash", "-c", 'sleep 30 & echo $! > "$1"; wait', "bash", str(ready)],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        start_new_session=True,
    )
    try:
        deadline = time.monotonic() + 10
        while not ready.exists() and time.monotonic() < deadline:
            time.sleep(0.05)
        assert ready.exists(), "the grandchild did not start"
        grandchild = int(ready.read_text(encoding="utf-8").strip())
        process.kill()
        with pytest.raises(subprocess.TimeoutExpired):
            process.communicate(timeout=0.1)
        started = time.monotonic()
        reap_bounded(process, timeout=0.2)
        assert time.monotonic() - started < 5
        # The grandchild is still alive, so an unbounded wait would have hung.
        os.kill(grandchild, 0)
    finally:
        try:
            os.kill(grandchild, signal.SIGKILL)
        except (NameError, ProcessLookupError):
            pass

def test_failed_final_sweep_after_a_failed_test_reports_cleanup(tmp_path: Path) -> None:
    """The test failure is preserved, but the failed sweep is still reported."""
    process, calls = start_recipe("test-fail-post-fail", tmp_path)
    try:
        _stdout, stderr = process.communicate(timeout=20)
    finally:
        if process.poll() is None:
            process.kill()
            reap_bounded(process)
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
            reap_bounded(process)
    recorded = calls.read_text(encoding="utf-8").splitlines()
    assert process.returncode == 143, recorded
    assert "post-test janitor sweep failed" in stderr, stderr
    assert "cleanup remains incomplete" in stderr, stderr
