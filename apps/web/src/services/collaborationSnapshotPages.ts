import {
  MAX_PAGE_ENTRIES,
  PageStreamAssembler,
  computeTreeRoot,
  validateCanonicalPath,
} from '@contracts/version-tree'
import type { FileLeaf, PageResponse, PageSummary } from '@contracts/version-tree'
import type { CollaborationFile, CollaborationManifest } from '@/types/collaboration'

export type CollaborationSnapshotRepository = {
  task_repository_id: string
  repository_id?: string
  repo_url: string
  repo_slug: string
  rel_path: string
  branch_name: string
  base_commit_sha: string
  tree_root: string
  total_entries: number
  total_bytes: number
  files_digest?: string
  page_summaries: PageSummary[]
  [key: string]: unknown
}

export type CollaborationSnapshotTree = {
  protocol_version: 2
  snapshot_id: string
  task_id: string
  workspace_revision: number
  session_generation: number
  session_revision: number
  repository_set_digest: string
  source: string
  repositories: CollaborationSnapshotRepository[]
  [key: string]: unknown
}

export type SnapshotPageFetcher = (
  repositoryId: string,
  pageIndex: number,
  cursor?: string,
) => Promise<PageResponse>

const HASH = /^[0-9a-f]{64}$/
const encoder = new TextEncoder()
const TREE_META_KEYS = new Set(['tree_root', 'total_entries', 'total_bytes', 'files_digest', 'page_summaries'])

function compareUtf8(left: string, right: string): number {
  const a = encoder.encode(left)
  const b = encoder.encode(right)
  const length = Math.min(a.length, b.length)
  for (let index = 0; index < length; index += 1) {
    if (a[index] !== b[index]) return a[index] < b[index] ? -1 : 1
  }
  return a.length === b.length ? 0 : a.length < b.length ? -1 : 1
}

function validateSummaries(meta: CollaborationSnapshotRepository): PageSummary[] {
  if (!meta || typeof meta !== 'object' || Array.isArray(meta)) throw new Error('INVALID_TREE_METADATA')
  if (typeof meta.task_repository_id !== 'string' || !meta.task_repository_id) {
    throw new Error('INVALID_TREE_METADATA')
  }
  if (typeof meta.tree_root !== 'string' || !HASH.test(meta.tree_root)) throw new Error('TREE_ROOT_MISMATCH')
  if (!Number.isSafeInteger(meta.total_entries) || meta.total_entries < 0
    || !Number.isSafeInteger(meta.total_bytes) || meta.total_bytes < 0) {
    throw new Error('TREE_SIZE_OVERFLOW')
  }
  if (meta.files_digest !== undefined && (typeof meta.files_digest !== 'string' || !HASH.test(meta.files_digest))) {
    throw new Error('INVALID_TREE_METADATA')
  }
  if (!Array.isArray(meta.page_summaries)) throw new Error('INVALID_TREE_METADATA')
  const summaries = meta.page_summaries
  const hashes = new Set<string>()
  let previousLast: string | undefined
  let totalEntries = 0
  let totalBytes = 0
  for (const summary of summaries) {
    if (!summary || typeof summary !== 'object') throw new Error('INVALID_TREE_METADATA')
    if (!Number.isInteger(summary.count) || summary.count <= 0) throw new Error('PAGE_EMPTY')
    if (summary.count > MAX_PAGE_ENTRIES) throw new Error('PAGE_TOO_MANY_ENTRIES')
    if (!Number.isSafeInteger(summary.total_bytes) || summary.total_bytes < 0) throw new Error('TREE_SIZE_OVERFLOW')
    if (typeof summary.page_hash !== 'string' || !HASH.test(summary.page_hash)) throw new Error('INVALID_PAGE_HASH')
    if (hashes.has(summary.page_hash)) throw new Error('DUPLICATE_PAGE_HASH')
    hashes.add(summary.page_hash)
    validateCanonicalPath(summary.first_path)
    validateCanonicalPath(summary.last_path)
    if (summary.count === 1) {
      if (summary.first_path !== summary.last_path) throw new Error('PAGE_SUMMARY_MISMATCH')
    } else if (compareUtf8(summary.first_path, summary.last_path) >= 0) {
      throw new Error('PAGE_SUMMARY_MISMATCH')
    }
    if (previousLast !== undefined && compareUtf8(previousLast, summary.first_path) >= 0) {
      throw new Error('PAGE_RANGE_OVERLAP')
    }
    previousLast = summary.last_path
    totalEntries += summary.count
    totalBytes += summary.total_bytes
    if (!Number.isSafeInteger(totalEntries) || !Number.isSafeInteger(totalBytes)) {
      throw new Error('TREE_SIZE_OVERFLOW')
    }
  }
  if (meta.total_entries !== totalEntries) throw new Error('TREE_TOTAL_ENTRIES_MISMATCH')
  if (meta.total_bytes !== totalBytes) throw new Error('TREE_TOTAL_BYTES_MISMATCH')
  if (computeTreeRoot(summaries) !== meta.tree_root) throw new Error('TREE_ROOT_MISMATCH')
  return summaries
}

function validatePage(
  page: PageResponse,
  snapshotId: string,
  treeRoot: string,
  summary: PageSummary,
  index: number,
  last: boolean,
  seenCursors: Set<string>,
): string | undefined {
  if (!page || typeof page !== 'object') throw new Error('INVALID_PAGE_RESPONSE')
  if (page.version !== snapshotId) throw new Error('COLLABORATION_SNAPSHOT_VERSION_MISMATCH')
  if (page.root !== treeRoot) throw new Error('TREE_ROOT_MISMATCH')
  if (page.page_index !== index) throw new Error('PAGE_OUT_OF_ORDER')
  if (page.page_hash !== summary.page_hash) throw new Error('PAGE_HASH_MISMATCH')
  if (!page.range || page.range.first_path !== summary.first_path || page.range.last_path !== summary.last_path) {
    throw new Error('PAGE_SUMMARY_MISMATCH')
  }
  if (page.is_last !== last) throw new Error(last ? 'PAGE_STREAM_INCOMPLETE' : 'PAGE_OUT_OF_ORDER')
  if (!Array.isArray(page.entries)) throw new Error('PAGE_EMPTY')
  if (last) {
    if (page.next_cursor !== null && page.next_cursor !== undefined) {
      throw new Error('COLLABORATION_SNAPSHOT_CURSOR_INVALID')
    }
    return undefined
  }
  if (typeof page.next_cursor !== 'string' || page.next_cursor.length === 0) {
    throw new Error('COLLABORATION_SNAPSHOT_CURSOR_MISSING')
  }
  if (seenCursors.has(page.next_cursor)) throw new Error('COLLABORATION_SNAPSHOT_CURSOR_REPLAY')
  seenCursors.add(page.next_cursor)
  return page.next_cursor
}

function publicRepository(meta: CollaborationSnapshotRepository, files: CollaborationFile[]): Record<string, unknown> {
  const repository: Record<string, unknown> = {}
  for (const [key, value] of Object.entries(meta)) {
    if (key === 'files' || key === 'deleted' || TREE_META_KEYS.has(key)) continue
    repository[key] = value
  }
  repository.files = files
  return repository
}

export async function assembleSnapshotPages(
  snapshotId: string,
  taskId: string,
  tree: CollaborationSnapshotTree,
  fetchPage: SnapshotPageFetcher,
): Promise<CollaborationManifest> {
  if (!tree || typeof tree !== 'object' || Array.isArray(tree)) throw new Error('INVALID_SNAPSHOT_HEADER')
  if (tree.protocol_version !== 2) throw new Error('COLLABORATION_SNAPSHOT_PROTOCOL_UNSUPPORTED')
  if (tree.snapshot_id !== snapshotId) throw new Error('COLLABORATION_SNAPSHOT_VERSION_MISMATCH')
  if (tree.task_id !== taskId) throw new Error('COLLABORATION_SNAPSHOT_TASK_MISMATCH')
  if (typeof tree.repository_set_digest !== 'string' || !tree.repository_set_digest) {
    throw new Error('INVALID_SNAPSHOT_HEADER')
  }
  if (!Array.isArray(tree.repositories) || tree.repositories.length === 0) throw new Error('INVALID_TREE_METADATA')

  const seenRepositories = new Set<string>()
  const pending: Array<{ meta: CollaborationSnapshotRepository; summaries: PageSummary[] }> = []
  for (const meta of tree.repositories) {
    const repositoryId = meta?.task_repository_id
    if (typeof repositoryId !== 'string' || !repositoryId || seenRepositories.has(repositoryId)) {
      throw new Error('COLLABORATION_SNAPSHOT_REPOSITORY_MISMATCH')
    }
    seenRepositories.add(repositoryId)
    pending.push({ meta, summaries: validateSummaries(meta) })
  }

  const repositories: Record<string, unknown>[] = []
  for (const { meta, summaries } of pending) {
    const repositoryId = meta.task_repository_id
    const assembler = new PageStreamAssembler(meta.tree_root)
    const seenCursors = new Set<string>()
    let cursor: string | undefined
    for (let index = 0; index < summaries.length; index += 1) {
      const summary = summaries[index]
      const last = index === summaries.length - 1
      const page = await fetchPage(repositoryId, index, cursor)
      cursor = validatePage(page, snapshotId, meta.tree_root, summary, index, last, seenCursors)
      const accepted = assembler.pushPage(index, { summary, entries: page.entries }, last)
      if (!accepted) throw new Error('PAGE_OUT_OF_ORDER')
    }
    const assembled = assembler.finalize()
    if (assembled.total_entries !== meta.total_entries) throw new Error('TREE_TOTAL_ENTRIES_MISMATCH')
    if (assembled.total_bytes !== meta.total_bytes) throw new Error('TREE_TOTAL_BYTES_MISMATCH')
    const files: CollaborationFile[] = []
    for (const page of assembled.pages) {
      for (const leaf of page.entries as FileLeaf[]) {
        files.push({
          path: leaf.path,
          sha256: leaf.raw_sha256,
          content_sha256: leaf.content_sha256,
          size: leaf.size,
          mode: leaf.mode,
        })
      }
    }
    repositories.push(publicRepository(meta, files))
  }

  const header: Record<string, unknown> = {}
  for (const [key, value] of Object.entries(tree)) {
    if (key === 'repositories' || key === 'delta') continue
    header[key] = value
  }
  return { ...header, repositories } as unknown as CollaborationManifest
}
