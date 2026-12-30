"""Exact checkout transport and ambiguity handling independent of an HTTP server."""

from app.domains.workspace_collaboration import initial_delivery as delivery


def file(name, raw="one"):
    return {"path": name, "size": len(raw), "sha256": raw, "content_sha256": "normalized", "mode": "100644"}


def manifest(*files):
    return {
        "task_id": "task",
        "repository_set_digest": "set",
        "repositories": [{"task_repository_id": "a", "base_commit_sha": "base", "files": list(files)}],
    }


def inventory(checkout, initial):
    proofs, changes = delivery.between(checkout["repositories"], initial["repositories"])
    return {"checkout": proofs, "changes": changes}, delivery.checkout_anchor(initial, proofs)


def test_anchor_is_canonical_across_languages():
    rows = [file("\U00010000", "3"), file("\ue000", "1")]
    rows[0].update(content_sha256="4", mode="100755", size=6)
    rows[1].update(content_sha256="2", size=5)
    root = manifest(*rows)
    root["repositories"].insert(0, {"task_repository_id": "b", "base_commit_sha": "head", "files": []})
    assert inventory(root, root)[1] == "checkout:14c2ed949907fe3bc8362051355d65281fd3313037ac09c1b91129692904e43b"


def test_preserves_checkout_changes_and_deletes_without_dropping_only_byte_changes():
    clean = manifest(file("a"), file("b"), file("d"), file("e"))
    initial = manifest(file("a", "two"), file("b"), file("d"))
    target = manifest(file("a", "two"), file("b", "two"), file("c"))
    proof, anchor = inventory(clean, initial)
    wire = delivery.from_checkout(initial, proof, target, anchor)
    assert wire["delta"]["base_snapshot_id"] == anchor
    assert wire["repositories"][0]["files"] == target["repositories"][0]["files"]
    assert wire["repositories"][0]["deleted"] == ["d", "e"]
    assert delivery.from_checkout(initial, proof, target, anchor[:-1]) is target
    target["repositories"][0]["base_commit_sha"] = "changed"
    assert delivery.from_checkout(initial, proof, target, anchor) is target


def test_ambiguous_deletion_and_mismatched_task_fail_back_to_full_manifest():
    clean, initial, target = manifest(), manifest(file("new")), manifest()
    proof, anchor = inventory(clean, initial)
    assert delivery.from_checkout(initial, proof, target, anchor) is target
    target["task_id"] = "other"
    assert delivery.from_checkout(initial, proof, target, anchor) is target


def test_manual_download_uses_same_checked_anchor_and_preserves_full_fallback(monkeypatch):
    from types import SimpleNamespace
    from unittest.mock import Mock

    from app.domains.workspace_collaboration import manifest_store, session

    initial = manifest(file("constant"), file("a"))
    target = manifest(file("constant"), file("a", "changed"))
    proof, anchor = inventory(initial, initial)
    db = Mock()
    row = SimpleNamespace(manifest_json={"repository_set_digest": "set", "checkout_delivery": proof})
    db.query.return_value.filter_by.return_value.order_by.return_value.first.return_value = row
    monkeypatch.setattr(manifest_store, "read_manifest", lambda *_: initial)
    monkeypatch.setattr(session, "latest_snapshot", lambda *_: target)
    task = SimpleNamespace(id="task")
    result = session.download(db, task, "viewer", anchor)
    assert result["delta"]["base_snapshot_id"] == anchor
    assert result["repositories"][0]["files"] == [file("a", "changed")]
    assert session.download(db, task, "viewer", "checkout:wrong") is target
    row.manifest_json.pop("checkout_delivery")
    assert session.download(db, task, "viewer", anchor) is target
