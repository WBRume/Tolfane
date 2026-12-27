"""Recompute first-Read evidence without connecting to the test environment."""

import json
from pathlib import Path
from statistics import median

ROOT = Path(__file__).parent / "evidence" / "first-read"
COMMIT = "03f58a161d3cd92b21ef6e94d07ab741aeb1473f"
FILE = "packages/util/time/src/duration.ts"
METHODS = ["fromHours(", "toMinutes(", "minus("]


def load(name):
    return json.loads((ROOT / f"{name}.json").read_text(encoding="utf-8"))


def verify():
    results = load("results")
    offset = load("clocks")["used"]
    assert offset == median(row[1] for row in load("clocks")["samples"])
    windows = {w["name"]: w for w in load("windows")}
    assert not windows["ide-B"]["status"] or all(
        FILE not in f for f in windows["ide-B"]["status"]
    )
    spans = load("spans")
    diffs = load("diffs")
    final = load("cohorts")["after"] + load("cohorts")["post_deploy"]
    for group, folder in load("groups").items():
        runs = sorted(load(group)["rounds"], key=lambda x: x["seconds"]["tag"])
        assert len(runs) == 3
        assert max(r["backend"]["events"]["user"] for r in runs) < min(
            r["backend"]["end"] for r in runs
        )
        for i, run in enumerate(runs):
            tag = f"{group}-{'abc'[i]}"
            m = run["seconds"]
            clock, job, proof = run["client_ms"], run["backend"], run["proof"]
            assert m["tag"] == tag and job["task"] == proof["id"]
            assert all(results[tag][k] == v for k, v in m.items())
            assert job["users"] == 1 and job["status"] == "SUCCESS"
            assert proof["branch"] == f"measure-{group}-1227"
            assert proof["sealed"] and not proof["open"] and all(proof["mounts"])
            assert any(x.get("refs") == [COMMIT] for x in run["node"])
            assert job["model"] == "volcengine-plan/volcengine/deepseek-v4.1-flash"
            if i == 0:
                assert any(t[:2] == ["edit", "completed"] for t in job["tools"])
            if i == 1:
                assert any(t[:3] == ["shell", "completed", True] for t in job["tools"])
            tool = job["tools"][0]
            assert tool[:2] == ["read", "completed"]
            for k, ts in [
                ("first_tool", tool[3]),
                ("first_result", tool[5]),
                ("opencode", job["events"]["user"]),
                ("text", job["events"]["text"]),
                ("prepared", run["prepare"]["ended"]),
            ]:
                assert abs((ts - offset - clock["start"]) / 1000 - m[k]) < 0.001
            assert m["first_tool"] <= m["first_result"] <= m["text"]
            assert m["open"] == round((clock["opened"] - clock["start"]) / 1000, 3)
            for k, field, value in [
                ("mounted", "ready", True),
                ("cut", "point", "cut"),
                ("bound", "pending", False),
            ]:
                found = next(x["at"] for x in run["node"] if x.get(field) == value)
                assert abs((found - offset - clock["start"]) / 1000 - m[k]) < 0.001
            private, _, base = proof["files"]
            assert not base["features"]
            assert set(private["features"]) <= {METHODS[i]}
            if m["tag"].endswith("-c"):
                assert m["visible"] == round(
                    (clock["visible"] - clock["start"]) / 1000, 3
                )
                _, start, dur = next(
                    e
                    for e in run["native"]
                    if e[0] == "collaboration.first-connect.total"
                )
                assert m["local"] == round((start + dur - clock["start"]) / 1000, 3)
                work = windows["ide-B-task-" + folder]
                assert work["commit"] == COMMIT
                assert work["files"][FILE]["sha256"].lower() in {
                    base["sha256"],
                    private["sha256"],
                }
            ok = bool(
                not proof["failed"]
                and proof["keys"] == ["deepseek-harness-1226/" + FILE]
                and private["features"] == [METHODS[i]]
                and proof["delta"][0] == private["sha256"]
            )
            assert run["independent"] == results[tag]["independent"] == ok
            if group in final:
                assert ok and diffs[tag]["removed"] == 0 and diffs[tag]["added"] > 0
                assert spans[tag]["seed"] == ("fill" if tag == "pr16-a" else "hit")
                assert spans[tag]["small_files"] == 25178 and spans[tag]["reused_cut"]
                if i == 2:
                    assert work["status"] == [" M " + FILE]
                    assert work["files"][FILE]["sha256"].lower() == private["sha256"]
        print(group, "eligible", sum(r["independent"] for r in runs), "/ 3")
    for side, groups in load("cohorts").items():
        subset = [r for k, r in results.items() if k.split("-")[0] in groups]
        assert len(subset) == len(groups) * 3
        print(
            side,
            {
                key: round(median(r[key] for r in subset if r.get(key) is not None), 3)
                for key in (
                    "open",
                    "opencode",
                    "mounted",
                    "cut",
                    "bound",
                    "first_result",
                    "text",
                    "visible",
                    "local",
                    "finish",
                )
            },
        )


if __name__ == "__main__":
    verify()
