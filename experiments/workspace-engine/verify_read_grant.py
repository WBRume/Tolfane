"""Recompute staged Read and joint alignment evidence without connecting to the test environment."""

import argparse
import hashlib
import json
import re
from pathlib import Path
from statistics import median

ROOT = Path(__file__).parent / "evidence" / "read-grant"
COMMIT = "03f58a161d3cd92b21ef6e94d07ab741aeb1473f"
FILE = "packages/util/time/src/duration.ts"
METHODS = ["fromHours(", "toMinutes(", "minus("]


def load(name):
    return json.loads((ROOT / f"{name}.json").read_text(encoding="utf-8"))


def sha(data):
    return hashlib.sha256(data).hexdigest()


def replay(group, runs, live_root):
    """Reinsert only the byte ranges present in each independent output."""
    verify_replay(load("replay")[group], runs, live_root)


def verify_replay(proof, runs, live_root):
    ids = {r["seconds"]["tag"]: r["proof"] for r in runs}
    assert proof["matches"] == [
        r["proof"]["view_key"] == proof["recomposed"] for r in runs
    ]
    assert all(p["files"][2]["sha256"] == proof["base"] for p in ids.values())
    assert {v["task"] for v in proof["insertions"]} == {
        k for k, p in ids.items() if p["adds"]
    }
    for insert in proof["insertions"]:
        assert ids[insert["task"]]["files"][0]["sha256"] == insert["independent"]
    if live_root is None:
        return
    path = "deepseek-harness-1226/" + FILE
    private = {}
    views = {}
    for key, p in ids.items():
        assert re.fullmatch("[a-f0-9-]{36}", p["id"]) and re.fullmatch(
            "[a-f0-9]{64}", p["base"]
        )
        base = (live_root / "node/layers" / p["base"] / "tree" / path).read_bytes()
        private[key] = (live_root / "tasks" / p["id"] / path).read_bytes()
        views[key] = (live_root / "joint-work" / p["id"] / path).read_bytes()
        assert [sha(b) for b in (private[key], views[key], base)] == [
            f["sha256"] for f in p["files"]
        ]
    combined = base
    parts = dict.fromkeys(ids, base)
    last = 0
    for patch in proof["insertions"]:
        key, offset, size = patch["task"], patch["offset"], patch["length"]
        assert last <= offset <= len(base) and size > 0
        last = offset
        pos = offset + len(parts[key]) - len(base)
        snippet = private[key][pos : pos + size]
        assert len(snippet) == size and sha(snippet) == patch["sha256"]
        parts[key] = parts[key][:pos] + snippet + parts[key][pos:]
        pos = offset + len(combined) - len(base)
        combined = combined[:pos] + snippet + combined[pos:]
    assert private == parts and sha(combined) == proof["recomposed"]
    assert [v == combined for v in views.values()] == proof["matches"]


def verify(live_root=None):
    assert not any(
        x["status"] == "SUCCESS" for x in load("interrupted") if "PR23-" in x["name"]
    )
    assert any(
        x["status"] == "INTERRUPTED" and "PR29-B" in x["name"]
        for x in load("interrupted")
    )
    mid = {a["id"]: a for a in load("pr24-mid")}
    end = {a["id"]: a for a in load("pr24-end")}
    assert mid.keys() == end.keys() and len(end) == 3
    assert sum(x["open"] for x in mid.values()) == 1
    assert len({x["view_key"] for x in mid.values()}) == 2
    assert len({x["view_key"] for x in end.values()}) == 1
    for task, r in end.items():
        assert not r["open"] and r["sealed"] and mid[task]["files"][0] == r["files"][0]
        assert r["files"][1]["features"] == METHODS
    before, closing, final_view = (
        {x["id"]: x for x in load("pr32-" + t)} for t in ("mid", "closing", "end")
    )
    assert before.keys() == closing.keys() == final_view.keys() and len(before) == 3
    assert (
        all(x["open"] for x in before.values())
        and sum(x["open"] for x in closing.values()) == 1
    )
    assert len({x["view_key"] for x in before.values()}) == 3
    assert len({x["view_key"] for x in closing.values()}) == 2
    assert len({x["view_key"] for x in final_view.values()}) == 1
    for task, r in final_view.items():
        assert not r["open"] and r["sealed"]
        assert before[task]["files"][0] == closing[task]["files"][0] == r["files"][0]
        assert before[task]["at"] < closing[task]["at"] < r["at"]
        assert r["files"][1]["features"] == METHODS
    late = {x["id"]: x for x in load("pr35-late")}
    done = {x["id"]: x for x in load("pr35-end")}
    assert late.keys() == done.keys() and len(done) == 3
    for i, rec in enumerate(load("pr35")["rounds"]):
        key = rec["proof"]["id"]
        assert late[key]["open"] == (i == 1) and not done[key]["open"]
        assert (
            late[key]["files"][1]["features"] == [METHODS[:1], METHODS, METHODS[::2]][i]
        )
        assert late[key]["files"][0] == done[key]["files"][0]
        assert done[key]["files"][1] == rec["proof"]["files"][1]
        assert late[key]["at"] < done[key]["at"]
    assert len({x["view_key"] for x in done.values()}) == 1
    results = load("results")
    offset = load("clocks")["used"]
    assert offset == median(row[1] for row in load("clocks")["samples"])
    windows = {w["name"]: w for w in load("windows")}
    assert not windows["ide-B"]["status"] or all(
        FILE not in f for f in windows["ide-B"]["status"]
    )
    assert (
        windows["ide-B"]["files"][
            "packages/experimental/liveshare/src/owner-gateway/retry-backoff.ts"
        ]["sha256"]
        == "241EAEA8E204B4D157FA4F22EB4B6DEEC7582FB0F8930814174444D18D8E3747"
    )
    cohorts = load("cohorts")
    final = cohorts["after"] + cohorts["cold"]
    assert set(results) == {
        g + "-" + who for groups in cohorts.values() for g in groups for who in "abc"
    }
    for group, folder in load("groups").items():
        runs = sorted(load(group)["rounds"], key=lambda x: x["seconds"]["tag"])
        assert len(runs) == 3
        replay(group, runs, live_root)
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
                initial = [
                    e
                    for e in run["native"]
                    if e[0] == "collaboration.first-connect.total"
                ]
                if tag == "pr28-c":
                    assert not initial and m["local"] is None
                    assert (
                        len(
                            [
                                e
                                for e in run["native"]
                                if e[0] == "collaboration.first-connect.install"
                            ]
                        )
                        == 2
                    )
                elif "manual_retry" in clock:
                    _, start, dur = initial[0]
                    assert (
                        clock["manual_retry"] <= start
                        and clock["manual_done"] == start + dur
                    )
                    assert m["local"] is None
                else:
                    _, start, dur = initial[0]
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
            spans = run["spans"]
            assert job["readback"]["full_path"] and job["readback"]["sequential"]
            assert job["readback"]["sha256"] == base["sha256"]
            assert proof["view_key"] == proof["files"][1]["sha256"]
            assert m["grant_wait"] == round(m["authorized"] - m["first_tool"], 3)
            assert m["read_cost"] == round(m["first_result"] - m["first_tool"], 3)
            if "granted" in spans:
                assert (
                    abs(
                        (spans["granted"] - offset - clock["start"]) / 1000
                        - m["authorized"]
                    )
                    < 0.001
                )
                assert tool[3] <= spans["granted"] <= spans["end"] <= tool[5]
                assert m["first_result"] < m["bound"]
            else:
                assert m["authorized"] == m["bound"]
            if group in final:
                assert "granted" in spans and job["readback"]["lines"] == 110
                assert tool[3] <= spans["arrival"] <= spans["granted"]
                assert (
                    min(
                        spans["lookup_ms"],
                        spans["slot_ms"],
                        spans["worker_ms"],
                        spans["validate_ms"],
                    )
                    >= 0
                )
                if tag == "pr35-b":
                    second = job["tools"][1]
                    assert second[:2] == ["read", "completed"]
                    assert spans["arrival"] < tool[5] < spans["arrivals"][1] < second[5]
                    assert second[5] > run["prepare"]["ended"]
            if group in cohorts["after"] + cohorts["before"]:
                assert spans["seed"] == "hit"
            if group in final + cohorts["race"] + cohorts["race_cold"]:
                assert ok and proof["drops"] == 0 and proof["adds"] > 0
                assert spans["files"] == 25178 and spans["input"] == "checkpoint"
                assert proof["files"][1]["features"] == METHODS
                assert len({x["proof"]["view_key"] for x in runs}) == 1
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
                    "grant_wait",
                    "read_cost",
                    "first_result",
                    "text",
                    "visible",
                    "local",
                    "finish",
                )
            },
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "--live-root", type=Path, help="also compare the mounted test files, read-only"
    )
    verify(parser.parse_args().live_root)
