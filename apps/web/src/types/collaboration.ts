export type CollaborationFile = { path: string; sha256: string; content_sha256: string; size: number; mode: '100644' | '100755' | '120000' }
export type CollaborationHumanChange = {
  id: string; delta_id: string | null; actor_name: string | null; submission_id: string | null
  created_at: string; changed_files_count: number; repository_count: number
}
export type CollaborationHumanChangePage = { items: CollaborationHumanChange[]; total: number; page: number; page_size: number }
export type CollaborationHumanChangeDetail = {
  id: string; base_snapshot_id: string; input_snapshot_id: string; created_at: string
  files: Array<{ task_repository_id: string; repo_slug: string; branch_name: string; path: string; before: CollaborationFile | null; after: CollaborationFile | null }>
}
export type CollaborationRepository = {
  task_repository_id: string; repository_id: string; repo_url: string; repo_slug: string
  rel_path: string; branch_name: string; base_commit_sha: string; files: CollaborationFile[]; deleted?: string[]
}
export type CollaborationManifest = {
  protocol_version: 2; snapshot_id: string; task_id: string; workspace_revision: number
  session_generation: number; session_revision: number; repository_set_digest: string
  source: string; repositories: CollaborationRepository[]
  session_turn_id?: string; turn_index?: number; turn_title?: string; turn_created_at?: string
  delta?: { base_snapshot_id: string; base_repository_set_digest?: string }
}
export type CollaborationInitialDelivery = {
  checkout: { task_repository_id: string; base_commit_sha: string; files_digest: string }[]
  target: CollaborationManifest
}
export type CollaborationConflict = {
  task_repository_id: string; path: string; local_sha256?: string | null
  expected_sha256?: string | null; cloud_sha256?: string | null
  local?: CollaborationFile | null; base?: CollaborationFile | null; cloud?: CollaborationFile | null; reason?: string
}
export type CollaborationReviewScope = 'cumulative' | 'round'
export type ParallelFile = {
  task_repository_id: string; path: string; peer_id: string; peer_snapshot_id: string
  name: string; same_base: boolean
}
export type ParallelPreview = {
  status: 'combined' | 'conflict' | 'different_base' | 'structural' | 'unsupported'
  mine?: string | null; other?: string | null; combined?: string
}
/** Server-computed review containing only the changed files. */
export type CollaborationReviewDiff = {
  parallel_review?: boolean
  scope: CollaborationReviewScope
  baseline_snapshot_id: string | null; cloud_snapshot_id: string | null; protocol_version: number
  repositories: Array<{ task_repository_id: string; repo_slug: string; branch_name: string }>
  files: Array<{
    task_repository_id: string; repo_slug: string; path: string; change: 'A' | 'M' | 'D' | 'T'
    left: CollaborationFile | null; right: CollaborationFile | null
  }>
  running: boolean
}
export type ReviewPhase = 'OPEN' | 'QUEUED' | 'RUNNING' | 'BLOCKED' | 'DONE' | 'EXPIRED'
export type ReviewCategory = 'line' | 'sentence' | 'chapters' | 'mixed'
export type ReviewEntry = {
  anchor: string; version: string; question: string; path: string; line: number | null
  phase: ReviewPhase; tasks: Record<string, string>; mine: boolean; category?: ReviewCategory
}
export type ExpertReview = {
  shadow_pending?: boolean
  shadow?: ShadowReport
  references?: Array<{ source: string; summary: string }>
  editorial?: {
    kind: 'sentence' | 'chapters' | 'mixed'
    leaders: string[]
    reads: Record<string, string[]>
    writes: Record<string, string[]>
    passages: Array<{ title: string; quote: string; line: number }>
  }
  proof?: Array<{ path: string; quote: string }>
  anchor: string; question: string; phase: ReviewPhase; note?: string
  progress?: Record<string, { phase: string; reason?: string }>
  path: string; line: number | null; version: string; role: 'owner' | 'participant'
  selected: string | null; can_review: boolean; waiting: boolean; stale: boolean
  options: Array<{ task_id: string; name: string; preferred: boolean; isolated: boolean; source: string; requirement: string }>
}
export type DeliveryTrial = {
  order: string[]; status: 'clean' | 'conflict' | 'different'
  at?: string; files?: string[]
}
export type DeliveryPlan = {
  status: string; version: string; names: Record<string, string>; task: string
  repositories: Array<{
    repository: string; branch: string; base: string; target: string; tree?: string
    status: string; order: string[]; waiting: string[]; merged: string[]; files: string[]
    callers?: Record<string, string[]>
    weights: Record<string, number>; edges: [string, string, string][]; trials: DeliveryTrial[]
    limited: boolean
  }>
}
export type VerificationProfile = {
  enabled: boolean; compile: string; tests: string; timeout_seconds: number
}
export type ShadowReport = {
  version: string; repository?: string; status: 'pending' | 'skipped' | 'passed' | 'failed' | 'unavailable'
  summary: string; elapsed_ms: number; provider?: string; commands?: string[]; cases?: string[]; diagnosis?: string
}
export type StackBinding = {
  parent?: string; installed?: string; revision?: string; previous?: string; reason?: string
  names?: Record<string, string>
  candidates?: Array<{ task: string; recommended: boolean; receiving: boolean; source: 'provider' | 'method' | 'caller' }>
}
export type JointAssessment = {
  integration_verified?: boolean
  verification?: ShadowReport[]
  delivery?: DeliveryPlan | null
  expert?: { version: string; status: 'expert_pending' | 'expert_aligning' | 'expert_blocked' | 'expert_aligned' } | null
  status: string; version: string; snapshot_id: string
  accepted: boolean; allow: boolean; participants: number; paths: string[]; path_count?: number
  checks: Array<{ label: string; status: string; count: number }>
  path_a?: { stack?: StackBinding; mode: 'independent' | 'leader_follower' | 'stacked_base'; leader?: string; order: string[]; edges: Array<Record<string, unknown>>; version?: string }
}
export type CollaborationPerformance = {
  trace_id: string; stage: string; duration_ms: number; outcome: string; metadata: Record<string, unknown>; created_at?: string | null
}
export type CollaborationState = {
  joint?: JointAssessment | null
  delivery_key?: string
  capabilities?: { manifest_delta?: number; checkout_delivery?: number; large_manifest?: number }
  repository_configured?: boolean
  checkout_delivery_pending?: boolean
  input_mode?: 'LOCAL' | 'CLOUD'
  enabled: boolean; sync_phase: string; state_version: number; workspace_revision: number
  snapshot_id: string | null; input_snapshot_id: string | null; progress_snapshot_id: string | null
  lease_epoch: number; lease_expires_at?: string | null; driver_user_id?: string | null
  driver_profile?: { display_name: string; avatar_url: string | null; avatar_svg: string | null }
  driver_client_id?: string; driver_instance_id?: string; binding_id?: string | null
  client_id?: string | null; instance_id?: string | null; pending_submission_id?: string | null; input_submission_id?: string | null
  recovery_kind?: string | null; recovery_message?: string | null; driver_connected?: boolean
  recovery_operation_id?: string | null
  session_generation: number; session_revision: number; repository_set_digest: string
  repositories: CollaborationRepository[]; conflicts: CollaborationConflict[]
  pending_local_changes?: LocalCollaborationStatus['local_changes']
  preparation?: { submission_id: string; operation_id: string } | null
  progress_seq?: number; progress_epoch?: string; final_progress_seq?: number
  performance?: CollaborationPerformance[]
}
export type LocalCollaborationStatus = {
  deliveries?: Record<string, { target: string; tree: string; path: string; branch: string; snapshot: string; owner?: Record<string, CollaborationFile | null>; parent?: Record<string, CollaborationFile | null> }>
  released?: boolean; suspended?: boolean
  directory_mode?: 'MAPPED'
  transport?: { token: string; base_token?: string; bases?: Record<string, string> }
  task_id: string; binding_id?: string; task_root?: string
  repositories?: Array<CollaborationRepository & { local_worktree_path: string; mapped_repo_root: string; configured_git_url?: string; generation?: string; installed_head?: string; local_head?: string; task_branch?: string; staging?: 'committed' | 'unstaged' | 'partial' | 'exact' }>
  manifest?: CollaborationManifest; baseline?: CollaborationManifest; target?: CollaborationManifest
  received?: CollaborationManifest
  conflict_set_id?: string; conflicts?: CollaborationConflict[]
  preview_conflicts?: CollaborationConflict[]
  local_changes?: Array<{ task_repository_id: string; path: string; base: CollaborationFile | null; local: CollaborationFile | null }>
  state?: string; errors?: string[]
  initial_capture?: { started_at: number; elapsed_ms: number; commit_repositories: number; scans: Array<Record<string, unknown>> }
  workspace_root?: string; applied_snapshot_id?: string
}
export type CollaborationCapture = {
  manifest: CollaborationManifest; objects: Array<{ sha256: string; content: string }>; status: LocalCollaborationStatus; input_cut_seq?: number
}
export type CollaborationBackup = {
  operation_id: string; task_repository_id: string; path: string; sha256: string | null; state: string; backup_path: string | null
  created_at?: string
  context?: {
    task_id: string; snapshot_id: string; workspace_revision: number; session_generation: number; session_revision: number
    session_turn_id?: string; turn_index?: number; turn_title?: string; turn_created_at?: string; source: string; kind: 'receive' | 'restore'
    repo_slug: string; branch_name: string
  }
}
export type CollaborationMappingCheck = {
  task_repository_id: string; local_path: string; expected_head: string; local_head?: string; local_branch?: string
  clean?: boolean; changes: string[]; errors: string[]
}
