"""Durable collaboration timing events.

The collector records platform lifecycle stages only. Provider network, MCP,
container and model internals remain outside the platform boundary.
"""

import re
from collections.abc import Iterator, Mapping
from contextlib import contextmanager
from contextvars import ContextVar
from time import perf_counter_ns, time
from uuid import uuid4

try:
    import psutil
except ImportError:  # pragma: no cover - the production image includes psutil
    psutil = None

from sqlalchemy.orm import Session

from .models import CollaborationPerformance

TRACE_ID_HEADER = "X-Tolfane-Trace-Id"
OP_ID_HEADER = "X-Tolfane-Op-Id"
PARENT_OP_ID_HEADER = "X-Tolfane-Parent-Op-Id"

_TRACE_TOKEN = re.compile(r"[A-Za-z0-9._:-]{1,96}")
_TRACE_CONTEXT: ContextVar[tuple[str, str | None, str | None] | None] = ContextVar(
    "collaboration_trace_context", default=None
)


def now() -> int:
    return perf_counter_ns()


def sanitize_trace_token(value: str | None) -> str | None:
    """Return a bounded trace token, or None for unsafe or malformed input."""
    if not isinstance(value, str) or _TRACE_TOKEN.fullmatch(value) is None:
        return None
    return value


def _generated_trace_id() -> str:
    return f"req-{uuid4().hex[:16]}"


@contextmanager
def bind_trace(
    trace_id: str | None,
    op_id: str | None = None,
    parent_op_id: str | None = None,
) -> Iterator[dict[str, str | None]]:
    """Bind the current trace context for the duration of a block."""
    context = (
        sanitize_trace_token(trace_id) or _generated_trace_id(),
        sanitize_trace_token(op_id),
        sanitize_trace_token(parent_op_id),
    )
    token = _TRACE_CONTEXT.set(context)
    try:
        yield current_trace()
    finally:
        _TRACE_CONTEXT.reset(token)


def current_trace() -> dict[str, str | None]:
    context = _TRACE_CONTEXT.get()
    if context is None:
        return {"trace_id": None, "operation_id": None, "parent_op_id": None}
    trace_value, operation_id, parent_op_id = context
    return {"trace_id": trace_value, "operation_id": operation_id, "parent_op_id": parent_op_id}


def trace_headers() -> dict[str, str]:
    context = current_trace()
    headers: dict[str, str] = {}
    if context["trace_id"]:
        headers[TRACE_ID_HEADER] = context["trace_id"]
    if context["operation_id"]:
        headers[OP_ID_HEADER] = context["operation_id"]
    if context["parent_op_id"]:
        headers[PARENT_OP_ID_HEADER] = context["parent_op_id"]
    return headers


def record(
    db: Session,
    task_id: str,
    trace_id: str,
    stage: str,
    started_ns: int,
    *,
    outcome: str = "ok",
    metadata: Mapping | None = None,
) -> None:
    if not stage or len(stage) > 64:
        raise ValueError("Invalid collaboration performance stage")
    details = dict(metadata or {})
    context = current_trace()
    details.setdefault("utc_ms", int(time() * 1000))
    if context["operation_id"]:
        details.setdefault("operation_id", context["operation_id"])
    if context["parent_op_id"]:
        details.setdefault("parent_op_id", context["parent_op_id"])
    if psutil is not None:
        try:
            process = psutil.Process()
            cpu = process.cpu_times()
            memory = process.memory_info()
            io = process.io_counters()
            details.setdefault(
                "process",
                {
                    "cpu_user_ms": round(cpu.user * 1000),
                    "cpu_system_ms": round(cpu.system * 1000),
                    "rss_bytes": memory.rss,
                    "io_read_bytes": io.read_bytes,
                    "io_write_bytes": io.write_bytes,
                },
            )
        except (OSError, psutil.Error):
            pass
    db.add(
        CollaborationPerformance(
            id=str(uuid4()),
            task_id=task_id,
            trace_id=trace_id,
            stage=stage,
            duration_ms=max(0, round((perf_counter_ns() - started_ns) / 1_000_000)),
            outcome=outcome,
            metadata_json=details,
        )
    )


def summary(db: Session, task_id: str, limit: int = 80) -> list[dict]:
    rows = (
        db.query(CollaborationPerformance)
        .filter_by(task_id=task_id)
        .order_by(CollaborationPerformance.created_at.desc(), CollaborationPerformance.id.desc())
        .limit(limit)
        .all()
    )
    return [
        {
            "trace_id": row.trace_id,
            "stage": row.stage,
            "duration_ms": row.duration_ms,
            "outcome": row.outcome,
            "metadata": row.metadata_json or {},
            "created_at": row.created_at.isoformat() + "Z" if row.created_at else None,
        }
        for row in reversed(rows)
    ]


def trace_id(task_id: str, state_version: int | None = None, *, op_id: str | None = None) -> str:
    context = _TRACE_CONTEXT.get()
    if context is not None and context[0]:
        return context[0]
    safe_op_id = sanitize_trace_token(op_id)
    if safe_op_id:
        return f"{task_id}:{safe_op_id}"
    if state_version is not None:
        return f"{task_id}:v{state_version}"
    return task_id
