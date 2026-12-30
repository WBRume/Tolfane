"""External runner SDK. No shell, CI credentials, or checkout in the execution node."""
from dataclasses import dataclass, asdict
from hashlib import sha256
import json
import re
from time import time_ns, monotonic
from typing import Callable, Literal, Protocol
from urllib.parse import urlsplit
from urllib.request import build_opener, HTTPRedirectHandler, ProxyHandler, Request
from urllib.error import HTTPError


@dataclass(frozen=True)
class Outcome:
    status: Literal["passed", "failed", "unavailable", "skipped"]
    summary: str
    commands: tuple[str, ...] = ()
    cases: tuple[str, ...] = ()


class VerificationProvider(Protocol):
    name: str

    def verify(self, job: dict, blob: Callable[[str, str], bytes]) -> Outcome:
        """Use a trusted checkout of job.target. Only fetch listed task blobs."""
        ...


class FailureSummary(Protocol):
    def explain(self, job: dict, failure: Outcome) -> str:
        """Optional, read-only advice. Never returns or changes a status."""
        ...


def expand_files(argv: list[str], files: list[str]) -> list[str]:
    """Expand an argument, never interpolate paths into shell source."""
    return [a for token in argv for a in (["./" + path for path in files] if token == "{files}" else [token])]


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class Runner:
    def __init__(self, base: str, token: str, *, private_test=False):
        addr = urlsplit(base)
        if not addr.hostname or addr.username or addr.query or addr.fragment or len(token) < 32:
            raise ValueError("Invalid runner configuration")
        if addr.scheme != "https" and not (private_test and addr.scheme == "http"):
            raise ValueError("TLS required")
        self.base = base.rstrip("/") + "/verification/"
        self.headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}
        self.client = build_opener(ProxyHandler({}), NoRedirect())

    def request(self, path, body=None, lease=None):
        headers = dict(self.headers)
        if lease:
            headers["X-Runner-Lease"] = lease
        data = json.dumps(body, ensure_ascii=False).encode() if body is not None else None
        req = Request(self.base + path, data=data, headers=headers)
        with self.client.open(req, timeout=15) as response:
            return response.read(64 * 1024 * 1024 + 1)

    def pull(self):
        return json.loads(self.request("pull", {}))

    def read(self, job, task, digest):
        if not re.fullmatch(r"[\w-]+", task) or not re.fullmatch("[0-9a-f]{64}", digest):
            raise ValueError("Invalid input")
        payload = self.request(f'{job["version"]}/blobs/{task}/{digest}', lease=job["lease"])
        if sha256(payload).hexdigest() != digest:
            raise ValueError("Wrong blob")
        return payload

    def verify(self, job, provider: VerificationProvider, diagnosis: FailureSummary | None = None):
        start = monotonic()
        if time_ns() // 1_000_000 >= job["deadline_ms"]:
            raise TimeoutError()
        version = job["version"]
        try:
            outcome = provider.verify(job, lambda task, digest: self.read(job, task, digest))
        except HTTPError:
            raise
        except Exception:
            outcome = Outcome("unavailable", "验证环境不可用")
        receipt = dict(asdict(outcome), version=version, provider=provider.name,
                       elapsed_ms=int((monotonic() - start) * 1000))
        if outcome.status == "failed" and diagnosis:
            try:
                summary = " ".join(diagnosis.explain(job, outcome).split())[:360]
                if summary:
                    receipt["diagnosis"] = summary
            except Exception:
                pass  # An optional explanation can never suppress the failure.
        return receipt

    def submit(self, job, receipt):
        self.request(job["version"] + "/result", receipt, job["lease"])
