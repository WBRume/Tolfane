/// <reference types="node" />
import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it, vi } from 'vitest'
import { buildVersionTree, type FileLeaf, type VersionTree } from '@contracts/version-tree'
import api from '@/utils/api'
import { collaborationApi } from '../collaborationApi'

vi.mock('@/utils/api', () => ({ default: { get: vi.fn(), post: vi.fn(), put: vi.fn() } }))

type Golden = {
  cases: {
    basic_and_crlf: { leaves: FileLeaf[] }
    large_sharded_dir: { before: { leaves: FileLeaf[] } }
  }
}

function golden(): Golden {
  const candidates = [
    resolve(process.cwd(), 'contracts/golden/version-tree.json'),
    resolve(process.cwd(), '../../contracts/golden/version-tree.json'),
  ]
  const found = candidates.find(candidate => existsSync(candidate))
  if (!found) throw new Error('contracts/golden/version-tree.json is missing')
  return JSON.parse(readFileSync(found, 'utf8')) as Golden
}

const data = golden()
const basicTree = buildVersionTree(data.cases.basic_and_crlf.leaves)
const largeTree = buildVersionTree(data.cases.large_sharded_dir.before.leaves)
const emptyTree = buildVersionTree([])
const trees = new Map<string, VersionTree>([
  ['repo-large', largeTree],
  ['repo-basic', basicTree],
  ['repo-empty', emptyTree],
])

const endpoint = '/workspaces/ws/tasks/task-1/collaboration'

function repoMeta(id: string, tree: VersionTree, overrides: Record<string, unknown> = {}): any {
  return {
    task_repository_id: id,
    repository_id: `rid-${id}`,
    repo_url: `https://example.test/${id}.git`,
    repo_slug: id,
    rel_path: id,
    branch_name: 'main',
    base_commit_sha: 'b'.repeat(40),
    tree_root: tree.tree_root,
    total_entries: tree.total_entries,
    total_bytes: tree.total_bytes,
    files_digest: 'f'.repeat(64),
    page_summaries: tree.pages.map(page => ({ ...page.summary })),
    ...overrides,
  }
}

function treeResponse(
  repositories = [
    repoMeta('repo-large', largeTree),
    repoMeta('repo-basic', basicTree),
    repoMeta('repo-empty', emptyTree),
  ],
  overrides: Record<string, unknown> = {},
): any {
  return {
    protocol_version: 2,
    snapshot_id: 'snap-2',
    task_id: 'task-1',
    workspace_revision: 7,
    parent_snapshot_id: 'snap-1',
    session_generation: 3,
    session_revision: 9,
    repository_set_digest: 'set-digest',
    source: 'AGENT_OUTPUT',
    run_id: 'run-1',
    execution_epoch: 4,
    progress_seq: 12,
    session_turn_id: 'turn-1',
    turn_index: 5,
    turn_title: 'Round title',
    turn_created_at: '2026-12-31T00:00:00',
    repositories,
    ...overrides,
  }
}

type RequestCall = { url: string; config: Record<string, any> | undefined }
type BackendOptions = {
  failTree?: boolean
  failPage?: boolean
  page?: (page: any, meta: any, params: Record<string, any>) => any
}

function installBackend(payload = treeResponse(), options: BackendOptions = {}) {
  const calls: RequestCall[] = []
  vi.mocked(api.get).mockImplementation((async (url: string, config?: Record<string, any>) => {
    calls.push({ url, config })
    if (options.failTree && url.endsWith('/tree')) throw Object.assign(new Error('network down'), { code: 'ERR_NETWORK' })
    if (url === `${endpoint}/snapshots/snap-2/tree`) return { data: JSON.parse(JSON.stringify(payload)) }
    if (url === `${endpoint}/snapshots/snap-2/pages`) {
      if (options.failPage) throw Object.assign(new Error('network down'), { code: 'ERR_NETWORK' })
      const params = (config?.params || {}) as Record<string, any>
      const meta = payload.repositories.find((row: any) => row.task_repository_id === params.task_repository_id)
      const tree = trees.get(params.task_repository_id)
      if (!meta || !tree || Number(params.page_index) >= tree.pages.length) {
        throw { response: { status: 404, data: { detail: { code: 'PAGE_NOT_FOUND', message: 'not found' } } } }
      }
      if (params.page_index > 0 && !params.cursor) {
        throw { response: { status: 400, data: { detail: { code: 'CURSOR_REQUIRED', message: 'cursor required' } } } }
      }
      const page = tree.pages[params.page_index]
      const summary = page.summary
      let response: any = {
        version: payload.snapshot_id,
        root: meta.tree_root,
        page_index: params.page_index,
        range: { first_path: summary.first_path, last_path: summary.last_path },
        page_hash: summary.page_hash,
        entries: page.entries,
        next_cursor: params.page_index < tree.pages.length - 1
          ? `cursor-${params.task_repository_id}-${params.page_index + 1}` : null,
        is_last: params.page_index === tree.pages.length - 1,
      }
      if (options.page) response = options.page(response, meta, params)
      return { data: response }
    }
    throw new Error(`unexpected full snapshot request: ${url}`)
  }) as any)
  return calls
}

function filesFor(entries: FileLeaf[]) {
  return entries.map(leaf => ({
    path: leaf.path,
    sha256: leaf.raw_sha256,
    content_sha256: leaf.content_sha256,
    size: leaf.size,
    mode: leaf.mode,
  }))
}

function expectedFiles(tree: VersionTree) {
  return filesFor(tree.pages.flatMap(page => page.entries))
}

const TREE_META_KEYS = ['tree_root', 'total_entries', 'total_bytes', 'files_digest', 'page_summaries']

describe('collaborationApi.snapshot cold pagination', () => {
  it('assembles every repository from tree and page responses without a full download', async () => {
    const calls = installBackend()
    const trace = { trace_id: 'web:snapshot:1', operation_id: 'op:1', parent_op_id: 'parent:1' }
    const client = collaborationApi('ws', 'task-1', trace)
    const manifest = await client.snapshot('snap-2')

    expect(manifest).toMatchObject({
      protocol_version: 2,
      snapshot_id: 'snap-2',
      task_id: 'task-1',
      workspace_revision: 7,
      parent_snapshot_id: 'snap-1',
      session_generation: 3,
      session_revision: 9,
      repository_set_digest: 'set-digest',
      source: 'AGENT_OUTPUT',
      run_id: 'run-1',
      execution_epoch: 4,
      progress_seq: 12,
      session_turn_id: 'turn-1',
      turn_index: 5,
      turn_title: 'Round title',
      turn_created_at: '2026-12-31T00:00:00',
    })
    expect(manifest.delta).toBeUndefined()
    expect(manifest.repositories.map(repo => repo.task_repository_id)).toEqual(['repo-large', 'repo-basic', 'repo-empty'])
    expect(manifest.repositories[0].files).toEqual(expectedFiles(largeTree))
    expect(manifest.repositories[1].files).toEqual(expectedFiles(basicTree))
    expect(manifest.repositories[2].files).toEqual([])
    for (const repo of manifest.repositories) {
      for (const key of TREE_META_KEYS) expect(repo).not.toHaveProperty(key)
    }

    expect(calls[0]).toEqual({
      url: `${endpoint}/snapshots/snap-2/tree`,
      config: {
        timeout: 120_000,
        headers: {
          'X-Tolfane-Trace-Id': 'web:snapshot:1',
          'X-Tolfane-Op-Id': 'op:1',
          'X-Tolfane-Parent-Op-Id': 'parent:1',
        },
      },
    })
    expect(calls.filter(call => call.url.includes('/pages'))).toHaveLength(largeTree.pages.length + basicTree.pages.length)
    expect(calls.every(call => call.url.endsWith('/tree') || call.url.endsWith('/pages'))).toBe(true)
    expect(calls.find(call => call.config?.params?.page_index === 1)?.config?.params).toEqual({
      task_repository_id: 'repo-large',
      page_index: 1,
      cursor: 'cursor-repo-large-1',
    })
    expect(calls.some(call => call.url === `${endpoint}/snapshots/snap-2`)).toBe(false)
  })

  it('keeps anchored hot downloads on the snapshot endpoint', async () => {
    const wire = { protocol_version: 2, snapshot_id: 'snap-2', task_id: 'task-1', delta: { base_snapshot_id: 'snap-1' }, repositories: [] }
    vi.mocked(api.get).mockResolvedValue({ data: wire })
    const client = collaborationApi('ws', 'task-1')
    expect(await client.snapshot('snap-2', 'snap-1')).toBe(wire)
    expect(api.get).toHaveBeenCalledTimes(1)
    expect(api.get).toHaveBeenCalledWith(`${endpoint}/snapshots/snap-2`, {
      timeout: 120_000,
      params: { base_snapshot_id: 'snap-1' },
    })
  })

  it('rejects task, version, protocol, and duplicate repository mismatches before paging', async () => {
    const cases: Array<[string, any, string]> = [
      ['task', treeResponse(undefined, { task_id: 'other-task' }), 'COLLABORATION_SNAPSHOT_TASK_MISMATCH'],
      ['version', treeResponse(undefined, { snapshot_id: 'other-snap' }), 'COLLABORATION_SNAPSHOT_VERSION_MISMATCH'],
      ['protocol', treeResponse(undefined, { protocol_version: 1 }), 'COLLABORATION_SNAPSHOT_PROTOCOL_UNSUPPORTED'],
      ['duplicate', treeResponse([
        repoMeta('repo-basic', basicTree),
        repoMeta('repo-basic', basicTree),
      ]), 'COLLABORATION_SNAPSHOT_REPOSITORY_MISMATCH'],
    ]
    for (const [name, payload, code] of cases) {
      const calls = installBackend(payload)
      await expect(collaborationApi('ws', 'task-1').snapshot('snap-2'), name).rejects.toThrow(code)
      expect(calls.some(call => call.url.endsWith('/pages')), name).toBe(false)
    }
  })

  it('rejects page version, root, range, order, hash, and last-page mismatches', async () => {
    const basePayload = treeResponse([repoMeta('repo-basic', basicTree)])
    const cases: Array<[string, BackendOptions, string]> = [
      ['version', { page: page => ({ ...page, version: 'other-snap' }) }, 'COLLABORATION_SNAPSHOT_VERSION_MISMATCH'],
      ['root', { page: page => ({ ...page, root: '0'.repeat(64) }) }, 'TREE_ROOT_MISMATCH'],
      ['range', { page: page => ({ ...page, range: { ...page.range, last_path: 'wrong/path' } }) }, 'PAGE_SUMMARY_MISMATCH'],
      ['order', { page: page => ({ ...page, page_index: 1 }) }, 'PAGE_OUT_OF_ORDER'],
      ['hash', { page: page => ({ ...page, page_hash: '0'.repeat(64) }) }, 'PAGE_HASH_MISMATCH'],
      ['truncated', { page: page => ({ ...page, is_last: false }) }, 'PAGE_STREAM_INCOMPLETE'],
      ['entry', {
        page: page => ({ ...page, entries: page.entries.map((entry: FileLeaf, index: number) => index === 0 ? { ...entry, size: entry.size + 1 } : entry) }),
      }, 'PAGE_HASH_MISMATCH'],
    ]
    for (const [name, options, code] of cases) {
      installBackend(basePayload, options)
      await expect(collaborationApi('ws', 'task-1').snapshot('snap-2'), name).rejects.toThrow(code)
    }
  })

  it('rejects tree metadata totals, root, and malformed summary fields before paging', async () => {
    const valid = basicTree.pages[0].summary
    const cases: Array<[string, any, string]> = [
      ['entries', treeResponse([repoMeta('repo-basic', basicTree, { total_entries: basicTree.total_entries + 1 })]), 'TREE_TOTAL_ENTRIES_MISMATCH'],
      ['bytes', treeResponse([repoMeta('repo-basic', basicTree, { total_bytes: basicTree.total_bytes + 1 })]), 'TREE_TOTAL_BYTES_MISMATCH'],
      ['root', treeResponse([repoMeta('repo-basic', basicTree, { tree_root: '0'.repeat(64) })]), 'TREE_ROOT_MISMATCH'],
      ['range', treeResponse([repoMeta('repo-basic', basicTree, {
        page_summaries: [{ ...valid, first_path: valid.last_path }],
      })]), 'PAGE_SUMMARY_MISMATCH'],
    ]
    for (const [name, payload, code] of cases) {
      const calls = installBackend(payload)
      await expect(collaborationApi('ws', 'task-1').snapshot('snap-2'), name).rejects.toThrow(code)
      expect(calls.some(call => call.url.endsWith('/pages')), name).toBe(false)
    }
    const invalidPath = treeResponse([repoMeta('repo-basic', basicTree, {
      page_summaries: [{ ...valid, first_path: '../escape' }],
    })])
    const calls = installBackend(invalidPath)
    await expect(collaborationApi('ws', 'task-1').snapshot('snap-2')).rejects.toThrow('PATH_DOT_SEGMENT')
    expect(calls.some(call => call.url.endsWith('/pages'))).toBe(false)
  })

  it('rejects empty repository roots that do not match the empty tree', async () => {
    const payload = treeResponse([repoMeta('repo-empty', emptyTree, { tree_root: '0'.repeat(64) })])
    const calls = installBackend(payload)
    await expect(collaborationApi('ws', 'task-1').snapshot('snap-2')).rejects.toThrow('TREE_ROOT_MISMATCH')
    expect(calls.some(call => call.url.endsWith('/pages'))).toBe(false)
  })

  it('rejects missing, replayed, and unexpected cursors', async () => {
    const largePayload = treeResponse([repoMeta('repo-large', largeTree)])
    let calls = installBackend(largePayload, {
      page: (page, _meta, params) => params.page_index === 0 ? { ...page, next_cursor: null } : page,
    })
    await expect(collaborationApi('ws', 'task-1').snapshot('snap-2')).rejects.toThrow('COLLABORATION_SNAPSHOT_CURSOR_MISSING')
    expect(calls.filter(call => call.url.endsWith('/pages'))).toHaveLength(1)

    calls = installBackend(largePayload, {
      page: (page, _meta, params) => params.page_index <= 1 ? { ...page, next_cursor: 'same-cursor' } : page,
    })
    await expect(collaborationApi('ws', 'task-1').snapshot('snap-2')).rejects.toThrow('COLLABORATION_SNAPSHOT_CURSOR_REPLAY')
    expect(calls.filter(call => call.url.endsWith('/pages'))).toHaveLength(2)
    expect(calls.filter(call => call.url.endsWith('/pages'))[1].config?.params.cursor).toBe('same-cursor')

    installBackend(treeResponse([repoMeta('repo-basic', basicTree)]), {
      page: page => ({ ...page, next_cursor: 'unexpected' }),
    })
    await expect(collaborationApi('ws', 'task-1').snapshot('snap-2')).rejects.toThrow('COLLABORATION_SNAPSHOT_CURSOR_INVALID')
  })

  it('propagates tree and page transport failures without falling back to a full snapshot', async () => {
    const treeCalls = installBackend(treeResponse(), { failTree: true })
    await expect(collaborationApi('ws', 'task-1').snapshot('snap-2')).rejects.toMatchObject({ code: 'ERR_NETWORK' })
    expect(treeCalls).toHaveLength(1)
    expect(treeCalls[0].url.endsWith('/tree')).toBe(true)

    const pageCalls = installBackend(treeResponse([repoMeta('repo-basic', basicTree)]), { failPage: true })
    await expect(collaborationApi('ws', 'task-1').snapshot('snap-2')).rejects.toMatchObject({ code: 'ERR_NETWORK' })
    expect(pageCalls.map(call => call.url)).toEqual([
      `${endpoint}/snapshots/snap-2/tree`,
      `${endpoint}/snapshots/snap-2/pages`,
    ])
    expect(pageCalls.every(call => call.url.endsWith('/tree') || call.url.endsWith('/pages'))).toBe(true)
  })
})
