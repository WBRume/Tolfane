import asyncio
import hashlib
import json
from types import SimpleNamespace

import pytest

from app.domains.workspace_collaboration import initial_delivery, permit, permit_timing


def legacy_digest(files):
    rows = [
        [f["path"], f["sha256"], f["content_sha256"], f["size"], f["mode"]]
        for f in sorted(files, key=lambda f: f["path"])
    ]
    return hashlib.sha256(json.dumps(rows, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()


@pytest.mark.parametrize("count", [0, 1, 2048])
def test_verified_manifest_matches_desktop_vectors(count, monkeypatch):
    files = [
        {
            "path": f'文档/{i} 📝 é\u0301 \u2028 \t \\".md',
            "size": i * 15,
            "mode": ("100644", "100755", "120000")[i % 3],
            "sha256": hashlib.sha256(str(i).encode()).hexdigest(),
            "content_sha256": hashlib.sha256(str(i + 1).encode()).hexdigest(),
        }
        for i in reversed(range(count))
    ]
    r = {
        "task_repository_id": "r",
        "repository_id": "id",
        "branch_name": "feat/a",
        "rel_path": "app",
        "base_commit_sha": "head",
        "files": files,
    }
    raw = json.dumps([r], ensure_ascii=False).encode()
    snap = SimpleNamespace(task_id="t", content_digest=hashlib.sha256(raw).hexdigest())
    monkeypatch.setattr(permit, "_proofs", {})
    monkeypatch.setattr(permit.manifest_store, "verified_inventory", lambda db, snapshot: raw)
    proof = permit._verified_repositories(None, snap)
    assert proof == (("r", "id", "feat/a", "app", "head", legacy_digest(files)),)
    assert initial_delivery.files_digest(files) == legacy_digest(files)
    if files:
        for key in ("path", "mode", "size", "sha256", "content_sha256"):
            changed = [dict(files[0], **{key: 42 if key == "size" else "changed"}), *files[1:]]
            assert initial_delivery.files_digest(changed) != proof[0][-1]


def test_invalid_manifest_cannot_prime_proof(monkeypatch):
    monkeypatch.setattr(permit, "_proofs", {})
    monkeypatch.setattr(permit.manifest_store, "verified_inventory", lambda db, snapshot: b'[{"files":NaN}]')
    with pytest.raises(ValueError):
        permit._verified_repositories(None, SimpleNamespace(task_id="t", content_digest="digest"))
    assert not permit._proofs


@pytest.mark.asyncio
async def test_timings_follow_worker_and_never_mix_tasks_or_retain_secrets(monkeypatch):
    captured = {}

    def bind(**kwargs):
        captured[kwargs["task_id"]] = kwargs
        return SimpleNamespace(info=lambda text: None)

    monkeypatch.setattr(permit_timing, "_log", SimpleNamespace(bind=bind))

    async def run(key):
        def work():
            permit_timing.mark("pool")
            permit_timing.mark("proof")
            if key == "denied":
                raise ValueError("private contents")

        with permit_timing.measure(key, "issue"):
            permit_timing.mark("lock")
            await asyncio.to_thread(work)
            permit_timing.mark("unlock")

    results = await asyncio.gather(run("ok"), run("denied"), return_exceptions=True)
    assert isinstance(results[1], ValueError)
    assert captured["ok"]["ok"] and not captured["denied"]["ok"]
    assert "proof" in captured["ok"]["permit_ms"]
    assert "unlock" not in captured["denied"]["permit_ms"]
    assert permit_timing._active.get() is None
    assert "private contents" not in json.dumps(captured)
