"""Offline replay only. Never updates the real index, refs, checkout, or review status."""

import hashlib
import itertools
import json
import os
import subprocess as sp
import sys
import tempfile
from pathlib import Path

BASE = "03f58a161d3cd92b21ef6e94d07ab741aeb1473f"
DOC = "packages/util/time/src/duration.ts"
SUBJECTS = "ABC"
BEHAVIOR = """
import { Duration as D } from './result.mts'
import assert from 'node:assert/strict'
const want = process.argv[2]
assert.equal(typeof D.fromMinutes, want.includes('A') ? 'function' : 'undefined')
assert.equal(typeof D.prototype.toSeconds, want.includes('B') ? 'function' : 'undefined')
assert.equal(typeof D.prototype.plus, want.includes('C') ? 'function' : 'undefined')
if (want.includes('A')) {
  assert.equal(D.fromMinutes(1.5).decompose().seconds, 30)
  assert.throws(() => D.fromMinutes(Number.MAX_SAFE_INTEGER), TypeError)
}
if (want.includes('B')) {
  assert.equal(D.fromMilliseconds(-1250).toSeconds(), -1.25)
}
if (want.includes('C')) {
  const first = D.fromMilliseconds(7)
  assert.equal(first.plus(D.fromMilliseconds(-2)).decompose().milliseconds, 5)
  assert.equal(first.decompose().milliseconds, 7)
  assert.throws(() => first.plus(D.fromMilliseconds(Number.MAX_SAFE_INTEGER)), TypeError)
}
"""


def verify(tmp, data, names):
    (tmp / "result.mts").write_bytes(data)
    sp.run(["node", "check.mjs", names], cwd=tmp, check=True)


def merge(tmp, current, candidate):
    (tmp / "current.ts").write_bytes(current)
    result = sp.run(
        ["git", "merge-file", "-p", "current.ts", "base.ts", str(candidate)],
        cwd=tmp,
        stdout=sp.PIPE,
        check=False,
    )
    if result.returncode not in [0, 1]:
        raise RuntimeError(result.returncode)
    return None if result.returncode else result.stdout


def main(tmp, root):
    inputs = root / "inputs"
    (tmp / "check.mjs").write_text(BEHAVIOR, encoding="utf-8")
    env = dict(os.environ, GIT_INDEX_FILE=str(tmp / "index"))
    paths = {a: inputs / (a + ".ts") for a in SUBJECTS}

    def git(*args):
        return sp.check_output(
            [
                "git",
                "-C",
                str(root / "slot-t10b"),
                "--no-optional-locks",
                "-c",
                "core.hooksPath=NUL",
                *args,
            ],
            env=env,
        )

    baseline = git("show", BASE + ":" + DOC)
    (tmp / "base.ts").write_bytes(baseline)
    verify(tmp, baseline, "")
    proofs = {}
    for a in SUBJECTS:
        git("read-tree", BASE)
        patch = str(inputs / (a + ".patch"))
        git("apply", "--cached", "--check", patch)
        git("apply", "--cached", patch)
        assert git("diff", "--cached", "--name-only", BASE).decode().splitlines() == [
            DOC
        ]
        data = git("show", ":" + DOC)
        assert data == paths[a].read_bytes()
        verify(tmp, data, a)
        proofs[a] = hashlib.sha256(data).hexdigest()
    orders = {}
    for length in (2, 3):
        for order in itertools.permutations(SUBJECTS, length):
            accepted = ""
            candidate = baseline
            for a in order:
                data = merge(tmp, candidate, paths[a])
                if data is None:
                    break
                accepted += a
                verify(tmp, data, accepted)
                candidate = data
            key = "".join(order)
            expected = not {"B", "C"}.issubset(order)
            assert (accepted == key) == expected
            orders[key] = {
                "clean": expected,
                "applied": accepted,
                "sha256": hashlib.sha256(candidate).hexdigest(),
            }
    for a in "BC":
        assert orders[a + "A"]["sha256"] == orders["A" + a]["sha256"]
    # Remove one participant by reprojecting from its peers, never by reverting a joint patch.
    assert merge(tmp, baseline, paths["A"]) == paths["A"].read_bytes()
    assert git("show", BASE + ":" + DOC) == baseline
    print(
        json.dumps(
            {
                "files": proofs,
                "orders": orders,
                "held": ["B"],
                "baseline_unchanged": True,
            }
        )
    )


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        main(Path(folder), Path(sys.argv[1]).resolve())
