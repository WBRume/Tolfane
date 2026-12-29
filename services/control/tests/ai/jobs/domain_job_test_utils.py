"""Seed domain inputs and their single execution identity in database tests."""

from contextlib import contextmanager
from datetime import datetime
from uuid import uuid4

from app.domains.ai.models.ai_job import AiJob, AiJobChannel, AiJobStatus
from app.domains.api_mock.models.api_mock import ApiMockJob
from app.domains.skill.models.skill import SkillAnalysis
from app.domains.workflow.models.provision_job import ProvisionJob


def seed_domain_job(model, kind, source, **kwargs):
    job_id = kwargs.pop("id", None) or str(uuid4())
    fields = {
        key: kwargs.pop(key)
        for key in list(kwargs)
        if key
        in {
            "status",
            "progress",
            "stage",
            "message",
            "error_message",
            "started_at",
            "finished_at",
            "updated_at",
        }
    }
    if "updated_at" in fields:
        fields["state_changed_at"] = fields.pop("updated_at")
    if kind != "SKILL_ANALYSIS" and "result_json" in kwargs:
        fields["result_json"] = kwargs.pop("result_json")
    cancel = kwargs.pop("cancel_requested", False)
    fields["status"] = AiJobStatus(getattr(fields.get("status", "PENDING"), "value", fields.get("status", "PENDING")))
    resource = kwargs.get("project_id") or job_id
    execution = AiJob(
        id=job_id,
        workspace_id=kwargs.get("workspace_id"),
        task_id=kwargs.get("task_id"),
        creator_id=kwargs.get("creator_id") or kwargs.get("created_by_id"),
        channel=AiJobChannel.BACKGROUND,
        queue_key=f"DOMAIN_JOB:{kind}:{resource}",
        queue_source=source,
        job_type=str(getattr(kwargs.get("job_type", kind), "value", kwargs.get("job_type", kind))),
        resource_id=resource,
        context_json={"job_kind": kind, "inputs": {}},
        cancel_requested_at=datetime.utcnow() if cancel else None,
        **fields,
    )
    return model(id=job_id, execution=execution, **kwargs)


def make_analysis(**kwargs):
    return seed_domain_job(SkillAnalysis, "SKILL_ANALYSIS", "skill_analysis", **kwargs)


def make_mock_job(**kwargs):
    return seed_domain_job(ApiMockJob, "API_MOCK", "api_mock", **kwargs)


def make_provision_job(**kwargs):
    return seed_domain_job(ProvisionJob, "PROVISION", "provision", **kwargs)


@contextmanager
def bound_domain_attempt(db, job_id):
    from unittest.mock import patch

    from sqlalchemy.orm import sessionmaker

    from app.agents import bind_agent_attempt, reset_agent_attempt
    from app.domains.ai.services.jobs import attempts, registry, store
    from tests.ai.jobs.ai_job_test_utils import patched_ai_job_db

    db.commit()
    factory = sessionmaker(bind=db.get_bind(), expire_on_commit=False, autoflush=False)
    with (
        patched_ai_job_db(factory),
        patch("app.database.SessionLocal", factory),
        patch.object(registry.runtime, "shutting_down", False),
    ):
        with patch.object(store, "resolve_execution_kind_for_claim", lambda *_args, **_kwargs: "LOCAL_PROCESS"):
            queue = db.get(AiJob, job_id).queue_key
            db.commit()
            assert store.take_next_pending_job_id_sync(queue) == job_id
        token = bind_agent_attempt(attempts.load_attempt_context_sync(job_id))
        try:
            db.expire_all()
            yield
        finally:
            reset_agent_attempt(token)


_active_provision_runs = {}


async def run_provision_job(service, job_id):
    """Exercise provisioning through the real claim/attempt/finalizer boundary."""
    from contextlib import ExitStack
    from unittest.mock import patch

    from sqlalchemy.pool import StaticPool

    from app.domains.ai.services.jobs import queue_runner, registry
    from app.domains.workspace_collaboration import prewarm
    from tests.ai.jobs.ai_job_test_utils import patched_ai_job_db

    factory = service.SessionLocal
    with factory() as db:
        key = db.get(AiJob, job_id).queue_key
        bind = db.get_bind()
        shared_connection = isinstance(getattr(getattr(bind, "engine", bind), "pool", None), StaticPool)
    state = _active_provision_runs.get(factory)
    if state is None:
        stack = ExitStack()
        stack.enter_context(patched_ai_job_db(factory))
        stack.enter_context(patch("app.database.SessionLocal", factory))
        stack.enter_context(patch.object(registry.runtime, "shutting_down", False))
        stack.enter_context(patch.object(registry.runtime, "schedule_queue", lambda *_args: None))
        deferred_prewarm: list[str] = []
        if shared_connection:
            # StaticPool shares one SQLite connection across threads; running
            # prewarm concurrently can roll back an in-flight job finalizer.
            stack.enter_context(patch.object(prewarm, "schedule", deferred_prewarm.append))

        async def no_broadcast(*_args):
            pass

        stack.enter_context(patch("app.domains.ai.services.jobs.publishing.broadcast_job_payload", no_broadcast))
        state = [stack, 0, deferred_prewarm]
        _active_provision_runs[factory] = state
    state[1] += 1
    try:
        await queue_runner.run_queue(key)
    finally:
        state[1] -= 1
        if not state[1]:
            # Drain the single review worker while its session factory and
            # temporary object store are still alive, including on failures.
            try:
                for task_id in state[2]:
                    if prewarm._pending.acquire(blocking=False):
                        prewarm._warm(task_id)
                prewarm._worker.submit(lambda: None).result(timeout=30)
            finally:
                state[0].close()
                del _active_provision_runs[factory]
