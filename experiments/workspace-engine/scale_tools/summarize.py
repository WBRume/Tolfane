"""Aggregate a run's evidence files into ``matrix.csv`` and ``summary.json``.

Input JSONL files (all optional path-wise but required for ``complete``):

``cases.jsonl``
    One planned/executed cell per line: ``case_id``, ``build``, ``run_id``,
    ``scale``, ``visible_paths``, ``changed_paths``, ``tasks``, ``repeat``,
    ``cache``, ``provider``, ``trace_id``, ``outcome``, optional ``evidence``.
``timing.jsonl``
    UI timing metrics (33-column names) keyed by ``case_id``/``trace_id``/
    composite identity; optional interval records ``{"case_id", "task",
    "start_ms", "end_ms"}`` used for three-way overlap.
``bench.jsonl``
    Service/node metrics or raw ``{"t", "phase", "stage"}`` events.
``native.jsonl``
    Native-side metrics or ``{"op", "ts", "us", "ok"}`` operations.
``resources.jsonl``
    Resource samples (``cpu_s``, ``rss_mib``/``peak_rss_mib``, bytes, or
    observe.py samples with ``units``/``containers``).
``replay.jsonl``
    Records from replay.py (``order``, ``ok``, ``status``, ``tree`` ...).

Missing/empty evidence files, unfilled matrix columns, or malformed JSON make
``complete=False`` and produce entries in ``gaps``.
"""

from __future__ import annotations

import argparse
import csv
import json
import math
import re
import statistics
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Iterable, Sequence

MATRIX_COLUMNS: list[str] = [
    "build",
    "run_id",
    "scale",
    "visible_paths",
    "changed_paths",
    "tasks",
    "repeat",
    "cache",
    "provider",
    "trace_id",
    "init_to_session_ms",
    "submit_to_provider_ms",
    "first_read_ms",
    "first_write_ms",
    "first_text_ms",
    "connect_ms",
    "first_receive_ms",
    "discover_ms",
    "queue_ms",
    "adopt_ms",
    "ui_ms",
    "local_receive_ms",
    "total_ms",
    "git_top_level",
    "walk_entries",
    "layer_files",
    "bytes_read",
    "bytes_written",
    "cpu_s",
    "peak_rss_mib",
    "overlap_ms",
    "outcome",
    "evidence",
]

IDENTITY_COLUMNS: tuple[str, ...] = (
    "build",
    "run_id",
    "scale",
    "visible_paths",
    "changed_paths",
    "tasks",
    "repeat",
    "cache",
    "provider",
    "trace_id",
)
TRAILER_COLUMNS: tuple[str, ...] = ("outcome", "evidence")
TIMING_COLUMNS: tuple[str, ...] = tuple(c for c in MATRIX_COLUMNS if c.endswith("_ms"))
METRIC_COLUMNS: tuple[str, ...] = tuple(
    c for c in MATRIX_COLUMNS if c not in IDENTITY_COLUMNS and c not in TRAILER_COLUMNS
)
SUCCESS_OUTCOMES = {
    "ok",
    "pass",
    "passed",
    "success",
    "succeeded",
    "complete",
    "completed",
    "通过",
    "成功",
}
EVIDENCE_FILES: tuple[str, ...] = (
    "cases.jsonl",
    "timing.jsonl",
    "bench.jsonl",
    "native.jsonl",
    "resources.jsonl",
    "replay.jsonl",
)
GROUP_FIELDS: tuple[str, ...] = ("scale", "changed_paths", "tasks", "cache", "provider")
MIN_SAMPLES_PER_GROUP = 3


# ---------------------------------------------------------------------------
# overlap formulas
# ---------------------------------------------------------------------------


def compute_overlap_ms(intervals: list[tuple[int, int]]) -> int:
    """Return overlap of >=2 intervals: ``max(0, min(end) - max(start))``."""
    if intervals is None or len(intervals) < 2:
        return 0
    starts: list[int] = []
    ends: list[int] = []
    for interval in intervals:
        start, end = interval
        starts.append(start)
        ends.append(end)
    return max(0, min(ends) - max(starts))


def compute_three_way_overlap_ms(intervals: list[tuple[int, int]]) -> int:
    """Return three-way overlap; requires at least three valid intervals.

    A valid interval has numeric ``end > start``.  Invalid intervals are
    ignored; fewer than three valid intervals yields 0.
    """
    valid: list[tuple[int, int]] = []
    for interval in intervals or []:
        if not isinstance(interval, (tuple, list)) or len(interval) != 2:
            continue
        start, end = interval
        if isinstance(start, bool) or isinstance(end, bool):
            continue
        if not isinstance(start, (int, float)) or not isinstance(end, (int, float)):
            continue
        if end <= start:
            continue
        valid.append((start, end))
    if len(valid) < 3:
        return 0
    return compute_overlap_ms(valid)


# ---------------------------------------------------------------------------
# JSONL helpers
# ---------------------------------------------------------------------------


def _to_number(value: Any) -> int | float | None:
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, (int, float)):
        number = float(value)
    elif isinstance(value, str):
        text = value.strip()
        if not text:
            return None
        try:
            number = float(text)
        except ValueError:
            return None
    else:
        return None
    if not math.isfinite(number):
        return None
    if number.is_integer() and abs(number) < 2**53:
        return int(number)
    return number


def _fmt_value(value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, float):
        if not math.isfinite(value):
            return ""
        if value.is_integer():
            return str(int(value))
        text = f"{value:.3f}".rstrip("0").rstrip(".")
        return text if text not in ("", "-0") else "0"
    return str(value)


def _read_jsonl(path: Path) -> tuple[list[tuple[int, dict[str, Any]]], list[dict[str, Any]]]:
    records: list[tuple[int, dict[str, Any]]] = []
    errors: list[dict[str, Any]] = []
    if not path.exists():
        return records, errors
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        errors.append({"kind": "read_error", "file": path.name, "error": str(exc)})
        return records, errors
    for lineno, line in enumerate(text.splitlines(), start=1):
        stripped = line.strip()
        if not stripped:
            continue
        try:
            obj = json.loads(stripped)
        except json.JSONDecodeError as exc:
            errors.append({"kind": "invalid_json", "file": path.name, "line": lineno, "error": str(exc)})
            continue
        if not isinstance(obj, dict):
            errors.append(
                {"kind": "invalid_json", "file": path.name, "line": lineno, "error": "JSON line is not an object"}
            )
            continue
        records.append((lineno, obj))
    return records, errors


def _write_json(path: Path, obj: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, ensure_ascii=False, indent=2, sort_keys=False) + "\n", encoding="utf-8")


# ---------------------------------------------------------------------------
# case index and record matching
# ---------------------------------------------------------------------------


def _norm_key_value(value: Any) -> Any:
    number = _to_number(value)
    if number is not None:
        return number
    if isinstance(value, str):
        return value.strip()
    return value


def _case_identity(case: dict[str, Any]) -> dict[str, Any]:
    return {field: case.get(field) for field in GROUP_FIELDS}


def _composite_key(record: dict[str, Any]) -> tuple[Any, ...] | None:
    keys = ("build", "run_id", "scale", "changed_paths", "tasks", "repeat", "cache")
    values: list[Any] = []
    for key in keys:
        value = record.get(key)
        if value is None or (isinstance(value, str) and not value.strip()):
            return None
        values.append(_norm_key_value(value))
    return tuple(values)


def _record_case_id(record: dict[str, Any]) -> str | None:
    for key in ("case_id", "case"):
        value = record.get(key)
        if isinstance(value, str) and value.strip():
            return value.strip()
    return None


def _record_trace_id(record: dict[str, Any]) -> str | None:
    value = record.get("trace_id")
    if isinstance(value, str) and value.strip():
        return value.strip()
    return None


class _CaseIndex:
    def __init__(self, cases: list[dict[str, Any]]) -> None:
        self.by_case_id: dict[str, int] = {}
        self.by_trace_id: dict[str, int] = {}
        self.by_composite: dict[tuple[Any, ...], int] = {}
        for idx, case in enumerate(cases):
            cid = _record_case_id(case)
            if cid is not None and cid not in self.by_case_id:
                self.by_case_id[cid] = idx
            trace = _record_trace_id(case)
            if trace is not None and trace not in self.by_trace_id:
                self.by_trace_id[trace] = idx
            comp = _composite_key(case)
            if comp is not None and comp not in self.by_composite:
                self.by_composite[comp] = idx

    def match(self, record: dict[str, Any]) -> int | None:
        cid = _record_case_id(record)
        if cid is not None:
            return self.by_case_id.get(cid)
        trace = _record_trace_id(record)
        if trace is not None and trace in self.by_trace_id:
            return self.by_trace_id[trace]
        comp = _composite_key(record)
        if comp is not None and comp in self.by_composite:
            return self.by_composite[comp]
        return None


# ---------------------------------------------------------------------------
# metric extraction
# ---------------------------------------------------------------------------

_OP_ALIASES = {
    "receive": "local_receive_ms",
    "local_receive": "local_receive_ms",
    "local_first_receive": "local_receive_ms",
    "first_receive": "first_receive_ms",
    "init_session": "init_to_session_ms",
    "init_to_session": "init_to_session_ms",
    "submit_provider": "submit_to_provider_ms",
    "submit_to_provider": "submit_to_provider_ms",
    "first_read": "first_read_ms",
    "first_write": "first_write_ms",
    "first_text": "first_text_ms",
    "connect": "connect_ms",
    "discover": "discover_ms",
    "queue": "queue_ms",
    "adopt": "adopt_ms",
    "ui": "ui_ms",
    "total": "total_ms",
    "overlap": "overlap_ms",
}


def _normalize_token(value: Any) -> str:
    return re.sub(r"[^a-z0-9]+", "_", str(value).lower()).strip("_")


def _token_to_column(token: Any) -> str | None:
    norm = _normalize_token(token)
    if norm.endswith("_ms"):
        norm = norm[:-3]
    if not norm:
        return None
    if norm in _OP_ALIASES:
        return _OP_ALIASES[norm]
    candidate = f"{norm}_ms"
    if candidate in METRIC_COLUMNS:
        return candidate
    if norm in METRIC_COLUMNS:
        return norm
    return None


def _extract_direct_metrics(record: dict[str, Any], *, include_aliases: bool = False) -> dict[str, int | float]:
    out: dict[str, int | float] = {}

    def _put(key: str, value: Any) -> None:
        if key not in METRIC_COLUMNS:
            return
        number = _to_number(value)
        if number is not None:
            out[key] = number

    metrics = record.get("metrics")
    if isinstance(metrics, dict):
        for key, value in metrics.items():
            _put(key, value)
    for key in METRIC_COLUMNS:
        if key in record:
            _put(key, record[key])
    if include_aliases:
        if "rss_mib" in record and "peak_rss_mib" not in out:
            _put("peak_rss_mib", record.get("rss_mib"))
        if "peak_rss_mib" in record:
            _put("peak_rss_mib", record.get("peak_rss_mib"))
        for mib_key, bytes_key in (
            ("bytes_read_mib", "bytes_read"),
            ("bytes_written_mib", "bytes_written"),
        ):
            if bytes_key not in out and mib_key in record:
                number = _to_number(record.get(mib_key))
                if number is not None:
                    out[bytes_key] = int(round(number * 1024 * 1024))
        for group_key in ("units", "containers"):
            group = record.get(group_key)
            if not isinstance(group, dict) or not group:
                continue
            cpu_total = 0.0
            rss_total = 0.0
            cpu_seen = False
            rss_seen = False
            for item in group.values():
                if not isinstance(item, dict):
                    continue
                cpu = _to_number(item.get("cpu_s"))
                rss = _to_number(item.get("rss_mib"))
                if cpu is not None:
                    cpu_total += float(cpu)
                    cpu_seen = True
                if rss is not None:
                    rss_total += float(rss)
                    rss_seen = True
            if cpu_seen and "cpu_s" not in out:
                out["cpu_s"] = _to_number(round(cpu_total, 3)) or 0
            if rss_seen and "peak_rss_mib" not in out:
                out["peak_rss_mib"] = _to_number(round(rss_total, 3)) or 0
    return out


def _merge_metrics(bucket: dict[str, Any], metrics: dict[str, int | float], *, source: str) -> None:
    for key, value in metrics.items():
        if key not in METRIC_COLUMNS:
            continue
        number = _to_number(value)
        if number is None:
            continue
        current = bucket["metrics"].get(key)
        # Never sum nested or parallel timings; keep the maximum observation.
        if current is None or number > current:
            bucket["metrics"][key] = number
        bucket["sources"].setdefault(key, set()).add(source)


def _phase_key(record: dict[str, Any]) -> tuple[str, str] | None:
    """Return ``(base, 'start'|'end')`` for a raw bench phase event."""
    stage = record.get("stage") or record.get("name") or record.get("op")
    phase = record.get("phase")
    if isinstance(phase, str):
        phase_norm = _normalize_token(phase)
        if phase_norm.endswith("_start"):
            return _normalize_token(stage or phase_norm[: -len("_start")]), "start"
        if phase_norm.endswith("_end"):
            return _normalize_token(stage or phase_norm[: -len("_end")]), "end"
        if phase_norm in ("start", "end") and stage:
            return _normalize_token(stage), phase_norm
    if isinstance(stage, str) and record.get("event") in ("start", "end"):
        return _normalize_token(stage), str(record["event"])
    return None


def _extract_intervals(record: dict[str, Any], implicit_task: str) -> list[tuple[str, Any, Any]]:
    """Return ``(task, start, end)`` candidates from an interval record."""
    found: list[tuple[str, Any, Any]] = []
    raw_list = record.get("intervals")
    if isinstance(raw_list, list):
        for item in raw_list:
            if isinstance(item, dict):
                start = item.get("start_ms", item.get("start"))
                end = item.get("end_ms", item.get("end"))
                task = item.get("task") or item.get("role") or item.get("name") or implicit_task
                found.append((str(task), start, end))
            elif isinstance(item, (list, tuple)) and len(item) == 2:
                found.append((implicit_task, item[0], item[1]))
    if "start_ms" in record or "start" in record or "end_ms" in record or "end" in record:
        start = record.get("start_ms", record.get("start"))
        end = record.get("end_ms", record.get("end"))
        if start is not None or end is not None:
            task = record.get("task") or record.get("role") or record.get("name") or implicit_task
            found.append((str(task), start, end))
    return found


def _is_interval_only_record(record: dict[str, Any]) -> bool:
    if any(key in record for key in METRIC_COLUMNS):
        return False
    if "intervals" in record:
        return True
    return ("start_ms" in record or "start" in record) and ("end_ms" in record or "end" in record)


# ---------------------------------------------------------------------------
# outcome and grouping helpers
# ---------------------------------------------------------------------------


def _outcome_is_failure(outcome: Any) -> bool:
    if outcome is None:
        return False
    if isinstance(outcome, bool):
        return not outcome
    text = str(outcome).strip().lower()
    if not text:
        return False
    return text not in SUCCESS_OUTCOMES


def _stat_block(values: Sequence[int | float]) -> dict[str, Any]:
    nums = [float(v) for v in values]
    nums_int = [int(v) for v in values]
    ordered = sorted(nums)
    median = statistics.median(ordered)
    return {
        "n": len(values),
        "values": nums_int,
        "median": _to_number(median),
        "min": _to_number(min(nums)),
        "max": _to_number(max(nums)),
        "range": _to_number(max(nums) - min(nums)),
    }


def _ratio(numerator: int | float | None, denominator: int | float | None) -> float | None:
    if numerator is None or denominator is None:
        return None
    if denominator == 0:
        return None
    return round(float(numerator) / float(denominator), 6)


def _group_key(row: dict[str, Any]) -> tuple[str, dict[str, Any]]:
    scale = str(row.get("scale") if row.get("scale") is not None else "?").strip()
    changed = _norm_key_value(row.get("changed_paths"))
    tasks = _norm_key_value(row.get("tasks"))
    cache = _normalize_token(row.get("cache") or "?") or "?"
    provider = _normalize_token(row.get("provider") or "?") or "?"
    key = f"scale={scale}|changed={changed}|tasks={tasks}|cache={cache}|provider={provider}"
    return key, {
        "scale": scale,
        "changed_paths": changed,
        "tasks": tasks,
        "cache": cache,
        "provider": provider,
    }


def _build_label(row: dict[str, Any]) -> str:
    value = row.get("build")
    return str(value).strip() if value is not None and str(value).strip() else "?"


def _find_ab_builds(build_map: dict[str, Any]) -> tuple[str | None, str | None]:
    a_label = None
    b_label = None
    for label in build_map:
        upper = label.upper()
        if upper == "A" and a_label is None:
            a_label = label
        elif upper == "B" and b_label is None:
            b_label = label
    return a_label, b_label


# ---------------------------------------------------------------------------
# main summarizer
# ---------------------------------------------------------------------------


def summarize_run(run_dir: Path, out_dir: Path) -> dict:
    """Read run evidence, write ``matrix.csv`` and ``summary.json``, return summary."""
    run_path = Path(run_dir)
    out_path = Path(out_dir)
    gaps: list[dict[str, Any]] = []
    warnings: list[dict[str, Any]] = []
    files: dict[str, dict[str, Any]] = {}
    loaded: dict[str, list[tuple[int, dict[str, Any]]]] = {}

    for name in EVIDENCE_FILES:
        path = run_path / name
        info: dict[str, Any] = {"exists": path.exists(), "records": 0, "matched": 0, "unmatched": 0, "empty": False}
        if not path.exists():
            gaps.append({"kind": "missing_file", "file": name})
            files[name] = info
            loaded[name] = []
            continue
        records, parse_errors = _read_jsonl(path)
        loaded[name] = records
        info["records"] = len(records)
        info["empty"] = len(records) == 0
        if len(records) == 0:
            gaps.append({"kind": "empty_file", "file": name})
        if parse_errors:
            info["parse_errors"] = parse_errors
            gaps.extend(parse_errors)
        files[name] = info

    case_records = loaded.get("cases.jsonl") or []
    cases: list[dict[str, Any]] = []
    case_lines: list[int] = []
    for lineno, record in case_records:
        cases.append(record)
        case_lines.append(lineno)
    if not case_records:
        gaps.append({"kind": "no_cases"})

    index = _CaseIndex(cases)
    buckets: list[dict[str, Any]] = []
    for case in cases:
        bucket: dict[str, Any] = {"metrics": {}, "sources": {}, "intervals": {}, "replay": []}
        buckets.append(bucket)
        _merge_metrics(bucket, _extract_direct_metrics(case), source="cases.jsonl")

    # ---- timing.jsonl: metrics and three-way intervals ----
    for lineno, record in loaded.get("timing.jsonl") or []:
        idx = index.match(record)
        if idx is None:
            files["timing.jsonl"]["unmatched"] += 1
            continue
        files["timing.jsonl"]["matched"] += 1
        bucket = buckets[idx]
        if _is_interval_only_record(record):
            for task, start, end in _extract_intervals(record, f"task{idx}"):
                start_n = _to_number(start)
                end_n = _to_number(end)
                if start_n is None or end_n is None:
                    continue
                bucket["intervals"].setdefault(task, []).append((start_n, end_n))
            continue
        _merge_metrics(bucket, _extract_direct_metrics(record), source="timing.jsonl")
        if isinstance(record.get("intervals"), list):
            for task, start, end in _extract_intervals({"intervals": record["intervals"]}, f"task{idx}"):
                start_n = _to_number(start)
                end_n = _to_number(end)
                if start_n is not None and end_n is not None:
                    bucket["intervals"].setdefault(task, []).append((start_n, end_n))

    # ---- bench.jsonl: metrics and paired start/end phases ----
    for lineno, record in loaded.get("bench.jsonl") or []:
        idx = index.match(record)
        if idx is None:
            files["bench.jsonl"]["unmatched"] += 1
            continue
        files["bench.jsonl"]["matched"] += 1
        bucket = buckets[idx]
        _merge_metrics(bucket, _extract_direct_metrics(record), source="bench.jsonl")
        phase = _phase_key(record)
        if phase is not None:
            base, kind = phase
            ts = _to_number(record.get("t"))
            if ts is not None:
                open_phases = bucket.setdefault("bench_open", {})
                if kind == "start":
                    open_phases[base] = ts
                else:
                    started = open_phases.pop(base, None)
                    if started is not None:
                        column = _token_to_column(base)
                        if column is not None and column != "overlap_ms":
                            _merge_metrics(bucket, {column: max(0, ts - started)}, source="bench.jsonl")

    # ---- native.jsonl: metrics, op/us durations ----
    for lineno, record in loaded.get("native.jsonl") or []:
        idx = index.match(record)
        if idx is None:
            files["native.jsonl"]["unmatched"] += 1
            continue
        files["native.jsonl"]["matched"] += 1
        bucket = buckets[idx]
        _merge_metrics(bucket, _extract_direct_metrics(record, include_aliases=True), source="native.jsonl")
        if record.get("ok") is not False and record.get("op") is not None:
            column = _token_to_column(record.get("op"))
            if column is not None:
                value_ms: int | float | None = None
                us = _to_number(record.get("us"))
                ms = _to_number(record.get("ms"))
                if ms is not None:
                    value_ms = ms
                elif us is not None:
                    value_ms = _to_number(round(float(us) / 1000.0, 6))
                if value_ms is not None and value_ms >= 0:
                    _merge_metrics(bucket, {column: value_ms}, source="native.jsonl")

    # ---- resources.jsonl: samples / aggregates ----
    for lineno, record in loaded.get("resources.jsonl") or []:
        idx = index.match(record)
        if idx is None:
            files["resources.jsonl"]["unmatched"] += 1
            continue
        files["resources.jsonl"]["matched"] += 1
        bucket = buckets[idx]
        _merge_metrics(
            bucket,
            _extract_direct_metrics(record, include_aliases=True),
            source="resources.jsonl",
        )

    # ---- replay.jsonl: evidence and failures ----
    replay_failures: list[dict[str, Any]] = []
    replay_ok = 0
    for lineno, record in loaded.get("replay.jsonl") or []:
        idx = index.match(record)
        if idx is None:
            files["replay.jsonl"]["unmatched"] += 1
        else:
            files["replay.jsonl"]["matched"] += 1
        ok = record.get("ok")
        if ok is True:
            replay_ok += 1
        elif ok is False:
            failure = {
                "kind": "replay",
                "file": "replay.jsonl",
                "line": lineno,
                "case_id": _record_case_id(record),
                "case_index": idx,
                "order": record.get("order"),
                "status": record.get("status"),
                "failed_patch": record.get("failed_patch"),
                "error": record.get("error"),
            }
            replay_failures.append(failure)
            if idx is not None:
                buckets[idx]["replay"].append(failure)
        # replay records may also carry explicit metrics in some runs
        if idx is not None:
            _merge_metrics(buckets[idx], _extract_direct_metrics(record), source="replay.jsonl")

    # propagate non-blocking unmatched warnings
    for name in EVIDENCE_FILES:
        if name == "cases.jsonl":
            continue
        unmatched = files[name].get("unmatched", 0)
        if unmatched:
            warnings.append({"kind": "unmatched_records", "file": name, "count": unmatched})

    # ---- assemble matrix rows ----
    rows: list[dict[str, Any]] = []
    gaps_by_case: dict[str, list[str]] = {}
    case_identifiers: list[str] = []
    for idx, case in enumerate(cases):
        bucket = buckets[idx]
        # three-way overlap from per-task envelopes when not explicitly reported
        if "overlap_ms" not in bucket["metrics"]:
            envelopes: list[tuple[int, int]] = []
            for task, task_intervals in bucket["intervals"].items():
                valid = [(s, e) for s, e in task_intervals if e > s]
                if valid:
                    envelopes.append((min(s for s, _ in valid), max(e for _, e in valid)))
            if len(envelopes) >= 3:
                overlap = compute_three_way_overlap_ms(envelopes)
                _merge_metrics(bucket, {"overlap_ms": overlap}, source="timing.jsonl")

        lineno = case_lines[idx]
        case_id = _record_case_id(case) or f"case-line-{lineno}"
        case_identifiers.append(case_id)
        row: dict[str, Any] = {}
        for column in MATRIX_COLUMNS:
            if column in IDENTITY_COLUMNS:
                value = case.get(column)
                if column in ("visible_paths", "changed_paths", "tasks", "repeat"):
                    number = _to_number(value)
                    row[column] = number if number is not None else value
                elif isinstance(value, str):
                    row[column] = value.strip() or None
                else:
                    row[column] = value
            elif column == "outcome":
                value = case.get("outcome")
                row[column] = value if value is not None and not (isinstance(value, str) and not value.strip()) else None
            elif column == "evidence":
                value = case.get("evidence")
                row[column] = str(value) if value is not None and str(value).strip() else f"cases.jsonl#L{lineno}"
            else:
                row[column] = bucket["metrics"].get(column)

        missing_columns = [c for c in MATRIX_COLUMNS if row.get(c) is None]
        if missing_columns:
            gaps_by_case[case_id] = missing_columns
            for column in missing_columns:
                gaps.append({"kind": "missing_column", "case_id": case_id, "column": column})
        rows.append(row)

    # ---- group statistics ----
    grouped: dict[str, dict[str, Any]] = {}
    for row in rows:
        key, dims = _group_key(row)
        group = grouped.setdefault(key, {**dims, "key": key, "builds": {}})
        label = _build_label(row)
        build = group["builds"].setdefault(label, {"n": 0, "failure_count": 0, "values": {}})
        build["n"] += 1
        if _outcome_is_failure(row.get("outcome")):
            build["failure_count"] += 1
        for column in METRIC_COLUMNS:
            value = row.get(column)
            if isinstance(value, (int, float)) and not isinstance(value, bool):
                build["values"].setdefault(column, []).append(value)

    groups: dict[str, Any] = {}
    ab_ratios: dict[str, Any] = {}
    for key, group in grouped.items():
        builds_out: dict[str, Any] = {}
        for label, build in group["builds"].items():
            metrics_out = {
                column: _stat_block(values) for column, values in build["values"].items() if values
            }
            builds_out[label] = {
                "n": build["n"],
                "failure_count": build["failure_count"],
                "metrics": metrics_out,
            }
            if build["n"] < MIN_SAMPLES_PER_GROUP:
                warnings.append(
                    {
                        "kind": "fewer_than_three_samples",
                        "group": key,
                        "build": label,
                        "n": build["n"],
                        "message": "report all raw values; do not report P95 with fewer than three samples",
                    }
                )
        group_out = {**{field: group[field] for field in GROUP_FIELDS}, "key": key, "builds": builds_out}
        groups[key] = group_out
        a_label, b_label = _find_ab_builds(builds_out)
        if a_label is not None and b_label is not None:
            ratios: dict[str, Any] = {}
            metrics_a = builds_out[a_label]["metrics"]
            metrics_b = builds_out[b_label]["metrics"]
            for column in METRIC_COLUMNS:
                if column not in metrics_a or column not in metrics_b:
                    continue
                a_median = metrics_a[column]["median"]
                b_median = metrics_b[column]["median"]
                ratios[column] = {
                    "a_build": a_label,
                    "b_build": b_label,
                    "a_median": a_median,
                    "b_median": b_median,
                    "a_over_b": _ratio(a_median, b_median),
                    "b_over_a": _ratio(b_median, a_median),
                }
            if ratios:
                ab_ratios[key] = ratios

    # ---- scale sensitivity (R200 median / R26 median) ----
    scale_index: dict[tuple[Any, ...], dict[str, Any]] = {}
    for key, group in groups.items():
        dims = group
        for label, build in group["builds"].items():
            scale = str(dims.get("scale") or "?")
            bucket_key = (
                label,
                _norm_key_value(dims.get("changed_paths")),
                _norm_key_value(dims.get("tasks")),
                dims.get("cache"),
                dims.get("provider"),
            )
            scale_index.setdefault(bucket_key, {})[scale] = build
    scale_ratios: dict[str, Any] = {}
    for bucket_key, by_scale in scale_index.items():
        if "R26" not in by_scale or "R200" not in by_scale:
            continue
        small = by_scale["R26"]["metrics"]
        large = by_scale["R200"]["metrics"]
        ratios: dict[str, Any] = {}
        for column in METRIC_COLUMNS:
            if column in small and column in large:
                r26 = small[column]["median"]
                r200 = large[column]["median"]
                ratios[column] = {
                    "r26_median": r26,
                    "r200_median": r200,
                    "r200_over_r26": _ratio(r200, r26),
                }
        if ratios:
            label, changed, tasks, cache, provider = bucket_key
            scale_ratios[f"build={label}|changed={changed}|tasks={tasks}|cache={cache}|provider={provider}"] = ratios

    # ---- failures ----
    case_failures: list[dict[str, Any]] = []
    for idx, row in enumerate(rows):
        if _outcome_is_failure(row.get("outcome")):
            case_failures.append(
                {
                    "kind": "case",
                    "case_id": case_identifiers[idx],
                    "outcome": row.get("outcome"),
                    "build": row.get("build"),
                    "scale": row.get("scale"),
                    "changed_paths": row.get("changed_paths"),
                    "tasks": row.get("tasks"),
                    "repeat": row.get("repeat"),
                }
            )
    failures: list[dict[str, Any]] = case_failures + replay_failures
    failure_count = len(failures)

    complete = len(gaps) == 0

    summary: dict[str, Any] = {
        "run_dir": str(run_path),
        "out_dir": str(out_path),
        "generated_at": datetime.now(timezone.utc).isoformat(timespec="seconds"),
        "columns": list(MATRIX_COLUMNS),
        "complete": complete,
        "case_count": len(rows),
        "failure_count": failure_count,
        "failure_breakdown": {
            "cases": len(case_failures),
            "replay": len(replay_failures),
        },
        "failures": failures,
        "gaps": gaps,
        "gaps_by_case": gaps_by_case,
        "warnings": warnings,
        "files": files,
        "replay": {
            "total": files["replay.jsonl"]["records"],
            "ok": replay_ok,
            "failed": len(replay_failures),
        },
        "matrix": rows,
        "groups": groups,
        "ab_ratios": ab_ratios,
        "scale_ratios": scale_ratios,
    }

    out_path.mkdir(parents=True, exist_ok=True)
    csv_path = out_path / "matrix.csv"
    summary_path = out_path / "summary.json"
    summary["files_written"] = {"matrix_csv": str(csv_path), "summary_json": str(summary_path)}
    with csv_path.open("w", encoding="utf-8", newline="") as fp:
        writer = csv.writer(fp, lineterminator="\n")
        writer.writerow(MATRIX_COLUMNS)
        for row in rows:
            writer.writerow([_fmt_value(row.get(column)) for column in MATRIX_COLUMNS])
    _write_json(summary_path, summary)
    return summary


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def run_summarize_cli(args: argparse.Namespace) -> int:
    run_dir = Path(args.run_dir)
    out_dir = Path(args.out_dir) if getattr(args, "out_dir", None) else run_dir / "summary"
    summary = summarize_run(run_dir, out_dir)
    print(
        f"summarize: cases={summary['case_count']} complete={str(summary['complete']).lower()} "
        f"failures={summary['failure_count']} gaps={len(summary['gaps'])} "
        f"out={summary['files_written']['summary_json']}"
    )
    for gap in summary["gaps"][:20]:
        print(f"GAP {gap}")
    return 0 if summary["complete"] and summary["failure_count"] == 0 else 1


def register_parser(subparsers: argparse._SubParsersAction) -> argparse.ArgumentParser:
    parser = subparsers.add_parser(
        "summarize",
        help="Aggregate run evidence into matrix.csv and summary.json",
        description="Read cases/timing/bench/native/resources/replay JSONL and report gaps, stats and A/B ratios.",
    )
    parser.add_argument("--run-dir", required=True, help="evidence directory containing the JSONL files")
    parser.add_argument("--out-dir", help="output directory (default: <run-dir>/summary)")
    parser.set_defaults(func=run_summarize_cli)
    return parser
