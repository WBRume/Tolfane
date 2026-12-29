"""Recompute development access, subsequent tool delays and Windows delivery from archived events."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from statistics import median

from verify_read_grant import verify_replay

ROOT = Path(__file__).resolve().parent / "evidence"
NEW = ROOT / "development-access"
OLD = ROOT / "read-grant"
PATH = "packages/util/time/src/duration.ts"
DRAFT = "packages/experimental/liveshare/src/owner-gateway/retry-backoff.ts"
DRAFT_HASH = "241EAEA8E204B4D157FA4F22EB4B6DEEC7582FB0F8930814174444D18D8E3747"
BASE = "03f58a161d3cd92b21ef6e94d07ab741aeb1473f"
METHODS = {"a": "fromHours(", "b": "toMinutes(", "c": "minus("}


# Negative outcomes are part of the recorded experiment. Validate the
# rejection and the untouched local checkout, never count it as delivery.
ISOLATED = {"pr45": "SYNTAX", "pr52": "OWNERSHIP"}


def load(path):
    return json.loads(path.read_text(encoding="utf-8"))


def rows(root, groups):
    for group in groups:
        yield from load(root / f"{group}.json")["rounds"]


def cost(tool):
    return (tool[5] - tool[3]) / 1000


def measures(run):
    out = run["seconds"].copy()
    tools = run["backend"]["tools"]
    spans = run["spans"]
    for op in ["snapshot_create", "capture_initial", "prepare", "bind_snapshot_ms"]:
        if op in spans:
            out[op] = spans[op] / 1000
    if out.get("bound") is not None:
        out["after_read"] = max(0, out["bound"] - out["first_result"])
    later = [t for t in tools[1:] if t[5]]
    if later:
        out["next"] = cost(later[0])
    reads = [t for t in later if t[0] == "read"]
    if reads:
        out["second_read"] = cost(reads[0])
    writes = [
        t for t in later if t[0] in {"edit", "write", "shell", "bash", "apply_patch"}
    ]
    if writes:
        out["attempt"] = cost(writes[0])
        done = next((t for t in writes if t[1] == "completed"), None)
        if done:
            out["write"] = cost(done)
            out["write_done"] = out["first_tool"] + (done[5] - tools[0][3]) / 1000
    # Historical snapshots only indicate Python use. Measure a confirmed
    # writing command separately when its redacted classification is available.
    backend = run["backend"]
    for i, tool in enumerate(tools[1:], 1):
        if not tool[5]:
            continue
        if tool[0] in {"grep", "glob"}:
            out.setdefault("search", cost(tool))
        if tool[0] == "read" and (kind := backend.get("read_kinds", {}).get(str(i))):
            out.setdefault("read_" + kind, cost(tool))
        if tool[0] in {"edit", "apply_patch", "write"} or i in backend.get(
            "python_writes", []
        ):
            out.setdefault("modification_attempt", cost(tool))
            if tool[1] == "completed":
                out.setdefault("modification_cost", cost(tool))
                out.setdefault(
                    "modification_done",
                    out["first_tool"] + (tool[5] - tools[0][3]) / 1000,
                )
    for name, _, elapsed in run.get("native", []):
        if out.get("local") is not None:
            out[name.split(".")[-1]] = elapsed / 1000
    return out


def compare(runs):
    data = [measures(row) for row in runs]

    def select(key):
        values = [r[key] for r in data if r.get(key) is not None]
        if values:
            return [round(median(values), 4), round(max(values), 4), len(values)]

    return {key: select(key) for key in sorted({k for r in data for k in r} - {"tag"})}


def check(live_root=None):
    sets = load(NEW / "cohorts.json")
    posts = load(NEW / "server-post.json")
    clocks = load(NEW / "clocks.json")
    offset = median(sample[1] for sample in clocks["samples"])
    assert offset == clocks["used"]
    replay = load(NEW / "replay.json")
    dirs = load(NEW / "groups.json")
    windows = {v["name"]: v for v in load(NEW / "windows.json")}
    original = windows["ide-B"]
    assert (
        original["status"] == [" M " + DRAFT]
        and original["files"][DRAFT]["sha256"] == DRAFT_HASH
    )
    attempts = load(NEW / "pr36-c-enable.json")
    assert [x["status"] for x in attempts] == [409] * 16 + [200]
    groups = [
        name
        for kind, cohort in sets.items()
        if not kind.startswith("before")
        for name in cohort
    ]
    assert len(groups) == len(set(groups)) and set(groups) == set(dirs) == set(replay)
    for group in groups:
        records = list(rows(NEW, [group]))
        assert len(records) == 3
        assert max(x["backend"]["start"] for x in records) < min(
            x["backend"]["end"] for x in records
        )
        witness = replay[group]
        assert witness
        if group in ISOLATED:
            # This is a negative control observed during the live run.
            # Only A and B published. The earlier A view was not refreshed.
            assert witness["matches"] == [False, True, True]
        else:
            assert all(witness["matches"]), group
        verify_replay(witness, records, live_root)
        assert len({r["backend"]["task"] for r in records}) == 3
        assert (
            sum(status == 200 and op == "enable" for op, status, *_ in posts[group])
            == 1
        )
        for run in records:
            obs, backend, pr = run["seconds"], run["backend"], run["proof"]
            tag = obs["tag"]
            assert (
                backend["status"] == run["prepare"]["status"] == "SUCCESS"
                and backend["users"] == 1
            )
            assert backend["tools"][0][0:2] == ["read", "completed"]
            read = backend["readback"]
            assert read["full_path"] and read["sequential"] and read["lines"] == 110
            assert read["sha256"] == pr["files"][2]["sha256"] == witness["base"]
            assert pr["sealed"] and not pr["open"] and all(pr["mounts"])
            assert pr["branch"] == f"measure-{group}-1227"
            assert pr["files"][1]["sha256"] == pr["view_key"]
            if group in ISOLATED and tag.endswith("-c"):
                assert not run["independent"] and not pr["keys"] and pr["failed"]
                assert pr["files"][0]["sha256"] == witness["base"]
                assert {ISOLATED[group], "ISOLATED"}.issubset(
                    backend["errors"].values()
                )
                assert all(
                    t[1] != "completed"
                    for t in backend["tools"]
                    if t[0] in {"edit", "write"}
                )
            else:
                assert run["independent"] and not pr["failed"]
                assert pr["keys"] == ["deepseek-harness-1226/" + PATH]
                assert pr["files"][0]["features"] == [METHODS[tag[-1]]]
                assert pr["delta"][0] == pr["files"][0]["sha256"]
            if group not in ISOLATED:
                assert witness["recomposed"] == pr["view_key"]
            assert all(x["refs"] == [BASE] for x in run["node"] if "refs" in x)
            start = run["client_ms"]["start"]

            def seconds(end, start=start):
                return round((end - start - offset) / 1000, 3)

            assert backend["model"] == "volcengine-plan/volcengine/deepseek-v4.1-flash"
            if tag == "pr49-a":
                assert run["spans"]["restart"] == run["spans"]["seed"] == "hit"
            if tag == "pr48-a":
                assert run["spans"]["seed"] == "fill"
            if (
                tag.endswith("-c")
                and (review := run["client_ms"].get("review"))
                and review.get("start")
            ):
                assert review["synced"] and obs["review"] == round(
                    (review["end"] - review["start"]) / 1000, 3
                )
            assert obs["first_tool"] == seconds(backend["tools"][0][3])
            assert obs["authorized"] == seconds(run["spans"]["granted"])
            if group in sets["after"] + sets["cold"] + sets["again"]:
                assert all(t[5] and t[5] >= t[3] for t in backend["tools"])
                if tag.endswith("-b"):
                    assert any(
                        backend["tools"][i][1] == "completed"
                        for i in backend["python_writes"]
                    )
                elif group not in ISOLATED or not tag.endswith("-c"):
                    assert any(t[:2] == ["edit", "completed"] for t in backend["tools"])
            assert obs["first_result"] == seconds(backend["tools"][0][5])
            time = next(x["at"] for x in run["node"] if x.get("pending") is False)
            assert obs["bound"] == seconds(time)
            if tag.endswith("-c"):
                completed = [
                    s + d
                    for k, s, d in run["native"]
                    if k == "collaboration.first-connect.total"
                ]
                assert len(completed) == 1 and obs["local"] == round(
                    (completed[0] - start) / 1000, 3
                )
                assert "manual_retry" not in run["client_ms"]
                local = windows["ide-B-task-" + dirs[group]]
                assert local["commit"] == BASE
                assert local["status"] == ([] if group in ISOLATED else [" M " + PATH])
                assert (
                    local["files"][PATH]["sha256"].lower() == pr["files"][0]["sha256"]
                )
        print(
            group,
            "isolated C, partial alignment" if group in ISOLATED else "verified",
            [
                (r["seconds"]["tag"], r["seconds"]["bound"], r["seconds"]["local"])
                for r in records
            ],
        )
    for kind, groups in sets.items():
        summary = compare(rows(OLD if kind.startswith("before") else NEW, groups))
        print(
            kind,
            {
                name: summary.get(name)
                for name in (
                    "bound",
                    "local",
                    "grant_wait",
                    "next",
                    "write_done",
                    "second_read",
                    "finish",
                )
            },
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--live-root", type=Path)
    check(parser.parse_args().live_root)
