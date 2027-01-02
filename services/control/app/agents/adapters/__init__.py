"""Agent adapters 包。"""

from app.agents.registration import EndpointFieldSchema
from app.agents.registry import register_backend


def register_all() -> None:
    """注册所有内置 adapter。"""
    from app.agents.adapters.claude_code.claude_code_adapter import ClaudeCodeAdapter
    from app.agents.adapters.dsh.dsh_server_adapter import DshServerAdapter
    from app.agents.adapters.mock.mock_adapter import MockAdapter
    from app.agents.adapters.opencode.opencode_adapter import OpenCodeAdapter
    from app.engine.claude_bridge import create_cli_bridge

    register_backend(
        "opencode",
        OpenCodeAdapter,
        label="OpenCode v2 (Server)",
        short_label="OpenCode",
        description="启用后由节点代理 OpenCode v2 Server 会话与任务。",
        node_hosted=True,
        runtime_kwargs={"runtime_credentials": True},
        model_format="provider/model",
        status="active",
        endpoint_fields=(
            EndpointFieldSchema(
                key="url",
                parameter="server_url",
                label="OpenCode 服务地址",
                kind="url",
                required=True,
                max_length=500,
                placeholder="http://127.0.0.1:4097",
                env="OPENCODE_SERVER_URL",
                address_key=True,
            ),
            EndpointFieldSchema(
                key="username",
                parameter="username",
                label="OpenCode 用户名",
                kind="text",
                required=True,
                default="opencode",
                max_length=120,
                placeholder="opencode",
                env="OPENCODE_SERVER_USERNAME",
            ),
            EndpointFieldSchema(
                key="password",
                parameter="password",
                label="OpenCode 密码",
                kind="secret",
                required=False,
                clearable=True,
                full_width=True,
                placeholder="留空表示无密码认证",
                hint="编辑时留空保持原凭据不变；如需无密码认证可开启清空开关。",
                env="OPENCODE_SERVER_PASSWORD",
            ),
        ),
    )
    register_backend(
        "dsh",
        DshServerAdapter,
        label="DSH (Web Host)",
        short_label="DSH",
        description="启用后由节点代理 DSH Web Host 会话与任务。",
        node_hosted=True,
        runtime_kwargs={"runtime_credentials": True},
        model_format="provider/model",
        status="active",
        endpoint_fields=(
            EndpointFieldSchema(
                key="url",
                parameter="server_url",
                label="DSH Web Host 地址",
                kind="url",
                required=True,
                max_length=500,
                placeholder="http://127.0.0.1:3080",
                env="DSH_SERVER_URL",
                address_key=True,
                full_width=True,
            ),
            EndpointFieldSchema(
                key="browser_token",
                parameter="browser_token",
                label="DSH 启动令牌 (Token)",
                kind="secret",
                required=False,
                clearable=True,
                full_width=True,
                placeholder="可选：用于换取会话 Cookie 的启动令牌",
                hint="编辑时留空保持原令牌不变。",
                env="DSH_BROWSER_TOKEN",
            ),
            EndpointFieldSchema(
                key="browser_cookie",
                parameter="browser_cookie",
                label="DSH 会话 Cookie",
                kind="secret",
                required=False,
                clearable=True,
                full_width=True,
                placeholder="可选：直接传入浏览器认证 Cookie",
                hint="编辑时留空保持原 Cookie 不变。",
                env="DSH_BROWSER_COOKIE",
            ),
        ),
    )
    register_backend(
        "claude-code",
        ClaudeCodeAdapter,
        label="Claude Code CLI（已废弃）",
        runtime_factory=create_cli_bridge,
        probe_scope="binary",
        status="deprecated",
    )
    register_backend(
        "mock",
        MockAdapter,
        label="Mock",
        selectable=False,
        runtime_factory=create_cli_bridge,
        probe_scope="simulation",
    )
