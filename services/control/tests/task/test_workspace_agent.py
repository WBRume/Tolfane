"""Control client against the real Rust node on both storage strategies."""

import base64
import hashlib
import json
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import SimpleNamespace
from uuid import uuid4

import httpx
import pytest

from app.workspace_node import client
from tests.native_agent import commit, repository, spec, task


def test_startup_requires_node_endpoint():
    with pytest.raises(RuntimeError, match="WORKSPACE_AGENT_URL"):
        client.verify_startup()


def test_validates_real_node_identity_on_startup(storage_root):
    client.verify_startup()


def test_refresh_task_skills_preserves_runtime_copy_and_lists_manifest(storage_root):
    from app.domains.skill.services.runtime.materialization import TASK_SKILLS_MANIFEST

    profile = client.node_profile("test-node")
    task(storage_root, repository(storage_root), "example")
    request = {"task_id": "example", "root": ".agents/skills"}
    item = {"skill_id": "one", "materialized_dir": "demo", "name": "Demo"}

    def entry(name, data):
        return {
            "path": f".agents/skills/{name}",
            "content": base64.b64encode(data).decode(),
            "sha256": hashlib.sha256(data).hexdigest(),
        }

    def manifest(items):
        return entry(TASK_SKILLS_MANIFEST, json.dumps({"version": 1, "items": items}).encode())

    files = [manifest([item]), entry("demo/SKILL.md", b"local knowledge")]
    client.call("task.skills", profile=profile, **{**request, "files": files, "preserve": True})
    query = {**request, "action": "manifest"}
    assert client.call("task.skill_file", profile=profile, **query) == {"items": [item], "folders": ["demo"]}
    client.call("task.skills", profile=profile, **{**request, "files": [manifest([])], "preserve": True})
    listing = client.call("task.skill_file", profile=profile, **query)
    assert listing["folders"] == ["demo"]
    assert listing["items"][0]["skill_id"] == "one"
    assert (storage_root / "tasks" / "example" / request["root"] / "demo/SKILL.md").read_bytes() == b"local knowledge"


def test_dashboard_scan_confirms_known_tip_and_reads_an_advanced_ref(storage_root):
    profile = client.node_profile("test-node")
    source = repository(storage_root)
    (source / "code.py").write_text("value = 1\n", encoding="utf-8")
    first = commit(source, "code")
    info = spec(storage_root, source)
    repository_spec = info["repositories"][0]
    address = info["workspace_path"]

    initial = client.call(
        "workspace.scan_repository", profile=profile, workspace_path=address, repository=repository_spec, since=0
    )
    assert initial["commit"] == first
    assert [item["path"] for item in initial["files"]] == ["code.py"]
    assert client.call(
        "workspace.scan_repository",
        profile=profile,
        workspace_path=address,
        repository=repository_spec,
        since=0,
        known_commit=first,
    ) == {
        "commit": first,
        "shallow": "",
        "unchanged": True,
    }

    (source / "code.py").write_text("value = 1\nsecond = 2\n", encoding="utf-8")
    second = commit(source, "advance")
    latest = client.call(
        "workspace.scan_repository",
        profile=profile,
        workspace_path=address,
        repository=repository_spec,
        since=0,
        known_commit=first,
    )
    assert latest["commit"] == second
    assert latest["files"][0]["loc"] == 2


def test_concurrent_replay_disconnect_cancellation_and_credential_scope(storage_root):
    http = client.agent_http(client.node_profile("test-node"))
    with httpx.Client(base_url=http.base_url, trust_env=False) as untrusted:
        assert untrusted.get("health").status_code == 401
    assert http.post("joint/begin", json={}).status_code == 401
    op = {
        "id": str(uuid4()),
        "node": "test-node",
        "command": {
            "op": "workspace.create",
            "params": {
                "workspace_path": (storage_root / "workspaces" / "repo").as_posix(),
                "workspace_id": str(uuid4()),
                "exclusive": True,
            },
        },
    }
    assert http.post("operations", json=dict(op, node="other")).status_code == 409
    assert http.post("operations", json=dict(op, extra=True)).status_code == 422
    accepted = http.post("operations", json=op, headers={"Prefer": "respond-async"})
    accepted.raise_for_status()
    with ThreadPoolExecutor(max_workers=5) as pool:
        replies = list(pool.map(lambda _: http.post("operations", json=op).json(), range(8)))
    assert replies[0]["status"] == "COMPLETED", replies[0]
    assert all(r == replies[0] for r in replies)
    path = "operations/" + op["id"]
    assert http.get(path).json() == replies[0]
    assert json.loads(http.get(path + "/events").text.splitlines()[-1]) == replies[0]
    assert http.post("operations", json=dict(op, command={"op": "node.stats", "params": {}})).status_code == 409
    op["id"] = str(uuid4())
    assert http.delete("operations/" + op["id"]).json()["status"] == "CANCELLED"
    assert http.post("operations", json=op).json()["status"] == "CANCELLED"


def test_cold_binary_transfers_and_journal(storage_root):
    profile = client.node_profile("test-node")
    tree = task(storage_root, repository(storage_root), "cold")
    assert client.call("task.hibernate", profile=profile, task_id="cold")
    http = client.agent_http(profile)
    raw = (b"a" * 7999 + b"\r\n") * 340
    digest = hashlib.sha256(raw).hexdigest()
    url = f"files/cold/objects/{digest}"
    for _ in range(2):
        upload = http.put(url, content=(raw[i : i + 32768] for i in range(0, len(raw), 32768)))
        assert upload.json() == {"sha256": digest, "size": len(raw)}
    assert http.put(url, content=b"wrong").status_code == 422
    response = http.get(url)
    assert response.content == raw
    assert response.headers["content-length"] == str(len(raw))
    asset = "files/cold/assets/example/v1/spec.md"
    assert http.put(asset, content=b"# original").is_success
    assert http.put(asset, content=b"replacement").status_code == 409
    assert http.get(asset).content == b"# original"
    assert http.put("files/cold/assets/example/v1/a%2fb", content=b"bad").is_error
    payload = {"operation_id": "handoff-1"}
    client.call(
        "task.collaboration",
        profile=profile,
        task_id="cold",
        action="write_journal",
        data={**payload, "value": {"status": "applying"}},
    )
    assert client.call("task.collaboration", profile=profile, task_id="cold", action="read_journal", data=payload) == {
        "status": "applying"
    }
    assert not tree.exists()


def _task_profile(storage_root, name):
    return SimpleNamespace(
        id=name,
        workspace_id="workspace",
        project_path=str(storage_root / "tasks" / name),
        workspace=SimpleNamespace(plan_doc_roots=["docs", "docs/specs"]),
        task_meta_json={"workspace_host": client.node_profile("test-node")},
    )


def _checkpoint(owner, **options):
    from app.domains.task.services import task_session_snapshot_service as snapshots

    return snapshots._create_checkpoint_sync(
        owner.project_path, [], "none", None, owner.workspace_id, "测试工作区", owner.id, "开发任务", **options
    )


def test_disk_document_assets_and_compensating_undo(storage_root):
    from app.domains.asset.services.document import storage
    from app.domains.task.services import task_session_snapshot_service as snapshots
    from app.domains.task.services.git_worktree_service import GitWorktreeError
    from app.domains.task.services.task_workspace import documents

    owner = _task_profile(storage_root, "writing_team")
    client.call(
        "task.register",
        profile=client.task_profile(owner),
        task_id=owner.id,
        workspace_path=(storage_root / "workspaces" / "test").as_posix(),
        repositories=[],
    )
    client.task_call(owner, "task.materialize")
    initial = _checkpoint(owner, seed_initial=True)["root"]
    assert client.owner_for_path(initial, "snapshots") == owner.id
    assert snapshots.hosted_snapshot(initial, "exists") == (True, True)
    owner.task_meta_json["initial_workspace_checkpoint"] = initial
    name = "docs/specs/交付规范.md"
    text = "# 交付规范\n\n保留上一次确认结果。\n"
    docs = documents.save_plan_doc(owner, "specs", text, path=name)
    assert docs["size"] == len(text.encode())
    assert documents.read_plan_doc(owner, "specs", path=name)["content"] == text
    listing = documents.list_plan_docs(owner)
    assert listing["plans"] == [] and listing["baseline_available"]
    assert [row["relative_path"] for row in listing["specs"]] == [name]
    assert client.task_call(owner, "task.rules", entries=["docs", name]) == [{"path": name, "content": text}]
    with pytest.raises(GitWorktreeError):
        documents.save_plan_doc(owner, "plans", "no", path="docs/../../other.md")
    asset = storage.write_original_file(owner, SimpleNamespace(id="asset"), "version", "spec.md", text.encode())
    with storage.open_original(asset) as fp:
        assert fp.read() == text.encode()
    with storage.download_original(asset) as download:
        assert b"".join(download.body) == text.encode()
    spec_copy = Path(storage.materialize_spec(asset))
    cli = Path(storage.write_cli_workspace_copy(owner, "trace.txt", b"evidence"))
    assert spec_copy.read_bytes() == text.encode()
    assert cli.read_bytes() == b"evidence"
    storage.remove_original_file(asset)
    with pytest.raises(FileNotFoundError):
        storage.open_original(asset)
    assert spec_copy.is_file()
    checkpoint = _checkpoint(owner, initial_checkpoint=initial)["root"]
    documents.save_plan_doc(owner, "specs", "revision", path=name)
    assert snapshots.hosted_snapshot(checkpoint, "restore") == (True, None)
    assert documents.read_plan_doc(owner, "specs", path=name)["content"] == text
    current = client.checkpoint_child(client.task_profile(owner), checkpoint, "current-worktree")
    backup = client.checkpoint_child(client.task_profile(owner), checkpoint, "current-recovery-worktree")
    assert snapshots.hosted_snapshot(current, "restore", backup=backup) == (True, None)
    assert documents.read_plan_doc(owner, "specs", path=name)["content"] == "revision"
    assert snapshots.hosted_snapshot(checkpoint, "cleanup") == (True, None)
    assert snapshots.hosted_snapshot(checkpoint, "exists") == (True, False)
    client.task_call(owner, "task.prune", workspace_id=owner.workspace_id, keep=[initial])
    client.task_call(owner, "task.release")
    client.task_call(owner, "task.archive_snapshots", workspace_id=owner.workspace_id)
    assert snapshots.hosted_snapshot(initial, "exists") == (True, False)


def test_disk_checkout_inventory_handoff_and_pinned_restore(storage_root):
    from app.core.source_validation import git, revision
    from app.domains.task.services import task_session_snapshot_service as snapshots
    from app.domains.workspace_collaboration import content, identity, initial_delivery, manifest_store

    source = repository(storage_root)
    owner = _task_profile(storage_root, "handoff")
    root = task(storage_root, source, owner.id)
    repos = [
        {
            "task_repository_id": "bound",
            "repository_id": "origin",
            "repo_slug": "example",
            "repo_url": str(source),
            "rel_path": "example",
            "branch_name": "main",
            "base_commit_sha": revision(source, "HEAD"),
        }
    ]
    initial = _checkpoint(owner, seed_initial=True)["root"]
    store = content.ObjectStore(owner)
    store.bind(initial, owner.project_path)
    (root / ".env").write_bytes(b"private")
    (root / "ignored").mkdir()
    (root / "ignored" / "test.txt").write_bytes(b"private")
    (root / "README.md").write_bytes(b"staged\n")
    git(root, "add", "README.md")
    (root / "README.md").write_bytes(b"working\n")
    state = store.capture_initial(root.parent, repos, "initial")
    packed = base64.b64decode(state["packed"], validate=True)
    current = json.loads(manifest_store._verified_bytes(state["digest"], packed))
    assert state["digest"] == content.digest(current)
    base = store.execute("committed", repositories=repos, canonical=True)
    assert initial_delivery.between(base, current) == (state["checkout"], state["changes"])
    assert [entry["path"] for entry in state["changes"][0]["files"]] == ["README.md"]
    assert {entry["path"] for entry in current[0]["files"]} == {".gitignore", "README.md", "unchanged.bin"}
    snapshot = _checkpoint(
        owner, initial_checkpoint=initial, pinned_worktree=store.snapshot_record("initial")["worktree"]
    )
    assert store.execute("checkpoint", repositories=repos, checkpoint=snapshot["root"]) == current
    raw = b"new\r\n"
    entry = {
        "path": "docs/方案.md",
        "sha256": store.put(raw),
        "content_sha256": identity.content_digest(raw),
        "mode": "100644",
        "size": len(raw),
    }
    assert store.read(entry["sha256"]) == raw
    assert store.has(entry["sha256"])
    assert store.object_sizes([entry["sha256"]]) == {entry["sha256"]: len(raw)}
    store.validate_objects([entry])
    with pytest.raises(FileNotFoundError):
        store.validate_objects([{**entry, "size": 1}])
    before = {"task_id": owner.id, "repositories": current}
    target = {
        "task_id": owner.id,
        "submission_id": "send",
        "repositories": [{**current[0], "files": [*current[0]["files"], entry]}],
    }
    content.apply_manifest(root.parent, before, target, store, "operation")
    journal = store.read_journal("operation")
    assert journal["status"] == "COMPLETED"
    assert journal["target_digest"] == identity.repositories_digest(target["repositories"])
    assert store.input_journals("send") == [journal]
    assert (root / entry["path"]).read_text() == "new\n"
    captured = store.execute("capture", repositories=repos, stable=True)
    store.attach_snapshot(captured, "published")
    assert store.snapshot_record("published")["worktree"]["key"] != snapshot["worktree"]["key"]
    assert client.task_call(owner, "task.hibernate")
    assert store.read(entry["sha256"]) == raw and not root.exists()
    assert snapshots.hosted_snapshot(snapshot["root"], "restore") == (True, None)
    assert (root / ".env").read_bytes() == b"private"
    assert (root / "README.md").read_bytes() == b"working\n"
    assert git(root, "show", ":README.md").strip() == "staged"
    assert not (root / entry["path"]).exists()


def test_disk_repository_preview_conflict_resolution_and_independent_patch(storage_root):
    from app.core.source_validation import revision
    from app.domains.task.services import git_patch_service
    from app.domains.task.services.repository_updates import service

    source = repository(storage_root)
    owner = _task_profile(storage_root, "preview")
    root = task(storage_root, source, owner.id)
    original = revision(source, "HEAD")
    (root / "README.md").write_bytes(b"task\n")
    (source / "README.md").write_bytes(b"remote\n")
    remote = commit(source, "upstream")
    assert client.task_call(owner, "task.inspect")["example"]["head"]["sha"] == original
    evidence = client.task_call(
        owner, "task.human_delta", source_type="FILE_PATH", repository="example", baseline=original, paths=["README.md"]
    )
    assert "+task" in evidence
    plan = {"id": str(uuid4())}
    item = {"rel_path": "example", "url": str(source), "branch": "main", "baseline": original, "ref_type": "BRANCH"}
    item.update(service.disk(owner, plan, "prepare", item))
    assert item["target"] == remote and item["linked_candidate"]
    assert service.disk(owner, plan, "conflicts", item)
    assert service.disk(owner, plan, "list", item)[0]["conflict"]
    detail = service.disk(owner, plan, "detail", item, path="README.md")
    assert detail["versions"]["task"]["text"] == "task\n"
    assert detail["versions"]["remote"]["text"] == "remote\n"
    adapted = {**plan, "candidate_directory": "a-" + uuid4().hex}
    candidate = service.disk(owner, adapted, "adapt_create", item)
    assert service.disk(owner, adapted, "adapt_inspect") == candidate
    service.disk(owner, adapted, "adapt_check", item)
    updated = service.disk(owner, plan, "resolve", item, path="README.md", choice="edit", text="remote\ntask\n")
    assert updated["resolved"] == ["README.md"] and not service.disk(owner, plan, "conflicts", updated)
    updated["candidate"] = service.disk(owner, plan, "finish", updated)
    assert service.disk(owner, plan, "compare", updated)
    assert (root / "README.md").read_bytes() == b"task\n"
    service.disk(owner, plan, "install", updated)
    assert revision(root, "HEAD") == remote
    assert (root / "README.md").read_text() == "remote\ntask\n"
    patch = git_patch_service._host_patch(owner, "example", str(source), "main", remote)
    assert patch.changed_files_count == patch.insertions == 1 and patch.deletions == 0
    assert patch.files[0].file_path == "README.md"
    assert "+task" in patch.patch_text and "+remote" not in patch.patch_text
    service.remove_candidates(owner, plan["id"])
    assert not Path(candidate).exists()
    init = {"repositories": ["example"], "repository": item, "protected": []}
    assert client.task_call(owner, "task.initialize", action="fetch", **init)["target"] == remote
    assert client.task_call(owner, "task.initialize", action="reset", **init)["completed"]
    assert git_patch_service._host_patch(owner, "example", str(source), "main", remote) is None
