export interface VolumeCapacity {
  total_bytes: number
  used_bytes: number
  free_bytes: number
  used_percent: number
  gc_min_free_bytes: number
  inodes_total: number | null
  inodes_used: number | null
  inodes_free: number | null
  status: 'healthy' | 'warning' | 'critical'
}

export interface UsageStatus {
  status: 'ready' | 'scanning' | 'partial' | 'stale' | 'unavailable'
  scanned_at: number | null
  retry_after_seconds: number
  last_attempt_complete: boolean | null
  basis: 'allocated' | 'apparent'
}

export interface DirectoryUsage {
  bytes?: number
  file_count?: number
  item_count: number
  complete?: boolean
  shared_reflink?: boolean
}

export interface StorageTask {
  task_id: string
  task_name?: string
  task_status?: string
  workspace_id?: string
  workspace_name?: string
  updated_at?: string | null
  cold_phase?: string | null
  last_active_at?: number | null
}

export interface RetryTask extends StorageTask {
  retry_count: number
  next_retry_at: number
}

export interface LargeTask extends StorageTask {
  bytes: number
  assets: number
  snapshots_undo: number
  snapshots_updates: number
  snapshots_collaboration: number
}

export interface SharedRepository {
  repo_key: string
  repo_url?: string
  current_dir: string | null
  retired_dir: string | null
  bytes: number | null
  template_count: number
  template_limit: number
  active_task_refs: number
  cold_task_refs: number
  last_heavy_at: number | null
  next_at: number | null
  retry_heavy_at: number | null
  deferred_reason: string | null
}

export interface ExecutionStorage {
  status: 'online'
  node_id: string
  data_root: string
  strategy: 'worktree' | 'xfs_reflink'
  capacity: VolumeCapacity
  usage: UsageStatus
  tasks: Record<'total' | 'hot' | 'cold' | 'provisioning' | 'cooling_or_waking' | 'retry_failed_count', number>
  hibernate_retries: RetryTask[]
  hot_tasks: StorageTask[]
  top_tasks: LargeTask[]
  repositories: SharedRepository[]
  gc: {
    enabled: boolean
    last_references_at: number | null
    last_cleanup_at: number | null
    deferred_reason: string | null
  }
  namespaces: Record<string, DirectoryUsage | undefined>
  previews: { active: number; expired: number; protected: number; bytes: number | null }
  trash: { items: number; expired: number; bytes: number | null }
}

export interface LocalStorageMetrics {
  volumes: { id: string; path: string; capacity: VolumeCapacity }[]
  directories: { key: string; path: string; volume_id: string | null; usage: DirectoryUsage | null }[]
  usage: UsageStatus
}

export type StorageNodeHealthStatus = 'healthy' | 'degraded' | 'unhealthy' | 'unknown'
export type StorageNodeHeatLevel = 'low' | 'medium' | 'high' | 'critical'
export type StorageNodeStatus = 'enabled' | 'draining' | 'disabled'

/** Per-node load / heat summary returned in `GET /admin/storage/overview` (`nodes`). */
export interface StorageNodeSummary {
  node_id: string
  display_name: string
  storage_strategy: 'worktree' | 'xfs_reflink'
  status: StorageNodeStatus
  health_status: StorageNodeHealthStatus
  online: boolean
  workspace_count: number
  pending_workspace_count: number
  max_workspaces: number
  active_sessions: number
  max_concurrent_sessions: number
  hot_task_count: number
  disk_used_ratio: number | null
  disk_total_bytes: number | null
  disk_used_bytes: number | null
  disk_free_bytes: number | null
  heat_score: number
  heat_level: StorageNodeHeatLevel
  error_code?: string | null
}

export interface StorageOverview {
  host_mode: 'agent'
  storage_strategy: 'worktree' | 'xfs_reflink'
  automatic_hibernation: boolean
  selected_node_id?: string | null
  nodes?: StorageNodeSummary[]
  local: LocalStorageMetrics
  node: ExecutionStorage | { status: 'disabled' | 'unreachable'; error_code?: string; node_id?: string }
  database: { total: number; server: number; local: number; running: number }
}

export type StorageAction = { kind: 'collect' } | { kind: 'purge' } | { kind: 'hibernate'; task: StorageTask }
