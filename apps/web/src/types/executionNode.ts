export type ExecutionNodeStorageStrategy = 'worktree' | 'xfs_reflink'
export type ExecutionNodeStatus = 'enabled' | 'draining' | 'disabled'
export type ExecutionNodeHealthStatus = 'healthy' | 'degraded' | 'unhealthy' | 'unknown'
export type ExecutionNodeHeatLevel = 'low' | 'medium' | 'high' | 'critical'
export type ExecutionNodePathStyle = 'posix' | 'windows'

export interface ExecutionNodeIdentity {
  node_id?: string | null
  strategy?: string | null
  data_root?: string | null
  path_style?: string | null
}

export interface ExecutionNodeCapacity {
  total?: number | null
  used?: number | null
  free?: number | null
}

export interface ExecutionNodeHealth {
  node_id: string
  health_status: ExecutionNodeHealthStatus
  workspace_agent_ok: boolean
  opencode_ok: boolean
  workspace_agent_error_code: string | null
  workspace_agent_error: string | null
  opencode_error_code: string | null
  opencode_error: string | null
  latency_ms: number | null
  identity: ExecutionNodeIdentity | null
  capacity: ExecutionNodeCapacity | null
  last_checked_at: string | null
  last_healthy_at: string | null
  consecutive_failures: number
}

export interface ExecutionNodeUsage {
  workspace_count: number
  pending_workspace_count: number
  active_sessions: number
  active_jobs: number
  pending_deletions: number
  disk_used_ratio: number | null
}

export interface ExecutionNodeHeat {
  heat_score: number
  heat_level: ExecutionNodeHeatLevel
  workspace_usage_ratio: number
  session_usage_ratio: number
  disk_used_ratio: number | null
  hot_task_count: number
}

export interface ExecutionNodeItem {
  id: string
  node_id: string
  display_name: string
  description: string
  storage_strategy: ExecutionNodeStorageStrategy
  status: ExecutionNodeStatus
  workspace_agent_url: string
  workspace_agent_timeout_seconds: number
  opencode_url: string
  opencode_username: string
  max_workspaces: number
  max_concurrent_sessions: number
  data_root: string | null
  path_style: string | null
  address_generation: number
  revision: number
  updated_by: string | null
  created_at: string | null
  updated_at: string | null
  workspace_agent_token_configured: boolean
  workspace_agent_token_masked: string | null
  opencode_password_configured: boolean
  opencode_password_masked: string | null
  health: ExecutionNodeHealth
  usage: ExecutionNodeUsage
  heat: ExecutionNodeHeat
  can_delete: boolean
  delete_block_reason: string | null
}

export interface ExecutionNodeListResponse {
  items: ExecutionNodeItem[]
  total: number
}

export interface ExecutionNodeCreatePayload {
  node_id: string
  display_name: string
  description: string
  storage_strategy: ExecutionNodeStorageStrategy
  status: ExecutionNodeStatus
  workspace_agent_url: string
  workspace_agent_token: string
  workspace_agent_timeout_seconds: number
  opencode_url: string
  opencode_username: string
  opencode_password: string
  max_workspaces: number
  max_concurrent_sessions: number
}

export interface ExecutionNodeUpdatePayload {
  node_id: string
  display_name: string
  description: string
  storage_strategy: ExecutionNodeStorageStrategy
  workspace_agent_url: string
  workspace_agent_token?: string
  workspace_agent_timeout_seconds: number
  opencode_url: string
  opencode_username: string
  opencode_password?: string
  clear_opencode_password?: boolean
  max_workspaces: number
  max_concurrent_sessions: number
  revision: number
}

export interface ExecutionNodeStatusUpdatePayload {
  status: ExecutionNodeStatus
  revision: number
}

export interface ExecutionNodeDeleteResponse {
  node_id: string
  deleted: boolean
}

export interface ExecutionNodeAgentProbe {
  ok: boolean
  error_code: string | null
  error: string | null
  identity: ExecutionNodeIdentity | null
  capacity: ExecutionNodeCapacity | null
}

export interface ExecutionNodeOpencodeProbe {
  ok: boolean
  error_code: string | null
  error: string | null
  version?: string | null
}

export interface ExecutionNodeConnectionTestPayload {
  node_id?: string
  existing_node_id?: string
  storage_strategy?: ExecutionNodeStorageStrategy
  workspace_agent_url?: string
  workspace_agent_token?: string
  workspace_agent_timeout_seconds?: number
  opencode_url?: string
  opencode_username?: string
  opencode_password?: string
  clear_opencode_password?: boolean
}

export interface ExecutionNodeConnectionTestResult {
  ok: boolean
  health_status: ExecutionNodeHealthStatus
  node_id: string
  storage_strategy: ExecutionNodeStorageStrategy
  workspace_agent: ExecutionNodeAgentProbe
  opencode: ExecutionNodeOpencodeProbe
  latency_ms: number | null
  last_checked_at: string | null
}

/** Workspace creation / scheduling selector item (`GET /workspaces/execution-nodes`). */
export interface WorkspaceExecutionNodeItem {
  node_id: string
  display_name: string
  description: string
  storage_strategy: ExecutionNodeStorageStrategy
  status: ExecutionNodeStatus
  health_status: ExecutionNodeHealthStatus
  workspace_agent_ok: boolean
  opencode_ok: boolean
  workspace_count: number
  pending_workspace_count: number
  max_workspaces: number
  active_sessions: number
  max_concurrent_sessions: number
  heat_score: number
  heat_level: ExecutionNodeHeatLevel
  disk_used_ratio: number | null
  selectable: boolean
  disabled_reason_code: string | null
}

export interface WorkspaceExecutionNodeListResponse {
  items: WorkspaceExecutionNodeItem[]
  total: number
  selectable_count: number
}
