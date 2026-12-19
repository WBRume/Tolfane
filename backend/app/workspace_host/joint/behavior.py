"""Replay exact owner deltas and execute pinned test contracts in disposable overlays."""

import hashlib
import os
import re
import shlex
import subprocess
import tempfile
import time
from functools import lru_cache, partial
from pathlib import Path

from ..layout import read_json, write_json
from . import compose, sandbox, trees

NODE = (".ts", ".mts", ".cts", ".js", ".mjs", ".cjs")
TYPES = (".ts", ".mts", ".cts")
POLICY = "independent-overlay-2"


def environment():
    tools = sandbox.toolchain()
    stamp = []
    if tools:
        for key in (
            "bin/node",
            "bin/tsc",
            "typescript/lib/_tsc.js",
            "typescript/package.json",
            "node_modules/@types/node/package.json",
        ):
            path = tools / key
            if path.is_file():
                st = path.stat()
                stamp.append([str(path), st.st_ino, st.st_size, st.st_ctime_ns])
    return trees.digest([POLICY, stamp])


def replay(base, own, paths, temp):
    """Use a sparse Git diff, including additions, deletions and executable bits."""
    for folder in ("a", "b", "check"):
        (temp / folder).mkdir()
    for key in paths:
        before = trees.value(base, key)
        if before:
            for folder in ("a", "check"):
                trees.replace(temp / folder, key, before)
        after = trees.value(own, key)
        if after:
            trees.replace(temp / "b", key, after)

    def git(*args, data=None):
        return subprocess.run(
            ["git", "-c", "core.autocrlf=false", *args],
            input=data,
            cwd=temp,
            capture_output=True,
            timeout=15,
            env={
                "PATH": os.environ["PATH"],
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_CEILING_DIRECTORIES": str(temp.parent),
            },
        )

    patch = git("diff", "--no-index", "--binary", "--no-ext-diff", "--no-textconv", "--no-renames", "a", "b")
    if patch.returncode != 1 or not patch.stdout:
        return False
    applied = git("apply", "--no-index", "--whitespace=nowarn", "-p2", "--directory=check", "-", data=patch.stdout)
    return applied.returncode == 0 and trees.files(temp / "check") == trees.files(temp / "b")


def _fingerprint(edits):
    return {k: [hashlib.sha256(v[0]).hexdigest(), v[1]] if v else None for k, v in edits.items()}


def _node_checks(candidate, anchor, tests):
    """Only Node's built-in test runner. Never run package scripts or install dependencies."""
    command = "node --test --test-concurrency=1 --test-reporter=tap " + shlex.join("./" + name for name in tests)
    code, output, _ = sandbox.run(candidate, command, timeout=15, anchor=anchor)
    if code in (126, 127):
        return {"status": "unknown", "count": 0}
    totals = {k: int(n) for k, n in re.findall(r"^# (tests|pass|fail|skipped|todo|cancelled) (\d+)$", output, re.M)}
    count = totals.get("tests", 0)
    status = "unknown"
    if code or totals.get("fail") or totals.get("cancelled"):
        status = "failed"
    elif count and count == totals.get("pass") and not totals.get("skipped") and not totals.get("todo"):
        status = "passed"
    result = {"status": status, "count": count}
    if status == "failed":
        # Keep arbitrary stdout and project data out of future model context.
        result["failures"] = [
            Path(k).name for k in tests if re.search(r"(?m)^\s+location: .*" + re.escape(Path(k).name), output)
        ][:4]
        result["differences"] = [
            list(pair) for pair in re.findall(r"^\s+expected: (-?\d{1,12})\s+actual: (-?\d{1,12})$", output, re.M)[:3]
        ]
    return result


def _compile(candidate, anchor, files):
    args = (
        "tsc --ignoreConfig --noEmit --strict --skipLibCheck --allowImportingTsExtensions "
        "--target es2024 --module esnext --moduleResolution bundler "
    )
    tools = sandbox.toolchain()
    if tools and (tools / "node_modules/@types/node").is_dir():
        args += "--typeRoots /tools/node_modules/@types --types node "
    code, output, _ = sandbox.run(candidate, args + shlex.join("./" + k for k in files), timeout=18, anchor=anchor)
    if not code:
        return {"status": "passed", "count": len(files)}
    codes = sorted(set(re.findall(r"error (TS\d+):", output)))
    # Missing project dependencies are inconclusive. Do not treat absent SDKs as successful builds.
    missing = {"TS2307", "TS2688", "TS2792", "TS7016", "TS2591", "TS2580", "TS5023"}
    status = "failed" if codes and not missing.intersection(codes) else "unknown"
    return {"status": status, "count": len(files), "diagnostics": codes[:6]}


@lru_cache(maxsize=48)
def _adjacent(base, directory):
    return tuple(
        p.relative_to(base).as_posix()
        for p in (base / directory).glob("*")
        if p.is_file()
        and p.name.endswith(NODE)
        and compose.is_test(p.relative_to(base).as_posix())
        and p.stat().st_size <= 256_000
        and b"node:test" in p.read_bytes()
    )


def _plan(base, edits):
    tests, sources = set(), set()
    for name, value in edits.items():
        if not name.endswith(NODE):
            continue
        if compose.is_test(name):
            if value and b"node:test" in value[0]:
                tests.add(name)
        else:
            tests.update(_adjacent(base, str(Path(name).parent)))
            if name.endswith(TYPES) and value:
                sources.add(name)
    return sorted(tests), sorted(sources)


class Verification:
    def __init__(self, root, owner, fresh):
        self.store = root / owner["id"]
        self.base, _ = trees.version(self.store, owner["base"])
        self.baseline = read_json(self.store / "records" / (owner["base"] + ".json"))["tree"]
        self.fresh = fresh
        self.runtime = environment()

    def cached(self, category, key, run):
        if not self.fresh():
            raise Superseded
        path = (
            self.store / "records" / ("check-" + trees.digest([self.runtime, self.baseline, category, key]) + ".json")
        )
        hit = read_json(path)
        if hit:
            return dict(hit, cached=True, elapsed_ms=0)
        start = time.monotonic()
        check = run()
        if check["status"] in ("passed", "failed"):
            write_json(path, check)
        return dict(check, cached=False, elapsed_ms=round((time.monotonic() - start) * 1000))

    def independent(self, own, paths):
        def run():
            with tempfile.TemporaryDirectory(dir=self.store) as tmp:
                passed = replay(self.base, own, paths, Path(tmp))
            return {"status": "passed" if passed else "failed", "count": len(paths)}

        values = {key: trees.value(own, key) for key in paths}
        return self.cached("replay", _fingerprint(values), run)

    def execute(self, label, edits, *, compile_sources=True):
        tests, sources = _plan(self.base, edits)
        if not tests and not (compile_sources and sources):
            return []
        signature = _fingerprint(edits)
        checks = []
        with tempfile.TemporaryDirectory(dir=self.store) as tmp:
            folder = Path(tmp) / "candidate"
            anchor = self.base
            if any(value is None for value in edits.values()):
                # A deletion must hide the anchor file; never resurrect it on a lower layer.
                trees.materialize(anchor, folder)
                anchor = None
            else:
                folder.mkdir()
            for key, value in edits.items():
                trees.replace(folder, key, value)
            plans = []
            if tests:
                plans.append(("tests", tests, _node_checks))
            if sources and compile_sources:
                plans.append(("types", sources, _compile))
            for kind, names, runner in plans:
                if len(names) > 24:
                    checks.append({"label": label + "_" + kind, "status": "unknown", "count": 0})
                    continue
                check = self.cached(kind, [signature, names], partial(runner, folder, anchor, names))
                checks.append(dict(check, label=label + "_" + kind))
        return checks


class Superseded(Exception):
    """The active member vector changed. Only a fresh plan can publish evidence."""
