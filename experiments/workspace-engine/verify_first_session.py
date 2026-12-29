"""Recompute client latency and check the sealed deliveries. No network or services."""

import json
from pathlib import Path
from statistics import median

ROOT = Path(__file__).parent / "evidence" / "first-session"


def load(name):
    return json.loads((ROOT / (name + ".json")).read_text(encoding="utf-8"))


def verify():
    baseline = "03f58a161d3cd92b21ef6e94d07ab741aeb1473f"
    advanced = "da0d9842537f4ce472691d53ad9467eaa5a0b0a8"
    offset = load("clocks")["used"]
    rows = load("results")
    windows = {row["name"]: row for row in load("windows")}
    draft = "packages/experimental/liveshare/src/owner-gateway/retry-backoff.ts"
    assert (
        windows["ide-B"]["files"][draft]["sha256"]
        == "241EAEA8E204B4D157FA4F22EB4B6DEEC7582FB0F8930814174444D18D8E3747"
    )
    assert (
        windows["ide-B-task-00a604bae2c6"]["files"][draft]["sha256"]
        == "EDF5A5043FDAFE7ABBAE2921F8539B41678B6B1CF48EB1F22B27CAFAE9B7F7CF"
    )
    assert (
        windows["ide-B-task-5f779b83f830"]["files"][draft]["sha256"]
        == "090494BB2FC7BC1BAB526E1D884F01D5BF24D795D8840B92398379F8FBE0BB84"
    )
    for n, folder in [
        (0, "08eca2fdbd3f"),
        (1, "c43cf47a8d42"),
        (2, "ebcb4dcf5546"),
        (6, "aa43e046592e"),
        (8, "00a604bae2c6"),
        (9, "9753d11c7550"),
    ]:
        runs = sorted(load(f"pr{n}")["rounds"], key=lambda run: run["seconds"]["tag"])
        assert len(runs) == 3
        assert max(r["backend"]["events"]["user"] for r in runs) < min(
            r["backend"]["end"] for r in runs
        )
        for idx, run in enumerate(runs):
            m = run["seconds"]
            tag = f"pr{n}-{'abc'[idx]}"
            clock = run["client_ms"]
            start = clock["start"]
            provider = run["backend"]
            proof = run["proof"]
            assert m["tag"] == tag and rows[tag]["ok"] and provider["users"] == 1
            assert provider["task"] == run["prepare"]["task"] == proof["id"]
            assert run["prepare"]["status"] == provider["status"] == "SUCCESS"
            assert m["open"] == round((clock["opened"] - start) / 1000, 3)
            for k, event in [("opencode", "user"), ("text", "text")]:
                assert m[k] == round(
                    (provider["events"][event] - start - offset) / 1000, 3
                )
            if n >= 6:
                assert (
                    m["opencode"] < m["prepared"]
                    and m["first_tool"] < m["bound"] < m["first_result"]
                )
                assert any(s.get("pending") is True for s in run["node"])
                if idx == 2:
                    assert m["opencode"] < m["registered"]
            assert any(
                t[1] == "completed"
                and (t[0] == "shell" and t[2] if idx == 1 else t[0] == "edit")
                for t in provider["tools"]
            )
            own, _, original = proof["files"]
            assert proof["keys"] == [
                "deepseek-harness-1226/packages/util/time/src/duration.ts"
            ]
            assert proof["sealed"] and not proof["open"] and not proof["failed"]
            assert own["sha256"] == proof["delta"][0] and not original["features"]
            assert own["features"] == [["fromHours("], ["toMinutes("], ["minus("]][idx]
        client = windows["ide-B-task-" + folder]
        c = runs[2]
        assert client["commit"] == (advanced if n in (2, 9) else baseline)
        start_at, elapsed = next(
            (s, d)
            for name, s, d in c["native"]
            if name == "collaboration.first-connect.total"
        )
        assert c["seconds"]["local"] == round(
            (start_at + elapsed - c["client_ms"]["start"]) / 1000, 3
        )
        result = client["files"]["packages/util/time/src/duration.ts"]
        if n:
            assert result["sha256"].lower() == c["proof"]["files"][0]["sha256"]
        else:
            assert not result["methods"]
    assert len(rows) == 30
    assert {k for k, v in rows.items() if not v["independent"]} == {
        "pr3-b",
        "pr4-c",
        "pr7-a",
        "pr7-b",
    }
    for groups in [(0, 1, 2), (6, 8, 9), (8, 9)]:
        data = [v for k, v in rows.items() if int(k[2]) in groups]
        print(
            groups,
            {
                k: round(median(r[k] for r in data if r[k] is not None), 3)
                for k in ("open", "opencode", "text", "visible", "local")
            },
        )


if __name__ == "__main__":
    verify()
