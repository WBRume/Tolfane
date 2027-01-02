import type {
  ExecutionNodeAgentHealth,
  ExecutionNodeConnectionTestResult,
  ExecutionNodeDshEndpoint,
  ExecutionNodeItem,
  ExecutionNodeOpenCodeEndpoint,
} from '@/types/executionNode'

export function makeOpenCodeEndpoint(
  overrides: Partial<ExecutionNodeOpenCodeEndpoint> = {},
): ExecutionNodeOpenCodeEndpoint {
  return {
    url: 'https://opencode-a.example.test',
    username: 'opencode',
    has_password: true,
    password_masked: '********',
    address_generation: 1,
    ...overrides,
  }
}

export function makeDshEndpoint(
  overrides: Partial<ExecutionNodeDshEndpoint> = {},
): ExecutionNodeDshEndpoint {
  return {
    url: 'https://dsh-a.example.test',
    has_browser_token: true,
    browser_token_masked: '********',
    has_browser_cookie: true,
    browser_cookie_masked: '********',
    address_generation: 1,
    ...overrides,
  }
}

export function makeOpencodeAgentHealth(
  overrides: Partial<ExecutionNodeAgentHealth> = {},
): ExecutionNodeAgentHealth {
  return {
    ok: true,
    latency_ms: 25,
    error_code: null,
    error: null,
    version: '2.1.0',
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
