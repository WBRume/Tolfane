"""Restricted OpenCode-facing endpoint. This credential grants no workspace RPCs."""

import hmac
import os
import time

from fastapi import FastAPI, Header, HTTPException

from app.config import settings
from app.domains.task.services.git_worktree_service import GitWorktreeError

from ..client import local_host
from ..layout import inside, read_json, segment
from . import alignment, compose, languages, live, rebase, sandbox, trees
from .coordinator import Coordinator

api = FastAPI(docs_url=None, redoc_url=None, openapi_url=None)


def _relative(work, path):
    return inside(work, work / (path or "."), equal=True).relative_to(work).as_posix()


def _before(service, state, work, data):
    if state.get("blocked") and data["tool"] in {"shell", "edit", "write"}:
        raise ValueError(
            "This revision is held for review. Edit, Write and Shell are closed for the rest of this turn. "
            "Retries cannot publish changes. The task is incomplete."
        )
    if state["call"]:
        raise ValueError("Tool already running")
    args = data["input"]
    tool = data["tool"]
    if tool not in {"read", "edit", "write", "glob", "grep", "shell"}:
        raise ValueError("Unmanaged tool")
    name = _relative(work, args.get("filePath") or args.get("path"))
    if tool in {"edit", "write", "shell"} and alignment.reads(state) - set(state["observed"]):
        raise ValueError("Read the approved joint files before continuing")
    if tool == "glob":
        trees.check_name(args["pattern"])
    base = state["head"]
    # The immutable member vector is the read linearization point. A newer
    # version during materialization is handled by the commit check.
    with service.gate(state):
        _, members, vector = service.plan(state["id"])
    last_view = state["view"]
    inventory = live.pin(service, state, members, vector)
    replacement = expected = previous = None
    if tool in {"edit", "write"}:
        trees.check_name(name)
        seen = state["seen"].get(name)
        # An agent can quote the exact owner-only line in its last receipt.
        # Accept only that attested line, never an approximate search.
        old = args.get("oldString")
        quoted = (
            tool == "edit"
            and seen
            and isinstance(old, str)
            and old.strip()
            and seen.get("independent") == trees.digest([base, old.strip()])
            and name in inventory
            and old.encode() not in trees.value(work, name)[0]
        )
        if quoted or (seen and seen["entry"]) != inventory.get(name):
            try:
                if not seen or tool != "edit":
                    raise compose.Conflict
                previous = base if quoted else seen["revision"]
                replacement, expected = rebase.retarget(service.root / state["id"], previous, work, name, args)
            except (compose.Conflict, UnicodeError):
                service.event(state["id"], event="stale", tool=tool, call=data["call"], key=name, view=state["view"])
                raise live.Stale from None
    call = {
        "tool": tool,
        "key": name,
        "id": data["call"],
        "message": data["mid"],
        "base": base,
        "started": time.time(),
        "vector": vector,
        "view": state["view"],
        "advanced": last_view != state["view"],
        "members": {item["id"]: item["head"] for item in members},
        "snapshot": state["view"],
        "source": inventory.get(name),
        "previous": previous,
        "expected": expected,
    }
    if tool == "shell":
        if args.get("background") or args.get("shellID"):
            raise ValueError("Only foreground commands are supported")
        call.update(command=trees.digest(args["command"]), cwd=_relative(work, args.get("workdir") or args.get("cwd")))
    state["message"] = data["mid"]
    state["call"] = call
    service.save(state)
    service.event(state["id"], event="begin", **call)
    return {"replacement": replacement}


def _exec(service, state, work, data):
    call = state["call"]
    if not call or call["tool"] != "shell" or call.get("executed") or call["command"] != trees.digest(data["cmd"]):
        raise ValueError("Command does not match the active tool")
    call["executed"] = time.time()
    service.save(state)
    # The first pin can take seconds on a cold checkout. At this point the
    # reservation is visible to competing editors and no command has run.
    with service.gate(state):
        _, members, vector = service.plan(state["id"])
    if vector != call["vector"]:
        live.pin(service, state, members, vector)
        call.update(
            view=state["view"],
            snapshot=state["view"],
            vector=vector,
            advanced=True,
            members={item["id"]: item["head"] for item in members},
        )
        service.save(state)
        service.event(state["id"], event="repin", **call)
    _, inventory = trees.version(service.root / state["id"], call["view"])
    try:
        code, out, changes = sandbox.run(work, data["cmd"], directory=work, cwd=call["cwd"], collect=True)
    except ValueError as error:
        call["rejected"] = str(error)[:180]
        service.save(state)
        raise
    if trees.files(work) != inventory:
        raise ValueError("Concurrent write")
    for key, value in changes.items():
        trees.replace(work, key, value)
        if value:
            os.chown(work / key, service.uid, -1, follow_symlinks=False)
    call.update(exit=code, outputs=sorted(changes))
    service.save(state)
    return {"exit": code, "stdout": out}


def _end(service, state, work, data, abort):
    call = state["call"]
    if not call or call["id"] != data["call"] or call["base"] != state["head"]:
        raise ValueError("Stale tool completion")
    task = state["id"]
    lower, inventory = trees.version(service.root / task, call["view"])
    tool = call["tool"]
    key = call["key"]
    changed = []
    try:
        if abort:
            trees.restore_view(lower, inventory, work, service.uid)
            return []
        if tool == "shell" and "exit" not in call:
            raise ValueError(call.get("rejected", "Uncontained shell"))
        after = trees.files(work)
        changed = trees.changes(inventory, after)
        allowed = call.get("outputs", [key] if tool in {"edit", "write"} else [])
        if not set(changed).issubset(allowed):
            raise ValueError("Tool write set mismatch")
        if tool == "read" and key in inventory:
            state["seen"][key] = {"entry": inventory[key], "revision": call["view"]}
            if key in alignment.reads(state):
                service.event(task, event="decision-read", key=key, view=call["view"], members=call["members"])
            if key not in state["observed"] and (len(state["observed"]) < 64 or key in alignment.reads(state)):
                state["observed"].append(key)
        return live.publish(service, state, after)
    except Exception as error:
        if state["call"] is not None:
            trees.restore_view(lower, inventory, work, service.uid)
            state["failed_call"] = call["id"]
            state["seen"].clear()
            state["disputed"] = sorted(set(state["disputed"]) | set(changed))
            if isinstance(error, compose.Conflict):
                # Do not let an irreconcilable edit burn through the model
                # budget indefinitely. Stale reads are not semantic conflicts.
                stamp = trees.digest([call["snapshot"], changed])
                failures = state["conflicts"]
                failures[stamp] = failures.get(stamp, 0) + 1
                if failures[stamp] >= 2:
                    state["blocked"] = True
                    service.event(task, event="held", paths=changed, call=call["id"])
                    raise ValueError(
                        "Overlapping change isolated. Stop writing for this turn; independent review required."
                    ) from error

        raise
    finally:
        if state["call"] is not None:
            state["call"] = None
            service.save(state)


def invoke(service, action, data):
    sid = segment(data["sid"])
    bound = read_json(service.root / ("session-" + sid + ".json"))
    if not bound:
        raise ValueError("Unbound session")
    task = bound["task"]
    work = service.views / task
    with service.layout.lock("author", task):
        state = service.require(task, bound["job"], bound["epoch"])
        if not state["open"] or state["session"] != sid:
            raise ValueError("Session revoked")
        if action == "begin":
            if data["tool"] != "shell" or state["call"]:
                return _before(service, state, work, data)
            # Publish the reservation before scanning the checkout. A peer
            # already preparing an Edit can yield without holding a file lock.
            state["preparing_shell"] = {"id": data["call"], "started": time.time()}
            service.save(state)
            try:
                return _before(service, state, work, data)
            finally:
                state.pop("preparing_shell")
                service.save(state)
        if action == "exec":
            return _exec(service, state, work, data)
        if action not in {"end", "abort"}:
            raise ValueError("Unknown operation")
        call = state["call"]
        paths = _end(service, state, work, data, action == "abort")
    if action == "abort":
        return {}
    return _feedback(service, task, bound, call, paths)


def _receipt(service, current, call, paths):
    """Show the two actual projections once, next to a shared expression."""
    if call["tool"] == "read" and not current.get("rules"):
        saved = [p["proposal"][:300] for p in current.get("proposals", {}).values() if p["key"] == call["key"]]
        if saved:
            return (
                "以下改写已保存在待验收方案中，Read 显示的是未裁决的联合原文。无需再次写入。"
                "若没有其他独立内容，立即结束本轮并说明等待专家确认。已保存改写：" + " / ".join(saved)
            )
    if call.get("proposed"):
        return "正文改写已单独保留，等待专家确认。联合稿暂时保留原文，请勿重复改写。可继续完成你自己的其他章节。"
    changed = call["advanced"] or call.get("merged") or call["expected"]
    key = paths[0] if len(paths) == 1 else call["key"]
    if languages.supported(key) and (paths or call["tool"] == "read" and call["source"]):
        store = service.root / current["id"]
        own = trees.value(trees.version(store, current["head"])[0], key)
        shared = trees.value(trees.version(store, current["view"])[0], key)
        pair = rebase.preview(key, own, shared)
        if pair and (changed or current.get("preview") != trees.digest([key, pair])):
            current["preview"] = trees.digest([key, pair])
            seen = current["seen"].get(key)
            if seen and seen["revision"] == current["view"]:
                seen["independent"] = trees.digest([current["head"], pair[0]])
            return (
                "Parallel workspace. Read/Edit/Shell use combined code. Peer changes excluded from delivery."
                f"\nCombined: {pair[1]}\nThis task alone: {pair[0]}"
            )
    if changed:
        if current.get("document"):
            return "共写文档有更新。其他任务的章节不会进入你的独立稿，改写他人正文将作为待确认方案保存。"
        return "Shared development snapshot updated by parallel tasks before this tool."
    return ""


def _feedback(service, task, bound, call, paths):
    evidence = service.evidence(task, wait=0)
    status = evidence["status"]
    key = evidence["key"]
    observations = [r["changes"] for r in evidence["runs"] if "changes" in r]
    facts = [pair for r in evidence["runs"] for pair in r.get("differences", [])]
    failing = sorted({name for r in evidence["runs"] for name in r.get("failures", [])})
    with service.layout.lock("author", task):
        current = service.require(task, bound["job"], bound["epoch"])
        if not current["open"]:
            raise ValueError("Task stopped")
        if service.plan(task)[2] != key:
            status = "pending"
        problem = status in {
            "syntax",
            "regression",
            "weakened",
            "overlap",
            "semantic_conflict",
            "independent_failed",
            "order_conflict",
            "unfinished",
        }
        stamp = trees.digest([status, sorted(paths), facts])
        repeats = current.get("repeats", 0) + 1 if current.get("issue") == stamp else 1
        if paths or not problem:
            current.update(issue=stamp, repeats=repeats)
        if problem and paths and repeats > 2:
            current["blocked"] = True
        # Report provenance at the relevant tool boundary only. Otherwise a
        # legitimate sync looks like a formatter or a stray background process.
        receipts = []
        if call["tool"] == "read" and call["key"] in alignment.reads(current):
            from difflib import unified_diff

            store = service.root / task
            original, own = [
                (trees.value(trees.version(store, current[k])[0], call["key"]) or (b"", False))[0]
                for k in ("base", "head")
            ]
            delta = "".join(unified_diff(original.decode().splitlines(True), own.decode().splitlines(True), n=2))
            receipts.append(
                "Expert continuation. Your own changes (other tasks excluded). "
                "Follow the approved scope only. Keep your independent work.\n" + (delta[:5000] or "(empty)")
            )
        receipt = _receipt(service, current, call, paths)
        if receipt:
            receipts.append(receipt)
        if status != "pending" and current.get("reported") != [key, status]:
            feedback = f"Independent / combined verification: {status}. Revision {current['head'][:10]}. Participants {len(evidence['members'])}."
            if observations and status != "pending":
                feedback += " Changed observations (own, combined): " + str(observations[:2])
            if facts and problem:
                feedback += " Assertion differences: " + str(facts[:3])
            if problem and failing:
                feedback += (
                    " Failed checks: "
                    + str(failing[:3])
                    + ". Read the current combined source. Fix only your independent implementation, preserve tests "
                    "and approved lines. If requirements conflict, report the conflict instead of changing the contract."
                )
            current["reported"] = [key, status]
            receipts.append(feedback)
        feedback = "\n".join(receipts)
        service.save(current)
        service.event(
            task,
            event="end",
            call=call["id"],
            revision=current["head"],
            vector=key,
            status=status,
            feedback=bool(feedback),
            paths=paths,
        )
    if paths:
        service.invalidate_peers(current)
    return {"feedback": feedback}


@api.post("/{action}")
def tool(action: str, data: dict, authorization: str = Header(default="")):
    secret = settings.WORKSPACE_JOINT_TOKEN.get_secret_value()
    if not secret or not hmac.compare_digest(authorization.encode(), ("Bearer " + secret).encode()):
        raise HTTPException(401, "Invalid tool credential")
    try:
        return invoke(Coordinator(local_host().layout), action, data)
    except (ValueError, OSError, KeyError, GitWorktreeError) as exc:
        raise HTTPException(409, str(exc)[:220]) from exc
