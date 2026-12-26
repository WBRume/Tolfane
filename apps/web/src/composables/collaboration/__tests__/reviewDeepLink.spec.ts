import { flushPromises } from '@vue/test-utils'
import { effectScope, ref, shallowReactive } from 'vue'
import { createMemoryHistory, createRouter } from 'vue-router'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { useReviewDeepLink } from '../useReviewDeepLink'

const { list } = vi.hoisted(() => ({ list: vi.fn() }))
vi.mock('@/services/collaborationApi', () => ({ listExpertReviews: list }))

const version = 'a'.repeat(64)
const otherVersion = 'b'.repeat(64)
const scopes: ReturnType<typeof effectScope>[] = []

async function setup() {
  const router = createRouter({
    history: createMemoryHistory(),
    routes: [{ path: '/workspaces/:wsId/chat/:taskId?', name: 'taskChat', component: { template: '<div />' } }],
  })
  await router.push('/workspaces/ws/chat/old')
  const supported = ref(true)
  const vm = shallowReactive({
    router, get route() { return router.currentRoute.value },
    currentWorkspace: { id: 'ws' },
    currentTask: { id: 'old', workspace_id: 'ws' },
    tasks: [{ id: 'old', execution_location: 'SERVER', task_type: 'DEVELOPMENT' }],
    collaboration: { supported },
    isTaskProvisioning: false,
  })
  const open = vi.fn()
  const scope = effectScope()
  scopes.push(scope)
  scope.run(() => useReviewDeepLink(vm as unknown as Parameters<typeof useReviewDeepLink>[0], open))
  return { vm, open, supported, router }
}

afterEach(() => {
  for (const scope of scopes.splice(0)) scope.stop()
})

describe('review notification navigation', () => {
  it('opens the file drawer for document conflicts', async () => {
    const { open, router } = await setup()
    await router.push('/workspaces/ws/chat/old?reviewTab=files')
    await flushPromises()
    expect(open).toHaveBeenCalledWith('files', '')
    expect(router.currentRoute.value.query.reviewTab).toBeUndefined()
  })

  it('waits for the right workspace, active task and controller before consuming the link', async () => {
    const { vm, open, supported, router } = await setup()
    await router.push(`/workspaces/other/chat/target?review=${version}&source=chat#focus`)
    await flushPromises()
    expect(open).not.toHaveBeenCalled()
    vm.currentTask = { id: 'target', workspace_id: 'other' }
    await flushPromises()
    expect(open).not.toHaveBeenCalled()
    supported.value = false
    vm.currentWorkspace = { id: 'other' }
    await flushPromises()
    expect(router.currentRoute.value.query.review).toBe(version)
    expect(open).not.toHaveBeenCalled()
    supported.value = true
    await flushPromises()
    expect(open.mock.calls).toEqual([['review', version]])
    expect(router.currentRoute.value.fullPath).toBe('/workspaces/other/chat/target?source=chat#focus')
  })

  it('resolves workspace-only links by exact version even with another task selected', async () => {
    const { vm, open, router } = await setup()
    list.mockResolvedValue([{ anchor: 'old', version: otherVersion }, { anchor: 'target', version }])
    await router.push(`/workspaces/ws/chat?review=${version}&reviewTab=workspace-reviews`)
    await flushPromises()
    expect(router.currentRoute.value.params.taskId).toBe('target')
    expect(open).not.toHaveBeenCalled()
    vm.currentTask = { id: 'target', workspace_id: 'ws' }
    await flushPromises()
    expect(open.mock.calls).toEqual([['workspace-reviews', version]])
    expect(router.currentRoute.value.query).toEqual({})
  })

  it('ignores late anchor lookups and only opens the latest notification', async () => {
    const { open, router } = await setup()
    let resolve!: (rows: unknown[]) => void
    list.mockReturnValueOnce(new Promise(done => { resolve = done }))
    await router.push(`/workspaces/ws/chat?review=${version}`)
    await flushPromises()
    await router.push(`/workspaces/ws/chat/old?review=${otherVersion}`)
    await flushPromises()
    resolve([{ anchor: 'too-late', version }])
    await flushPromises()
    expect(open.mock.calls).toEqual([['review', otherVersion]])
    expect(router.currentRoute.value.fullPath).toBe('/workspaces/ws/chat/old')
  })

  it('does not substitute a different decision if a version has expired', async () => {
    const { open, router } = await setup()
    list.mockResolvedValue([{ anchor: 'old', version: otherVersion }])
    await router.push(`/workspaces/ws/chat?review=${version}`)
    await flushPromises()
    expect(open).not.toHaveBeenCalled()
    expect(router.currentRoute.value.params.taskId).toBeFalsy()
  })
})
