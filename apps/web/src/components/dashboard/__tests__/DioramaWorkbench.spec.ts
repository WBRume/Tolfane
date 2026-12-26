import { nextTick } from 'vue'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import en from '@/locales/en.json'
import type { DashboardDioramaResponse } from '@/types/dashboardDiorama'
import { dioramaScope, discardDiorama } from '@/utils/dioramaCache'
import type { DioramaAccess } from '@/composables/useDashboardDioramaData'
import DioramaTimelineBar from '../DioramaTimelineBar.vue'
import DioramaWorkbench from '../DioramaWorkbench.vue'

const {
  apiGetMock,
  pushMock,
  listReviewsMock,
  expertReviewsMock,
  postDecisionMock,
  engineConstructMock,
  engineDestroyMock,
  engineDataMock,
  engineEnableReposMock,
  engineSearchMock,
  engineConflictsMock,
  engineConflictFocusMock,
  engineFocusModulesMock,
} = vi.hoisted(() => ({
  apiGetMock: vi.fn(),
  pushMock: vi.fn(),
  listReviewsMock: vi.fn(),
  expertReviewsMock: vi.fn(),
  postDecisionMock: vi.fn(),
  engineConstructMock: vi.fn(),
  engineDestroyMock: vi.fn(),
  engineDataMock: vi.fn(),
  engineEnableReposMock: vi.fn(),
  engineSearchMock: vi.fn(),
  engineConflictsMock: vi.fn(),
  engineConflictFocusMock: vi.fn(),
  engineFocusModulesMock: vi.fn(),
}))

vi.mock('vue-router', () => ({
  useRouter: () => ({ push: pushMock }),
}))

vi.mock('@/stores/auth', () => ({
  useAuthStore: () => ({ token: 'test-token', user: { id: 'test-user' } }),
}))

vi.mock('@/utils/api', () => ({
  default: { get: apiGetMock },
  getApiServerUrl: () => 'http://localhost:8000',
}))

vi.mock('@/services/collaborationApi', () => ({
  listExpertReviews: listReviewsMock,
  collaborationApi: () => ({
    expertReviews: expertReviewsMock,
    post: postDecisionMock,
  }),
}))

vi.mock('@/utils/dioramaEngine', () => ({
  ArchitecturalDioramaEngine: class {
    constructor(...args: unknown[]) {
      engineConstructMock(...args)
    }

    setData = engineDataMock
    setEnabledRepos = engineEnableReposMock
    setMetric = vi.fn()
    setIsoMode = vi.fn()
    setLayers = vi.fn()
    setTimeline = vi.fn()
    setHighlight = vi.fn()
    setPendingRepoLabel = vi.fn()
    setSearchMatches = engineSearchMock
    setConflicts = engineConflictsMock
    setConflictFocus = engineConflictFocusMock
    focusModules = engineFocusModulesMock
    focusEntity = vi.fn()
    resetView = vi.fn()
    rotateView = vi.fn()
    zoomBy = vi.fn()
    destroy = engineDestroyMock
  },
}))

function createTestI18n() {
  return createI18n({
    legacy: false,
    locale: 'zh',
    fallbackLocale: 'en',
    messages: { zh, en },
  })
}

function makeTasks() {
  return [
    {
      id: 'task-newest',
      name: 'OpenCode-资产同步验证',
      description: '已确认资产同步策略',
      status: 'COMPLETED',
      interrupt_kind: null,
      task_type: 'DIAGNOSIS',
      creator_id: 'u-yk',
      creator_name: 'yk',
      requirement_ids: [],
      requirement_titles: [],
      repos: [],
      modules: [],
      primary_modules: [],
      files: [],
      added: 0,
      deleted: 0,
      created_at: '2026-10-01T08:00:00Z',
      updated_at: '2026-10-02T12:00:00Z',
      last_activity_at: '2026-11-26T12:00:00Z',
    },
    {
      id: 'task-mid',
      name: '自检验收-健康回执',
      description: '健康回执执行中',
      status: 'RUNNING',
      interrupt_kind: null,
      task_type: 'DEVELOPMENT',
      creator_id: 'u-yk',
      creator_name: 'yk',
      requirement_ids: ['req-1'],
      requirement_titles: ['健康规范'],
      repos: [],
      modules: [],
      primary_modules: [],
      files: [],
      added: 0,
      deleted: 0,
      created_at: '2026-11-24T09:00:00Z',
      updated_at: '2026-11-25T10:00:00Z',
      last_activity_at: '2026-11-25T10:00:00Z',
    },
    {
      id: 'task-interrupted',
      name: '实战路径查看',
      description: '可恢复的中断任务',
      status: 'INTERRUPTED',
      interrupt_kind: 'MANUAL',
      task_type: 'DEVELOPMENT',
      creator_id: 'u-collab',
      creator_name: '白板兜底协作者',
      requirement_ids: [],
      requirement_titles: [],
      repos: [],
      modules: [],
      primary_modules: [],
      files: [],
      added: 0,
      deleted: 0,
      created_at: '2026-11-23T09:00:00Z',
      updated_at: '2026-11-26T13:00:00Z',
      last_activity_at: '2026-11-05T11:00:00Z',
    },
  ]
}

function makeResponse(hasRepos: boolean): DashboardDioramaResponse {
  const repos = hasRepos
    ? [
        {
          id: 'repo-1',
          name: 'workspace-web',
          slug: 'workspace-web',
          branch: 'main',
          state: 'READY',
          color: '#0284c7',
          loc: 1200,
          file_count: 14,
          module_count: 3,
          available: true,
          modules: [
            {
              id: 'repo-1::src/views',
              repo_id: 'repo-1',
              name: 'src/views',
              loc: 1200,
              file_count: 14,
              commits: 4,
              added: 120,
              deleted: 20,
              recent_commits: [],
              files: [],
            },
          ],
        },
      ]
    : []

  const tasks = makeTasks().map(task => ({
    ...task,
    repos: hasRepos ? ['repo-1'] : [],
  }))

  const period = {
    days: 30,
    date_range: hasRepos ? ['2026-11-24', '2026-11-26'] : [],
    has_repositories: hasRepos,
    total_loc: hasRepos ? 1200 : 0,
    total_files: hasRepos ? 14 : 0,
    total_modules: hasRepos ? 3 : 0,
    total_commits: hasRepos ? 4 : 0,
    repos,
    tasks,
    timeline: hasRepos
      ? [
          {
            date: '2026-11-26',
            commit_count: 2,
            total_churn: 40,
            commits: [],
            module_heat: {},
            repo_heat: {},
          },
        ]
      : [],
  }

  return {
    ...period,
    workspace_id: hasRepos ? 'ws-repo' : 'ws-repoless',
    workspace_name: 'workspace',
    members: [
      { id: 'u-yk', display_name: 'yk', role: 'OWNER', color: '#0284c7' },
      { id: 'u-collab', display_name: '白板兜底协作者', role: 'DEVELOPER', color: '#059669' },
    ],
    generated_at: '2026-11-26T12:00:00Z',
    windows: hasRepos ? {} : { 14: { ...period, days: 14, tasks: tasks.slice(0, 2) } },
  }
}

function mountWorkbench(workspaceId: string, attachTo?: HTMLElement, access: DioramaAccess = null) {
  return mount(DioramaWorkbench, {
    props: { workspaceId, access },
    attachTo,
    global: {
      plugins: [createTestI18n()],
      directives: { loading: () => {} },
      stubs: {
        'el-button': { template: '<button><slot /></button>' },
        'el-input': {
          props: ['modelValue', 'size', 'clearable', 'placeholder'],
          emits: ['update:modelValue'],
          template: '<input :value="modelValue" @input="$emit(\'update:modelValue\', $event.target.value)" />',
        },
        'el-empty': { props: ['description'], template: '<div>{{ description }}<slot /></div>' },
        UserAvatar: { props: ['displayName'], template: '<span class="avatar-stub">{{ displayName }}</span>' },
      },
    },
  })
}

describe('DioramaWorkbench 3D spatial glass theater', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    apiGetMock.mockReset()
    pushMock.mockReset()
    listReviewsMock.mockReset()
    listReviewsMock.mockResolvedValue([])
    expertReviewsMock.mockReset()
    expertReviewsMock.mockResolvedValue([])
    postDecisionMock.mockReset()
    engineConstructMock.mockReset()
    engineDestroyMock.mockReset()
    engineDataMock.mockReset()
    engineConflictsMock.mockReset()
    engineConflictFocusMock.mockReset()
    engineFocusModulesMock.mockReset()
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('无仓工作区按接口顺序轮播活跃任务并支持侧栏预览', async () => {
    const response = makeResponse(false)
    apiGetMock.mockResolvedValueOnce({ data: response })
    apiGetMock.mockResolvedValueOnce({ data: { ...response, ...response.windows?.[14] } })
    const wrapper = mountWorkbench('ws-repoless')
    await flushPromises()
    await nextTick()

    expect(engineConstructMock).not.toHaveBeenCalled()
    expect(wrapper.find('canvas.diorama-canvas').exists()).toBe(false)
    expect(wrapper.find('.diorama-timeline').exists()).toBe(false)
    expect(wrapper.find('.search-box').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('绑定仓库')
    expect(wrapper.text()).not.toContain('0 仓')
    expect(wrapper.text()).not.toContain('建筑详情')

    const cards = wrapper.findAll('.spatial-card')
    expect(cards).toHaveLength(3)
    expect(cards[0].text()).toContain('OpenCode-资产同步验证')
    expect(cards[0].classes()).toContain('is-front')
    expect(cards[0].get('time').attributes('datetime')).toBe('2026-11-26T12:00:00Z')

    // 中断任务更新时间较晚，轮播仍遵循接口给出的活动顺序。
    vi.advanceTimersByTime(4600)
    await nextTick()
    expect(wrapper.findAll('.spatial-card')[1].classes()).toContain('is-front')

    // 右栏悬停任务预览会同步拉到前景并暂停轮播
    const inspectorCards = wrapper.findAll('.task-card')
    await inspectorCards[2].trigger('mouseenter')
    await nextTick()
    expect(wrapper.findAll('.spatial-card')[2].classes()).toContain('is-front')
    expect(wrapper.find('.hud-pause-pill').text()).toContain('交互预览中')

    const shortWindow = wrapper.findAll('.toolbar-row-top .seg-btn').find(btn => btn.text() === '14天')
    await shortWindow!.trigger('click')
    await flushPromises()
    await nextTick()
    expect(wrapper.get('.toolbar-row-top .seg-btn.is-active').text()).toBe('14天')
    expect(wrapper.findAll('.spatial-card')).toHaveLength(2)
    expect(wrapper.findAll('.task-card')).toHaveLength(2)
    expect(apiGetMock).toHaveBeenCalledTimes(2)
    expect(apiGetMock.mock.calls.map(([, config]) => config.params)).toEqual([
      { days: 30, refresh: false },
      { days: 14, refresh: false },
    ])

    wrapper.unmount()
  })

  it('授权后立即展示缓存，304 和同版本手动刷新保留时间轴与场景', async () => {
    const workspaceId = 'ws-conditional'
    const scope = dioramaScope('http://localhost:8000', 'test-user', workspaceId)
    const response = { ...makeResponse(true), workspace_id: workspaceId, version: 'a'.repeat(64) }
    response.timeline.unshift({ ...response.timeline[0], date: '2026-11-25' })
    apiGetMock.mockResolvedValueOnce({ status: 200, data: response })
    const initial = mountWorkbench(workspaceId)
    await flushPromises()
    initial.unmount()

    let finish!: (value: { status: number }) => void
    apiGetMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
    const wrapper = mountWorkbench(workspaceId)
    await flushPromises()
    expect(wrapper.find('canvas.diorama-canvas').exists()).toBe(false)
    expect(apiGetMock).toHaveBeenLastCalledWith(
      `/workspaces/${workspaceId}/dashboard/repo-diorama`,
      expect.objectContaining({ headers: { 'If-None-Match': `W/"${response.version}"` } }),
    )
    await wrapper.setProps({ access: { scope, allowed: true } })
    expect(wrapper.find('canvas.diorama-canvas').exists()).toBe(true)
    await wrapper.get('.diorama-timeline .play-btn').trigger('click')
    const rendered = engineDataMock.mock.calls.length

    finish({ status: 304 })
    await flushPromises()
    expect(engineDataMock).toHaveBeenCalledTimes(rendered)
    expect(wrapper.getComponent(DioramaTimelineBar).props()).toMatchObject({ dayIndex: 0, playing: true })

    apiGetMock.mockResolvedValueOnce({ status: 200, data: { ...response, generated_at: '2026-11-26T13:00:00Z' } })
    await wrapper.get('.refresh-btn').trigger('click')
    await flushPromises()
    expect(apiGetMock.mock.lastCall?.[1]).toMatchObject({ params: { days: 30, refresh: true }, headers: undefined })
    expect(engineDataMock).toHaveBeenCalledTimes(rendered)
    expect(wrapper.getComponent(DioramaTimelineBar).props()).toMatchObject({ dayIndex: 0, playing: true })
    wrapper.unmount()
    discardDiorama(scope)
  })

  it('撤销权限时清空缓存并忽略旧请求结果', async () => {
    const workspaceId = 'ws-revoked'
    const scope = dioramaScope('http://localhost:8000', 'test-user', workspaceId)
    const response = { ...makeResponse(true), workspace_id: workspaceId, version: 'b'.repeat(64) }
    apiGetMock.mockResolvedValueOnce({ status: 200, data: response })
    const initial = mountWorkbench(workspaceId)
    await flushPromises()
    initial.unmount()

    let finish!: (value: { status: number }) => void
    apiGetMock.mockImplementationOnce(() => new Promise(resolve => { finish = resolve }))
    const wrapper = mountWorkbench(workspaceId, undefined, { scope, allowed: true })
    await flushPromises()
    expect(wrapper.find('canvas.diorama-canvas').exists()).toBe(true)
    await wrapper.setProps({ access: { scope, allowed: false } })
    finish({ status: 304 })
    await flushPromises()
    expect(wrapper.find('canvas.diorama-canvas').exists()).toBe(false)
    wrapper.unmount()

    apiGetMock.mockResolvedValueOnce({ status: 200, data: response })
    const reopened = mountWorkbench(workspaceId)
    await flushPromises()
    expect(apiGetMock.mock.lastCall?.[1].headers).toBeUndefined()
    reopened.unmount()
    discardDiorama(scope)
  })

  it('有仓工作区可在 2.5D、俯视 与 剧场 视图之间切换', async () => {
    const response = makeResponse(true)
    response.timeline.unshift({ ...response.timeline[0], date: '2026-11-25' })
    apiGetMock.mockResolvedValue({ data: response })
    const wrapper = mountWorkbench('ws-repo')
    await flushPromises()
    await nextTick()

    expect(engineConstructMock).toHaveBeenCalledTimes(1)
    expect(wrapper.find('canvas.diorama-canvas').exists()).toBe(true)
    expect(wrapper.find('.diorama-timeline').exists()).toBe(true)
    expect(wrapper.find('.search-box').exists()).toBe(true)

    await wrapper.get('.search-box input').setValue('src/views')
    const matches = new Set(['repo-1::src/views'])
    expect(engineSearchMock).toHaveBeenLastCalledWith(matches)
    engineSearchMock.mockClear()

    await wrapper.get('.diorama-timeline .play-btn').trigger('click')
    expect(wrapper.getComponent(DioramaTimelineBar).props()).toMatchObject({ playing: true, dayIndex: 0 })

    const topBtn = wrapper.findAll('.seg-btn').find(btn => btn.text().includes('俯视'))
    await topBtn!.trigger('click')
    expect(engineEnableReposMock).not.toHaveBeenCalled()

    const theaterBtn = wrapper.findAll('.seg-btn').find(btn => btn.text().includes('剧场'))
    expect(theaterBtn).toBeDefined()
    await theaterBtn!.trigger('click')
    await nextTick()

    expect(engineDestroyMock).toHaveBeenCalledTimes(1)
    expect(wrapper.find('canvas.diorama-canvas').exists()).toBe(false)
    expect(wrapper.find('.diorama-timeline').exists()).toBe(false)
    expect(wrapper.find('.search-box').exists()).toBe(false)
    expect(wrapper.find('.spatial-stage').exists()).toBe(true)

    vi.advanceTimersByTime(1000)
    const view3dBtn = wrapper.findAll('.seg-btn').find(btn => btn.text().includes('2.5D'))
    await view3dBtn!.trigger('click')
    await nextTick()

    expect(engineConstructMock).toHaveBeenCalledTimes(2)
    expect(wrapper.find('canvas.diorama-canvas').exists()).toBe(true)
    expect(wrapper.find('.diorama-timeline').exists()).toBe(true)
    expect(wrapper.getComponent(DioramaTimelineBar).props()).toMatchObject({ playing: false, dayIndex: 0 })
    expect(engineSearchMock).toHaveBeenLastCalledWith(matches)

    wrapper.unmount()
  })

  it('固定超出六张卡片的任务后正确翻页，隐藏仓库后清理不可见的固定任务', async () => {
    const response = makeResponse(true)
    response.workspace_id = 'ws-repo-filter'
    response.repos.push({ ...response.repos[0], id: 'repo-2', name: '第二个仓库', modules: [] })
    response.tasks = Array.from({ length: 8 }, (_, i) => ({
      ...response.tasks[0],
      id: `task-${i + 1}`,
      name: `任务 ${i + 1}`,
      repos: [i === 7 ? 'repo-2' : 'repo-1'],
    }))
    apiGetMock.mockResolvedValue({ data: response })
    const wrapper = mountWorkbench(response.workspace_id)
    await flushPromises()

    await wrapper.findAll('.seg-btn').find(btn => btn.text().includes('剧场'))!.trigger('click')
    const frontTitle = () => wrapper.get('.spatial-card.is-front .card-title').text()
    await wrapper.findAll('.task-card')[7].trigger('click')
    expect(frontTitle()).toBe('任务 8')

    await wrapper.get('.nav-step-btn[title="下一条"]').trigger('click')
    expect(frontTitle()).toBe('任务 1')

    await wrapper.findAll('.task-card')[7].trigger('click')
    await wrapper.findAll('.repo-pill')[1].trigger('click')
    expect(wrapper.findAll('.task-card')).toHaveLength(7)
    expect(wrapper.find('.task-card.is-pinned').exists()).toBe(false)
    expect(frontTitle()).toBe('任务 1')
    expect(wrapper.get('.hud-counter').text()).toBe('1 / 6')

    vi.advanceTimersByTime(4500)
    await nextTick()
    expect(frontTitle()).toBe('任务 2')

    wrapper.unmount()
  })

  it('在按钮上保留空格键的原生操作', async () => {
    const response = { ...makeResponse(false), workspace_id: 'ws-keyboard' }
    apiGetMock.mockResolvedValue({ data: response })
    const wrapper = mountWorkbench(response.workspace_id, document.body)
    await flushPromises()

    const toggle = wrapper.get('button.toggle-chip')
    const buttonSpace = new KeyboardEvent('keydown', { key: ' ', bubbles: true, cancelable: true })
    toggle.element.dispatchEvent(buttonSpace)
    await nextTick()
    expect(buttonSpace.defaultPrevented).toBe(false)
    expect(toggle.attributes('aria-pressed')).toBe('true')

    const shortcut = new KeyboardEvent('keydown', { key: ' ', cancelable: true })
    window.dispatchEvent(shortcut)
    await nextTick()
    expect(shortcut.defaultPrevented).toBe(true)
    expect(toggle.attributes('aria-pressed')).toBe('false')

    wrapper.unmount()
  })

  it('4D 冲突验收双轨异步加载零重排、切时间窗零重拉，且支持检查器巡检与居中建筑', async () => {
    const response = makeResponse(true)
    response.workspace_id = 'ws-4d-repo'
    response.repos[0].modules[0].files = [
      {
        path: 'src/views/PriceView.vue',
        name: 'PriceView.vue',
        loc: 280,
        lang: 'vue',
        commits: 3,
        added: 45,
        deleted: 10,
        last_date: '2026-11-26',
        is_aggregate: false,
        file_count: 1,
      },
    ]
    apiGetMock
      .mockResolvedValueOnce({ data: response })
      .mockResolvedValueOnce({ data: { ...response, days: 14 } })
    listReviewsMock.mockResolvedValue([
      {
        version: 'rev-1',
        anchor: 'task-mid',
        question: '首单能否叠加满减与九折？',
        path: 'src/views/PriceView.vue',
        line: 42,
        phase: 'OPEN',
        mine: true,
        category: 'line',
        tasks: { 'task-mid': '自检验收-健康回执', 'task-newest': 'OpenCode-资产同步验证' },
      },
      {
        version: 'rev-2',
        anchor: 'task-interrupted',
        question: '是否保留超时降级重试？',
        path: 'src/views/RetryPanel.vue',
        line: 18,
        phase: 'DONE',
        mine: false,
        category: 'line',
        tasks: { 'task-interrupted': '实战路径查看' },
      },
    ])

    const wrapper = mountWorkbench('ws-4d-repo')
    await flushPromises()
    await nextTick()

    expect(listReviewsMock).toHaveBeenCalledTimes(1)
    expect(engineDataMock).not.toHaveBeenCalled()
    expect(engineConflictsMock).toHaveBeenCalled()
    const injected = engineConflictsMock.mock.lastCall?.[0]
    expect(injected).toHaveLength(2)
    expect(injected[0]).toMatchObject({
      version: 'rev-1',
      primaryModuleId: 'repo-1::src/views',
      shortFile: 'PriceView.vue',
    })

    // 切换 14 天窗口绝不重拉 /reviews
    const shortWindow = wrapper.findAll('.toolbar-row-top .seg-btn').find(btn => btn.text() === '14天')
    await shortWindow!.trigger('click')
    await flushPromises()
    await nextTick()
    expect(listReviewsMock).toHaveBeenCalledTimes(1)

    const dioramaCallsBeforeConflict = apiGetMock.mock.calls.length
    const setDataCallsBeforeConflict = engineDataMock.mock.calls.length

    // 切换到「冲突验收」4D 页签，验证 3 格仪表卡、焦点巡检卡与居中建筑
    const conflictTab = wrapper.findAll('.inspector-tab').find(tab => tab.text().includes('冲突验收'))
    expect(conflictTab?.text()).toContain('1')
    await conflictTab!.trigger('click')
    await nextTick()

    expect(wrapper.find('.conflict-panel-4d').exists()).toBe(true)
    expect(wrapper.find('.spotlight-question').text()).toContain('首单能否叠加满减与九折？')
    await wrapper.get('.locate-link-btn').trigger('click')
    await nextTick()
    expect(engineFocusModulesMock).toHaveBeenCalledWith(['repo-1::src/views'])
    expect(wrapper.find('.hud-focus-banner.is-conflict-banner').text()).toContain('PriceView.vue:42')

    // 冲突巡检与居中定位绝不触发 /repo-diorama 重载或 Treemap 几何重排
    expect(apiGetMock).toHaveBeenCalledTimes(dioramaCallsBeforeConflict)
    expect(engineDataMock).toHaveBeenCalledTimes(setDataCallsBeforeConflict)

    // 点击「打开裁决抽屉」懒加载抽屉，并验证仅拉取单条详情
    expertReviewsMock.mockResolvedValueOnce([
      {
        version: 'rev-1',
        anchor: 'task-mid',
        question: '首单能否叠加满减与九折？',
        path: 'src/views/PriceView.vue',
        line: 42,
        phase: 'OPEN',
        can_review: true,
        options: [],
      },
    ])
    await wrapper.get('.spotlight-primary-btn').trigger('click')
    await vi.dynamicImportSettled()
    await flushPromises()
    await nextTick()
    expect(expertReviewsMock).toHaveBeenCalledWith('rev-1')
    expect(apiGetMock).toHaveBeenCalledTimes(dioramaCallsBeforeConflict)
    expect(engineDataMock).toHaveBeenCalledTimes(setDataCallsBeforeConflict)

    wrapper.unmount()
  })

  it('无仓库 3D 剧场展示冲突验收页签，聚焦冲突同步拉起关联任务卡并高亮', async () => {
    const response = makeResponse(false)
    response.workspace_id = 'ws-4d-theater'
    apiGetMock.mockResolvedValue({ data: response })
    listReviewsMock.mockResolvedValue([
      {
        version: 'rev-md-1',
        anchor: 'task-interrupted',
        question: '「送达承诺」有多种写法，最终应如何表述？',
        path: '履约承诺.md',
        line: 3,
        phase: 'OPEN',
        mine: true,
        category: 'sentence',
        tasks: { 'task-interrupted': '实战路径查看' },
      },
    ])

    const wrapper = mountWorkbench('ws-4d-theater')
    await flushPromises()
    await nextTick()

    const conflictTab = wrapper.findAll('.inspector-tab').find(tab => tab.text().includes('冲突验收'))
    expect(conflictTab).toBeDefined()
    await conflictTab!.trigger('click')
    await nextTick()

    // 悬停队列条目时，3D 剧场自动将 task-interrupted 拉至前景并挂冲突高亮
    const indexRow = wrapper.get('.index-row')
    await indexRow.trigger('mouseenter')
    await nextTick()
    const frontCard = wrapper.get('.spatial-card.is-front')
    expect(frontCard.text()).toContain('实战路径查看')
    expect(frontCard.classes()).toContain('is-conflict-highlighted')
    expect(frontCard.find('.conflict-card-pill').text()).toContain('待验收')

    wrapper.unmount()
  })
})
