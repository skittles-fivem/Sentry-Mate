#!/usr/bin/env python3
"""Runs the tests of some packages the way `cargo test` does, but several test binaries at once.

    .github/run-tests.py [-j N] [--part K/N --slow NAME=SECS,... --by-test NAME,...] [--only NAME,...]
                         [--skip NAME,...] [--alone NAME,...] [--dry-run]
                         -- CARGO-TEST-ARGS...   (e.g. -- --locked -p web)

`cargo test` runs one test binary at a time, and most of them wait more than they work (a server started, files
written and read back), so a part of the fast set took as long as its slowest binaries added up (web: about 190 s
of tests on 4 cores). This builds every test binary once (`cargo test --no-run`, the same build), then runs them N
at a time (default: the machine's cores), each in its package's folder with CARGO_MANIFEST_DIR set, as cargo runs
them, and the doc tests beside them (`cargo test --doc` with the same arguments, so nothing is built again). Each binary's
output is printed whole when it ends, with its time; the run fails when any of them does, and the times end the
log, slowest first (docs/development.md keeps what they were).

With --part K/N only part K of N of the binaries runs (every part builds them all): the binaries are dealt out
slowest first, each to the part with the least time so far, by the times --slow gives (a test target's name and
its seconds; any other counts 3 s), so the parts take about as long on N machines. The doc tests are in part 1.
The test targets --by-test names are dealt out test by test instead of whole, with the others, by the seconds
TEST_SECS gives each test (any other counts 1 s, an #[ignore]d one none), and each part runs such a binary once with
its own tests (`--exact`): sentry-mate's own binary held 22 minutes of tests (its window_batch proofs, run
47596715308), so no one machine could run it within the image's build time. The binary's summary must count exactly
the tests it was given, or the part fails: a test is never left out or run twice. --dry-run builds and prints what
the part would run, and runs nothing.

--only runs just the test targets named (and no doc tests: they are the other machine's), --skip all but them, so a
package's binaries can be dealt out to machines by name.

The binaries whose tests hold the engine to a wall-clock bar (a car's Now within 2 s while a full rebuild works, a
stop seen within seconds: ALONE, or the names --alone gives) never run beside other binaries: they run after the
others, one at a time, with every core to themselves. Beside three other binaries, each with as many test threads as
there are cores, a 4-core runner gave them a quarter of what they get alone (live_during_rebuild took 548 s there, 80
to 140 s alone on 4 cores), so their bars failed one by one; the bars themselves stay as they are. On CI (CI set, as
GitHub sets it) each runs ALONE_THREADS of its tests at a time rather than one a core: a runner's 4 vCPUs are about
half as fast as a desktop's cores, and four of these tests at once, each with a full rebuild and an engine's workers
of its own, still starved one another there (live_during_rebuild alone: 316 s on a runner, 166 s on 4 desktop
cores). RUST_TEST_THREADS, when set, wins; outside CI libtest's default stays.
"""

import json
import os
import re
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor

# The test targets with wall-clock bars, run alone (see above).
ALONE = {"live_during_rebuild", "full_rebuild_stops", "pipeline"}
# Their tests at a time on CI (see above).
ALONE_THREADS = 2
# The seconds of the tests of the --by-test targets (see above), 10 s and more: sentry-mate's, timed with libtest's
# --report-time, the whole binary at once on 3 cores (833 s), and scaled to the 1296 s it took on a runner in run
# 47596715308 (the sum is more: several tests at a time). Its window_batch proofs: 3,340 of its 3,740 s.
TEST_SECS = {
    "window_batch::a_gps_layout_change_by_day_gives_the_history_a_window_per_log_gives": 572,
    "window_batch::a_rebuild_of_a_period_cutting_a_drive_or_charge_gives_the_same_timeline_per_run_of_logs": 555,
    "window_batch::a_full_rebuild_gives_the_history_built_as_the_data_came": 519,
    "window_batch::a_full_rebuild_by_day_gives_the_history_a_window_per_log_gives": 407,
    "window_batch::a_full_rebuild_holding_its_records_gives_the_records_written_for_every_log": 333,
    "window_batch::a_rebuild_of_a_period_gives_the_same_timeline_per_run_of_logs": 229,
    "window_batch::a_long_noted_window_built_in_slices_gives_the_history_built_whole": 163,
    "window_batch::a_rebuild_cleared_in_parts_gives_the_history_cleared_at_once": 146,
    "window_batch::windows_rebuilt_once_per_run_of_logs_give_the_same_timeline": 137,
    "window_batch::windows_nobody_listens_to_give_the_same_history": 90,
    "window_batch::window_bounds_looked_for_near_the_log_give_the_same_history": 77,
    "tests::a_restart_after_a_long_linger_takes_a_write_of_the_web_side_that_ended_during_it": 64,
    "tests::a_restart_during_a_long_compaction_unit_waits_for_it_and_gives_way_to_a_stop_signal": 63,
    "window_batch::a_gps_layout_set_during_a_full_rebuild_is_kept_at_its_switch": 40,
    "window_batch::a_full_rebuild_carried_on_after_a_restart_gives_the_same_timeline_per_run_of_logs": 34,
    "gps_layout::tests::an_older_server_that_never_answers_is_read_beside": 31,
    "window_batch::logs_read_ahead_on_other_cores_give_the_same_history": 26,
    "tests::an_imports_switch_after_the_engines_work_lingered_still_waits_for_a_write_of_the_web_side": 24,
    "tests::an_imports_switch_put_off_by_the_engines_lingering_work_still_pauses_the_gates_writes": 24,
    "move_e2e::a_move_is_one_to_one_the_old_server_stops_every_input_and_the_new_one_starts_them": 22,
    "tests::a_stop_signal_during_a_long_compaction_unit_stops_within_the_engines_stop_wait": 19,
    "tests::while_a_move_waits_for_the_engines_work_the_web_port_answers_and_the_move_is_told_once_it_ended": 15,
    "tests::after_a_restart_into_a_moved_away_start_the_first_starts_web_state_is_let_go": 12,
    "tests::a_stop_signal_while_a_restart_waits_for_the_engines_work_ends_the_server_within_seconds": 11,
    "site::tests::a_stop_waits_its_whole_wait_for_the_engines_writers_and_says_when_one_still_runs": 11,
    "gps_layout::tests::the_command_asks_the_running_server": 11,
    "tests::an_imports_switch_waits_for_a_write_of_the_web_side_under_way_and_refuses_new_ones": 11,
    "tests::a_restart_waits_for_a_write_of_the_web_side_under_way_and_refuses_new_ones": 11,
    "window_batch::a_full_rebuild_gives_the_car_the_now_of_its_new_history": 10,
    "seed::tests::trouble_shows_as_one_gap_and_more_days_only_add_logs": 10,
    "tests::a_plain_stop_keeps_the_web_state_for_a_drives_repair_until_the_engine_is_stopping": 10,
}


def main() -> int:
    argv = sys.argv[1:]
    jobs = len(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else os.cpu_count() or 2
    part, parts, slow = 1, 1, {}
    only, skip, alone, by_test, dry = None, set(), set(ALONE), set(), False
    names = lambda s: {x for x in s.split(",") if x}  # noqa: E731
    while argv[:1] == ["--dry-run"] or (
        len(argv) >= 2 and argv[0] in ("-j", "--part", "--slow", "--only", "--skip", "--alone", "--by-test")
    ):
        if argv[0] == "--dry-run":
            dry, argv = True, argv[1:]
            continue
        if argv[0] == "-j":
            jobs = int(argv[1])
        elif argv[0] == "--part":
            part, parts = (int(x) for x in argv[1].split("/"))
        elif argv[0] == "--only":
            only = names(argv[1])
        elif argv[0] == "--skip":
            skip = names(argv[1])
        elif argv[0] == "--alone":
            alone = names(argv[1])
        elif argv[0] == "--by-test":
            by_test = names(argv[1])
        else:
            slow = {k: float(v) for k, v in (x.split("=") for x in argv[1].split(",") if x)}
        argv = argv[2:]
    if argv[:1] == ["--"]:
        argv = argv[1:]
    started = time.monotonic()
    build = subprocess.run(
        ["cargo", "test", "--no-run", "--message-format=json-render-diagnostics", *argv],
        stdout=subprocess.PIPE,
        text=True,
    )
    if build.returncode != 0:
        return build.returncode
    tests = []  # (name, executable, package folder, test target)
    lib_packages = set()
    for line in build.stdout.splitlines():
        if not line.startswith("{"):
            continue
        m = json.loads(line)
        if m.get("reason") != "compiler-artifact":
            continue
        target = m["target"]
        package = m["package_id"]
        folder = os.path.dirname(m["manifest_path"])
        name = os.path.basename(folder)
        if "lib" in target["kind"] and not m["profile"]["test"] and package.startswith("path+"):
            lib_packages.add(name)
        if m.get("executable") and m["profile"]["test"]:
            kind = "unittests" if set(target["kind"]) & {"lib", "bin"} else "tests"
            tests.append((f"{name} {kind} {target['name']}", m["executable"], folder, target["name"]))
    found = {t[3] for t in tests}
    for opt, asked in (("--only", only or set()), ("--skip", skip), ("--by-test", by_test)):
        if asked - found:  # (a name mistyped, or a target renamed: its tests would quietly run nowhere)
            print(f"::error::{opt} names no test target here: {', '.join(sorted(asked - found))}", flush=True)
            return 2
    tests = [t for t in tests if (only is None or t[3] in only) and t[3] not in skip]
    picked = {}  # test binary name: the names of its tests this part runs (--by-test), each exactly
    if parts > 1:
        # the units dealt out: a whole binary, or one test of a --by-test binary
        units = []  # (seconds, name, test binary, test name or None)
        listed = set()
        for t in tests:
            if t[3] not in by_test:
                units.append((slow.get(t[3], 3.0), t[0], t, None))
                continue
            every, ignored = _listed(t), set(_listed(t, "--ignored"))
            listed.update(every)
            units += [(0.0 if n in ignored else TEST_SECS.get(n, 1.0), f"{t[0]} {n}", t, n) for n in every]
        if by_test and set(TEST_SECS) - listed:  # (a test renamed: only the balance suffers)
            print(f"::warning::TEST_SECS names no test here: {', '.join(sorted(set(TEST_SECS) - listed))}")
        load, mine = [0.0] * parts, []
        for secs, name, t, test in sorted(units, key=lambda u: (-u[0], u[1])):
            i = load.index(min(load))
            load[i] += secs
            if i == part - 1:
                mine.append((t, test))
        tests = sorted({t for t, test in mine})
        for t, test in mine:
            if test is not None:
                picked.setdefault(t[0], []).append(test)
        print(
            f"part {part} of {parts}: {len(mine)} of {len(units)} units, {len(tests)} test binaries"
            + "".join(f", {len(v)} tests of {k}" for k, v in sorted(picked.items()))
            + f" (about {load[part - 1]:.0f} s; the parts: {', '.join(f'{x:.0f}' for x in load)} s)"
        )
    lone = sorted(t[0] for t in tests if t[3] in alone)
    print(
        f"built in {time.monotonic() - started:.0f} s: {len(tests)} test binaries, {jobs} at a time"
        + (f", then alone: {', '.join(lone)}" if lone else ""),
        flush=True,
    )

    # The doc tests, with the same arguments as the build: other packages or features would build the libraries
    # again for them (cargo leaves out a package with no library). None when no package asked has a library.
    doc = ["cargo", "test", "--doc", *argv] if lib_packages and part == 1 and only is None else None
    if dry:
        for name in (["doc tests"] if doc else []) + [t[0] for t in sorted(tests)]:
            print(f"  {name}" + (f": {len(picked[name])} tests" if name in picked else ""))
            for test in sorted(picked.get(name, [])):
                print(f"    {test}")
        return 0

    def run(task):
        name, cmd, folder, env = task
        t = time.monotonic()
        with tempfile.TemporaryFile("w+") as out:
            code = subprocess.run(cmd, cwd=folder, env=env, stdout=out, stderr=subprocess.STDOUT).returncode
            out.seek(0)
            text = out.read()
        return name, code, time.monotonic() - t, text

    tasks, lone_tasks = [], []
    lone_threads = os.environ.get("CI") and not os.environ.get("RUST_TEST_THREADS")
    for name, exe, folder, target in sorted(tests):
        env = dict(os.environ, CARGO_MANIFEST_DIR=folder)
        # (a --by-test binary: this part's tests of it, each by its whole name)
        cmd = [exe, "--exact", *sorted(picked[name])] if name in picked else [exe]
        if target in alone:
            lone_tasks.append((name, cmd + ([f"--test-threads={ALONE_THREADS}"] if lone_threads else []), folder, env))
        else:
            tasks.append((name, cmd, folder, env))
    if doc:
        tasks.insert(0, ("doc tests", doc, os.getcwd(), dict(os.environ)))

    def done():
        # the others several at a time, then each of the alone ones by itself
        with ThreadPoolExecutor(max_workers=jobs) as pool:
            yield from _as_done(pool, run, tasks)
        for t in lone_tasks:
            print(f"{t[0]}: alone" + (f", {ALONE_THREADS} tests at a time" if lone_threads else ""), flush=True)
            yield run(t)

    failed, times = [], []
    for name, code, secs, text in done():
        times.append((secs, name))
        counted = _counted(text)
        if code == 0 and name in picked and counted != len(picked[name]):
            # (not each test given run once: libtest's filters or a test's name did something else than meant)
            text += f"\nrun-tests.py: {len(picked[name])} tests given, the summary counts {counted}\n"
            code = 3
        print(f"::group::{name}: {'ok' if code == 0 else 'FAILED'} in {secs:.1f} s", flush=True)
        print(text, end="" if text.endswith("\n") else "\n")
        print("::endgroup::", flush=True)
        if code != 0:
            failed.append(name)
            print(f"::error::{name} failed (exit {code})", flush=True)
            # the output again, outside the folded group, so the failure is in sight
            print(text[-20000:], flush=True)
    print(f"all in {time.monotonic() - started:.0f} s; slowest:")
    for secs, name in sorted(times, reverse=True)[:12]:
        print(f"  {secs:6.1f} s  {name}")
    if failed:
        print("failed: " + ", ".join(failed))
        return 1
    return 0


def _listed(t, *only):
    """The names of a test binary's tests (with --ignored: only its #[ignore]d ones), as libtest lists them."""
    out = subprocess.run(
        [t[1], "--list", "--format=terse", *only],
        cwd=t[2],
        env=dict(os.environ, CARGO_MANIFEST_DIR=t[2]),
        stdout=subprocess.PIPE,
        text=True,
        check=True,
    ).stdout
    return [line[: -len(": test")] for line in out.splitlines() if line.endswith(": test")]


def _counted(text):
    """The tests libtest's summary counts (passed, failed, ignored, measured), or None without one."""
    found = re.findall(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured;", text, re.M)
    return sum(int(x) for row in found for x in row) if found else None


def _as_done(pool, fn, tasks):
    from concurrent.futures import as_completed

    for f in as_completed([pool.submit(fn, t) for t in tasks]):
        yield f.result()


if __name__ == "__main__":
    sys.exit(main())
