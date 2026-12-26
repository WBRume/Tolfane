"""Exercise real XFS joint RPCs and the static shell on a disposable node.

Run as the node service account with NODE_ACCEPTANCE=1. JOINT_BASH names the
built wrapper. The server must already be listening. No production repositories,
provider credentials or model calls are used.
"""

import base64
import hashlib
import http.client
import ipaddress
import json
import os
import subprocess
import sys
import tempfile
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

SOURCE = "def price(x):\n    return x * 1 + 0\n"
KEY = "shop/price.py"


def require(ok, check):
    if not ok:
        raise RuntimeError(check)


def digest(value):
    return hashlib.sha256(
        json.dumps(value, sort_keys=True, separators=(",", ":")).encode()
    ).hexdigest()


def git(folder, *args, data=None):
    command = [
        "git",
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "commit.gpgSign=false",
        *args,
    ]
    process = subprocess.run(
        command,
        cwd=folder,
        input=data,
        capture_output=True,
        check=False,
        timeout=30,
        env={
            "PATH": os.environ["PATH"],
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
        },
    )
    require(process.returncode == 0, "git fixture")
    return process.stdout.decode().strip()


class Endpoint:
    def __init__(self):
        host, raw_port = os.environ["WORKSPACE_AGENT_BIND"].rsplit(":", 1)
        ip = ipaddress.ip_address(host.strip("[]"))
        require(ip.is_loopback or ip.is_unspecified, "local endpoint required")
        self.host = "::1" if ip.version == 6 else "127.0.0.1"
        self.port = int(raw_port)
        self.socket = (
            f"[::1]:{self.port}" if ip.version == 6 else f"127.0.0.1:{self.port}"
        )
        self.admin = os.environ["WORKSPACE_AGENT_TOKEN"]
        self.token = os.environ["WORKSPACE_JOINT_TOKEN"]
        self.node = os.environ["WORKSPACE_NODE_ID"]
        self.root = Path(os.environ["WORKSPACE_DATA_ROOT"]).resolve(strict=True)
        self.binary = Path(os.environ["JOINT_BASH"]).resolve(strict=True)
        require(
            self.admin != self.token and min(len(self.admin), len(self.token)) >= 32,
            "credential separation",
        )
        health = self.request("/health", None, self.admin)
        require(
            health["node_id"] == self.node and health["strategy"] == "xfs_reflink",
            "XFS node identity",
        )
        require(self.root == Path(health["data_root"]), "node root")
        self.request("/operations", {}, self.token, 401)
        self.request("/joint/begin", {}, self.admin, 401)
        self.prefix = "accept" + uuid.uuid4().hex[:12]
        self.workspace = self.root / "workspaces" / self.prefix
        self.origin = self.root / "imports" / self.prefix
        self.repos = [{"relative": "shop", "url": str(self.origin), "ref": "main"}]

    def request(self, path, value, token, expected=200):
        conn = http.client.HTTPConnection(self.host, self.port, timeout=90)
        try:
            headers = {
                "Authorization": "Bearer " + token,
                "Content-Type": "application/json",
            }
            conn.request(
                "GET" if value is None else "POST",
                path,
                None if value is None else json.dumps(value),
                headers,
            )
            response = conn.getresponse()
            require(
                response.status == expected,
                f"{path} HTTP {response.status} expected {expected}",
            )
            return json.loads(response.read())
        finally:
            conn.close()

    def operation(self, op, **params):
        body = {
            "id": str(uuid.uuid4()),
            "node": self.node,
            "command": {"op": op, "params": params},
        }
        result = self.request("/operations", body, self.admin)
        require(result["status"] == "COMPLETED", f"{op} {params.get('action', '')}")
        return result["result"]

    def initialize(self):
        self.origin.mkdir()
        git(self.origin, "init", "-b", "main")
        (self.origin / "price.py").write_text(SOURCE)
        git(self.origin, "add", "price.py")
        git(self.origin, "commit", "-m", "base")
        self.sha = git(self.origin, "rev-parse", "HEAD")
        self.operation(
            "workspace.prepare_batch",
            workspace_path=str(self.workspace),
            workspace_id=self.prefix,
            repositories=self.repos,
            exclusive=True,
        )


class Author:
    def __init__(self, node, name, document=False):
        self.node = node
        self.task = node.prefix + name
        self.job = "job" + self.task
        self.sid = "ses_" + self.task
        self.directory = node.root / "tasks" / self.task
        specs = [] if document else node.repos
        node.operation(
            "task.register",
            task_id=self.task,
            workspace_path=str(node.workspace),
            repositories=specs,
        )
        node.operation("task.materialize", task_id=self.task)
        repos = (
            []
            if document
            else [
                {
                    "rel_path": "shop",
                    "repository_id": node.prefix,
                    "task_repository_id": self.task,
                    "repo_url": str(node.origin),
                    "base_commit_sha": node.sha,
                    "branch_name": "main",
                }
            ]
        )
        inventory = (
            None
            if document
            else digest({KEY: [hashlib.sha256(SOURCE.encode()).hexdigest(), False]})
        )
        work = self.joint(
            "prepare",
            job=self.job,
            epoch=1,
            generation=1,
            workspace=node.prefix,
            repositories=repos,
            input_id=self.job,
            inventory=inventory,
            document="guide.md" if document else None,
        )
        self.work = node.root / "joint-work" / self.task
        require(Path(work) == self.work, "joint directory")
        self.joint("bind", job=self.job, epoch=1, session=self.sid)

    def joint(self, action, **data):
        return self.node.operation(
            "task.joint", task_id=self.task, action=action, data=data
        )

    def invoke(self, action, payload, expected=200):
        return self.node.request("/joint/" + action, payload, self.node.token, expected)

    def begin(self, kind, **args):
        call = {"sid": self.sid, "call": uuid.uuid4().hex, "tool": kind}
        response = self.invoke("begin", dict(call, input=args))
        return call, response.get("replacement") or args

    def read(self, key=KEY):
        call, _ = self.begin("read", filePath=str(self.work / key))
        text = (self.work / key).read_text()
        self.invoke("end", call)
        return text

    def edit(self, old, new, expected=200):
        self.read()
        call, args = self.begin("edit", filePath=KEY, oldString=old, newString=new)
        path = self.work / KEY
        before = path.read_text()
        require(before.count(args["oldString"]) == 1, "unique selection")
        path.write_text(before.replace(args["oldString"], args["newString"], 1))
        self.invoke("end", call, expected)

    def shell(self, command, *, deny=False, repeat=False):
        call, _ = self.begin("shell", command=command)
        with tempfile.NamedTemporaryFile("w") as secret:
            secret.write(self.node.token)
            secret.flush()
            env = {
                "WORKSPACE_JOINT_SOCKET": self.node.socket,
                "WORKSPACE_JOINT_CREDENTIAL": secret.name,
                "OPENCODE_SESSION_ID": self.sid,
                "PATH": os.environ["PATH"],
            }
            process = subprocess.run(
                [self.node.binary, "-c", command],
                cwd=self.work,
                env=env,
                capture_output=True,
                check=False,
                timeout=75,
            )
        if deny:
            require(process.returncode != 0, "sandbox accepted unsafe entry")
            self.invoke("abort", call)
            return ""
        require(process.returncode == 0, "joint-bash failed")
        if repeat:
            self.invoke("exec", {"sid": self.sid, "cmd": command}, 409)
        self.invoke("end", call)
        return process.stdout.decode()

    def close(self):
        return self.joint("checkpoint", job=self.job, epoch=1, stop=True)

    def plan(self):
        vector = self.joint("evidence")["key"]
        deadline = time.monotonic() + 55
        while time.monotonic() < deadline:
            result = self.joint("delivery", vector=vector, issue=True)
            if result["status"] != "checking":
                return result
            time.sleep(0.25)
        raise RuntimeError("delivery deadline")


def code(node):
    with ThreadPoolExecutor(max_workers=3) as pool:
        a, b, c = list(pool.map(lambda task: Author(node, task), "abc"))
    a.invoke(
        "begin",
        {
            "sid": a.sid,
            "call": "refuse",
            "tool": "read",
            "input": {"path": "../escape"},
        },
        409,
    )
    a.edit("* 1", "* 2")
    require("* 2" in b.read(), "Edit to Read projection")
    result = b.shell(
        "python3 - <<'PY'\nfrom pathlib import Path\np=Path('shop/price.py')\n"
        "s=p.read_text()\nprint(s)\np.write_text(s.replace('+ 0', '+ 7'))\nPY",
        repeat=True,
    )
    require("* 2" in result and "* 2 + 7" in a.read(), "shell bidirectional projection")
    require(a.read() == b.read() == c.read(), "three-author projection")
    print(
        "PASS XFS provisioning, Edit, joint-bash, single execution and bidirectional projection",
        flush=True,
    )
    c.shell("ln -s price.py shop/alias", deny=True)
    c.shell("printf x >shop/new; ln shop/new shop/hard", deny=True)
    require(
        not (c.work / "shop/new").exists() and not (c.work / "shop/alias").is_symlink(),
        "sandbox cleanup",
    )
    c.edit("x * 2 + 7", "x ** 3", 409)
    choices = a.joint("evidence")["disputes"][0]["choices"]
    require(
        set(choices) == {a.task, b.task, c.task} and choices[c.task]["isolated"],
        "isolated dispute",
    )
    require(
        (c.directory / KEY).read_text() == SOURCE and "x ** 3" not in a.read(),
        "dispute contamination",
    )
    c.joint("withdraw")
    require(not a.joint("evidence")["disputes"], "withdrawn draft")
    print(
        "PASS sandbox symlink and hardlink rejection, dispute isolation and withdrawal",
        flush=True,
    )
    for who, own in (
        (a, SOURCE.replace("* 1", "* 2")),
        (b, SOURCE.replace("+ 0", "+ 7")),
    ):
        outcome = who.close()
        require(outcome["status"] == "verified", "checkpoint integrity")
        require((who.directory / KEY).read_text() == own, "independent checkout")
    initial = a.plan()
    require(initial["status"] == "ready", "first PR")
    patch = base64.b64decode(initial["repositories"][0]["patch"], validate=True)
    git(node.origin, "apply", "-", data=patch)
    require(
        (node.origin / "price.py").read_text() == SOURCE.replace("* 1", "* 2"),
        "first patch independence",
    )
    git(node.origin, "commit", "-am", "approved A")
    after = b.plan()
    require(
        after["status"] == "ready" and after["repositories"][0]["merged"] == [a.task],
        "advanced baseline",
    )
    patch = base64.b64decode(after["repositories"][0]["patch"], validate=True)
    git(node.origin, "apply", "-", data=patch)
    require(
        (node.origin / "price.py").read_text() == SOURCE.replace("* 1 + 0", "* 2 + 7"),
        "second PR",
    )
    print(
        "PASS replay, merge order, independent patches and target advance", flush=True
    )


def documents(node):
    a, b = Author(node, "docA", document=True), Author(node, "docB", document=True)
    title, first, second = "# Guide\n", "\n## First\nBody A\n", "\n## Second\nBody B\n"
    for member, content in ((a, title + first), (b, title + first + second)):
        if member is b:
            require(member.read("guide.md") == title + first, "first chapter")
        call, _ = member.begin("write", filePath="guide.md")
        (member.work / "guide.md").write_text(content)
        member.invoke("end", call)
        member.joint("checkpoint", job=member.job, epoch=1)
    preview = a.joint("document", key="guide.md")
    require(
        preview["status"] == "writing" and preview["text"] == title + first + second,
        "joint preview",
    )
    require(
        (b.directory / "guide.md").read_text() == title + second, "chapter independence"
    )
    b.joint("withdraw")
    require(a.read("guide.md") == title + first, "chapter withdrawal")
    a.joint("withdraw")
    print(
        "PASS repository-free Markdown preview, chapter independence and withdrawal",
        flush=True,
    )


def main():
    require(
        os.environ.get("NODE_ACCEPTANCE") == "1" and sys.platform == "linux",
        "disposable Linux node required",
    )
    node = Endpoint()
    node.initialize()
    code(node)
    documents(node)


if __name__ == "__main__":
    try:
        main()
    except (
        RuntimeError,
        OSError,
        LookupError,
        TypeError,
        ValueError,
        subprocess.SubprocessError,
        http.client.HTTPException,
    ) as exc:
        # No request, response, environment, credential, command output or paths in logs.
        reason = str(exc) if type(exc) is RuntimeError else type(exc).__name__
        print(f"FAIL {reason}", file=sys.stderr)
        sys.exit(1)
