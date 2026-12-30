"""Bounded request timings. No grants, repository names or manifest contents."""

from contextlib import contextmanager
from contextvars import ContextVar
from time import perf_counter_ns, thread_time_ns

from app.core.logging import get_logger

from . import metrics

try:
    import resource
except ImportError:  # Windows
    resource = None


def _major_faults():
    if resource is not None and hasattr(resource, "RUSAGE_THREAD"):
        return resource.getrusage(resource.RUSAGE_THREAD).ru_majflt
    return 0


_log = get_logger(__name__)
_active: ContextVar[dict | None] = ContextVar("permit_timings", default=None)


def mark(stage: str) -> None:
    trace = _active.get()
    if trace is None:
        return
    now = perf_counter_ns()
    trace["ms"][stage] = round((now - trace["last"]) / 1e6, 2)
    trace["last"] = now
    if stage == "pool":
        trace["cpu_start"] = thread_time_ns()
        trace["fault_start"] = _major_faults()
    if "cpu_start" in trace and stage not in {"unlock", "pool"}:
        trace["major_faults"] = _major_faults() - trace["fault_start"]
        trace["cpu"] = round((thread_time_ns() - trace["cpu_start"]) / 1e6, 2)


@contextmanager
def measure(task_id: str, operation: str):
    started = perf_counter_ns()
    trace = {"ms": {}, "last": started}
    token = _active.set(trace)
    ok = False
    try:
        yield
        ok = True
    finally:
        _active.reset(token)
        context = metrics.current_trace()
        _log.bind(
            task_id=task_id,
            operation=operation,
            ok=ok,
            trace_id=context["trace_id"],
            operation_id=context["operation_id"],
            parent_op_id=context["parent_op_id"],
            permit_ms=trace["ms"],
            elapsed_ms=round((perf_counter_ns() - started) / 1e6, 2),
            worker_cpu_ms=trace.get("cpu", 0),
            worker_major_faults=trace.get("major_faults", 0),
        ).info("Collaboration permit timing")
