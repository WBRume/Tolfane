import type {
  AgentEndpointFieldSchema,
  ExecutionNodeAgentEndpoint,
  ExecutionNodeAgentHealth,
  ExecutionNodeConnectionTestResult,
  ExecutionNodeItem,
  NodeAgentSchema,
} from '@/types/executionNode'

export function makeAgentEndpointField(
  overrides: Partial<AgentEndpointFieldSchema> = {},
): AgentEndpointFieldSchema {
  return {
    key: 'url',
    label: '服务地址',
    kind: 'url',
    required: true,
    default: '',
    max_length: 500,
    placeholder: 'https://example.test',
    hint: '',
    clearable: false,
    address_key: false,
    full_width: false,
    ...overrides,
  }
}

export function makeNodeAgentSchema(overrides: Partial<NodeAgentSchema> = {}): NodeAgentSchema {
  return {
    name: 'custom-webhost',
    label: 'Custom Web Host',
    short_label: 'Custom',
    description: 'Third-party web agent hosted on execution nodes.',
    status: 'active',
    fields: [],
    ...overrides,
  }
}

export const DEFAULT_AGENT_SCHEMAS: NodeAgentSchema[] = [
  {
    name: 'opencode',
    label: 'OpenCode v2 (Server)',
    short_label: 'OpenCode',
    description: '启用后由节点代理 OpenCode v2 Server 会话与任务。',
    status: 'active',
    fields: [
      makeAgentEndpointField({
        key: 'url',
        label: 'OpenCode 服务地址',
        kind: 'url',
        required: true,
        max_length: 500,
        placeholder: 'http://127.0.0.1:4097',
        address_key: true,
      }),
      makeAgentEndpointField({
        key: 'username',
        label: 'OpenCode 用户名',
        kind: 'text',
        required: true,
        default: 'opencode',
        max_length: 120,
        placeholder: 'opencode',
      }),
      makeAgentEndpointField({
        key: 'password',
        label: 'OpenCode 密码',
        kind: 'secret',
        required: false,
        max_length: 4096,
        placeholder: '留空表示无密码认证',
        hint: '编辑时留空保持原凭据不变；如需无密码认证可开启清空开关。',
        clearable: true,
        full_width: true,
      }),
    ],
  },
  {
    name: 'dsh',
    label: 'DSH (Web Host)',
    short_label: 'DSH',
    description: '启用后由节点代理 DSH Web Host 会话与任务。',
    status: 'active',
    fields: [
      makeAgentEndpointField({
        key: 'url',
        label: 'DSH Web Host 地址',
        kind: 'url',
        required: true,
        max_length: 500,
        placeholder: 'http://127.0.0.1:3080',
        address_key: true,
        full_width: true,
      }),
      makeAgentEndpointField({
        key: 'browser_token',
        label: 'DSH 启动令牌 (Token)',
        kind: 'secret',
        required: false,
        max_length: 4096,
        placeholder: '可选：用于换取会话 Cookie 的启动令牌',
        hint: '编辑时留空保持原令牌不变。',
        clearable: true,
        full_width: true,
      }),
      makeAgentEndpointField({
        key: 'browser_cookie',
        label: 'DSH 会话 Cookie',
        kind: 'secret',
        required: false,
        max_length: 4096,
        placeholder: '可选：直接传入浏览器认证 Cookie',
        hint: '编辑时留空保持原 Cookie 不变。',
        clearable: true,
        full_width: true,
      }),
    ],
  },
]

export function makeCustomWebhostSchema(overrides: Partial<NodeAgentSchema> = {}): NodeAgentSchema {
  return makeNodeAgentSchema({
    name: 'custom-webhost',
    label: 'Custom Web Host',
    short_label: 'Custom',
    description: '第三方 Web Agent，由执行节点托管。',
    status: 'active',
    fields: [
      makeAgentEndpointField({
        key: 'url',
        label: 'Custom 服务地址',
        kind: 'url',
        required: true,
        max_length: 500,
        placeholder: 'https://custom.example.test',
        address_key: true,
        full_width: true,
      }),
      makeAgentEndpointField({
        key: 'region',
        label: '部署区域',
        kind: 'text',
        required: false,
        default: 'eu-west',
        max_length: 64,
        placeholder: 'eu-west',
      }),
      makeAgentEndpointField({
        key: 'api_token',
        label: 'API Token',
        kind: 'secret',
        required: false,
        max_length: 4096,
        placeholder: '输入 API Token',
        hint: '编辑时留空保持原 Token 不变。',
        clearable: true,
        full_width: true,
      }),
    ],
    ...overrides,
  })
}

export function makeAgentEndpoint(
  overrides: Partial<ExecutionNodeAgentEndpoint> = {},
): ExecutionNodeAgentEndpoint {
  return {
    address_generation: 1,
    ...overrides,
  }
}

export function makeOpenCodeEndpoint(
  overrides: Partial<ExecutionNodeAgentEndpoint> = {},
): ExecutionNodeAgentEndpoint {
  return makeAgentEndpoint({
    url: 'https://opencode-a.example.test',
    username: 'opencode',
    has_password: true,
    password_masked: '********',
    ...overrides,
  })
}

export function makeDshEndpoint(
  overrides: Partial<ExecutionNodeAgentEndpoint> = {},
): ExecutionNodeAgentEndpoint {
  return makeAgentEndpoint({
    url: 'https://dsh-a.example.test',
    has_browser_token: true,
    browser_token_masked: '********',
    has_browser_cookie: true,
    browser_cookie_masked: '********',
    ...overrides,
  })
}

export function makeCustomWebhostEndpoint(
  overrides: Partial<ExecutionNodeAgentEndpoint> = {},
): ExecutionNodeAgentEndpoint {
  return makeAgentEndpoint({
    url: 'https://custom-a.example.test',
    region: 'eu-west',
    has_api_token: true,
    api_token_masked: '********',
    ...overrides,
  })
}

export function makeOpencodeAgentHealth(
  overrides: Partial<ExecutionNodeAgentHealth> = {},
): ExecutionNodeAgentHealth {
  return {
    ok: true,
    latency_ms: 25,
    error_code: null,
    error: null,
    version: '2.4.2',
    details: { username: 'opencode' },
    ...overrides,
  }
}

export function makeDshAgentHealth(
  overrides: Partial<ExecutionNodeAgentHealth> = {},
): ExecutionNodeAgentHealth {
  return {
    ok: true,
    latency_ms: 18,
    error_code: null,
    error: null,
    version: null,
    details: { auth_mode: 'cookie' },
    ...overrides,
  }
}

export function makeCustomWebhostAgentHealth(
  overrides: Partial<ExecutionNodeAgentHealth> = {},
): ExecutionNodeAgentHealth {
  return {
    ok: true,
    latency_ms: 14,
    error_code: null,
    error: null,
    version: null,
    details: { region: 'eu-west' },
    ...overrides,
  }
}

function baseExecutionNode(): ExecutionNodeItem {
  return {
    id: 'id-1',
    node_id: 'node-a',
    display_name: '上海节点',
    description: '主构建节点',
    storage_strategy: 'worktree',
    status: 'enabled',
    workspace_agent_url: 'https://agent-a.example.test',
    workspace_agent_timeout_seconds: 300,
    agent_endpoints: {
      opencode: makeOpenCodeEndpoint(),
    },
    max_workspaces: 50,
    max_concurrent_sessions: 10,
    data_root: '/srv/workspaces',
    path_style: 'posix',
    revision: 3,
    updated_by: 'admin',
    created_at: '2026-12-01T00:00:00Z',
    updated_at: '2026-12-02T00:00:00Z',
    workspace_agent_token_configured: true,
    workspace_agent_token_masked: '********',
    health: {
      health_status: 'healthy',
      workspace_agent_ok: true,
      workspace_agent_error_code: null,
      workspace_agent_error: null,
      agents: {
        opencode: makeOpencodeAgentHealth(),
      },
      latency_ms: 42,
      last_checked_at: '2026-12-02T01:00:00Z',
      last_healthy_at: '2026-12-02T01:00:00Z',
      consecutive_failures: 0,
    },
    usage: {
      workspace_count: 4,
      pending_workspace_count: 1,
      active_sessions: 2,
      active_jobs: 3,
      pending_deletions: 0,
      disk_used_ratio: 0.4,
    },
    heat: {
      heat_score: 52,
      heat_level: 'medium',
      workspace_usage_ratio: 0.1,
      session_usage_ratio: 0.2,
      disk_used_ratio: 0.4,
      hot_task_count: 2,
    },
    can_delete: true,
    delete_block_reason: null,
  }
}

/** Pure OpenCode execution node fixture. */
export function makeOpencodeNode(overrides: Partial<ExecutionNodeItem> = {}): ExecutionNodeItem {
  return { ...baseExecutionNode(), ...overrides }
}

/** Pure DSH execution node fixture. */
export function makeDshNode(overrides: Partial<ExecutionNodeItem> = {}): ExecutionNodeItem {
  const base = baseExecutionNode()
  return {
    ...base,
    agent_endpoints: {
      dsh: makeDshEndpoint(),
    },
    health: {
      ...base.health,
      agents: {
        dsh: makeDshAgentHealth(),
      },
    },
    ...overrides,
  }
}

/** Pure custom third-party execution node fixture. */
export function makeCustomWebhostNode(overrides: Partial<ExecutionNodeItem> = {}): ExecutionNodeItem {
  const base = baseExecutionNode()
  return {
    ...base,
    node_id: 'node-custom',
    display_name: '自定义节点',
    agent_endpoints: {
      'custom-webhost': makeCustomWebhostEndpoint(),
    },
    health: {
      ...base.health,
      agents: {
        'custom-webhost': makeCustomWebhostAgentHealth(),
      },
    },
    ...overrides,
  }
}

/** Dual-engine execution node fixture hosting both OpenCode and DSH. */
export function makeDualAgentNode(overrides: Partial<ExecutionNodeItem> = {}): ExecutionNodeItem {
  const base = baseExecutionNode()
  return {
    ...base,
    agent_endpoints: {
      opencode: makeOpenCodeEndpoint(),
      dsh: makeDshEndpoint(),
    },
    health: {
      ...base.health,
      agents: {
        opencode: makeOpencodeAgentHealth(),
        dsh: makeDshAgentHealth(),
      },
    },
    ...overrides,
  }
}

/** Default execution node fixture (pure OpenCode). */
export function makeExecutionNode(overrides: Partial<ExecutionNodeItem> = {}): ExecutionNodeItem {
  return makeOpencodeNode(overrides)
}

export function makeConnectionTestResult(
  overrides: Partial<ExecutionNodeConnectionTestResult> = {},
): ExecutionNodeConnectionTestResult {
  return {
    ok: true,
    health_status: 'healthy',
    node_id: 'node-a',
    storage_strategy: 'worktree',
    workspace_agent: {
      ok: true,
      error_code: null,
      error: null,
      identity: {
        node_id: 'node-a',
        strategy: 'worktree',
        data_root: '/srv/workspaces',
        path_style: 'posix',
      },
      capacity: { total: 1000, used: 400, free: 600 },
    },
    agents: {
      opencode: makeOpencodeAgentHealth(),
    },
    latency_ms: 42,
    last_checked_at: '2026-12-02T01:00:00Z',
    ...overrides,
  }
}
