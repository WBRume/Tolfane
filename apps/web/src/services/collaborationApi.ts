import api from '@/utils/api'
import type { VerificationProfile, ExpertReview, ReviewEntry, ParallelFile, ParallelPreview } from '@/types/collaboration'
import type { CollaborationInitialDelivery, CollaborationManifest, CollaborationReviewDiff, CollaborationReviewScope, CollaborationState, CollaborationHumanChangePage, CollaborationHumanChangeDetail } from '@/types/collaboration'

// Multi-repository manifests and raw objects can exceed a normal API request's
// transfer time. Lease and state requests retain the short default timeout.
const contentRequest = { timeout: 120_000 }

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

export function collaborationApi(workspaceId: string, taskId: string) {
  const path = `/workspaces/${encodeURIComponent(workspaceId)}/tasks/${encodeURIComponent(taskId)}/collaboration`
  return {
    setParent: (version: string, parent: string | null) => api.post(`${path}/review/stack`, { version, parent }),
    document: async (target: DocumentTarget): Promise<DocumentReview | null> =>
      (await api.post(`${path}/review/document`, target, contentRequest)).data,
    downloadDocument: async (target: DocumentTarget, version: string): Promise<ArrayBuffer> =>
      (await api.post(`${path}/review/document`, { ...target, version }, { ...contentRequest, responseType: 'arraybuffer' })).data,
    leaveDocument: (target: DocumentTarget) => api.post(`${path}/review/document/leave`, target),
    // Both review scopes are computed on the server; only changed files travel.
    expertReviews: async (version?: string): Promise<ExpertReview[]> => {
      const data = (await api.get(`${path}/review/expert`, { params: { version } })).data
      return Array.isArray(data) ? data : []
    },
    reviewDiff: async (scope: CollaborationReviewScope = 'cumulative', signal?: AbortSignal): Promise<CollaborationReviewDiff> =>
      (await api.get(`${path}/review/diff`, { ...contentRequest, params: { scope }, signal })).data,
    parallelFiles: async (snapshot_id: string, signal: AbortSignal, revision?: string): Promise<
      { unchanged: true } | { items: ParallelFile[]; partial: boolean; revision?: string | null }
    > =>
      (await api.post(`${path}/review/parallel`, { snapshot_id, revision }, { signal })).data,
    parallelPreview: async (snapshot_id: string, selection: ParallelFile, signal: AbortSignal): Promise<ParallelPreview> =>
      (await api.post(`${path}/review/parallel`, { snapshot_id, selection }, { signal })).data,
    state: async (): Promise<CollaborationState> => (await api.get(path)).data,
    humanChanges: async (page = 1): Promise<CollaborationHumanChangePage> => (await api.get(`${path}/human-changes`, { params: { page } })).data,
    humanChange: async (id: string): Promise<CollaborationHumanChangeDetail> => (await api.get(`${path}/human-changes/${encodeURIComponent(id)}`)).data,
    post: async <T = CollaborationState>(action: string, payload: Record<string, unknown>): Promise<T> =>
      (await api.post(`${path}/${action}`, payload, ['latest-snapshot', 'handoff'].includes(action) ? contentRequest : undefined)).data,
    snapshot: async (id: string, base?: string): Promise<CollaborationManifest> => (await api.get(`${path}/snapshots/${encodeURIComponent(id)}`, { ...contentRequest, params: base ? { base_snapshot_id: base } : {} })).data,
    enable: async (payload: Record<string, unknown>): Promise<CollaborationState & { initial_delivery?: CollaborationInitialDelivery }> =>
      (await api.post(`${path}/enable`, payload, contentRequest)).data,
    initialDelivery: async (id: string): Promise<CollaborationInitialDelivery> =>
      (await api.get(`${path}/initial-delivery/${encodeURIComponent(id)}`, contentRequest)).data,
    object: async (hash: string, signal?: AbortSignal): Promise<ArrayBuffer> => (await api.get(`${path}/objects/${hash}`, { ...contentRequest, signal, responseType: 'arraybuffer' })).data,
    exportFiles: async (files: { path: string; sha256: string }[]): Promise<Blob> =>
      (await api.post(`${path}/review/export`, { files }, { ...contentRequest, responseType: 'blob' })).data,
    upload: async (hash: string, data: Uint8Array, identity: { client_id: string; instance_id: string; lease_epoch: number }): Promise<void> => { await api.put(`${path}/objects/${hash}`, data, { ...contentRequest, params: identity, headers: { 'Content-Type': 'application/octet-stream' } }) },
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
