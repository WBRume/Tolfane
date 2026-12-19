"""The author tree is the only writer. Joint candidates never enter the snapshot store."""

from pathlib import PurePosixPath

from app.workspace_host import client
from app.workspace_host.joint.trees import digest


def context(task):
    return (getattr(task, "task_meta_json", None) or {}).get("joint")


def _save(task, value):
    meta = dict(task.task_meta_json or {})
    if value:
        meta["joint"] = value
    else:
        meta.pop("joint", None)
    task.task_meta_json = meta


def directory(task):
    state = context(task)
    if state and state["running"]:
        return state["directory"]
    return str(task.project_path or "").strip() or "."


def call(task, action, **data):
    return client.task_call(task, "task.joint", action=action, data=data)


def prepare(db, task, job, backend, token):
    from . import service

    profile = client.task_profile(task)
    current = context(task)
    if (
        not profile
        or profile["strategy"] != "xfs_reflink"
        or backend != "opencode"
        or not (job.context_json or {}).get("collaboration")
    ):
        if current and current["running"]:
            raise ValueError("Workspace owned by another execution")
        if current:
            withdraw(task)
        return bool(current)
    manifest = service.validate_execution(db, task, job.id, expected_run_token=token)
    if not manifest:
        raise ValueError("Execution input is unavailable")
    state = service._state(db, task.id)
    execution = {"job": job.id, "epoch": state.execution_epoch}
    path = call(
        task,
        "prepare",
        **execution,
        workspace=task.workspace_id,
        repositories=service.repository_metadata(db, task),
        input_id=state.input_snapshot_id,
        inventory=identity(manifest["repositories"]),
        generation=state.session_generation,
    )
    _save(task, dict(**execution, directory=path, running=True))
    return bool(job.session_id and (not current or current["directory"] != path))


def bind(task, job, session):
    current = context(task)
    if current and current["running"]:
        if current["job"] != job.id:
            raise ValueError("Author job changed")
        call(task, "bind", job=job.id, epoch=current["epoch"], session=session)


def withdraw(task):
    if context(task):
        call(task, "withdraw")
        _save(task, None)


def checkpoint(task, job, stop=False, cancel=False):
    current = context(task)
    if not current or current["job"] != job:
        return None
    return call(task, "checkpoint", job=job, epoch=current["epoch"], stop=stop, cancel=cancel)


def identity(repositories):
    return digest(
        {
            (PurePosixPath(repo["rel_path"]) / f["path"]).as_posix(): [f["sha256"], f["mode"] == "100755"]
            for repo in repositories
            for f in repo["files"]
        }
    )


def publish(task, manifest, cut, *, stop):
    if not cut:
        return
    current = context(task)
    if not current or current["job"] != manifest["run_id"]:
        raise ValueError("Author changed")
    _save(
        task,
        dict(
            **{k: current[k] for k in ("job", "epoch", "directory")},
            running=not stop,
            snapshot=manifest["snapshot_id"],
            revision=cut["revision"],
            matches=identity(manifest["repositories"]) == cut["inventory"],
            cancelled=cut["cancelled"],
        ),
    )


def assessment(task, state):
    current = context(task)
    if not current or not current.get("snapshot"):
        return None
    if current["snapshot"] not in (state.snapshot_id, state.progress_snapshot_id):
        return None
    result = call(task, "evidence")
    status = result["status"]
    if not current["matches"] or result["revision"] != current["revision"]:
        status = "source_changed"
    if current["cancelled"]:
        status = "cancelled"
    accepted = status == "review" and current.get("accepted") == [
        result["key"],
        state.driver_user_id,
        state.binding_id,
        state.lease_epoch,
    ]
    return {
        "status": status,
        "version": result["key"],
        "snapshot_id": current["snapshot"],
        "accepted": accepted,
        "allow": status == "verified" or accepted,
        "participants": len(result["members"]),
        "paths": result["paths"],
        "checks": [
            {k: r[k] for k in ("label", "status", "count", "differences", "changes") if k in r}
            for r in result["runs"][:24]
        ],
    }


def accept(db, task, user_id, request):
    from . import service

    state = service._state(db, task.id)
    if not state or not state.enabled:
        service._fail("COLLABORATION_DISABLED", "Local collaboration is disabled")
    service._check_fence(state, task, user_id, request)
    service._check_repositories(db, state, task)
    review = assessment(task, state)
    if (
        not review
        or review["status"] != "review"
        or state.sync_phase != "DELIVERY_PENDING"
        or (state.snapshot_id, review["version"]) != (request.snapshot_id, request.version)
    ):
        service._fail("JOINT_CHANGED", "Reopen the current independent changes before receiving")
    _save(task, {**context(task), "accepted": [request.version, user_id, state.binding_id, state.lease_epoch]})
    service._bump(state)
    db.flush()
    return service.get_state(db, task)
