"""Offline checks for the saved measurements. Run from the experiment directory."""

import json
from pathlib import Path
from statistics import median

DIR = Path(__file__).parent / "evidence"


def rows(name, count):
    data = [
        json.loads(line) for line in (DIR / (name + ".jsonl")).read_text().splitlines()
    ]
    assert len(data) == count, name
    return data


def windows(name, width):
    data = rows(name, 12 * width)
    for row in data:
        assert row["files"] == 25210 and row["bytes"] == 184737834
        assert (
            row["tree_sha256"]
            == "a1f9aeb874ece0373d1d916759b1e3522b6de3ea2fcfa18df3b4628ce9bb91be"
        )
        assert (
            row["index"]
            == "239659879a93ecf1f69305d79e43ca2d5d852e17f8850dd3db1babb7849f18f3"
        )
        assert row["samples"] and row["processes"] >= 2
    for mode in ("git", "gix", "claim"):
        group = [r for r in data if r["mode"] == mode]
        assert len(group) == width * 4
        print(name, mode, "median", median(r.get("batch", r["total"]) for r in group))
    assert {r["slot"] for r in data if r["mode"] == "claim"} == {
        r["slot"] for r in data if r["mode"] == "gix"
    }


def xfs():
    proofs = json.loads((DIR / "replay.json").read_text())
    assert proofs["baseline_unchanged"] and proofs["held"] == ["B"]
    for order, status in proofs["orders"].items():
        assert status["clean"] == (not {"B", "C"}.issubset(order))
    for run, size in [("xfs", 32), ("pack", 9)]:
        data = rows(run, size)
        assert data[-1]["engine"]["ok"]
        groups = {}
        for row in data:
            engine = row["engine"]
            if "result" in engine:
                groups.setdefault((row["count"], row["seq"]), []).append(
                    engine["result"]
                )
            elif row["action"] == "hundred":
                assert engine["ids"] == 100
            elif row["action"] == "export":
                assert engine["file"] == proofs["files"][row["seq"]]
        assert len(groups) == (12 if run == "xfs" else 4)
        assert all(len(pair) == 2 and pair[0] == pair[1] for pair in groups.values())
    checks = rows("checkpoints", 101)
    assert checks[-1]["proof"]["ok"]
    assert [r["index"] for r in checks[:-1]] == list(range(100))
    assert len({r["id"] for r in checks[:-1]}) == 100
    for row in rows("trio", 8):
        got = {t["owner"]: t["engine"]["file"] for t in row["tasks"]}
        assert got == proofs["files"]


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("assertions required")
    windows("t1", 1)
    windows("p3", 3)
    xfs()
    print("evidence checks passed")
