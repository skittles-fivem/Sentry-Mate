#!/usr/bin/env python3
"""Runs the tests of some packages the way `cargo test` does, but several test binaries at once.

    .github/run-tests.py [-j N] [--part K/N --slow 'PACKAGE/TARGET=SECS ...'] -- [--list] CARGO-TEST-ARGS... [-- TEST-ARGS...]
    (e.g. -- -p web; or -- --workspace -- --include-ignored --skip measure_)

`cargo test` runs one test binary at a time, and most of them wait more than they work (a server started, files
written and read back), so a part of the fast set took as long as its slowest binaries added up (web: about 190 s
of tests on 4 cores). This builds every test binary once (`cargo test --no-run`, the same build), then runs them N
at a time (default: the machine's cores), each in its package's folder with CARGO_MANIFEST_DIR set, as cargo runs
them, and the doc tests beside them (`cargo test --doc` with the same arguments, so nothing is built again). Each binary's
output is printed whole when it ends, with its time; the run fails when any of them does, and the times end the
log, slowest first (docs/development.md keeps what they were).

With --part K/N only part K of N of the binaries runs (every part builds them all): the binaries are dealt out
slowest first, each to the part with the least time so far, by the times --slow gives (a package and test target,
e.g. web/charges or engine/engine for its unit tests, and its seconds; any other counts 3 s), so the parts take
about as long on N machines. The doc tests are in part 1.

A --slow name can also be one test of a binary, PACKAGE/TARGET::TEST (the test's whole path, as `--list` prints
it, e.g. engine/engine::gps_fit::tests::pairs_of_wrong_moments_are_left_out_before_scoring): that test then runs on
its own (`BINARY --exact TEST`), dealt out like a binary, and the rest of its binary without it (`--skip TEST
--exact`), so one binary's slow tests run on several cores and machines at once. A test named so that the binary
does not have fails the run (`running 0 tests`): the list is kept in step with the tests.

TEST-ARGS (after a second `--`) go to every test binary and the doc tests, as with `cargo test -- ...`. A binary
run with --exact (the rest of one whose tests run on their own) would take each --skip as a whole name, so for it
the --skip of TEST-ARGS become the whole names of its tests they leave out (from the binary's --list).

--list (first of CARGO-TEST-ARGS) builds as for a run, then prints the tests this part would run, one a line
(binary, test and unit, tab-separated, as libtest's --list gives them with each unit's own arguments), and runs
none: the parts of a --part split can be checked to hold every test exactly once.
"""

import json
import os
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor


def main() -> int:
    argv = sys.argv[1:]
    jobs = os.cpu_count() or 2
    part, parts, slow = 1, 1, {}
    while len(argv) >= 2 and argv[0] in ("-j", "--part", "--slow"):
        if argv[0] == "-j":
            jobs = int(argv[1])
        elif argv[0] == "--part":
            part, parts = (int(x) for x in argv[1].split("/"))
        else:
            # (commas or white space between them)
            slow = {k: float(v) for k, v in (x.rsplit("=", 1) for x in argv[1].replace(",", " ").split())}
        argv = argv[2:]
    if argv[:1] == ["--"]:
        argv = argv[1:]
    listing = argv[:1] == ["--list"]
    if listing:
        argv = argv[1:]
    # CARGO-TEST-ARGS -- TEST-ARGS: what follows a second `--` is for each test binary, as with cargo test
    argv, test_args = (argv[: argv.index("--")], argv[argv.index("--") + 1 :]) if "--" in argv else (argv, [])
    # (--skip X skips every test whose name has X in it; a binary run with --exact takes it as a whole name)
    skips = [test_args[i + 1] for i, a in enumerate(test_args[:-1]) if a == "--skip"]
    flags = [a for i, a in enumerate(test_args) if a != "--skip" and (i == 0 or test_args[i - 1] != "--skip")]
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
            tests.append((f"{name} {kind} {target['name']}", m["executable"], folder, f"{name}/{target['name']}"))
    # The units that run: a binary (less the tests named on their own), or one test of it (`TARGET::TEST`).
    # (name, command, package folder, seconds, one test alone)
    units = []
    for name, exe, folder, target in tests:
        # (a test --skip leaves out is not run on its own either)
        alone = sorted(
            t for t in (k.split("::", 1)[1] for k in slow if k.startswith(target + "::")) if not any(s in t for s in skips)
        )
        if alone:
            # --exact makes every --skip a whole name: the --skip of TEST-ARGS become the whole names they leave out
            listed = subprocess.run(
                [exe, "--list", "--format", "terse", *flags], cwd=folder, stdout=subprocess.PIPE, text=True, check=True
            ).stdout
            names = [line.rsplit(": ", 1)[0] for line in listed.splitlines() if line.endswith((": test", ": bench"))]
            left_out = alone + sorted(n for n in names if any(s in n for s in skips))
            rest = [exe, *flags, *(a for t in left_out for a in ("--skip", t)), "--exact"]
        else:
            rest = [exe, *test_args]
        units.append((name, rest, folder, slow.get(target, 3.0), False))
        units += [(f"{name} {t}", [exe, *flags, "--exact", t], folder, slow[f"{target}::{t}"], True) for t in alone]
    if parts > 1:
        load, mine = [0.0] * parts, []
        for u in sorted(units, key=lambda u: (-u[3], u[0])):
            i = load.index(min(load))
            load[i] += u[3]
            if i == part - 1:
                mine.append(u)
        print(f"part {part} of {parts}: {len(mine)} of {len(units)} test units (about {load[part - 1]:.0f} s)")
        units = mine
    if listing:
        # each unit's tests, as its command would run them (libtest's --list takes the same filters), one a line:
        # BINARY-PATH<TAB>TEST<TAB>UNIT; nothing is run
        for name, cmd, folder, _, _ in sorted(units, key=lambda u: u[0]):
            listed = subprocess.run(
                [*cmd, "--list", "--format", "terse"], cwd=folder, stdout=subprocess.PIPE, text=True, check=True
            ).stdout
            for line in listed.splitlines():
                if line.endswith((": test", ": bench")):
                    print(f"{cmd[0]}\t{line.rsplit(': ', 1)[0]}\t{name}")
        return 0
    print(f"built in {time.monotonic() - started:.0f} s: {len(units)} test units, {jobs} at a time", flush=True)

    # The doc tests, with the same arguments as the build: other packages or features would build the libraries
    # again for them (cargo leaves out a package with no library). None when no package asked has a library.
    doc = ["cargo", "test", "--doc", *argv, *(["--", *test_args] if test_args else [])] if lib_packages and part == 1 else None

    def run(task):
        name, cmd, folder, env, alone = task
        t = time.monotonic()
        with tempfile.TemporaryFile("w+") as out:
            code = subprocess.run(cmd, cwd=folder, env=env, stdout=out, stderr=subprocess.STDOUT).returncode
            out.seek(0)
            text = out.read()
        if alone and code == 0 and "running 0 tests" in text:
            text += "::error::--slow names a test this binary does not have (renamed or removed?)\n"
            code = 1
        return name, code, time.monotonic() - t, text

    # (the slowest first, so the last to start are the short ones)
    tasks = []
    for name, cmd, folder, _, alone in sorted(units, key=lambda u: (-u[3], u[0])):
        env = dict(os.environ, CARGO_MANIFEST_DIR=folder)
        tasks.append((name, cmd, folder, env, alone))
    if doc:
        tasks.insert(0, ("doc tests", doc, os.getcwd(), dict(os.environ), False))
    failed, times = [], []
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        for name, code, secs, text in _as_done(pool, run, tasks):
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
    for secs, name in sorted(times, reverse=True)[:20]:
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
