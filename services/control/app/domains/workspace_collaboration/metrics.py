"""Durable collaboration timing events.

The collector records platform lifecycle stages only. Provider network, MCP,
container and model internals remain outside the platform boundary.
"""

from collections.abc import Mapping
from time import perf_counter_ns
from uuid import uuid4

try:
    import psutil
except ImportError:  # pragma: no cover - the production image includes psutil
    psutil = None

from sqlalchemy.orm import Session

from .models import CollaborationPerformance


def now() -> int:
    return perf_counter_ns()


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


def trace_id(task_id: str, state_version: int | None = None) -> str:
    return task_id
