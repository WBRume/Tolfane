import api from '@/utils/api'
import type { VerificationProfile, ExpertReview, ReviewEntry, ParallelFile, ParallelPreview } from '@/types/collaboration'
import type { CollaborationInitialDelivery, CollaborationManifest, CollaborationReviewDiff, CollaborationReviewScope, CollaborationState, CollaborationHumanChangePage, CollaborationHumanChangeDetail } from '@/types/collaboration'
import type { PageResponse } from '@contracts/version-tree'
import { assembleSnapshotPages, type CollaborationSnapshotTree as SnapshotTree } from './collaborationSnapshotPages'

export type { CollaborationSnapshotRepository, CollaborationSnapshotTree } from './collaborationSnapshotPages'

// Multi-repository manifests and raw objects can exceed a normal API request's
// transfer time. Lease and state requests retain the short default timeout.
const contentRequest = { timeout: 120_000 }

export type CollaborationTrace = {
  trace_id: string
  operation_id: string
  parent_op_id: string | null
}

export const COLLABORATION_TRACE_HEADERS = {
  traceId: 'X-Tolfane-Trace-Id',
  operationId: 'X-Tolfane-Op-Id',
  parentOpId: 'X-Tolfane-Parent-Op-Id',
} as const

function traceToken(value: string, limit = 96) {
  return value.replace(/[^A-Za-z0-9._:-]/g, '-').slice(0, limit) || 'operation'
}

function newTraceNonce() {
  return typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? crypto.randomUUID()
    : `${Date.now()}-${Math.random().toString(36).slice(2, 12)}`
}

export function createTrace(action: string): CollaborationTrace {
  const nonce = newTraceNonce()
  const name = traceToken(String(action || 'operation'), 24)
  return {
    trace_id: traceToken(`web:${name}:${nonce}`),
    operation_id: traceToken(`op:${nonce}`),
    parent_op_id: null,
  }
}

export function traceHeaders(trace?: CollaborationTrace | null): Record<string, string> {
  if (!trace) return {}
  const headers: Record<string, string> = {}
  if (trace.trace_id) headers[COLLABORATION_TRACE_HEADERS.traceId] = trace.trace_id
  if (trace.operation_id) headers[COLLABORATION_TRACE_HEADERS.operationId] = trace.operation_id
  if (trace.parent_op_id) headers[COLLABORATION_TRACE_HEADERS.parentOpId] = trace.parent_op_id
  return headers
}

export type DocumentReview = {
  version: string
  authors: string[]
  text: string
  status: 'writing' | 'solo' | 'unfinished' | 'unknown' | 'conflict' | 'clear'
  issues: { reason: string; passages: { title: string; line: number; quote: string }[] }[]
}

type DocumentTarget = { repository: string; path: string }

export async function listExpertReviews(workspaceId: string, signal?: AbortSignal): Promise<ReviewEntry[]> {
  const data = (await api.get(`/workspaces/${encodeURIComponent(workspaceId)}/reviews`, signal ? { signal } : undefined)).data
  return Array.isArray(data) ? data : []
}

export async function repositoryVerification(workspace: string, repository: string, profile?: VerificationProfile | null):
  Promise<{ editable: boolean; profile: VerificationProfile | null }> {
  const path = `/workspaces/${encodeURIComponent(workspace)}/reviews/verification/${encodeURIComponent(repository)}`
  return (await (profile === undefined ? api.get(path) : api.put(path, profile ?? { reset: true }))).data
}

export function collaborationApi(workspaceId: string, taskId: string, trace?: CollaborationTrace | null) {
  const path = `/workspaces/${encodeURIComponent(workspaceId)}/tasks/${encodeURIComponent(taskId)}/collaboration`
  const traceHeaderMap = traceHeaders(trace)
  const hasTrace = Object.keys(traceHeaderMap).length > 0
  const traced = (config?: Record<string, any>) => {
    if (!hasTrace) return config
    return { ...(config || {}), headers: { ...(config?.headers || {}), ...traceHeaderMap } }
  }
  const snapshotTree = async (id: string): Promise<SnapshotTree> =>
    (await api.get(`${path}/snapshots/${encodeURIComponent(id)}/tree`, traced(contentRequest))).data
  const snapshotPage = async (id: string, params: { task_repository_id: string; page_index: number; cursor?: string }): Promise<PageResponse> =>
    (await api.get(`${path}/snapshots/${encodeURIComponent(id)}/pages`, traced({ ...contentRequest, params }))).data
  const snapshot = async (id: string, base?: string): Promise<CollaborationManifest> => {
    if (base) {
      return (await api.get(`${path}/snapshots/${encodeURIComponent(id)}`, traced({ ...contentRequest, params: { base_snapshot_id: base } }))).data
    }
    const tree = await snapshotTree(id)
    return assembleSnapshotPages(id, taskId, tree, (repositoryId, pageIndex, cursor) =>
      snapshotPage(id, cursor === undefined
        ? { task_repository_id: repositoryId, page_index: pageIndex }
        : { task_repository_id: repositoryId, page_index: pageIndex, cursor }))
  }
  return {
    setParent: (version: string, parent: string | null) => api.post(`${path}/review/stack`, { version, parent }, traced()),
    document: async (target: DocumentTarget): Promise<DocumentReview | null> =>
      (await api.post(`${path}/review/document`, target, traced(contentRequest))).data,
    downloadDocument: async (target: DocumentTarget, version: string): Promise<ArrayBuffer> =>
      (await api.post(`${path}/review/document`, { ...target, version }, traced({ ...contentRequest, responseType: 'arraybuffer' }))).data,
    leaveDocument: (target: DocumentTarget) => api.post(`${path}/review/document/leave`, target, traced()),
    // Both review scopes are computed on the server; only changed files travel.
    expertReviews: async (version?: string): Promise<ExpertReview[]> => {
      const data = (await api.get(`${path}/review/expert`, traced({ params: { version } }))).data
      return Array.isArray(data) ? data : []
    },
    reviewDiff: async (scope: CollaborationReviewScope = 'cumulative', signal?: AbortSignal): Promise<CollaborationReviewDiff> =>
      (await api.get(`${path}/review/diff`, traced({ ...contentRequest, params: { scope }, signal }))).data,
    parallelFiles: async (snapshot_id: string, signal: AbortSignal, revision?: string): Promise<
      { unchanged: true } | { items: ParallelFile[]; partial: boolean; revision?: string | null }
    > =>
      (await api.post(`${path}/review/parallel`, { snapshot_id, revision }, traced({ signal }))).data,
    parallelPreview: async (snapshot_id: string, selection: ParallelFile, signal: AbortSignal): Promise<ParallelPreview> =>
      (await api.post(`${path}/review/parallel`, { snapshot_id, selection }, traced({ signal }))).data,
    state: async (): Promise<CollaborationState> => (await api.get(path, traced())).data,
    humanChanges: async (page = 1): Promise<CollaborationHumanChangePage> => (await api.get(`${path}/human-changes`, traced({ params: { page } }))).data,
    humanChange: async (id: string): Promise<CollaborationHumanChangeDetail> => (await api.get(`${path}/human-changes/${encodeURIComponent(id)}`, traced())).data,
    post: async <T = CollaborationState>(action: string, payload: Record<string, unknown>): Promise<T> =>
      (await api.post(`${path}/${action}`, payload, traced(['latest-snapshot', 'handoff'].includes(action) ? contentRequest : undefined))).data,
    snapshot,
    snapshotTree,
    snapshotPage,
    enable: async (payload: Record<string, unknown>): Promise<CollaborationState & { initial_delivery?: CollaborationInitialDelivery }> =>
      (await api.post(`${path}/enable`, payload, traced(contentRequest))).data,
    initialDelivery: async (id: string): Promise<CollaborationInitialDelivery> =>
      (await api.get(`${path}/initial-delivery/${encodeURIComponent(id)}`, traced(contentRequest))).data,
    object: async (hash: string, signal?: AbortSignal): Promise<ArrayBuffer> => (await api.get(`${path}/objects/${hash}`, traced({ ...contentRequest, signal, responseType: 'arraybuffer' }))).data,
    exportFiles: async (files: { path: string; sha256: string }[]): Promise<Blob> =>
      (await api.post(`${path}/review/export`, { files }, traced({ ...contentRequest, responseType: 'blob' }))).data,
    upload: async (hash: string, data: Uint8Array, identity: { client_id: string; instance_id: string; lease_epoch: number }): Promise<void> => { await api.put(`${path}/objects/${hash}`, data, traced({ ...contentRequest, params: identity, headers: { 'Content-Type': 'application/octet-stream' } })) },
  }
}

export function base64Bytes(content: string): Uint8Array<ArrayBuffer> {
  return Uint8Array.from(atob(content), (char) => char.charCodeAt(0))
}

export function decodeCollaborationText(data: Uint8Array, binaryMessage: string): string {
  if (data.length > 2 * 1024 * 1024 || data.includes(0)) throw new Error(binaryMessage)
  return new TextDecoder('utf-8', { fatal: true }).decode(data)
}
export function bytesBase64(data: ArrayBuffer): string {
  const bytes = new Uint8Array(data)
  let text = ''
  for (let offset = 0; offset < bytes.length; offset += 8192) text += String.fromCharCode(...bytes.subarray(offset, offset + 8192))
  return btoa(text)
}
