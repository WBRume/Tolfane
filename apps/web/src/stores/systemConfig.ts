import { defineStore } from 'pinia'
import { shallowRef } from 'vue'
import api from '@/utils/api'

export type WorkspaceCreatePolicy = 'admin_only' | 'authorized_users'

interface SystemConfigs {
  project_product_management_enabled: boolean
  workspace_root_dir?: string
  managed_workspace_base?: string
  workspace_root_configured: boolean
  workspace_create_policy: WorkspaceCreatePolicy
  workspace_allow_duplicate_name: boolean
  execution_node_count?: number
}

export const useSystemConfigStore = defineStore('systemConfig', () => {
  const projectProductManagementEnabled = shallowRef(false)
  const workspaceRootDir = shallowRef('')
  const managedWorkspaceBase = shallowRef('')
  const workspaceRootConfigured = shallowRef(false)
  const workspaceCreatePolicy = shallowRef<WorkspaceCreatePolicy>('admin_only')
  const workspaceAllowDuplicateName = shallowRef(false)
  const executionNodeCount = shallowRef(0)
  const loaded = shallowRef(false)
  let pending: Promise<void> | null = null

  function apply(data: Partial<SystemConfigs>) {
    projectProductManagementEnabled.value = data.project_product_management_enabled === true
    workspaceRootDir.value = data.workspace_root_dir ?? ''
    managedWorkspaceBase.value = data.managed_workspace_base ?? ''
    workspaceRootConfigured.value = data.workspace_root_configured === true
    workspaceCreatePolicy.value = data.workspace_create_policy === 'authorized_users' ? 'authorized_users' : 'admin_only'
    workspaceAllowDuplicateName.value = data.workspace_allow_duplicate_name === true
    executionNodeCount.value = typeof data.execution_node_count === 'number' ? data.execution_node_count : 0
    loaded.value = true
  }

  const load = async (force = false): Promise<void> => {
    if (loaded.value && !force) return
    if (pending) return pending
    pending = (async () => {
      try {
        const { data } = await api.get<SystemConfigs>('/system-configs')
        apply(data)
      } catch {
        // 拉取失败时保持默认，不阻塞主流程
      } finally {
        pending = null
      }
    })()
    return pending
  }

  const updateProjectProductManagementEnabled = async (value: boolean): Promise<void> => {
    await update('project_product_management_enabled', value)
  }

  const updateWorkspaceRootDir = async (value: string): Promise<void> => {
    await update('workspace_root_dir', value)
  }

  async function update(key: keyof SystemConfigs, value: string | boolean) {
    const { data } = await api.put<SystemConfigs>(`/system-configs/${key}`, { value })
    apply(data)
  }

  return {
    projectProductManagementEnabled,
    workspaceRootDir,
    managedWorkspaceBase,
    workspaceRootConfigured,
    workspaceCreatePolicy,
    workspaceAllowDuplicateName,
    executionNodeCount,
    loaded,
    load,
    updateProjectProductManagementEnabled,
    updateWorkspaceRootDir,
    updateWorkspaceCreatePolicy: (value: WorkspaceCreatePolicy) => update('workspace_create_policy', value),
    updateWorkspaceAllowDuplicateName: (value: boolean) => update('workspace_allow_duplicate_name', value),
  }
})
