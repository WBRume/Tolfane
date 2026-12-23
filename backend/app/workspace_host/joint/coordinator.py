"""Node-local durable membership, independent commits and version-fenced validation."""

import logging
import shutil
import time
from concurrent.futures import ThreadPoolExecutor, TimeoutError
from threading import Lock

from app.config import settings

from ..layout import read_json, segment, write_json
from . import (
    adapt,
    alignment,
    behavior,
    compose,
    disputes,
    document_review,
    editorial,
    markdown,
    semantic,
    trees,
    verify,
)

_jobs = {}
_mutex = Lock()
_pool = ThreadPoolExecutor(max_workers=2, thread_name_prefix="joint-verify")


class Coordinator:
    def __init__(self, layout):
        self.layout = layout
        self.root = layout.root / "state" / "joint"
        self.views = layout.root / "joint-work"
        self.root.mkdir(exist_ok=True, mode=0o700)
        self.views.mkdir(exist_ok=True, mode=0o711)
        self.views.chmod(0o711)
        self.uid = settings.WORKSPACE_JOINT_UID

    def gate(self, state):
        return self.layout.lock("joint-commit", state["workspace"])

    def state(self, task_id):
        return read_json(self.root / segment(task_id) / "state.json")

    def save(self, state):
        write_json(self.root / state["id"] / "state.json", state)

    def event(self, task_id, **event):
        import json

        with (self.root / task_id / "events.jsonl").open("a") as stream:
            stream.write(json.dumps({"time": time.time(), **event}, separators=(",", ":")) + "\n")

    def _input(self, store, task_id, previous, workspace, generation, repositories, rules, inventory, input_id):
        if rules:
            if (
                not previous
                or previous["workspace"] != workspace
                or previous["generation"] != generation
                or previous["head"] != previous["installed"]
                or [compose.identity(r) for r in previous["repositories"]]
                != [compose.identity(r) for r in repositories]
            ):
                raise ValueError("Cannot resume a different repository or session")
            anchor = previous["base"]
            parent = head = previous["head"]
            links = set(previous["links"])
            _, inputs = trees.version(store, head)
            if trees.digest(inputs) != inventory:
                raise ValueError("Reviewed inventory changed")
            if trees.installed(self.layout.task(task_id), repositories, links) != inputs:
                raise ValueError("Task files changed since approval")
        else:
            task = self.layout.task(task_id)
            base = store / "baseline"
            if base.exists():
                shutil.rmtree(base)
            base.mkdir()
            links = set()
            for repo in repositories:
                links.update(trees.checkout(task, repo, base))
            inputs = trees.installed(task, repositories, links)
            if trees.digest(inputs) != inventory:
                raise ValueError("Input is different from the authorized collaboration snapshot")
            anchor = trees.seal(store, base, None, task_id, "git")
            parent = (
                previous["head"]
                if previous and previous["base"] == anchor and previous["generation"] == generation
                else anchor
            )
            head = trees.seal(store, task, parent, task_id, "input:" + input_id, inputs)
        return anchor, parent, head, links, inputs

    def _document_input(self, store, task_id, previous, workspace, document, generation):
        if not markdown.supported(trees.check_name(document)) or "/" in document or document.startswith("."):
            raise ValueError("请选择任务根目录下的 Markdown 文件")
        path = self.layout.task(task_id)
        current = trees.value(path, document)
        if previous and previous.get("document") == document and previous["workspace"] == workspace:
            installed = previous["installed"]
            tree, inputs = trees.version(store, installed)
            if previous["generation"] == generation and current == trees.value(tree, document):
                return previous["base"], installed, installed, set(), inputs
        if current:
            raise ValueError("同名文件已有独立内容，请另选共写文件名")
        base = store / "blank"
        base.mkdir(exist_ok=True)
        anchor = trees.seal(store, base, None, task_id, "document:" + document)
        return anchor, anchor, anchor, set(), {}

    def prepare(
        self,
        task_id,
        job,
        epoch,
        workspace,
        repositories,
        input_id,
        generation,
        inventory,
        rules=None,
        intent=None,
        document=None,
    ):
        store = self.root / segment(task_id)
        work = self.views / task_id
        with self.layout.lock("author", task_id):
            previous = self.state(task_id)
            if previous and previous["job"] == job:
                if epoch < previous["epoch"] or not previous["open"]:
                    raise ValueError("Execution fenced")
                if epoch > previous["epoch"]:
                    previous.update(epoch=epoch, call=None, session=None, seen={})
                    trees.reset_view(trees.version(store, previous["view"])[0], work, self.uid)
                    self.save(previous)
                return str(work)
            if previous and previous["open"]:
                raise ValueError("Author still running")
            for folder in ("versions", "records"):
                (store / folder).mkdir(parents=True, exist_ok=True)
            if document:
                if repositories:
                    raise ValueError("Document workspaces cannot include repository inputs")
                anchor, parent, head, links, inputs = self._document_input(
                    store, task_id, previous, workspace, document, generation
                )
            else:
                anchor, parent, head, links, inputs = self._input(
                    store, task_id, previous, workspace, generation, repositories, rules, inventory, input_id
                )
            _, baseline = trees.version(store, anchor)
            _, prior = trees.version(store, parent)
            # A local IDE input is authorized for this task only. Preserve
            # attribution only on paths identical to our last sealed delivery.
            local = set(trees.changes(prior, inputs))
            private = local.copy()
            positions = {}
            if parent != anchor:
                private.update(previous["private"])
                positions = {k: v for k, v in previous["positions"].items() if k not in local}
            state = {
                "id": task_id,
                "job": job,
                "epoch": epoch,
                "workspace": workspace,
                "intent": previous.get("intent") if rules else intent,
                "generation": generation,
                "repositories": repositories,
                "document": document,
                "base": anchor,
                "head": head,
                "installed": head,
                "private": sorted(private.intersection(trees.changes(baseline, inputs))),
                "positions": positions,
                "view": head,
                "input": head,
                "disputed": [],
                "observed": [],
                "links": sorted(links),
                "message": None,
                "scope": None,
                "conflicts": {},
                "clashes": {},
                "proposals": {},
                "open": True,
                "call": None,
                "session": None,
                "seen": {},
                "participating": True,
            }
            if rules:
                if not previous or parent != previous["installed"] or local:
                    raise ValueError("Approved input no longer matches the installed task")
                projected = alignment.project(self, previous, rules)
                state.update(
                    head=projected["head"],
                    positions=projected["positions"],
                    rules=projected["rules"],
                    view=projected["head"],
                )
                self.event(
                    task_id,
                    event="aligned",
                    versions=[r["version"] for r in rules],
                    revision=state["head"],
                    parent=parent,
                )
            trees.reset_view(trees.version(store, state["view"])[0], work, self.uid)
            with self.gate(state):
                self.save(state)
            self.event(task_id, event="input", revision=head, parent=parent, job=job)
        return str(work)

    def require(self, task_id, job, epoch):
        state = self.state(task_id)
        if not state or (state["job"], state["epoch"]) != (job, epoch):
            raise ValueError("Execution fenced")
        return state

    def bind(self, task_id, job, epoch, session):
        with self.layout.lock("author", task_id):
            state = self.require(task_id, job, epoch)
            if not state["open"] or state["session"] not in (None, session):
                raise ValueError("Session fenced")
            state["session"] = segment(session)
            self.save(state)
            write_json(self.root / ("session-" + session + ".json"), {"task": task_id, "job": job, "epoch": epoch})
            return True

    def members(self, state):
        def keys(item):
            if item.get("document"):
                return {("document", item["document"])}
            return {compose.identity(r) for r in item["repositories"] if r["repository_id"]}

        targets = keys(state)
        members = [state]
        for file in sorted(self.root.glob("*/state.json")):
            item = read_json(file)
            if (
                item
                and item["id"] != state["id"]
                and item["participating"]
                and item["workspace"] == state["workspace"]
                and targets & keys(item)
            ):
                row_rules = [r for r in state.get("rules", []) if "contract" not in r and "editorial" not in r]
                members.append(alignment.project(self, item, row_rules) if state["open"] and row_rules else item)
        return members

    def plan(self, task_id):
        owner = self.state(task_id)
        members = self.members(owner)
        vector = {
            m["id"]: [
                m["base"],
                m["head"],
                m["generation"],
                m["job"],
                m.get("document"),
                m.get("intent"),
                document_review.POLICY,
                m.get("proposals"),
                m["installed"],
                m.get("failed_call"),
                m["positions"],
                m["private"],
                m["clashes"],
                m["open"],
                m.get("rules", []),
                [compose.identity(r) for r in m["repositories"]],
                [m["scope"], m["participating"]] if m["id"] == task_id else None,
            ]
            for m in members
        }
        return owner, members, trees.digest([behavior.environment(), vector])

    def _scope(self, state):
        task = state["id"]
        path = self.root / task / "records" / ("scope-" + state["scope"] + ".json")
        with self.layout.lock("joint-scope", task):
            cached = read_json(path)
            if cached:
                return cached
            try:
                result = adapt.assess(self, state)
            except Exception as exc:
                result = {"decision": "unknown", "error": type(exc).__name__}
            write_json(path, result)
            self.event(task, event="scope", **result)
            return result

    def _verify(self, task_id):
        for _ in range(2):
            state, members, key = self.plan(task_id)
            cached = read_json(self.root / task_id / "evidence.json")
            if cached and cached["key"] == key:
                return cached
            if state["open"]:
                # Collapse a burst into one job. Never sleep in a tool hook.
                time.sleep(0.35)
                if self.plan(task_id)[2] != key:
                    continue
            started = time.monotonic()
            try:

                def current(key=key):
                    return self.plan(task_id)[2] == key

                if state.get("document"):
                    result = {"status": "review", "paths": [state["document"]], "runs": []}
                else:
                    result = verify.evaluate(self.root, state, members, fresh=current)
                    semantic.assess(self, state, members, result, current)
                editorial.assess(self, state, members, result)
            except behavior.Superseded:
                self.event(task_id, event="superseded", key=key)
                continue
            except Exception:
                logging.getLogger(__name__).exception("Joint verification failed for %s", task_id)
                result = {"status": "unavailable", "runs": [], "paths": []}
            if state.get("failed_call"):
                result["status"] = "unfinished"
            needs_scope = result["status"] in {"verified", "review", "unfinished"} or bool(state["clashes"])
            if (
                needs_scope
                and not any("contract" in r or "editorial" in r for r in state.get("rules", []))
                and state["scope"]
                and state["participating"]
                and self.plan(task_id)[2] == key
            ):
                result["scope"] = self._scope(state)
                if (
                    not state.get("failed_call")
                    and state.get("rules")
                    and result["scope"]["decision"] == "consistent"
                    and result.get("independent") == "unchanged"
                    and all(r["winner"] != task_id for r in state["rules"])
                ):
                    result["status"] = "covered"
                if result["scope"]["decision"] == "mismatch" and result["status"] in {
                    "verified",
                    "review",
                    "covered",
                    "unfinished",
                }:
                    result["status"] = "scope_mismatch"
            if self.plan(task_id)[2] != key:
                continue
            record = dict(key=key, revision=state["head"], members={m["id"]: m["head"] for m in members}, **result)
            write_json(self.root / task_id / "evidence.json", record)
            write_json(self.root / task_id / "records" / ("proof-" + key + ".json"), record)
            self.event(
                task_id,
                event="verified",
                key=key,
                status=record["status"],
                elapsed_ms=round((time.monotonic() - started) * 1000),
            )
            return record
        return None

    def _schedule(self, task_id, *, background=False):
        tag = (self.root, task_id)
        with _mutex:
            current = _jobs.get(tag)
            if current and not current.done():
                return current
            try:
                future = _jobs[tag] = _pool.submit(self._verify, task_id)
            except RuntimeError:
                # A completion callback can race executor shutdown. The next foreground
                # evidence request recomputes a missing proof from the durable heads.
                if not background:
                    raise
                logging.getLogger(__name__).debug("Verification pool no longer accepts background work", exc_info=True)
                return None

        def complete(done):
            with _mutex:
                if _jobs.get(tag) is not done:
                    return
                _jobs.pop(tag)
            if done.cancelled() or done.exception() is not None:
                return
            # A hot workspace yields to other owners after two attempts.
            # Recheck even on success: a write may have raced publication.
            state = self.state(task_id)
            if (
                state
                and state["participating"]
                and (not done.result() or done.result()["key"] != self.plan(task_id)[2])
            ):
                self._schedule(task_id, background=True)

        future.add_done_callback(complete)
        return future

    def invalidate_peers(self, state):
        for peer in self.members(state):
            if peer["id"] != state["id"]:
                self._schedule(peer["id"])

    def evidence(self, task_id, wait=0):
        result = self._evidence(task_id, wait)
        _, members, key = self.plan(task_id)
        if key != result["key"]:
            result = {
                "status": "pending",
                "key": key,
                "revision": members[0]["head"],
                "members": {m["id"]: m["head"] for m in members},
                "runs": [],
                "paths": [],
            }
        owner = members[0]
        disputes_list = [*disputes.groups(task_id, members), *result.get("issues", [])]
        briefs = {}
        if disputes_list:
            for member in members:
                if member["scope"] and not member["open"]:
                    cache = read_json(self.root / member["id"] / "records" / ("scope-" + member["scope"] + ".json"))
                    if cache and cache.get("brief"):
                        briefs[member["id"]] = cache["brief"]
        return dict(
            result,
            disputes=disputes_list,
            briefs=briefs,
            diagnostics=alignment.diagnostics(self, owner),
            aligned=[
                r["version"]
                for r in owner.get("rules", [])
                if alignment.required(owner, r) <= set(owner["observed"])
                and ("contract" not in r or any(o["version"] == r["version"] for o in result.get("observations", [])))
            ],
        )

    def _evidence(self, task_id, wait=0):
        state, members, key = self.plan(task_id)
        cached = read_json(self.root / task_id / "evidence.json")
        if cached and cached["key"] == key:
            return cached
        deadline = time.monotonic() + wait
        while True:
            future = self._schedule(task_id)
            try:
                result = future.result(timeout=max(0, deadline - time.monotonic()))
            except TimeoutError:
                break
            state, members, key = self.plan(task_id)
            if result and result["key"] == key:
                return result
            if time.monotonic() >= deadline:
                break
        return {
            "status": "pending",
            "key": key,
            "revision": state["head"],
            "members": {m["id"]: m["head"] for m in members},
            "runs": [],
            "paths": [],
        }

    def checkpoint(self, task_id, job, epoch, stop=False, cancel=False):
        with self.layout.lock("author", task_id):
            state = self.require(task_id, job, epoch)
            store = self.root / task_id
            if (stop and state["open"]) or cancel:
                if state["call"] or trees.files(self.views / task_id) != trees.version(store, state["view"])[1]:
                    state["failed_call"] = "unsealed"
                if state.get("rules") and alignment.reads(state) - set(state["observed"]):
                    state["failed_call"] = "decision-not-read"
                if (
                    not state.get("document")
                    and not cancel
                    and state["session"]
                    and not state["call"]
                    and len(self.members(state)) > 1
                ):
                    _, initial = trees.version(store, state["input"])
                    _, final = trees.version(store, state["head"])
                    if alignment.reads(state) - set(state["observed"]):
                        state["failed_call"] = "decision-not-read"
                    elif initial == final and not state.get("rules"):
                        state["failed_call"] = "no-independent-change"
                    state["scope"] = trees.digest(
                        [job, epoch, state["session"], state["input"], state["head"], state.get("rules", [])]
                    )
                state.update(open=False, call=None, participating=state["participating"] and not cancel)
                with self.gate(state):
                    self.save(state)
                self.invalidate_peers(state)
            interrupted = read_json(store / "install.json")
            if interrupted:
                if state["installed"] not in interrupted.values():
                    raise ValueError("Stale installation")
                trees.install(store, self.layout.task(task_id), **interrupted)
                state["installed"] = interrupted["current"]
                self.save(state)
                (store / "install.json").unlink()
            if state["installed"] != state["head"]:
                trees.install(store, self.layout.task(task_id), state["installed"], state["head"])
                state["installed"] = state["head"]
                self.save(state)
                (store / "install.json").unlink(missing_ok=True)
                self.invalidate_peers(state)
            result = self.evidence(task_id, wait=2 if stop else 0)
            return dict(
                result,
                revision=state["installed"],
                cancelled=not state["participating"],
                inventory=trees.digest(trees.version(store, state["installed"])[1]),
                blocked=state.get("blocked", False),
            )

    def release(self, task_id):
        self.withdraw(task_id)
        with _mutex:
            future = _jobs.pop((self.root, task_id), None)
        if future:
            future.result(timeout=90)
        for path in self.root.glob("session-*.json"):
            if (read_json(path) or {}).get("task") == task_id:
                path.unlink(missing_ok=True)
        for path in (self.views / task_id, self.root / task_id):
            if path.exists():
                shutil.rmtree(path)

    def withdraw(self, task_id):
        with self.layout.lock("author", task_id):
            state = self.state(task_id)
            if state:
                state.update(participating=False, open=False, call=None)
                with self.gate(state):
                    self.save(state)
                self.event(task_id, event="withdraw")
                self.invalidate_peers(state)
        return True
