import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus'
import zh from '@/locales/zh.json'
import OpsStorageView from '../OpsStorageView.vue'
import type { StorageNodeSummary, StorageOverview } from '@/components/ops-storage/storageTypes'

const mocks = vi.hoisted(() => ({
  get: vi.fn(),
  post: vi.fn(),
  auth: { user: { id: 'admin-1', is_admin: true } },
}))

vi.mock('@/utils/api', () => ({
  default: { get: mocks.get, post: mocks.post },
  getApiServerUrl: () => '',
}))
vi.mock('@/stores/auth', () => ({ useAuthStore: () => mocks.auth }))

function makeNode(overrides: Partial<StorageNodeSummary> = {}): StorageNodeSummary {
  return {
    node_id: 'node-a',
    display_name: '上海节点',
    storage_strategy: 'worktree',
    status: 'enabled',
    health_status: 'healthy',
    online: true,
    workspace_count: 4,
    pending_workspace_count: 1,
    max_workspaces: 50,
    active_sessions: 2,
    max_concurrent_sessions: 10,
    hot_task_count: 1,
    disk_used_ratio: 0.4,
    disk_total_bytes: 1000,
    disk_used_bytes: 400,
    disk_free_bytes: 600,
    heat_score: 30,
    heat_level: 'low',
    error_code: null,
    ...overrides,
  }
}

function makeOverview(nodes: StorageNodeSummary[], requestedNodeId: string | null): StorageOverview {
  const selected = requestedNodeId
    ? nodes.find(node => node.node_id === requestedNodeId) ?? null
    : nodes.find(node => node.online) ?? nodes[0] ?? null
  const selectedId = selected?.node_id ?? null
  const online = Boolean(selected?.online)
  const strategy = selected?.storage_strategy ?? 'worktree'
  return {
    host_mode: 'agent',
    storage_strategy: strategy,
    automatic_hibernation: false,
    selected_node_id: selectedId,
    nodes: nodes.map(node => ({ ...node })),
    local: {
      volumes: [],
      directories: [],
      usage: {
        status: 'ready',
        scanned_at: 1_700_000_000,
        retry_after_seconds: 0,
        last_attempt_complete: true,
        basis: 'allocated',
      },
    },
    node: online && selected
      ? {
          status: 'online',
          node_id: selected.node_id,
          data_root: '/srv/workspaces',
          strategy: selected.storage_strategy,
          capacity: {
            total_bytes: 1000,
            used_bytes: 400,
            free_bytes: 600,
            used_percent: 40,
            gc_min_free_bytes: 100,
            inodes_total: 1000,
            inodes_used: 100,
            inodes_free: 900,
            status: 'healthy',
          },
          usage: {
            status: 'ready',
            scanned_at: 1_700_000_000,
            retry_after_seconds: 0,
            last_attempt_complete: true,
            basis: 'allocated',
          },
          tasks: { total: 3, hot: 1, cold: 2, provisioning: 0, cooling_or_waking: 0, retry_failed_count: 0 },
          hibernate_retries: [],
          hot_tasks: [],
          top_tasks: [],
          repositories: [],
          gc: { enabled: true, last_references_at: 1_700_000_000, last_cleanup_at: 1_700_000_000, deferred_reason: null },
          namespaces: {},
          previews: { active: 0, expired: 0, protected: 0, bytes: null },
          trash: { items: 0, expired: 0, bytes: null },
        }
      : selectedId
        ? { status: 'unreachable', error_code: 'WORKSPACE_AGENT_UNREACHABLE', node_id: selectedId }
        : { status: 'disabled' },
    database: { total: 3, server: 1, local: 2, running: 0 },
  }
}

let clusterNodes: StorageNodeSummary[] = []

function useCluster(nodes: StorageNodeSummary[]) {
  clusterNodes = nodes
  mocks.get.mockImplementation((url: string, config?: { params?: Record<string, unknown> }) => {
    if (url !== '/admin/storage/overview') return Promise.reject(new Error(`unexpected GET ${url}`))
    const requested = typeof config?.params?.node_id === 'string' ? config.params.node_id : null
    return Promise.resolve({ data: makeOverview(clusterNodes, requested) })
  })
  mocks.post.mockImplementation((url: string) => {
    if (url === '/admin/storage/collect') return Promise.resolve({ data: { status: 'completed' } })
    if (url === '/admin/storage/purge-expired') {
      return Promise.resolve({ data: { trash: { removed: 2, retained: 1 }, previews: { removed: 3, retained: 0 } } })
    }
    return Promise.resolve({ data: {} })
  })
}

function mountPage(options: { attachTo?: HTMLElement } = {}) {
  return mount(OpsStorageView, {
    ...(options.attachTo ? { attachTo: options.attachTo } : {}),
    global: {
      plugins: [createI18n({ legacy: false, locale: 'zh', messages: { zh } })],
      stubs: { teleport: true, RouterLink: true },
    },
  })
}

function overviewCalls() {
  return mocks.get.mock.calls.filter(([url]) => url === '/admin/storage/overview')
}

function lastOverviewParams(): Record<string, unknown> | undefined {
  const calls = overviewCalls()
  return calls[calls.length - 1]?.[1]?.params as Record<string, unknown> | undefined
}

describe('OpsStorageView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.auth.user.is_admin = true
    clusterNodes = []
  })

  it('renders node health, runtime status, composite heat and four load metrics in multi-node mode', async () => {
    useCluster([
      makeNode({
        node_id: 'node-a',
        display_name: '上海节点',
        storage_strategy: 'worktree',
        workspace_count: 4,
        pending_workspace_count: 1,
        max_workspaces: 50,
        active_sessions: 2,
        max_concurrent_sessions: 10,
        hot_task_count: 1,
        disk_used_ratio: 0.4,
        heat_score: 30,
        heat_level: 'low',
      }),
      makeNode({
        node_id: 'node-b',
        display_name: '北京节点',
        storage_strategy: 'xfs_reflink',
        status: 'draining',
        health_status: 'degraded',
        workspace_count: 8,
        pending_workspace_count: 2,
        max_workspaces: 20,
        active_sessions: 4,
        max_concurrent_sessions: 8,
        hot_task_count: 3,
        disk_used_ratio: 0.82,
        heat_score: 78,
        heat_level: 'high',
      }),
    ])
    const view = mountPage({ attachTo: document.body })
    await flushPromises()

    expect(overviewCalls()).toHaveLength(1)
    expect(view.get('[data-selected-node]').text()).toContain('上海节点')
    expect(view.get('[data-selected-node]').text()).toContain('node-a')
    expect(view.find('[data-single-node]').exists()).toBe(false)
    expect(view.find('.node-switcher-grid').exists()).toBe(true)

    const cardA = view.get('.node-card[data-node-id="node-a"]')
    expect(cardA.attributes('aria-pressed')).toBe('true')
    expect(cardA.attributes('data-status')).toBe('enabled')
    expect(cardA.attributes('data-health')).toBe('healthy')
    expect(cardA.attributes('data-heat')).toBe('low')
    expect(cardA.text()).toContain('上海节点')
    expect(cardA.text()).toContain('node-a')
    expect(cardA.text()).toContain('worktree')
    expect(cardA.text()).toContain('启用')
    expect(cardA.text()).toContain('在线')
    expect(cardA.text()).toContain('低 · 30')
    expect(cardA.text()).toContain('5 / 50')
    expect(cardA.text()).toContain('2 / 10')
    expect(cardA.text()).toContain('40%')
    expect(cardA.get('[data-metric="workspaces"]').text()).toContain('工作区配额')
    expect(cardA.get('[data-metric="sessions"]').text()).toContain('活跃会话')
    expect(cardA.get('[data-metric="disk"]').text()).toContain('磁盘占用')
    expect(cardA.get('[data-metric="hot_tasks"]').text()).toContain('热任务')
    expect(cardA.get('[data-metric="hot_tasks"]').text()).toContain('1')

    const cardB = view.get('.node-card[data-node-id="node-b"]')
    expect(cardB.attributes('aria-pressed')).toBe('false')
    expect(cardB.attributes('data-status')).toBe('draining')
    expect(cardB.attributes('data-health')).toBe('degraded')
    expect(cardB.attributes('data-heat')).toBe('high')
    expect(cardB.text()).toContain('北京节点')
    expect(cardB.text()).toContain('node-b')
    expect(cardB.text()).toContain('xfs_reflink')
    expect(cardB.text()).toContain('排空')
    expect(cardB.text()).toContain('降级')
    expect(cardB.text()).toContain('高 · 78')
    expect(cardB.text()).toContain('10 / 20')
    expect(cardB.text()).toContain('4 / 8')
    expect(cardB.text()).toContain('82%')
    expect(cardB.get('[data-metric="hot_tasks"]').text()).toContain('3')

    const grid = view.get('.node-switcher-grid')
    ;(cardA.element as HTMLButtonElement).focus()
    await grid.trigger('keydown', { key: 'ArrowRight' })
    expect(document.activeElement).toBe(cardB.element)
    await grid.trigger('keydown', { key: 'Home' })
    expect(document.activeElement).toBe(cardA.element)

    view.unmount()
    document.body.innerHTML = ''
  })

  it('switches node with node_id and sends the selected node_id for collect and purge actions', async () => {
    useCluster([
      makeNode({ node_id: 'node-a', display_name: '上海节点' }),
      makeNode({ node_id: 'node-b', display_name: '北京节点' }),
    ])
    const successSpy = vi.spyOn(ElMessage, 'success').mockImplementation((() => undefined) as never)
    const view = mountPage()
    await flushPromises()

    await view.get('.node-card[data-node-id="node-b"]').trigger('click')
    await flushPromises()
    expect(lastOverviewParams()).toEqual({ node_id: 'node-b' })
    expect(view.get('.node-card[data-node-id="node-b"]').attributes('aria-pressed')).toBe('true')
    expect(view.get('.node-card[data-node-id="node-a"]').attributes('aria-pressed')).toBe('false')
    expect(view.get('[data-selected-node]').text()).toContain('北京节点')
    expect(view.get('[data-card-node]').text()).toContain('北京节点')
    expect(view.get('[data-card-node]').text()).toContain('node-b')

    await view.get('[data-action="collect"]').trigger('click')
    await flushPromises()
    expect(view.get('.modal-emphasis-label').text()).toBe('目标节点')
    expect(view.get('.modal-emphasis-value').text()).toBe('北京节点')
    const callsBeforeCollect = overviewCalls().length
    await view.get('.confirm-btn').trigger('click')
    await flushPromises()
    expect(mocks.post).toHaveBeenCalledWith(
      '/admin/storage/collect',
      undefined,
      expect.objectContaining({ params: { node_id: 'node-b' }, timeout: 0 }),
    )
    expect(successSpy).toHaveBeenCalledWith(expect.stringContaining('北京节点'))
    expect(overviewCalls().length).toBeGreaterThan(callsBeforeCollect)
    expect(lastOverviewParams()).toEqual({ node_id: 'node-b' })

    await view.get('.purge-btn').trigger('click')
    await flushPromises()
    expect(view.get('.modal-emphasis-label').text()).toBe('目标节点')
    expect(view.get('.modal-emphasis-value').text()).toBe('北京节点')
    await view.get('.confirm-btn').trigger('click')
    await flushPromises()
    expect(mocks.post).toHaveBeenCalledWith(
      '/admin/storage/purge-expired',
      undefined,
      expect.objectContaining({ params: { node_id: 'node-b' }, timeout: 0 }),
    )
    expect(successSpy).toHaveBeenCalledWith(expect.stringContaining('北京节点'))
    expect(lastOverviewParams()).toEqual({ node_id: 'node-b' })
    successSpy.mockRestore()
    view.unmount()
  })

  it('shows an offline node clearly, disables online-only actions, and still lets admins switch to a healthy node', async () => {
    useCluster([
      makeNode({
        node_id: 'node-a',
        display_name: '离线节点',
        status: 'enabled',
        health_status: 'unhealthy',
        online: false,
        error_code: 'WORKSPACE_AGENT_UNREACHABLE',
        heat_level: 'critical',
        heat_score: 95,
      }),
      makeNode({ node_id: 'node-b', display_name: '健康节点', heat_level: 'medium', heat_score: 44 }),
    ])
    const view = mountPage()
    await flushPromises()
    expect(view.get('[data-selected-node]').text()).toContain('健康节点')

    await view.get('.node-card[data-node-id="node-a"]').trigger('click')
    await flushPromises()
    expect(lastOverviewParams()).toEqual({ node_id: 'node-a' })
    const offlineCard = view.get('.node-card[data-node-id="node-a"]')
    expect(offlineCard.attributes('aria-pressed')).toBe('true')
    expect(offlineCard.attributes('data-offline')).toBe('true')
    expect(offlineCard.attributes('data-health')).toBe('offline')
    expect(offlineCard.text()).toContain('离线')
    expect(offlineCard.text()).toContain('WORKSPACE_AGENT_UNREACHABLE')
    const offlineNotice = view.get('[data-offline-notice]')
    expect(offlineNotice.text()).toContain('离线节点 当前离线')
    expect(offlineNotice.text()).toContain('WORKSPACE_AGENT_UNREACHABLE')
    expect(view.get('[data-selected-node]').text()).toContain('离线节点')
    expect(view.get('.node-state').attributes('data-status')).toBe('unreachable')
    expect(view.get('[data-action="collect"]').attributes('disabled')).toBeDefined()
    expect(view.get('[data-action="scan"]').attributes('disabled')).toBeDefined()
    expect(view.find('[data-node-unavailable]').text()).toContain('离线节点')
    expect(view.find('.purge-btn').exists()).toBe(false)

    await view.get('.node-card[data-node-id="node-b"]').trigger('click')
    await flushPromises()
    expect(lastOverviewParams()).toEqual({ node_id: 'node-b' })
    expect(view.find('[data-offline-notice]').exists()).toBe(false)
    expect(view.get('.node-state').attributes('data-status')).toBe('online')
    const collect = view.get('[data-action="collect"]')
    expect(collect.attributes('disabled')).toBeUndefined()
    expect(view.get('[data-action="scan"]').attributes('disabled')).toBeUndefined()

    await collect.trigger('click')
    await flushPromises()
    expect(view.get('.modal-emphasis-value').text()).toBe('健康节点')
    await view.get('.confirm-btn').trigger('click')
    await flushPromises()
    expect(mocks.post).toHaveBeenCalledWith(
      '/admin/storage/collect',
      undefined,
      expect.objectContaining({ params: { node_id: 'node-b' }, timeout: 0 }),
    )
    view.unmount()
  })

  it('keeps a compact single-node summary without rendering the multi-node switcher grid', async () => {
    useCluster([
      makeNode({
        node_id: 'node-solo',
        display_name: '单节点',
        workspace_count: 4,
        pending_workspace_count: 1,
        max_workspaces: 50,
        active_sessions: 2,
        max_concurrent_sessions: 10,
        hot_task_count: 3,
        disk_used_ratio: 0.4,
        heat_score: 15,
        heat_level: 'low',
      }),
    ])
    const view = mountPage()
    await flushPromises()

    const summary = view.get('.node-switcher-single[data-single-node]')
    expect(view.find('.node-switcher-grid').exists()).toBe(false)
    expect(view.findAll('.node-card[aria-pressed]')).toHaveLength(0)
    expect(summary.text()).toContain('单节点')
    expect(summary.text()).toContain('node-solo')
    expect(summary.text()).toContain('启用')
    expect(summary.text()).toContain('在线')
    expect(summary.text()).toContain('低 · 15')
    expect(summary.text()).toContain('5 / 50')
    expect(summary.text()).toContain('2 / 10')
    expect(summary.text()).toContain('40%')
    expect(summary.get('[data-metric="hot_tasks"]').text()).toContain('3')
    expect(view.get('[data-card-node]').text()).toContain('单节点')
    expect(view.get('[data-card-node]').text()).toContain('node-solo')

    await view.get('[data-action="collect"]').trigger('click')
    await flushPromises()
    expect(view.get('.modal-emphasis-value').text()).toBe('单节点')
    await view.get('.confirm-btn').trigger('click')
    await flushPromises()
    expect(mocks.post).toHaveBeenCalledWith(
      '/admin/storage/collect',
      undefined,
      expect.objectContaining({ params: { node_id: 'node-solo' }, timeout: 0 }),
    )
    view.unmount()
  })

  it('disables online-only actions when the single node is offline and marks it offline', async () => {
    useCluster([
      makeNode({
        node_id: 'node-solo',
        display_name: '离线单节点',
        health_status: 'unhealthy',
        online: false,
        error_code: 'WORKSPACE_AGENT_UNREACHABLE',
      }),
    ])
    const view = mountPage()
    await flushPromises()
    const summary = view.get('.node-switcher-single[data-single-node]')
    expect(summary.attributes('data-offline')).toBe('true')
    expect(summary.text()).toContain('离线')
    expect(view.get('[data-action="collect"]').attributes('disabled')).toBeDefined()
    expect(view.get('[data-action="scan"]').attributes('disabled')).toBeDefined()
    expect(view.find('[data-node-unavailable]').text()).toContain('离线单节点')
    expect(view.find('[data-offline-notice]').exists()).toBe(false)
    view.unmount()
  })
})
