"""Generate bounded, assertion-free inputs. Execute only in disposable overlays."""

import ast
import itertools
import json
import math
import re
import shlex
import tempfile
from pathlib import Path

from . import behavior, sandbox, trees

_JS = r"""
const rows=JSON.parse(process.argv[1]), result=[];
for (const [file, name, args] of rows) {
  let out=null;
  try {
    const fn=(await import('./'+file))[name];
    if(typeof fn==='function') {
      const x=await fn(...args);
      if(typeof x==='boolean'||Number.isFinite(x)||(typeof x==='string'&&x.length<=100)) out=x;
    }
  } catch {}
  result.push(out);
}
console.log('OBS:'+JSON.stringify(result));
"""
_PY = r"""
import sys,runpy,json
result=[]
for file,name,args in json.loads(sys.argv[1]):
    try:
        x=runpy.run_path(file)[name](*args)
        result.append(x if type(x) in (bool,float,int) or isinstance(x,str) and len(x)<=100 else None)
    except Exception: result.append(None)
print("OBS:"+json.dumps(result))
"""
_FUNCTION = re.compile(r"\bexport\s+(?:async\s+)?(?:function\s+(\w+)|const\s+(\w+)\s*=\s*(?:async\s+)?)\s*\(([^)]*)\)")
_NUM = re.compile(rb"(?<![\w.])\d[\d_]{0,8}(?![\w.])")


def candidates(key, raw):
    if key.endswith(behavior.NODE):
        for match in _FUNCTION.finditer(raw.decode("utf8", "replace")):
            args = [p.strip() for p in match[3].split(",") if p.strip()]
            if len(args) <= 3 and all(re.fullmatch(r"\w+\??(?:\s*:\s*(number|string|boolean))?", a) for a in args):
                yield match[1] or match[2], [p.split(":")[-1].strip() if ":" in p else "number" for p in args]
    if key.endswith(".py"):
        for fn in ast.parse(raw).body:
            if isinstance(fn, ast.FunctionDef) and not fn.name.startswith("_") and len(fn.args.args) <= 3:
                yield (
                    fn.name,
                    [
                        {"str": "string", "bool": "boolean"}.get(getattr(a.annotation, "id", ""), "number")
                        for a in fn.args.args
                    ],
                )


def generate(edits, paths):
    numbers = {0, 1, 2, 10, 100, 1000, 1000000}
    cases = []
    for key in paths:
        value = edits.get(key)
        if value:
            for token in _NUM.findall(value[0])[:24]:
                if token.endswith(b"_") or b"__" in token:
                    continue
                n = int(token)
                if n > 1:
                    numbers.update([n - 1, n, n + 1])
    domains = {
        "number": [*sorted(numbers, reverse=True)[:16], 0, 1, 2, -1],
        "boolean": [True, False],
        "string": ["", "a", "a b", "a/b", "X", "x", "0", "中文"],
    }
    for key in sorted(paths):
        value = edits.get(key)
        if not value:
            continue
        for name, kinds in candidates(key, value[0]):
            values = [list(dict.fromkeys(domains[k])) for k in kinds]
            # Sample every parameter before trying pair combinations.
            probes = {tuple(v[i % len(v)] for v in values) for i in range(20)}
            probes.update(itertools.islice(itertools.product(*values), 12))
            cases.extend([key, name, list(args)] for args in sorted(probes, key=str))
            if len(cases) >= 80:
                return cases[:80]
    return cases


def finite(x):
    return type(x) in (int, float) and abs(x) <= 1e15 and math.isfinite(x)


def execute(store, base, edits, cases):
    values = [None] * len(cases)
    with tempfile.TemporaryDirectory(dir=store) as tmp:
        folder = Path(tmp) / "sample"
        anchor = base
        if any(v is None for v in edits.values()):
            trees.materialize(base, folder)
            anchor = None
        else:
            folder.mkdir()
        for key, value in edits.items():
            trees.replace(folder, key, value)
        for suffix, cmd, source in [
            (behavior.NODE, "node --input-type=module -e ", _JS),
            (".py", "python3 -B -c ", _PY),
        ]:
            subset = [i for i, (k, _, _) in enumerate(cases) if k.endswith(suffix) and edits.get(k, True)]
            if not subset:
                continue
            args = json.dumps([cases[i] for i in subset], separators=(",", ":"))
            if len(args) > 64000:
                continue
            line = cmd + shlex.quote(source) + " " + shlex.quote(args)
            code, out, _ = sandbox.run(folder, line, timeout=10, anchor=anchor)
            if code or "OBS:" not in out:
                continue
            try:
                samples = json.loads(out.rsplit("OBS:", 1)[-1].strip())
            except ValueError:
                continue
            if isinstance(samples, list) and len(samples) == len(subset):
                for i, x in zip(subset, samples, strict=False):
                    if finite(x) or type(x) is bool or isinstance(x, str) and len(x) <= 100:
                        values[i] = x
    return values
