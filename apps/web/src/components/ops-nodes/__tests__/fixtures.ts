import type {
  ExecutionNodeConnectionTestResult,
  ExecutionNodeItem,
} from '@/types/executionNode'

export function makeExecutionNode(overrides: Partial<ExecutionNodeItem> = {}): ExecutionNodeItem {
  return {
    id: 'id-1',
    node_id: 'node-a',
    display_name: '上海节点',
    description: '主构建节点',
    storage_strategy: 'worktree',
    status: 'enabled',
    workspace_agent_url: 'https://agent-a.example.test',
    workspace_agent_timeout_seconds: 300,
    opencode_url: 'https://opencode-a.example.test',
    opencode_username: 'opencode',
    max_workspaces: 50,
    max_concurrent_sessions: 10,
    data_root: '/srv/workspaces',
    path_style: 'posix',
    address_generation: 1,
    revision: 3,
    updated_by: 'admin',
    created_at: '2026-12-01T00:00:00Z',
    updated_at: '2026-12-02T00:00:00Z',
    workspace_agent_token_configured: true,
    workspace_agent_token_masked: '********',
    opencode_password_configured: true,
    opencode_password_masked: '********',
    health: {
      node_id: 'node-a',
      health_status: 'healthy',
      workspace_agent_ok: true,
      opencode_ok: true,
      workspace_agent_error_code: null,
      workspace_agent_error: null,
      opencode_error_code: null,
      opencode_error: null,
      latency_ms: 42,
      identity: {
        node_id: 'node-a',
        strategy: 'worktree',
        data_root: '/srv/workspaces',
        path_style: 'posix',
      },
      capacity: { total: 1000, used: 400, free: 600 },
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
    ...overrides,
  }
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
    opencode: {
      ok: true,
      error_code: null,
      error: null,
    },
    latency_ms: 42,
    last_checked_at: '2026-12-02T01:00:00Z',
    ...overrides,
  }
}
