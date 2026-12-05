#!/usr/bin/env python3
"""Runs the tests of some packages the way `cargo test` does, but several test binaries at once.

    .github/run-tests.py [-j N] [--part K/N --slow NAME=SECS,...] [--only NAME,...] [--skip NAME,...]
                         [--alone NAME,...] -- CARGO-TEST-ARGS...   (e.g. -- --locked -p web)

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
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor

# The test targets with wall-clock bars, run alone (see above).
ALONE = {"live_during_rebuild", "full_rebuild_stops", "pipeline"}
# Their tests at a time on CI (see above).
ALONE_THREADS = 2


def main() -> int:
    argv = sys.argv[1:]
    jobs = len(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else os.cpu_count() or 2
    part, parts, slow = 1, 1, {}
    only, skip, alone = None, set(), set(ALONE)
    names = lambda s: {x for x in s.split(",") if x}  # noqa: E731
    while len(argv) >= 2 and argv[0] in ("-j", "--part", "--slow", "--only", "--skip", "--alone"):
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
    for opt, asked in (("--only", only or set()), ("--skip", skip)):
        if asked - found:  # (a name mistyped, or a target renamed: its tests would quietly run nowhere)
            print(f"::error::{opt} names no test target here: {', '.join(sorted(asked - found))}", flush=True)
            return 2
    tests = [t for t in tests if (only is None or t[3] in only) and t[3] not in skip]
    if parts > 1:
        load, mine = [0.0] * parts, []
        for t in sorted(tests, key=lambda t: (-slow.get(t[3], 3.0), t[0])):
            i = load.index(min(load))
            load[i] += slow.get(t[3], 3.0)
            if i == part - 1:
                mine.append(t)
        print(f"part {part} of {parts}: {len(mine)} of {len(tests)} test binaries (about {load[part - 1]:.0f} s)")
        tests = mine
    lone = sorted(t[0] for t in tests if t[3] in alone)
    print(
        f"built in {time.monotonic() - started:.0f} s: {len(tests)} test binaries, {jobs} at a time"
        + (f", then alone: {', '.join(lone)}" if lone else ""),
        flush=True,
    )

    # The doc tests, with the same arguments as the build: other packages or features would build the libraries
    # again for them (cargo leaves out a package with no library). None when no package asked has a library.
    doc = ["cargo", "test", "--doc", *argv] if lib_packages and part == 1 and only is None else None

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
        if target in alone:
            cmd = [exe, f"--test-threads={ALONE_THREADS}"] if lone_threads else [exe]
            lone_tasks.append((name, cmd, folder, env))
        else:
            tasks.append((name, [exe], folder, env))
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


def _as_done(pool, fn, tasks):
    from concurrent.futures import as_completed

    for f in as_completed([pool.submit(fn, t) for t in tasks]):
        yield f.result()


if __name__ == "__main__":
    sys.exit(main())
