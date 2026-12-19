"""Optional deployment boundary for externally managed Skills/RAG. Nothing is indexed here."""

import logging
from dataclasses import dataclass
from typing import Protocol


@dataclass(frozen=True)
class ReviewContext:
    workspace: str
    actor: str
    version: str
    path: str
    question: str


@dataclass(frozen=True)
class Recommendation:
    source: str
    summary: str


class SkillsRag(Protocol):
    """Implementations must enforce actor ACLs and bounded lookups and deduplicate on workspace/version."""

    def recall(self, query: ReviewContext) -> list[Recommendation]: ...

    def publish(
        self, context: ReviewContext, *, task: str, note: str, comparison: str, target: float | bool | None
    ) -> None: ...


def provider() -> SkillsRag | None:
    """The internal deployment can register its adapter via FastAPI dependency overrides."""
    return None


def enrich(adapter, workspace, actor, rows):
    if adapter is None:
        return rows
    for row in rows:
        if not row["can_review"] or row["selected"]:
            continue
        context = ReviewContext(workspace, actor, row["version"], row["path"], row["question"])
        try:
            row["references"] = [
                {"source": x.source[:100], "summary": x.summary[:400]} for x in adapter.recall(context)[:3]
            ]
        except Exception:
            logging.getLogger(__name__).warning("External review hints unavailable for %s", context.version)
    return rows


def publish(adapter, context, decision):
    try:
        adapter.publish(
            context, task=decision.task_id, note=decision.note, comparison=decision.comparison, target=decision.target
        )
    except Exception:
        logging.getLogger(__name__).warning("External review handoff failed for %s", context.version)
