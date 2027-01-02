export interface WorkspaceRepositorySummary {
  id?: string
  repository_id?: string
  repo_name?: string
  repo_url?: string
  branch_name?: string
  state?: string
}

export interface WorkspaceProjectSummary {
  id?: string
  name?: string
  code?: string
}

export interface WorkspaceProductSummary {
  id?: string
  name?: string
  code?: string
  version_no?: string
}

export interface WorkspaceOwnerSummary {
  id?: string
  display_name?: string
  email?: string
  avatar_svg?: string
  avatar_url?: string
}

/** Workspace response item (`GET /workspaces`, `GET /workspaces/:id`). */
export interface Workspace {
  id: string
  name: string
  description?: string | null
  avatar_url?: string | null
  avatar_svg?: string | null
  can_edit_avatar?: boolean
  project_path?: string | null
  git_repo_url?: string | null
  project_id?: string | null
  owner_id?: string | null
  agent_backend?: string | null
  custom_project_name?: string
  custom_product_name?: string
  execution_node_id?: string | null
  execution_node_name?: string | null
  created_at?: string
  my_role?: string | null
  my_is_expert?: boolean | null
  can_delete_workspace?: boolean | null
  project?: WorkspaceProjectSummary | null
  products?: WorkspaceProductSummary[]
  owner?: WorkspaceOwnerSummary | null
  repositories?: WorkspaceRepositorySummary[]
}
