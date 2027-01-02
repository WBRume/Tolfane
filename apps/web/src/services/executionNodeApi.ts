import api from '@/utils/api'
import type {
  ExecutionNodeConnectionTestPayload,
  ExecutionNodeConnectionTestResult,
  ExecutionNodeCreatePayload,
  ExecutionNodeDeleteResponse,
  ExecutionNodeItem,
  ExecutionNodeListResponse,
  ExecutionNodeStatusUpdatePayload,
  ExecutionNodeUpdatePayload,
  WorkspaceExecutionNodeListResponse,
} from '@/types/executionNode'

const BASE = '/admin/execution-nodes'

export const listExecutionNodes = async (
  refreshHealth = false,
  signal?: AbortSignal,
): Promise<ExecutionNodeListResponse> => {
  const res = await api.get<ExecutionNodeListResponse>(BASE, {
    params: { refresh_health: refreshHealth },
    ...(signal ? { signal } : {}),
  })
  return res.data
}

export const createExecutionNode = async (payload: ExecutionNodeCreatePayload): Promise<ExecutionNodeItem> => {
  const res = await api.post<ExecutionNodeItem>(BASE, payload)
  return res.data
}

export const updateExecutionNode = async (
  nodeId: string,
  payload: ExecutionNodeUpdatePayload,
): Promise<ExecutionNodeItem> => {
  const res = await api.put<ExecutionNodeItem>(`${BASE}/${encodeURIComponent(nodeId)}`, payload)
  return res.data
}

export const updateExecutionNodeStatus = async (
  nodeId: string,
  payload: ExecutionNodeStatusUpdatePayload,
): Promise<ExecutionNodeItem> => {
  const res = await api.patch<ExecutionNodeItem>(`${BASE}/${encodeURIComponent(nodeId)}/status`, payload)
  return res.data
}

export const deleteExecutionNode = async (nodeId: string): Promise<ExecutionNodeDeleteResponse> => {
  const res = await api.delete<ExecutionNodeDeleteResponse>(`${BASE}/${encodeURIComponent(nodeId)}`)
  return res.data
}

export const testExecutionNodeConnection = async (
  payload: ExecutionNodeConnectionTestPayload,
): Promise<ExecutionNodeConnectionTestResult> => {
  const res = await api.post<ExecutionNodeConnectionTestResult>(`${BASE}/test-connection`, payload)
  return res.data
}

/** Execution nodes selectable by ordinary users when creating a workspace (reused by workspace wizard). */
export const getWorkspaceExecutionNodes = async (
  backend?: string,
  signal?: AbortSignal,
): Promise<WorkspaceExecutionNodeListResponse> => {
  const params = backend && backend.trim() ? { backend: backend.trim() } : undefined
  const config = params || signal ? { ...(params ? { params } : {}), ...(signal ? { signal } : {}) } : undefined
  const res = await api.get<WorkspaceExecutionNodeListResponse>('/workspaces/execution-nodes', config)
  return res.data
}
