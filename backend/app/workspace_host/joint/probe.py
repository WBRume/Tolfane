"""Bounded differential observations. No expected outputs or author source leave the sandbox."""

import ast
import json
import shlex
from pathlib import Path

from . import compose, sandbox

_SCRIPT = """
import hashlib, itertools, json, runpy
results = []
for path, name, arity, values in samples:
    try:
        function = runpy.run_path(path)[name]
    except Exception:
        continue
    for args in itertools.islice(itertools.product(values, repeat=arity), 216):
        try:
            output = function(*args)
            result = type(output).__name__ + ':' + repr(output)[:2048]
        except Exception as exc:
            result = 'raises:' + type(exc).__name__
        results.append(hashlib.sha256(result.encode()).hexdigest())
print('observations', json.dumps(results))
"""


def plan(tree, scope, paths):
    cases = []
    for name in paths:
        if (
            not name.endswith(".py")
            or not Path(name).is_relative_to(scope)
            or compose.is_test(name)
            or not (tree / name).is_file()
        ):
            continue
        for func in ast.parse((tree / name).read_bytes()).body:
            if not isinstance(func, ast.FunctionDef) or func.name.startswith("_"):
                continue
            arity = len(func.args.args)
            if not 1 <= arity <= 3:
                continue
            numbers = [
                n.value
                for n in ast.walk(func)
                if isinstance(n, ast.Constant) and type(n.value) is int and 1 < n.value < 512
            ]
            values = [0, 1, -1, True, False, 100]
            if arity == 1:
                values += ["", " ", "a/b", "Ａ／Ｂ", None]
                for n in sorted(set(numbers))[:6]:
                    for v in range(n - 1, n + 2):
                        values.extend([v, "a" * v])
            cases.append([str(Path(name).relative_to(scope)), func.name, arity, values])
            if len(cases) == 3:
                return cases
    return cases


def observe(tree, scope, cases, anchor=None):
    script = "samples=" + repr(cases) + _SCRIPT
    code, output, _ = sandbox.run(tree, "python3 -B -c " + shlex.quote(script), cwd=scope, timeout=6, anchor=anchor)
    if code or "observations " not in output:
        return []
    try:
        data = json.loads(output.rsplit("observations ", 1)[1])
        if isinstance(data, list) and all(isinstance(entry, str) and len(entry) == 64 for entry in data):
            return data
    except ValueError:
        pass
    return []


def compare(runs, scope, paths, base, own, combined=None, *, overlay=False):
    cases = plan(own, scope, paths)
    if not cases:
        return
    baseline = observe(base, scope, cases)
    for label, tree in (("owner_probe", own), ("joint_probe", combined)):
        if tree is None:
            continue
        values = observe(tree, scope, cases, base if overlay else None)
        if not values or len(values) != len(baseline):
            runs.append({"label": label, "status": "unknown", "count": 0})
            continue
        changes = sum(a != b for a, b in zip(values, baseline, strict=True))
        runs.append(
            {"label": label, "status": "different" if changes else "equal", "count": len(values), "changes": changes}
        )
