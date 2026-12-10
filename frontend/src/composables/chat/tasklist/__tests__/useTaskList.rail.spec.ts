import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent, onBeforeUnmount, reactive } from 'vue'
import { mount } from '@vue/test-utils'
import { useTaskList } from '../useTaskList'
import type { TaskRailView } from '@/types/taskRail'

const api = vi.hoisted(() => ({ get:vi.fn(), put:vi.fn(), delete:vi.fn() }))
vi.mock('@/utils/api', () => ({ default:api }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t:(key:string) => key }) }))

function harness() {
  const filter = reactive<{ view:TaskRailView; requirementId?:string }>({ view:'all' })
  let list!:ReturnType<typeof useTaskList>
  const wrapper = mount(defineComponent({ setup() {
    list = useTaskList({ getWorkspaceId:() => 'workspace', selectRouteTask:vi.fn(), canCreateTask:() => true, getRailFilter:() => filter })
    onBeforeUnmount(list.dispose)
    return () => null
  } }))
  return { list, filter, wrapper }
}

describe('task list rail filters', () => {
  beforeEach(() => vi.resetAllMocks())
  afterEach(() => vi.useRealTimers())

  it('debounces search, ignores stale responses and retains the keyword across pages', async () => {
    vi.useFakeTimers()
    const { list, wrapper } = harness()
    let finishOld!: (value: unknown) => void
    api.get.mockImplementationOnce(() => new Promise(resolve => { finishOld = resolve }))
    const oldRequest = list.loadTasks({ trySelectRouteTask: false })
    list.taskSearchQuery.value = 'old'
    list.taskSearchQuery.value = '  target  '
    finishOld({ data: { items: [{ id: 'stale' }], has_more: false } })
    await oldRequest
    expect(list.tasks.value).toEqual([])
    expect(api.get).toHaveBeenCalledTimes(1)
    api.get.mockResolvedValueOnce({ data: { items: [{ id: 'target' }], has_more: true, next_cursor: 'target-cursor' } })
    await vi.advanceTimersByTimeAsync(250)
    expect(api.get).toHaveBeenCalledTimes(2)
    expect(api.get.mock.calls.at(-1)?.[1].params).toMatchObject({ search: 'target', page: 1 })
    api.get.mockResolvedValueOnce({ data: { items: [{ id: 'target-2' }], has_more: false } })
    await list.loadMoreTasks()
    expect(api.get.mock.calls.at(-1)?.[1].params).toMatchObject({ search: 'target', page: 2, cursor: 'target-cursor' })
    api.get.mockResolvedValueOnce({ data: { items: [{ id: 'all' }], has_more: false } })
    list.taskSearchQuery.value = ''
    await vi.advanceTimersByTimeAsync(250)
    expect(api.get.mock.calls.at(-1)?.[1].params).toEqual({ ordering: 'activity', page: 1, page_size: 20 })
    expect(list.tasks.value).toEqual([{ id: 'all' }])
    wrapper.unmount()
  })

  it('applies all filters in one request and clears filters while keeping search', async () => {
    vi.useFakeTimers()
    const { list, wrapper } = harness()
    api.get.mockResolvedValue({ data: { items: [], has_more: false } })
    list.taskSearchQuery.value = 'target'
    await list.applyTaskFilters({ status: 'COMPLETED', taskType: 'DIAGNOSIS', relations: ['created_by_me', 'followed_by_me'] })
    await vi.advanceTimersByTimeAsync(250)
    expect(api.get).toHaveBeenCalledTimes(1)
    expect(api.get.mock.calls.at(-1)?.[1].params).toMatchObject({
      status: 'COMPLETED', task_type: 'DIAGNOSIS', relation: 'created_by_me,followed_by_me', search: 'target', page: 1,
    })
    await list.resetTaskFilters()
    expect(api.get.mock.calls.at(-1)?.[1].params).toEqual({ ordering: 'activity', search: 'target', page: 1, page_size: 20 })
    list.taskSearchQuery.value = 'pending'
    wrapper.unmount()
    await vi.advanceTimersByTimeAsync(250)
    expect(api.get).toHaveBeenCalledTimes(2)
  })

  it('ignores old responses and resets pagination when switching filters', async () => {
    const { list, filter, wrapper } = harness()
    let finishOld!:(value:unknown) => void
    api.get.mockImplementationOnce(() => new Promise((resolve) => { finishOld = resolve }))
    const oldRequest = list.loadTasks()
    filter.view = 'requirement'
    filter.requirementId = 'req-101'
    api.get.mockResolvedValueOnce({ data:{ items:[{ id:'new' }], has_more:true } })
    await list.loadTasks({ trySelectRouteTask:false })
    finishOld({ data:{ items:[{ id:'stale' }], has_more:false } })
    await oldRequest
    expect(list.tasks.value.map((task) => task.id)).toEqual(['new'])
    expect(api.get.mock.calls[1]?.[1].params).toMatchObject({ requirement_id:'req-101', page:1 })
    api.get.mockResolvedValueOnce({ data:{ items:[{ id:'next' }], has_more:false } })
    await list.loadMoreTasks()
    expect(api.get.mock.calls[2]?.[1].params.page).toBe(2)
    filter.view = 'independent'
    api.get.mockResolvedValueOnce({ data:{ items:[], has_more:false } })
    await list.loadTasks({ trySelectRouteTask:false })
    expect(api.get.mock.calls[3]?.[1].params).toMatchObject({ independent:'true', page:1 })
    expect(list.tasks.value).toEqual([])
    expect(list.taskListHasMore.value).toBe(false)
    wrapper.unmount()
  })

  it('removes an unfavorited task and refills the current-user favorite view', async () => {
    const { list, filter, wrapper } = harness()
    filter.view = 'following'
    list.tasks.value = [{ id:'favorite', is_following:true }]
    api.delete.mockResolvedValueOnce({ data:{ is_following:false } })
    api.get.mockResolvedValueOnce({ data:{ items:[], has_more:false } })
    expect(await list.toggleTaskFollow(list.tasks.value[0])).toBe(false)
    expect(list.tasks.value).toEqual([])
    expect(api.get.mock.calls.at(-1)?.[1].params).toMatchObject({ following:'true' })
    wrapper.unmount()
  })

  it('preserves existing tasks during reload to avoid jumping to empty loading state', async () => {
    const { list, wrapper } = harness()
    list.tasks.value = [{ id: 'task-1' }, { id: 'task-2' }]
    let resolveReload!: (value: unknown) => void
    api.get.mockImplementationOnce(() => new Promise((resolve) => { resolveReload = resolve }))
    const flight = list.loadTasks({ trySelectRouteTask: false })
    // While loading in flight, tasks must NOT be wiped out to []
    expect(list.taskListLoading.value).toBe(true)
    expect(list.tasks.value).toHaveLength(2)

    resolveReload({ data: { items: [{ id: 'task-1' }], has_more: false } })
    await flight
    expect(list.tasks.value).toEqual([{ id: 'task-1' }])

    // Explicit clear: true wipes immediately
    api.get.mockImplementationOnce(() => new Promise(() => {}))
    void list.loadTasks({ clear: true })
    expect(list.tasks.value).toEqual([])
    wrapper.unmount()
  })

  it('drops an in-flight page after activity and uses the new ranking and cursor', async () => {
    vi.useFakeTimers()
    const { list, wrapper } = harness()
    const first = Array.from({ length: 20 }, (_, index) => ({ id: `task-${index}` }))
    const second = Array.from({ length: 20 }, (_, index) => ({ id: `task-${index + 20}` }))
    api.get.mockResolvedValueOnce({ data: { items: first, has_more: true, next_cursor: 'first' } })
    api.get.mockResolvedValueOnce({ data: { items: second, has_more: true, next_cursor: 'second' } })
    await list.loadTasks()
    await list.loadMoreTasks()

    let finishStale!: (value: unknown) => void
    api.get.mockImplementationOnce(() => new Promise(resolve => { finishStale = resolve }))
    const stale = list.loadMoreTasks()
    const oldSignal = api.get.mock.calls.at(-1)?.[1].signal
    const promoted = { id: 'formerly-on-third-page' }
    const refreshed = [promoted, ...first, ...second.slice(0, -1)]
    api.get.mockResolvedValueOnce({ data: { items: refreshed, has_more: true, next_cursor: 'updated' } })

    list.scheduleActivityRefresh()
    expect(oldSignal.aborted).toBe(true)
    await vi.advanceTimersByTimeAsync(200)
    finishStale({ data: { items: [promoted], has_more: true, next_cursor: 'stale' } })
    await stale
    expect(api.get.mock.calls.at(-1)?.[1].params).toEqual({ ordering: 'activity', page: 1, page_size: 40 })
    expect(list.tasks.value.map(task => task.id)).toEqual(refreshed.map(task => task.id))

    api.get.mockResolvedValueOnce({ data: { items: second.slice(-1), has_more: false } })
    await list.loadMoreTasks()
    expect(api.get.mock.calls.at(-1)?.[1].params).toMatchObject({ page: 3, cursor: 'updated' })
    expect(list.tasks.value.map(task => task.id)).toEqual([promoted, ...first, ...second].map(task => task.id))
    wrapper.unmount()
  })

  it('refreshes once at the next priority expiry without a WebSocket message', async () => {
    vi.useFakeTimers()
    const { list, wrapper } = harness()
    api.get.mockResolvedValueOnce({ data: { items: [{ id: 'priority' }], has_more: false, priority_refresh_ms: 1000 } })
    api.get.mockResolvedValueOnce({ data: { items: [{ id: 'newer' }, { id: 'priority' }], has_more: false } })
    await list.loadTasks()
    await vi.advanceTimersByTimeAsync(1200)
    expect(api.get).toHaveBeenCalledTimes(2)
    expect(list.tasks.value.map(task => task.id)).toEqual(['newer', 'priority'])
    await vi.advanceTimersByTimeAsync(5000)
    expect(api.get).toHaveBeenCalledTimes(2)
    wrapper.unmount()
  })
})
