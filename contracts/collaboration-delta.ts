import { computeTreeRoot, MAX_PAGE_ENTRIES, validateCanonicalPath } from './version-tree'
import type { PageRange, PageSummary } from './version-tree'

export * from './version-tree'

/** Delta manifests retain the full repository identity, but carry only changed paths. */
type File = { path: string; sha256: string; content_sha256: string; size: number; mode: string }
type TreeFields = { tree_root?: string; page_summaries?: PageSummary[] }
type Repository = { task_repository_id: string; files: File[]; deleted?: string[] } & TreeFields
type Manifest = { task_id: string; snapshot_id: string; repository_set_digest: string; repositories: Repository[]; delta?: { base_snapshot_id: string; base_repository_set_digest?: string } } & TreeFields

export type TreeInventory = {
  tree_root?: string | null
  page_summaries?: PageSummary[] | null
}

const lowerHex64 = /^[0-9a-f]{64}$/
const isHash = (value: unknown): value is string => typeof value === 'string' && lowerHex64.test(value)

const equal = (a?: File, b?: File) => a?.content_sha256 === b?.content_sha256 && a?.mode === b?.mode

const scopeFields = ['repository_id', 'repo_url', 'repo_slug', 'rel_path', 'branch_name'] as const

function comparePaths(left: string, right: string): number {
  let leftIndex = 0
  let rightIndex = 0
  while (leftIndex < left.length && rightIndex < right.length) {
    const leftCode = left.codePointAt(leftIndex) as number
    const rightCode = right.codePointAt(rightIndex) as number
    if (leftCode !== rightCode) return leftCode < rightCode ? -1 : 1
    leftIndex += leftCode > 0xffff ? 2 : 1
    rightIndex += rightCode > 0xffff ? 2 : 1
  }
  return leftIndex < left.length ? 1 : rightIndex < right.length ? -1 : 0
}

export function samePageSummaries(left?: readonly PageSummary[] | null, right?: readonly PageSummary[] | null): boolean {
  if (!left || !right || left.length !== right.length) return false
  return left.every((summary, index) => {
    const other = right[index]
    return Boolean(other)
      && summary.first_path === other.first_path
      && summary.last_path === other.last_path
      && summary.count === other.count
      && summary.total_bytes === other.total_bytes
      && summary.page_hash === other.page_hash
  })
}

/**
 * Whether two repositories/manifests describe the same version tree.
 * Both sides must carry a matching `tree_root` and `page_summaries`.
 */
export function sameVersionTree(left?: TreeInventory | null, right?: TreeInventory | null): boolean {
  if (!left || !right || !isHash(left.tree_root) || left.tree_root !== right.tree_root) return false
  if (!Array.isArray(left.page_summaries) || !Array.isArray(right.page_summaries)) return false
  return samePageSummaries(left.page_summaries, right.page_summaries)
}

function trustedTree(meta?: TreeInventory | null): PageSummary[] | null {
  if (!meta || !isHash(meta.tree_root) || !Array.isArray(meta.page_summaries)) return null
  const summaries = meta.page_summaries
  let previousLast: string | undefined
  let totalEntries = 0
  let totalBytes = 0
  const hashes = new Set<string>()
  for (const summary of summaries) {
    if (!summary || typeof summary !== 'object') return null
    if (!Number.isInteger(summary.count) || summary.count <= 0 || summary.count > MAX_PAGE_ENTRIES) return null
    if (!Number.isSafeInteger(summary.total_bytes) || summary.total_bytes < 0) return null
    if (!isHash(summary.page_hash) || hashes.has(summary.page_hash)) return null
    hashes.add(summary.page_hash)
    try {
      validateCanonicalPath(summary.first_path)
      validateCanonicalPath(summary.last_path)
    } catch {
      return null
    }
    if (summary.count === 1) {
      if (summary.first_path !== summary.last_path) return null
    } else if (comparePaths(summary.first_path, summary.last_path) >= 0) return null
    if (previousLast !== undefined && comparePaths(previousLast, summary.first_path) >= 0) return null
    previousLast = summary.last_path
    totalEntries += summary.count
    totalBytes += summary.total_bytes
    if (!Number.isSafeInteger(totalEntries) || !Number.isSafeInteger(totalBytes)) return null
  }
  try {
    if (computeTreeRoot(summaries) !== meta.tree_root) return null
  } catch {
    return null
  }
  return summaries
}

/**
 * Path intervals covering changed version-tree pages. Returns `[]` when both
 * sides are a trusted tree with the same root. Returns `null` when tree metadata
 * is missing or untrusted; callers must reject it instead of falling back to a
 * full file scan.
 */
export function affectedTreeRanges(base?: TreeInventory | null, next?: TreeInventory | null): PageRange[] | null {
  const oldPages = trustedTree(base)
  const newPages = trustedTree(next)
  if (!oldPages || !newPages) return null
  if (base!.tree_root === next!.tree_root) return []
  const newByHash = new Map<string, number>()
  newPages.forEach((page, index) => newByHash.set(page.page_hash, index))
  const oldMatched = new Array<boolean>(oldPages.length).fill(false)
  const newMatched = new Array<boolean>(newPages.length).fill(false)
  let minNewIndex = 0
  for (let oldIndex = 0; oldIndex < oldPages.length; oldIndex += 1) {
    const oldSummary = oldPages[oldIndex]
    const newIndex = newByHash.get(oldSummary.page_hash)
    if (newIndex === undefined) continue
    const newSummary = newPages[newIndex]
    if (newIndex >= minNewIndex
      && oldSummary.first_path === newSummary.first_path
      && oldSummary.last_path === newSummary.last_path
      && oldSummary.count === newSummary.count
      && oldSummary.total_bytes === newSummary.total_bytes
      && oldSummary.page_hash === newSummary.page_hash) {
      oldMatched[oldIndex] = true
      newMatched[newIndex] = true
      minNewIndex = newIndex + 1
    }
  }
  const ranges: PageRange[] = []
  oldPages.forEach((summary, index) => {
    if (!oldMatched[index]) ranges.push({ first_path: summary.first_path, last_path: summary.last_path })
  })
  newPages.forEach((summary, index) => {
    if (!newMatched[index]) ranges.push({ first_path: summary.first_path, last_path: summary.last_path })
  })
  ranges.sort((left, right) => comparePaths(left.first_path, right.first_path) || comparePaths(left.last_path, right.last_path))
  const merged: PageRange[] = []
  for (const range of ranges) {
    const last = merged[merged.length - 1]
    if (last && comparePaths(range.first_path, last.last_path) <= 0) {
      if (comparePaths(range.last_path, last.last_path) > 0) last.last_path = range.last_path
    } else merged.push({ ...range })
  }
  return merged
}

function pathInRanges(ranges: PageRange[], path: string): boolean {
  let low = 0
  let high = ranges.length - 1
  while (low <= high) {
    const middle = (low + high) >>> 1
    const range = ranges[middle]
    if (comparePaths(path, range.first_path) < 0) high = middle - 1
    else if (comparePaths(path, range.last_path) > 0) low = middle + 1
    else return true
  }
  return false
}

export function sameBindings(base: Repository[], next: Repository[]) {
  const ids = new Set(next.map(r => r.task_repository_id))
  return base.length === next.length && ids.size === base.length && base.every(old => {
    const row = next.find(item => item.task_repository_id === old.task_repository_id)
    return row && scopeFields.every(k => (old as any)[k] === (row as any)[k])
  })
}

export function deliveryDelta<T extends Manifest>(base: T, target: T): T {
  if (base.repository_set_digest === target.repository_set_digest) return manifestDelta(base, target)
  if (!base.snapshot_id || !base.repository_set_digest || base.task_id !== target.task_id
    || !sameBindings(base.repositories, target.repositories)) return target
  return patch(base, target, true)
}

export function manifestDelta<T extends Manifest>(base: T, target: T): T {
  if (base.task_id !== target.task_id || base.repository_set_digest !== target.repository_set_digest) return target
  return patch(base, target, false)
}

function pageDelta(previous: Repository, repo: Repository, ranges: PageRange[], advance: boolean): Repository {
  const before = new Map<string, File>()
  for (const file of previous.files) {
    if (pathInRanges(ranges, file.path)) before.set(file.path, file)
  }
  const now = new Set<string>()
  const files = repo.files.filter(file => {
    if (!pathInRanges(ranges, file.path)) return false
    now.add(file.path)
    const old = before.get(file.path)
    return !equal(file, old) || (advance && (file.sha256 !== old?.sha256 || file.size !== old?.size))
  })
  const deleted = [...before.keys()].filter(name => !now.has(name))
  return { ...repo, files, deleted }
}

function patch<T extends Manifest>(base: T, target: T, advance: boolean): T {
  const delta = { base_snapshot_id: base.snapshot_id, ...(advance ? { base_repository_set_digest: base.repository_set_digest } : {}) }
  return { ...target, delta, repositories: target.repositories.map(repo => {
    const previous = base.repositories.find(item => item.task_repository_id === repo.task_repository_id)
    if (previous?.files === repo.files) return { ...repo, files: [], deleted: [] }
    if (previous) {
      const treeMetadata = Boolean(previous.tree_root || previous.page_summaries || repo.tree_root || repo.page_summaries)
      if (treeMetadata) {
        const previousTree = trustedTree(previous)
        const nextTree = trustedTree(repo)
        if (!previousTree || !nextTree) throw new Error('INVALID_TREE_METADATA')
        if (sameVersionTree(previous, repo)) return { ...repo, files: [], deleted: [] }
        const ranges = affectedTreeRanges(previous, repo)
        if (ranges === null) throw new Error('INVALID_TREE_METADATA')
        if (ranges.length === 0) return { ...repo, files: [], deleted: [] }
        return pageDelta(previous, repo, ranges, advance)
      }
    }
    const before = new Map(previous?.files.map(file => [file.path, file]))
    const now = new Set(repo.files.map(file => file.path))
    return { ...repo, files: repo.files.filter(file => {
      const old = before.get(file.path)
      return !equal(file, old) || (advance && (file.sha256 !== old?.sha256 || file.size !== old?.size))
    }), deleted: [...before.keys()].filter(name => !now.has(name)) }
  }) }
}

export function expandManifest<T extends Manifest>(base: T | null | undefined, incoming: T): T {
  if (!incoming.delta) return incoming
  const advance = Boolean(incoming.delta.base_repository_set_digest)
  if (!base || base.snapshot_id !== incoming.delta.base_snapshot_id || base.task_id !== incoming.task_id
    || base.repository_set_digest !== (incoming.delta.base_repository_set_digest || incoming.repository_set_digest) || base.repositories.length !== incoming.repositories.length) throw new Error('COLLABORATION_DELTA_BASE_MISMATCH')
  const seen = new Set<string>()
  const repositories = incoming.repositories.map(repo => {
    const previous = base.repositories.find(item => item.task_repository_id === repo.task_repository_id)
    if (!previous || seen.has(repo.task_repository_id)) throw new Error('COLLABORATION_DELTA_REPOSITORY_MISMATCH')
    seen.add(repo.task_repository_id)
    const old = previous as unknown as Record<string, unknown>, next = repo as unknown as Record<string, unknown>
    for (const key of advance ? scopeFields : [...scopeFields, 'base_commit_sha']) {
      if (old[key] !== next[key]) throw new Error('COLLABORATION_DELTA_REPOSITORY_MISMATCH')
    }
    const { deleted = [], ...metadata } = repo
    if (!deleted.length && !repo.files.length) return { ...metadata, files: previous.files }
    // Only delta-sized maps are allocated; full previous inventories are reused
    // by reference and never copied into temporary maps or sets.
    const removed = new Set<string>()
    for (const name of deleted) {
      if (removed.has(name)) throw new Error('COLLABORATION_DELTA_PATH_MISMATCH')
      removed.add(name)
    }
    const updates = new Map<string, File>()
    for (const file of repo.files) {
      if (removed.has(file.path) || updates.has(file.path)) throw new Error('COLLABORATION_DELTA_PATH_MISMATCH')
      updates.set(file.path, file)
    }
    const pendingRemoved = new Set(removed)
    const result: File[] = []
    for (const file of previous.files) {
      if (pendingRemoved.delete(file.path)) continue
      const replacement = updates.get(file.path)
      if (replacement !== undefined) {
        result.push(replacement)
        updates.delete(file.path)
      } else result.push(file)
    }
    if (pendingRemoved.size > 0) throw new Error('COLLABORATION_DELTA_PATH_MISMATCH')
    for (const file of updates.values()) result.push(file)
    return { ...metadata, files: result }
  })
  const { delta: _delta, ...metadata } = incoming
  return { ...metadata, repositories } as T
}

const fields = ['baseline', 'manifest', 'target', 'received', 'preview'] as const
export function statusDelta(previous: Record<string, any> | undefined, current: Record<string, any>, token: string, baseToken?: string) {
  const bases: Record<string, string> = {}
  const result: Record<string, any> = { ...current, transport: { token, base_token: previous ? baseToken : undefined, bases } }
  if (previous) for (const field of fields) if (current[field]) {
    const base = previous[field] ? field : previous.baseline ? 'baseline' : undefined
    if (base) { result[field] = manifestDelta(previous[base], current[field]); bases[field] = base }
  }
  if (!previous && current.baseline) {
    // The first IPC reply needs one full baseline, not several copies of the
    // same large inventory. Other views can refer to this reply's baseline.
    const currentBaseline: string[] = []
    for (const field of fields) if (field !== 'baseline' && current[field]) {
      result[field] = manifestDelta(current.baseline, current[field]); currentBaseline.push(field)
    }
    result.transport.current_baseline = currentBaseline
  }
  return result
}
export function expandStatus<T extends Record<string, any>>(previous: T | null | undefined, incoming: T): T {
  if (incoming.transport?.base_token && incoming.transport.base_token !== previous?.transport?.token) throw new Error('COLLABORATION_STATUS_BASE_MISMATCH')
  const result = { ...incoming }
  for (const field of fields) if (incoming[field]) {
    const base = field !== 'baseline' && incoming.transport?.current_baseline?.includes(field)
      ? result.baseline : previous?.[incoming.transport?.bases?.[field] || field]
    ;(result as Record<string, any>)[field] = expandManifest(base, incoming[field])
  }
  return result
}
