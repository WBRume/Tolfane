"""Bounded, externally invoked test provider. Never executes a repository command."""
import argparse
import json
import os
import shlex
from time import sleep, time
from urllib.error import HTTPError
from runner import Outcome, Runner, expand_files


class Fixture:
    name = "simulated-ci"

    def __init__(self, fail):
        self.fail = fail

    def verify(self, job, blob):
        if len(job["members"]) < 2:
            raise ValueError("not a combination")
        for task, row in job["members"].items():
            digest = next(b[0] for b in row["changes"].values() if b)
            blob(task, digest)
        commands = []
        for field in ("compile", "tests"):
            cmd = job["profile"][field]
            if not cmd:
                continue
            args = expand_files(shlex.split(cmd), job["files"])
            assert "{files}" not in args
            commands.append(shlex.join(args)[:240])
        if self.fail and any(path.endswith("_ids.py") for path in job["files"]):
            return Outcome("failed", "模拟验证：各任务单独通过，组合后子会话登记出现重复。",
                           tuple(commands), ("子会话标识 · 大小写与首尾空格",))
        return Outcome("passed", "模拟验证：组合编译和受影响用例通过。", tuple(commands), ("接口与调用方",))


class Explain:
    def explain(self, job, failure):
        return "请确认大小写或首尾空格不同的两个 ID 是否指同一会话。"


def expect(code, fn):
    try:
        fn()
    except HTTPError as e:
        assert e.code == code, (e.code, code)
    else:
        raise AssertionError(code)


def run():
    parser = argparse.ArgumentParser()
    parser.add_argument("action", choices=["pass", "fail", "timeout", "hold", "stale"])
    parser.add_argument("--wait", type=int, default=10)
    parser.add_argument("--count", type=int, default=1)
    parser.add_argument("--file", default="waiting.json")
    args = parser.parse_args()
    runner = Runner(os.environ["NODE_URL"], os.environ["SHADOW_RUNNER_TOKEN"], private_test=True)
    if args.action == "stale":
        with open(args.file) as f:
            job, result = json.load(f)
        expect(409, lambda: runner.submit(job, result))
        print(job["version"], "stale 409")
        os.unlink(args.file)
        return
    deadline = time() + args.wait
    count = 0
    while count < args.count and time() < deadline:
        job = runner.pull()
        if not job:
            sleep(.4)
            continue
        result = runner.verify(job, Fixture(args.action == "fail"), Explain())
        assert result["status"] in {"passed", "failed"}
        if args.action == "hold":
            with open(args.file, "x") as f:
                json.dump([job, result], f)
            print(job["version"], "held")
            return
        if args.action == "timeout":
            assert job["deadline_ms"] / 1000 - time() < 35
            sleep(max(.1, job["deadline_ms"] / 1000 - time() + .2))
            expect(409, lambda: runner.submit(job, result))
            print(job["version"], "timeout 409")
            return
        expect(413, lambda: runner.submit(job, dict(result, summary="x"*8500)))
        expect(422, lambda: runner.submit(job, dict(result, status="approved")))
        expect(422, lambda: runner.submit(job, dict(result, version="a"*64)))
        expect(409, lambda: runner.submit(dict(job, lease="invalid"), result))
        task = next(iter(job["members"]))
        expect(404, lambda: runner.read(job, task, "0"*64))
        runner.submit(job, result)
        runner.submit(job, result)
        expect(409, lambda: runner.submit(job, dict(result, summary="different")))
        count += 1
        print(json.dumps(dict(version=job["version"], members=len(job["members"]), files=len(job["files"]),
                              status=result["status"], elapsed_ms=result["elapsed_ms"],
                              rejected=[413,422,422,409,404,409], accepted=[204,204])), flush=True)
    if not count:
        raise SystemExit("no pending job")


if __name__ == "__main__":
    run()
