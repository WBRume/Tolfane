"""The author tree is the only writer. Joint candidates never enter the snapshot store."""

from pathlib import PurePosixPath

from app.workspace_node import client
from app.workspace_node.identity import digest


def context(task):
    return (getattr(task, "task_meta_json", None) or {}).get("joint")


def save(task, value):
    meta = dict(task.task_meta_json or {})
    if value:
        meta["joint"] = value
    else:
        meta.pop("joint", None)
    task.task_meta_json = meta


def directory(task):
    state = context(task)
    # Provider session identity survives a turn boundary. Resolving its original
    # cwd never grants author rights or authorizes a publication.
    if state and not state.get("cancelled"):
        return state["directory"]
    return str(task.project_path or "").strip() or "."


def call(task, action, **data):
    return client.task_call(task, "task.joint", action=action, data=data)


def baseline_request(db, task, job):
    """Copy only the registered Git bindings across the transaction boundary."""
    from functools import partial

    from . import service

    profile = client.task_profile(task)
    if not profile or profile["strategy"] != "xfs_reflink" or not (job.context_json or {}).get("collaboration"):
        return None
    return partial(
        client.call,
        "task.joint",
        profile=dict(profile),
        task_id=task.id,
        action="prime",
        data={"workspace": task.workspace_id, "repositories": service.repository_metadata(db, task)},
    )


def _receiving(db, task):
    from app.domains.task.models.task import Task

    from .models import CollaborationState

    return [
        ident
        for (ident,) in db.query(Task.id)
        .join(CollaborationState, CollaborationState.task_id == Task.id)
        .filter(
            Task.workspace_id == task.workspace_id,
            Task.id != task.id,
            Task.baselined_at.is_(None),
            CollaborationState.enabled.is_(True),
        )
        .all()
    ]


def _path_details(db, task, result):
    from app.domains.task.models.task import Task

    path = result.get("path_a")
    if not path:
        return None
    path["version"] = result["key"]
    binding = path.get("stack") or {}
    options = binding.get("candidates", [])
    ids = {item["task"] for item in options}
    ids.update(binding.get(key) for key in ("installed", "parent", "previous") if binding.get(key))
    if ids:
        names = dict(
            db.query(Task.id, Task.name).filter(Task.workspace_id == task.workspace_id, Task.id.in_(ids)).all()
        )
        receiving = set(_receiving(db, task))
        for item in options:
            item["receiving"] = item["task"] in receiving
        binding["names"] = names
    return path


def prepare(db, task, job, token):
    from . import documents, followup, service

    profile = client.task_profile(task)
    current = context(task)
    if (job.context_json or {}).get("job_kind") == "TASK_REPOSITORY_ADAPT":
        # prepare_job verified the exact additional candidate root and session.
        # The sealed author stays registered until the target is published.
        if current and (current["running"] or current.get("cancelled") or not current.get("matches")):
            raise ValueError("Baseline adaptation requires an idle sealed task")
        return False
    collaboration = (job.context_json or {}).get("collaboration")
    submission = (job.context_json or {}).get("submission_id") or (collaboration or {}).get("submission_id")
    rules = followup.rules(db, task, submission) if submission else []
    if not collaboration and profile:
        document = documents.requested(db, task, job, submission, current)
        if document:
            if profile["strategy"] != "xfs_reflink":
                raise ValueError("文档共写需要 XFS 节点")
            return documents.prepare(db, task, job, document, current, rules)
    if not profile or profile["strategy"] != "xfs_reflink" or not collaboration:
        if rules:
            raise ValueError("An approved continuation requires its original joint workspace")
        if current and current["running"]:
            raise ValueError("Workspace owned by another execution")
        if current:
            withdraw(task)
        return bool(current)
    snapshot = service.execution_snapshot(db, task, job.id, expected_run_token=token)
    if not snapshot:
        raise ValueError("Execution input is unavailable")
    state = service._state(db, task.id)
    # Protect only the final author binding. The immutable projection was
    # prepared outside this transaction and confers no execution rights.
    reservation = service._reserve_driver_lease(state)
    execution = {"job": job.id, "epoch": state.execution_epoch}
    # The node computes this projection from the same sealed capture. It
    # still proves the live input matches before publishing any view.
    from . import manifest_store

    if checkout := snapshot.manifest_json.get("checkout_delivery"):
        manifest_store.verified_inventory(db, snapshot)
        inventory = checkout["development_digest"]
    else:
        inventory = identity(manifest_store.read_manifest(db, snapshot)["repositories"])
    path = call(
        task,
        "prepare",
        **execution,
        workspace=task.workspace_id,
        repositories=service.repository_metadata(db, task),
        receiving=_receiving(db, task) if current else [],
        input_id=state.input_snapshot_id,
        inventory=inventory,
        generation=state.session_generation,
        rules=rules,
    )
    service._renew_reserved_lease(state, reservation)
    save(task, dict(**execution, directory=path, running=True, inventory=inventory))
    return bool(job.session_id and (not current or current["directory"] != path))


def bind(task, job, session):
    current = context(task)
    if current and current["running"]:
        if current["job"] != job.id:
            raise ValueError("Author job changed")
        action = "hold" if current.get("pending") else "bind"
        call(task, action, job=job.id, epoch=current["epoch"], session=session)


def withdraw(task):
    if context(task):
        call(task, "withdraw")
        save(task, None)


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
    inventory = identity(manifest["repositories"])
    save(
        task,
        dict(
            **{k: current[k] for k in ("job", "epoch", "directory")},
            running=not stop,
            snapshot=manifest["snapshot_id"],
            revision=cut["revision"],
            inventory=inventory,
            matches=inventory == cut["inventory"],
            cancelled=cut["cancelled"],
        ),
    )


def assessment(db, task, state, *, issue=False):
    from . import expert, followup

    if active := followup.hold(db, task, state):
        return active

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
    authority = expert.gate(db, task, result)
    # There is no candidate to verify after a rejected prompt. Never
    # discard an existing patch, a pending expert case or an inventory fault.
    if (
        task.interrupt_kind == "PROVIDER"
        and not authority
        and status == "unfinished"
        and not result["path_count"]
        and result.get("independent") == "unchanged"
        and len(result["members"]) == 1
    ):
        status = "interrupted"
    version = result["key"]
    if authority:
        version = digest([version, authority["version"]])
        if status not in {"source_changed", "cancelled"}:
            status = authority["status"]
    if not authority and result.get("aligned"):
        authority = {"status": "expert_aligned", "version": result["aligned"][0]}
        if status == "covered":
            status = "review"
    plan = None
    if status in {"verified", "review"} and not current["running"] and not current.get("document") and result["paths"]:
        from app.domains.task.models.task import Task

        plan = call(task, "delivery", vector=result["key"], issue=issue)
        version = digest([version, plan["version"]])
        peers = {p for repo in plan["repositories"] for p in repo["order"]}
        plan["names"] = (
            dict(db.query(Task.id, Task.name).filter(Task.workspace_id == task.workspace_id, Task.id.in_(peers)).all())
            if peers
            else {}
        )
        plan["task"] = task.id
        # A verified patch can be edited locally while an earlier PR is pending.
        # Keep the order visible and require the driver's explicit review.
        if (
            plan["status"] == "waiting"
            and plan["repositories"]
            and all(
                row.get("status") in {"ready", "waiting"} and row.get("target") and row.get("tree")
                for row in plan["repositories"]
            )
        ):
            status = "review"
        elif plan["status"] != "ready":
            status = "delivery_" + plan["status"]
        elif any(repo["limited"] or repo["base"] != repo["target"] for repo in plan["repositories"]):
            status = "review"
    accepted = (
        status == "review"
        and state.enabled
        and current.get("accepted")
        == [
            version,
            state.driver_user_id,
            state.binding_id,
            state.lease_epoch,
        ]
    )
    return {
        "status": status,
        "version": version,
        "expert": authority,
        "delivery": plan,
        "snapshot_id": current["snapshot"],
        "accepted": accepted,
        "allow": status == "verified" or accepted,
        "participants": len(result["members"]),
        "path_a": _path_details(db, task, result),
        "integration_verified": result["status"] == "verified",
        "verification": result.get("verification", []),
        "paths": result["paths"],
        "path_count": result["path_count"],
        "checks": [{k: r[k] for k in ("label", "status", "count")} for r in result["runs"][:24]],
    }


def accept(db, task, user_id, request):
    from types import SimpleNamespace

    from . import metrics, permit, service

    started = metrics.now()
    state = service._state(db, task.id)
    if not state or not state.enabled:
        service._fail("COLLABORATION_DISABLED", "Local collaboration is disabled")
    service._check_fence(state, task, user_id, request)
    service._check_repositories(db, state, task)
    review = assessment(db, task, state, issue=True)
    if (
        not review
        or review["status"] != "review"
        or state.sync_phase not in {"DELIVERY_PENDING", "READY"}
        or (state.snapshot_id, review["version"]) != (request.snapshot_id, request.version)
    ):
        service._fail("JOINT_CHANGED", "Reopen the current independent changes before receiving")
    save(task, {**context(task), "accepted": [request.version, user_id, state.binding_id, state.lease_epoch]})
    service._bump(state)
    db.flush()
    accepted = {**review, "accepted": True, "allow": True}
    response = dict(accepted)
    grant = None
    if plan := accepted.get("delivery"):
        # The driver has just confirmed this exact version under the task
        # lock. Return a stage grant only. No write grant crosses this path.
        target = SimpleNamespace(snapshot_id=request.snapshot_id, binding_id=state.binding_id)
        grant = permit.issue(db, task, user_id, target, accepted_review=accepted)
        response["delivery"] = {
            **plan,
            "repositories": [{k: v for k, v in r.items() if k != "patch"} for r in plan["repositories"]],
        }
    result = service.get_state(db, task, assessment=response)
    metrics.record(
        db,
        task.id,
        metrics.trace_id(task.id, state.state_version),
        "local_receive_review",
        started,
        metadata={"version": request.version, "snapshot_id": request.snapshot_id},
    )
    if grant and grant["purpose"] == "stage":
        result["stage_grant"] = grant
    return result


def rework(db, task, user_id, request):
    """Restore this task's pinned pre-turn input. The rejected snapshot stays in history."""
    from pathlib import Path

    from . import content, service
    from . import identity as files

    state = service._state(db, task.id)
    if not state or not state.enabled:
        service._fail("COLLABORATION_DISABLED", "Local collaboration is disabled")
    service._check_fence(state, task, user_id, request)
    service._check_repositories(db, state, task)
    service._assert_no_writer(db, task.id)
    review = assessment(db, task, state)
    if (
        not review
        or review["status"] != "unfinished"
        or state.sync_phase != "DELIVERY_PENDING"
        or context(task)["running"]
        or (state.snapshot_id, review["version"]) != (request.snapshot_id, request.version)
    ):
        service._fail("JOINT_CHANGED", "Reopen the current independent changes")
    baseline = service.get_snapshot(db, task.id, state.snapshot_id)
    original = service.get_snapshot(db, task.id, state.input_snapshot_id)
    target = {**baseline, "repositories": original["repositories"], "joint_rework": True}
    store = content.ObjectStore(task)
    service._validate_manifest(db, task, state, target, store)
    operation_id = "rework-" + digest([request.snapshot_id, request.version])
    try:
        content.apply_manifest(Path(task.project_path), baseline, target, store, operation_id)
        restored = service._capture(db, task, state, "JOINT_REWORK", stable=True)
        if not files.same_repositories(restored["repositories"], target["repositories"]):
            raise ValueError("Input verification failed")
        withdraw(task)
        service._complete_driver_operation(state, user_id, request)
    except (OSError, ValueError) as exc:
        state.sync_phase = "RECOVERY_REQUIRED"
        state.recovery_kind = "SERVER_INPUT"
        state.recovery_message = str(exc)[:1000]
        state.recovery_operation_id = operation_id
        service._bump(state)
        raise service.CollaborationError("RECOVERY_REQUIRED", str(exc)) from exc
    service._publish(state, restored)
    state.input_snapshot_id = restored["snapshot_id"]
    state.progress_snapshot_id = None
    state.sync_phase = "DELIVERY_PENDING"
    db.flush()
    return service.get_state(db, task)
