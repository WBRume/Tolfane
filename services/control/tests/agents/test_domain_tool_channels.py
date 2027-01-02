"""The same domain-tool invocation over loopback or the real workspace-agent relay."""

import asyncio

import httpx
import pytest
import websockets
from websockets.exceptions import InvalidStatus

from app.agents.domain_tools import DomainTool, DomainToolError, DomainToolRun
from app.agents.domain_tools.binding import opencode_tools
from app.agents.domain_tools.contracts import DiagnosisSubmission
from app.agents.tool_transports.protocol import CALL_KEY, CAPABILITIES_KEY, MCP_VERSION, VERSION_KEY
from app.config import settings
from app.core.source_validation import revision
from app.workspace_node import client as workspace_host
from tests.native_agent import repository


async def tool_call(client, endpoint, name, arguments, call_id, *, authorization=None):
    headers = {
        **(authorization if authorization is not None else endpoint.binding["headers"]),
        "accept": "application/json, text/event-stream",
        "mcp-protocol-version": MCP_VERSION,
        "mcp-method": "tools/call",
        "mcp-name": name,
    }
    return await client.post(
        endpoint.binding["url"],
        headers=headers,
        json={
            "id": call_id,
            "jsonrpc": "2.0",
            "method": "tools/call",
            "params": {
                "_meta": {VERSION_KEY: MCP_VERSION, CAPABILITIES_KEY: {}, CALL_KEY: call_id},
                "name": name,
                "arguments": arguments,
            },
        },
    )


@pytest.mark.asyncio
async def test_validation_and_pinned_workspace_in_every_deployment(storage_root):
    from contextlib import AsyncExitStack

    repo = repository(storage_root)

    async def validate(value):
        if value.summary != "Validated in the API worker":
            raise DomainToolError("Supply the expected summary")

    run = DomainToolRun(DomainTool("submit_diagnosis", "Submit", DiagnosisSubmission, validate))
    run.project_path = str(storage_root / "workspaces" / "review")
    run.repository_view = {
        "profile": workspace_host.node_profile("test-node"),
        "workspace_path": run.project_path,
        "repositories": [{"relative": "repo", "url": str(repo), "ref": "main"}],
        "pins": {"repo": revision(repo, "HEAD")},
    }
    payload = {"summary": "Draft", "root_cause": "Cause", "evidence": ["Observed"], "fix_steps": ["Repair"]}

    async with AsyncExitStack() as stack:
        client = await stack.enter_async_context(httpx.AsyncClient(trust_env=False))
        async with opencode_tools("http://node.test", run) as endpoint:
            read = await tool_call(client, endpoint, "read_workspace", {"path": "repo/README.md"}, "read")
            assert read.json()["result"]["structuredContent"]["text"] == "baseline"
            traversal = await tool_call(client, endpoint, "read_workspace", {"path": "../state"}, "escape")
            assert traversal.json()["result"]["structuredContent"]["code"] == "WORKSPACE_PATH_OUTSIDE_MOUNT"
            invalid = await tool_call(client, endpoint, run.tool.name, payload, "invalid")
            assert invalid.json()["result"]["structuredContent"]["code"] == "ARTIFACT_REJECTED"
            assert run.value is None
            payload["summary"] = "Validated in the API worker"
            accepted = await tool_call(client, endpoint, run.tool.name, payload, "accepted")
            assert not accepted.json()["result"]["isError"]
            assert run.require_result().summary == payload["summary"]

        revoked = await tool_call(client, endpoint, run.tool.name, payload, "revoked")
        assert revoked.status_code == 401
        async with asyncio.timeout(5):
            while any((storage_root / "previews").iterdir()):
                await asyncio.sleep(0.02)


@pytest.mark.asyncio
async def test_relay_credentials_are_isolated_and_disconnect_releases_workspace(storage_root):
    tool = DomainTool("submit_diagnosis", "Submit", DiagnosisSubmission)
    first, second = DomainToolRun(tool), DomainToolRun(tool)
    for run in (first, second):
        run.project_path = str(storage_root)
    async with httpx.AsyncClient(trust_env=False) as client:
        async with opencode_tools("http://node.test", first) as one, opencode_tools("http://node.test", second) as two:
            assert one.directory != two.directory
            relay_url = settings.WORKSPACE_AGENT_URL.replace("http://", "ws://") + "/relays/" + first.run_id
            with pytest.raises(InvalidStatus) as denied:
                async with websockets.connect(relay_url, additional_headers=one.binding["headers"]):
                    pytest.fail("A tool credential cannot open the authenticated relay")
            assert denied.value.response.status_code in {401, 403}
            response = await tool_call(client, two, "read_workspace", {}, "wrong", authorization=one.binding["headers"])
            assert response.status_code == 401
            assert (await tool_call(client, one, "read_workspace", {}, "right")).status_code == 200
        async with asyncio.timeout(5):
            while any((storage_root / "previews").iterdir()):
                await asyncio.sleep(0.02)
