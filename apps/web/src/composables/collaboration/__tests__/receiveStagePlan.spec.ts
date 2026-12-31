import { createHash, webcrypto } from 'node:crypto'
import { createPinia, setActivePinia } from 'pinia'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, nextTick, reactive, shallowRef } from 'vue'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import type { CollaborationManifest, CollaborationState, LocalCollaborationStatus } from '@/types/collaboration'

const mocks = vi.hoisted(() => ({
  desktop: true,
  changed: vi.fn(),
  unsubscribe: vi.fn(),
  api: { reviewDiff: vi.fn(), state: vi.fn(), enable: vi.fn(), initialDelivery: vi.fn(), post: vi.fn(), snapshot: vi.fn(), object: vi.fn(), upload: vi.fn() },
  native: vi.fn(), mapping: vi.fn(), setMapping: vi.fn(), directory: vi.fn(), validate: vi.fn(), remotes: vi.fn(), open: vi.fn(),
  auth: { user: null as { id: string } | null },
}))
vi.mock('@/stores/auth', () => ({ useAuthStore: () => mocks.auth }))
vi.mock('@/utils/runtime', () => ({
  getDesktopApi: () => mocks.desktop ? ({
    collaboration: { execute: mocks.native, onChanged: mocks.changed },
    config: { getRepoMapping: mocks.mapping, setRepoMapping: mocks.setMapping },
    git: { selectDirectory: mocks.directory, validateGitRepo: mocks.validate, getFetchRemotes: mocks.remotes },
    system: { openPath: mocks.open },
  }) : null,
}))
vi.mock('@/services/collaborationApi', async importOriginal => ({
  ...await importOriginal<typeof import('@/services/collaborationApi')>(),
  collaborationApi: () => mocks.api,
  bytesBase64: () => 'AQ==',
}))
vi.mock('@/components/collaboration/CodeComparison.vue', () => ({ default: { template: '<div />' } }))
vi.mock('@/utils/api', () => ({ default: { get: vi.fn().mockResolvedValue({ data: { repositories: [], plan: null } }) } }))
vi.mock('../useTaskFileExport', async original => ({
  ...await original<typeof import('../useTaskFileExport')>(),
  downloadTaskExport: vi.fn(),
}))
import { useLocalCollaboration, type LocalCollaboration } from '../useLocalCollaboration'
import { knownStageReview } from '../delivery'

let state: CollaborationState, manifest: CollaborationManifest, local: LocalCollaborationStatus, controller: LocalCollaboration
const wrappers: ReturnType<typeof mount>[] = []
const order: string[] = []
const nativeCalls: Array<{ kind: string; payload: Record<string, any> }> = []
const COMMIT = 'c'.repeat(40), TREE = 'd'.repeat(40), PATCH = 'ZGlmZg==', REVIEW = '9'.repeat(64)

function setup(task: () => Record<string, any> = () => ({ id: manifest.task_id, execution_location: 'SERVER' })) {
  const wrapper = mount(defineComponent({
    setup() { controller = useLocalCollaboration({ workspaceId: () => 'ws', task }); return () => null },
  }), { global: { plugins: [createI18n({ legacy: false, locale: 'zh', messages: { zh } })] } })
  wrappers.push(wrapper)
  return wrapper
}
const versionFor = (taskId: string, snapshotId: string, bindingId: string) =>
  createHash('sha256').update(JSON.stringify([taskId, snapshotId, bindingId])).digest('hex')
function emptyWire() {
  return {
    ...manifest,
    delta: { base_snapshot_id: manifest.snapshot_id },
    repositories: manifest.repositories.map(({ files: _files, deleted: _deleted, ...repo }) => ({ ...repo, files: [], deleted: [] })),
  } as CollaborationManifest
}
function stageGrant(overrides: Record<string, unknown> = {}) {
  return {
    purpose: 'stage', binding_id: 'binding', expires: Date.now() + 30_000, projections: [],
    version: versionFor(manifest.task_id, manifest.snapshot_id, 'binding'), signature: 'c2ln', ...overrides,
  }
}
function jointReady(overrides: Record<string, unknown> = {}): any {
  const repo = manifest.repositories[0]!
  return {
    status: 'verified', version: REVIEW, snapshot_id: manifest.snapshot_id, allow: true, accepted: false,
    participants: 1, paths: ['auth.py'], path_count: 1, checks: [], integration_verified: true,
    delivery: {
      status: 'ready', version: '1'.repeat(64), task: manifest.task_id, names: {},
      repositories: [{
        repository: repo.task_repository_id, branch: repo.branch_name, base: COMMIT, target: COMMIT,
        tree: TREE, status: 'ready', order: [manifest.task_id], waiting: [], merged: [], files: ['auth.py'],
        weights: {}, edges: [], trials: [], limited: false,
      }],
    },
    ...overrides,
  }
}
function projectedGrant(overrides: Record<string, unknown> = {}) {
  return {
    purpose: 'stage', binding_id: 'binding', expires: Date.now() + 30_000,
    projections: [['repo1', COMMIT, TREE, PATCH]], version: REVIEW, signature: 'c2ln', ...overrides,
  }
}
function changedWire() {
  const target: CollaborationManifest = {
    ...manifest,
    snapshot_id: 'snapshot2',
    workspace_revision: manifest.workspace_revision + 1,
    repositories: manifest.repositories.map(repo => ({
      ...repo,
      files: [...repo.files, { path: 'b.py', sha256: 'b'.repeat(64), content_sha256: 'b'.repeat(64), size: 1, mode: '100644' as const }],
    })),
  }
  const wire = {
    ...target,
    delta: { base_snapshot_id: manifest.snapshot_id },
    repositories: target.repositories.map(repo => ({ ...repo, files: repo.files.slice(1), deleted: [] })),
  } as CollaborationManifest
  return { wire, target }
}

beforeEach(() => {
  setActivePinia(createPinia())
  vi.useFakeTimers(); vi.clearAllMocks()
  vi.stubGlobal('crypto', webcrypto)
  order.length = 0; nativeCalls.length = 0
  mocks.desktop = true
  mocks.changed.mockReturnValue(mocks.unsubscribe)
  mocks.auth = reactive({ user: { id: 'user-1' } })
  const repo = {
    task_repository_id: 'repo1', repository_id: 'r1', repo_url: 'https://example.test/api', repo_slug: 'api',
    rel_path: 'api', branch_name: 'release/2.x', base_commit_sha: COMMIT,
    files: [{ path: 'auth.py', sha256: 'a'.repeat(64), content_sha256: 'a'.repeat(64), size: 1, mode: '100644' as const }],
  }
  manifest = {
    protocol_version: 2, task_id: 'task-1', snapshot_id: 'snapshot1', workspace_revision: 1,
    session_generation: 1, session_revision: 1, repository_set_digest: 'digest', source: 'DOWNLOAD', repositories: [repo],
  }
  state = {
    ...manifest, enabled: false, sync_phase: 'OFF', state_version: 1, input_snapshot_id: null,
    progress_snapshot_id: null, lease_epoch: 1, binding_id: 'binding', capabilities: { checkout_delivery: 1, manifest_delta: 1 }, conflicts: [],
  }
  local = {
    directory_mode: 'MAPPED', task_id: manifest.task_id, binding_id: 'binding', task_root: 'G:/private/task',
    manifest, baseline: manifest, target: manifest,
    repositories: [{ ...repo, local_worktree_path: 'G:/private/task/api', mapped_repo_root: 'G:/api' }],
    state: 'READY', conflicts: [], local_changes: [],
  }
  mocks.api.state.mockImplementation(async () => ({ ...state }))
  mocks.api.post.mockImplementation(async (action: string, body: Record<string, any>) => {
    order.push('post:' + action + (action === 'permit' || action === 'permit/apply' ? ':' + action : ''))
    if (action === 'objects/batch') return body.hashes.map((sha256: string) => ({ sha256, content: 'YQ==' }))
    if (action === 'objects/missing') return { missing: [] }
    if (action === 'latest-snapshot') return manifest
    if (action === 'permit') return { purpose: 'stage', version: 'fallback-stage' }
    if (action === 'permit/apply') return { purpose: 'apply', version: body.version }
    return { ...state }
  })
  mocks.mapping.mockResolvedValue({ localPath: 'G:/api', gitRemoteUrl: repo.repo_url })
  mocks.directory.mockResolvedValue({ canceled: false, path: 'G:/selected-api' })
  mocks.validate.mockResolvedValue({ ok: true })
  mocks.remotes.mockResolvedValue([{ name: 'origin', fetchUrl: repo.repo_url }])
  mocks.native.mockImplementation(async (request: { kind: string; payload: Record<string, any> }) => {
    nativeCalls.push(request)
    order.push('native:' + request.kind + (request.payload?.permit?.purpose ? ':' + request.payload.permit.purpose : ''))
    if (request.kind === 'inspect_mappings' || request.kind === 'stage_mappings') {
      return { ready: true, checks: manifest.repositories.map(row => ({ task_repository_id: row.task_repository_id, local_path: `G:/${row.repo_slug}`, expected_head: row.base_commit_sha, local_head: row.base_commit_sha, clean: true, changes: [], errors: [] })) }
    }
    if (request.kind === 'describe') return { mapped_repositories: 1, task_root: local.task_root, repositories: local.repositories }
    if (request.kind === 'binding' && request.payload.optional && !state.enabled) return local.suspended ? local : null
    if (['status', 'binding'].includes(request.kind) && !state.enabled) throw new Error('COLLABORATION_BINDING_MISSING')
    if (request.kind === 'missing_objects') return { missing: [] }
    if (request.kind === 'suspend') return {}
    return local
  })
})
afterEach(async () => {
  wrappers.splice(0).forEach(wrapper => wrapper.unmount())
  mocks.auth.user = null; await nextTick(); vi.useRealTimers(); vi.unstubAllGlobals()
})

describe('receiveOnce same-snapshot stage plan', () => {
  it('uses the signed stage plan and still runs stage_delivery before independent apply and reconcile', async () => {
    const wire = emptyWire()
    mocks.api.post.mockImplementation(async (action: string, body: Record<string, any>) => {
      order.push('post:' + action)
      if (action === 'latest-snapshot') return { manifest: wire, stage_permit: stageGrant() }
      if (action === 'permit/apply') return { purpose: 'apply', version: body.version }
      if (action === 'permit') throw new Error('stage permit should not be requested again')
      return { ...state }
    })
    setup(); await flushPromises(); order.length = 0; nativeCalls.length = 0
    await controller.receiveOnce()
    expect(controller.receivedOnce.value).toBe(true)
    expect(controller.error.value).toBe('')
    expect(mocks.api.post).toHaveBeenNthCalledWith(1, 'latest-snapshot', {
      base_snapshot_id: 'snapshot1', stage_binding_id: 'binding',
    })
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot', 'permit/apply'])
    expect(mocks.api.post.mock.calls[1][1]).toMatchObject({ version: versionFor('task-1', 'snapshot1', 'binding') })
    const stage = nativeCalls.find(call => call.kind === 'stage_delivery')
    const reconcile = nativeCalls.find(call => call.kind === 'reconcile')
    expect(stage?.payload.permit).toMatchObject({ purpose: 'stage', binding_id: 'binding' })
    expect(reconcile?.payload.permit).toMatchObject({ purpose: 'apply', version: versionFor('task-1', 'snapshot1', 'binding') })
    expect(order.indexOf('native:prepare')).toBeLessThan(order.indexOf('native:stage_delivery:stage'))
    expect(order.indexOf('native:stage_delivery:stage')).toBeLessThan(order.indexOf('post:permit/apply'))
    expect(order.indexOf('post:permit/apply')).toBeLessThan(order.indexOf('native:reconcile:apply'))
  })

  it('uses one signed projected stage grant for a verified ready joint and still applies independently', async () => {
    state = { ...state, joint: jointReady() }
    mocks.api.post.mockImplementation(async (action: string, body: Record<string, any>) => {
      order.push('post:' + action)
      if (action === 'latest-snapshot') return { manifest: emptyWire(), stage_permit: projectedGrant() }
      if (action === 'permit/apply') return { purpose: 'apply', version: body.version }
      if (action === 'permit') throw new Error('independent permit should not be requested')
      return { ...state }
    })
    setup(); await flushPromises(); order.length = 0; nativeCalls.length = 0
    await controller.receiveOnce()
    expect(controller.receivedOnce.value).toBe(true)
    expect(controller.error.value).toBe('')
    expect(mocks.api.post).toHaveBeenNthCalledWith(1, 'latest-snapshot', {
      base_snapshot_id: 'snapshot1', stage_binding_id: 'binding', stage_review_version: REVIEW,
    })
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot', 'permit/apply'])
    expect(mocks.api.post.mock.calls[1][1]).toMatchObject({
      snapshot_id: 'snapshot1', binding_id: 'binding', version: REVIEW,
    })
    const stageCalls = nativeCalls.filter(call => call.kind === 'stage_delivery')
    expect(stageCalls).toHaveLength(1)
    expect(stageCalls[0]!.payload.permit).toMatchObject({
      purpose: 'stage', binding_id: 'binding', version: REVIEW,
      projections: [['repo1', COMMIT, TREE, PATCH]],
    })
    const reconcile = nativeCalls.find(call => call.kind === 'reconcile')
    expect(reconcile?.payload.permit).toMatchObject({ purpose: 'apply', version: REVIEW })
    expect(order.indexOf('native:prepare')).toBeLessThan(order.indexOf('native:stage_delivery:stage'))
    expect(order.indexOf('native:stage_delivery:stage')).toBeLessThan(order.indexOf('post:permit/apply'))
    expect(order.indexOf('post:permit/apply')).toBeLessThan(order.indexOf('native:reconcile:apply'))
  })

  const invalidProjectedCases: Array<[string, (grant: any) => void]> = [
    ['stale version', grant => { grant.version = 'e'.repeat(64) }],
    ['wrong binding', grant => { grant.binding_id = 'other' }],
    ['apply purpose', grant => { grant.purpose = 'apply' }],
    ['expired grant', grant => { grant.expires = Date.now() - 1 }],
    ['missing signature', grant => { grant.signature = '' }],
    ['empty projections', grant => { grant.projections = [] }],
    ['wrong projection repo', grant => { grant.projections[0][0] = 'other' }],
    ['wrong projection target', grant => { grant.projections[0][1] = 'e'.repeat(40) }],
    ['wrong projection tree', grant => { grant.projections[0][2] = 'e'.repeat(40) }],
    ['empty projection patch', grant => { grant.projections[0][3] = '' }],
  ]
  it.each(invalidProjectedCases)('fails closed on an invalid joint stage grant: %s', async (_name, mutate) => {
    state = { ...state, joint: jointReady() }
    mocks.api.post.mockImplementation(async (action: string) => {
      if (action === 'latest-snapshot') {
        const grant: any = projectedGrant()
        mutate(grant)
        return { manifest: emptyWire(), stage_permit: grant }
      }
      if (action === 'permit') return { purpose: 'stage', version: 'fallback-stage', projections: [] }
      if (action === 'permit/apply') return { purpose: 'apply', version: 'fallback-stage' }
      return { ...state }
    })
    setup(); await flushPromises(); nativeCalls.length = 0
    await controller.receiveOnce()
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot'])
    expect(nativeCalls.some(call => ['stage_delivery', 'reconcile'].includes(call.kind))).toBe(false)
  })

  it('fails closed when the known joint review version changes while awaiting latest-snapshot', async () => {
    state = { ...state, joint: jointReady() }
    let resolve!: (value: any) => void
    mocks.api.post.mockImplementation((action: string) =>
      action === 'latest-snapshot' ? new Promise(done => { resolve = done }) : Promise.resolve({ ...state }))
    setup(); await flushPromises()
    const running = controller.receiveOnce(); await flushPromises()
    expect(mocks.api.post).toHaveBeenCalledWith('latest-snapshot', expect.objectContaining({
      stage_review_version: REVIEW,
    }))
    controller.state.value!.joint = jointReady({ version: '8'.repeat(64) })
    resolve({ manifest: emptyWire(), stage_permit: projectedGrant() })
    await running; await flushPromises()
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot'])
    expect(nativeCalls.some(call => ['stage_delivery', 'reconcile'].includes(call.kind))).toBe(false)
  })

  it('discards a pending combined plan after the task switches', async () => {
    state = { ...state, joint: jointReady() }
    let resolve!: (value: any) => void
    mocks.api.post.mockImplementation((action: string) => {
      if (action === 'latest-snapshot') return new Promise(done => { resolve = done })
      return Promise.resolve({ ...state })
    })
    const task = shallowRef({ id: manifest.task_id, execution_location: 'SERVER' })
    setup(() => task.value); await flushPromises()
    const running = controller.receiveOnce(); await flushPromises()
    expect(mocks.api.post).toHaveBeenCalledWith('latest-snapshot', expect.objectContaining({
      stage_binding_id: 'binding', stage_review_version: REVIEW,
    }))
    task.value = { id: 'other-task', execution_location: 'SERVER' }
    await flushPromises()
    resolve({ manifest: emptyWire(), stage_permit: projectedGrant() })
    await running; await flushPromises()
    expect(nativeCalls.some(call => ['stage_delivery', 'reconcile'].includes(call.kind))).toBe(false)
    expect(mocks.api.post.mock.calls.some(([action]) => action === 'permit/apply')).toBe(false)
  })

  it('keeps the independent permit flow for an accepted manual joint review', async () => {
    state = { ...state, joint: jointReady({ accepted: true, status: 'review' }) }
    const wire = emptyWire()
    mocks.api.post.mockImplementation(async (action: string, body: Record<string, any>) => {
      order.push('post:' + action)
      if (action === 'latest-snapshot') return { manifest: wire, stage_permit: null }
      if (action === 'permit') return { purpose: 'stage', version: 'manual', projections: [] }
      if (action === 'permit/apply') return { purpose: 'apply', version: body.version }
      return { ...state }
    })
    setup(); await flushPromises(); order.length = 0; nativeCalls.length = 0
    await controller.receiveOnce()
    expect(controller.receivedOnce.value).toBe(true)
    const payload = mocks.api.post.mock.calls[0]![1]
    expect(payload).toMatchObject({ base_snapshot_id: 'snapshot1', stage_binding_id: 'binding' })
    expect(payload).not.toHaveProperty('stage_review_version')
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot', 'permit', 'permit/apply'])
    expect(order.indexOf('post:permit')).toBeLessThan(order.indexOf('native:stage_delivery:stage'))
    expect(order.indexOf('native:stage_delivery:stage')).toBeLessThan(order.indexOf('post:permit/apply'))
  })

  it('surfaces joint authorization refusal without retry, fallback, or apply', async () => {
    state = { ...state, joint: jointReady() }
    mocks.api.post.mockImplementation(async (action: string) => {
      if (action === 'latest-snapshot') {
        throw { response: { status: 409, data: { detail: { code: 'DELIVERY_HELD', message: 'Delivery requires review' } } } }
      }
      throw new Error('unexpected ' + action)
    })
    setup(); await flushPromises(); nativeCalls.length = 0
    await controller.receiveOnce()
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot'])
    expect(mocks.api.post.mock.calls[0]![1]).toMatchObject({ stage_review_version: REVIEW })
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
    expect(nativeCalls.some(call => ['stage_delivery', 'reconcile'].includes(call.kind))).toBe(false)
  })

  it('does not apply or reconcile when native stage_delivery fails', async () => {
    state = { ...state, joint: jointReady() }
    mocks.api.post.mockImplementation(async (action: string, body: Record<string, any>) => {
      order.push('post:' + action)
      if (action === 'latest-snapshot') return { manifest: emptyWire(), stage_permit: projectedGrant() }
      if (action === 'permit/apply') return { purpose: 'apply', version: body.version }
      return { ...state }
    })
    const nativeImplementation = mocks.native.getMockImplementation()!
    mocks.native.mockImplementation(async (request: { kind: string; payload: Record<string, any> }) => {
      if (request.kind === 'stage_delivery') {
        nativeCalls.push(request); order.push('native:stage_delivery:stage')
        throw new Error('stage failed')
      }
      return nativeImplementation(request)
    })
    setup(); await flushPromises(); order.length = 0; nativeCalls.length = 0
    await controller.receiveOnce()
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot'])
    expect(nativeCalls.some(call => call.kind === 'reconcile')).toBe(false)
  })

  it('does not reconcile when independent permit/apply rejects the staged review', async () => {
    state = { ...state, joint: jointReady() }
    mocks.api.post.mockImplementation(async (action: string) => {
      order.push('post:' + action)
      if (action === 'latest-snapshot') return { manifest: emptyWire(), stage_permit: projectedGrant() }
      if (action === 'permit/apply') {
        throw { response: { status: 409, data: { detail: { code: 'JOINT_CHANGED', message: 'Changed' } } } }
      }
      return { ...state }
    })
    setup(); await flushPromises(); order.length = 0; nativeCalls.length = 0
    await controller.receiveOnce()
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot', 'permit/apply'])
    expect(nativeCalls.some(call => call.kind === 'stage_delivery')).toBe(true)
    expect(nativeCalls.some(call => call.kind === 'reconcile')).toBe(false)
  })

  it('does not request a combined review version for a repository subset delivery', () => {
    const second = { ...manifest.repositories[0]!, task_repository_id: 'repo2', repository_id: 'r2', repo_slug: 'web', rel_path: 'web' }
    const baseline = { ...manifest, repositories: [...manifest.repositories, second] }
    expect(knownStageReview(jointReady(), baseline, manifest.task_id)).toBeNull()
  })

  const invalidCases: Array<[string, (plan: any) => void]> = [
    ['wrong binding', plan => { plan.stage_permit.binding_id = 'other' }],
    ['apply purpose', plan => { plan.stage_permit.purpose = 'apply' }],
    ['wrong version', plan => { plan.stage_permit.version = 'f'.repeat(64) }],
    ['projections present', plan => { plan.stage_permit.projections = [['r', 'b', 't', 'p']] }],
    ['expired grant', plan => { plan.stage_permit.expires = Date.now() - 1 }],
    ['wrong task', plan => { plan.manifest.task_id = 'other-task' }],
    ['wrong snapshot', plan => { plan.manifest.snapshot_id = 'other-snapshot' }],
    ['nonempty page diff', plan => { plan.manifest.repositories[0].files = [{ path: 'x.py' }] }],
    ['missing signature', plan => { plan.stage_permit.signature = '' }],
    ['invalid manifest', plan => { plan.manifest = null }],
  ]
  it.each(invalidCases)('fails closed on an invalid plan: %s', async (_name, mutate) => {
    mocks.api.post.mockImplementation(async (action: string) => {
      if (action === 'latest-snapshot') {
        const plan: any = { manifest: emptyWire(), stage_permit: stageGrant() }
        mutate(plan)
        return plan
      }
      if (action === 'permit' || action === 'permit/apply') return { purpose: action === 'permit' ? 'stage' : 'apply', version: 'fallback' }
      return { ...state }
    })
    setup(); await flushPromises(); nativeCalls.length = 0
    await controller.receiveOnce()
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot'])
    expect(nativeCalls.some(call => ['stage_delivery', 'reconcile'].includes(call.kind))).toBe(false)
  })

  it('discards a pending plan after the task generation switches', async () => {
    let resolve!: (value: any) => void
    mocks.api.post.mockImplementation((action: string) => {
      if (action === 'latest-snapshot') return new Promise(done => { resolve = done })
      return Promise.resolve({ ...state })
    })
    const task = shallowRef({ id: manifest.task_id, execution_location: 'SERVER' })
    setup(() => task.value); await flushPromises()
    const running = controller.receiveOnce(); await flushPromises()
    expect(mocks.api.post).toHaveBeenCalledWith('latest-snapshot', expect.objectContaining({ stage_binding_id: 'binding' }))
    task.value = { id: 'other-task', execution_location: 'SERVER' }
    await flushPromises()
    resolve({ manifest: emptyWire(), stage_permit: stageGrant() })
    await running; await flushPromises()
    expect(nativeCalls.some(call => ['stage_delivery', 'reconcile'].includes(call.kind))).toBe(false)
    expect(mocks.api.post.mock.calls.some(([action]) => action === 'permit/apply')).toBe(false)
  })

  it('rejects a plan when the current binding changed while the response was pending', async () => {
    let resolve!: (value: any) => void
    mocks.api.post.mockImplementation((action: string) => {
      if (action === 'latest-snapshot') return new Promise(done => { resolve = done })
      return Promise.resolve({ ...state })
    })
    setup(); await flushPromises()
    const running = controller.receiveOnce(); await flushPromises()
    expect(mocks.api.post).toHaveBeenCalledWith('latest-snapshot', expect.objectContaining({ stage_binding_id: 'binding' }))
    controller.local.value!.binding_id = 'rebound'
    resolve({ manifest: emptyWire(), stage_permit: stageGrant() })
    await running
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
    expect(nativeCalls.some(call => ['stage_delivery', 'reconcile'].includes(call.kind))).toBe(false)
    expect(mocks.api.post.mock.calls.some(([action]) => action === 'permit' || action === 'permit/apply')).toBe(false)
  })

  it('retries TASK_BUSY on the read path', async () => {
    let latest = 0
    mocks.api.post.mockImplementation(async (action: string, body: Record<string, any>) => {
      if (action === 'latest-snapshot') {
        latest += 1
        if (latest === 1) throw { response: { status: 409, data: { detail: { code: 'TASK_BUSY', message: 'busy' } } } }
        return { manifest: emptyWire(), stage_permit: stageGrant() }
      }
      if (action === 'permit/apply') return { purpose: 'apply', version: body.version }
      return { ...state }
    })
    setup(); await flushPromises()
    const running = controller.receiveOnce(); await flushPromises()
    expect(latest).toBe(1)
    await vi.advanceTimersByTimeAsync(250); await running
    expect(latest).toBe(2)
    expect(controller.receivedOnce.value).toBe(true)
    expect(controller.error.value).toBe('')
  })

  it('does not retry a non-retryable permit TASK_BUSY', async () => {
    let latest = 0
    mocks.api.post.mockImplementation(async (action: string) => {
      if (action === 'latest-snapshot') {
        latest += 1
        throw { response: { status: 409, data: { detail: { code: 'TASK_BUSY', retryable: false, message: 'permit busy' } } } }
      }
      return { ...state }
    })
    setup(); await flushPromises()
    await controller.receiveOnce()
    expect(latest).toBe(1)
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot'])
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
  })

  it('surfaces authorization refusal without falling back or reconciling', async () => {
    mocks.api.post.mockImplementation(async (action: string) => {
      if (action === 'latest-snapshot') {
        throw { response: { status: 409, data: { detail: { code: 'DELIVERY_HELD', message: 'Delivery requires review' } } } }
      }
      return { ...state }
    })
    setup(); await flushPromises(); nativeCalls.length = 0
    await controller.receiveOnce()
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot'])
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
    expect(nativeCalls.some(call => ['stage_delivery', 'reconcile'].includes(call.kind))).toBe(false)
  })

  it('falls back to the independent permit flow when no stage grant is available', async () => {
    const { wire, target } = changedWire()
    mocks.api.post.mockImplementation(async (action: string, body: Record<string, any>) => {
      order.push('post:' + action)
      if (action === 'latest-snapshot') return { manifest: wire, stage_permit: null }
      if (action === 'permit') return { purpose: 'stage', version: 'fallback-stage' }
      if (action === 'permit/apply') return { purpose: 'apply', version: body.version }
      return { ...state }
    })
    setup(); await flushPromises(); order.length = 0; nativeCalls.length = 0
    await controller.receiveOnce()
    expect(controller.receivedOnce.value).toBe(true)
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot', 'permit', 'permit/apply'])
    expect(mocks.api.post).toHaveBeenNthCalledWith(1, 'latest-snapshot', {
      base_snapshot_id: 'snapshot1', stage_binding_id: 'binding',
    })
    const reconcile = nativeCalls.find(call => call.kind === 'reconcile')!
    expect(reconcile.payload.target.repositories[0].files.map((file: any) => file.path)).toEqual(['auth.py', 'b.py'])
    expect(reconcile.payload.target.snapshot_id).toBe(target.snapshot_id)
    expect(order.indexOf('post:latest-snapshot')).toBeLessThan(order.indexOf('post:permit'))
    expect(order.indexOf('post:permit')).toBeLessThan(order.indexOf('native:stage_delivery:stage'))
    expect(order.indexOf('native:stage_delivery:stage')).toBeLessThan(order.indexOf('post:permit/apply'))
    expect(order.indexOf('post:permit/apply')).toBeLessThan(order.indexOf('native:reconcile:apply'))
  })

  it.each([
    ['missing binding', (value: LocalCollaborationStatus) => ({ ...value, binding_id: '' })],
    ['missing snapshot id', (value: LocalCollaborationStatus) => ({ ...value, baseline: { ...value.baseline!, snapshot_id: '' } })],
  ])('does not request a stage plan with %s', async (_name, mutate) => {
    local = mutate(local)
    mocks.api.post.mockImplementation(async (action: string, body: Record<string, any>) => {
      if (action === 'latest-snapshot') return manifest
      if (action === 'permit') return { purpose: 'stage', version: 'fallback-stage' }
      if (action === 'permit/apply') return { purpose: 'apply', version: body.version }
      return { ...state }
    })
    setup(); await flushPromises()
    await controller.receiveOnce()
    expect(controller.receivedOnce.value).toBe(true)
    const latestCall = mocks.api.post.mock.calls.find(([action]) => action === 'latest-snapshot')!
    expect(latestCall[1]).not.toHaveProperty('stage_binding_id')
    expect(mocks.api.post.mock.calls.map(([action]) => action)).toEqual(['latest-snapshot', 'permit', 'permit/apply'])
  })

  it('does not issue a latest-snapshot request before native prepare succeeds', async () => {
    const implementation = mocks.native.getMockImplementation()!
    mocks.native.mockImplementation(async (request: { kind: string; payload: Record<string, any> }) => {
      if (request.kind === 'prepare') throw new Error('SNAPSHOT_FILE_CHANGED_DURING_CAPTURE')
      return implementation(request)
    })
    setup(); await flushPromises()
    await controller.receiveOnce()
    expect(mocks.api.post).not.toHaveBeenCalled()
    expect(controller.receivedOnce.value).toBe(false)
    expect(controller.error.value).not.toBe('')
  })
})
