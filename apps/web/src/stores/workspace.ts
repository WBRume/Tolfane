import { ref } from 'vue'
import { defineStore } from 'pinia'
import api from '@/utils/api'
import type { SavedAvatar } from '@/utils/avatar'
import type { Workspace } from '@/types/workspace'

export const useWorkspaceStore = defineStore('workspace', () => {
  const currentWorkspace = ref<Workspace | null>(null)
  const workspaces = ref<Workspace[]>([])
  let currentRequest = 0
  
  async function fetchWorkspaces(selectDefault = true) {
    const res = await api.get<Workspace[]>('/workspaces')
    workspaces.value = res.data
    
    // 如果没有选中，默认选第一个
    if (selectDefault && !currentWorkspace.value && res.data.length > 0) {
      setCurrent(res.data[0]!)
    }
    return res.data
  }
  
  function setCurrent(ws: Workspace) {
    currentRequest++
    currentWorkspace.value = ws
    localStorage.setItem('workspace.currentId', ws.id)
  }

  function setWorkspaceAvatar(id: string, avatar: SavedAvatar) {
    const listed = workspaces.value.find(workspace => workspace.id === id)
    if (listed) Object.assign(listed, avatar)
    if (currentWorkspace.value?.id === id) Object.assign(currentWorkspace.value, avatar)
  }
  
  async function restoreCurrent(wsId = localStorage.getItem('workspace.currentId')) {
    if (wsId) {
      const request = ++currentRequest
      try {
        const res = await api.get<Workspace>(`/workspaces/${encodeURIComponent(wsId)}`)
        if (request === currentRequest) setCurrent(res.data)
      } catch (e) {
        if (request !== currentRequest) return
        currentWorkspace.value = null
        if (localStorage.getItem('workspace.currentId') === wsId) localStorage.removeItem('workspace.currentId')
      }
    }
  }

  return { currentWorkspace, workspaces, fetchWorkspaces, setCurrent, setWorkspaceAvatar, restoreCurrent }
})
