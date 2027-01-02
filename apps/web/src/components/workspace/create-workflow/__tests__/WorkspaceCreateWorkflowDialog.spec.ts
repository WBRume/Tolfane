import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import WorkspaceCreateWorkflowDialog from '../WorkspaceCreateWorkflowDialog.vue'
import type { WorkspaceExecutionNodeItem, WorkspaceExecutionNodeListResponse } from '@/types/executionNode'

const mocks = vi.hoisted(() => ({
  get: vi.fn(),
  post: vi.fn(),
  auth: { user: { is_admin: true } },
  config: { projectProductManagementEnabled: false, workspaceRootConfigured: true, loaded: true, load: vi.fn() },
  listRepositories: vi.fn(),
  getRepoGroupTree: vi.fn(),
}))

vi.mock('@/utils/api', () => ({ default: { get: mocks.get, post: mocks.post } }))
vi.mock('@/services/managementApi', () => ({
  listRepositories: mocks.listRepositories, getRepoGroupTree: mocks.getRepoGroupTree,
  getProject: vi.fn(), getProjectRepoSet: vi.fn(), listProjects: vi.fn(),
}))
vi.mock('@/stores/systemConfig', () => ({ useSystemConfigStore: () => mocks.config }))
vi.mock('@/stores/auth', () => ({ useAuthStore: () => mocks.auth }))
vi.mock('vue-i18n', () => ({
  useI18n: () => ({
    t: (key: string) => (
      key === 'ops_nodes.agent_backends.opencode'
        ? 'OpenCode'
        : key === 'ops_nodes.agent_backends.dsh'
          ? 'DSH'
          : key
    ),
    te: () => true,
  }),
}))
vi.mock('element-plus', () => ({ ElMessage: { error: vi.fn(), success: vi.fn() } }))

const path = '/data/workspaces/Script workspace-20261206-2'

function makeNode(overrides: Partial<WorkspaceExecutionNodeItem> = {}): WorkspaceExecutionNodeItem {
  return {
    node_id: 'node-a',
    display_name: '上海节点',
    description: '主构建节点',
    storage_strategy: 'worktree',
    status: 'enabled',
    health_status: 'healthy',
    workspace_agent_ok: true,
    supported_backends: ['opencode'],
    agents: {
      opencode: { ok: true, error_code: null },
    },
    workspace_count: 4,
    pending_workspace_count: 1,
    max_workspaces: 50,
    active_sessions: 2,
    max_concurrent_sessions: 10,
    heat_score: 32,
    heat_level: 'low',
    disk_used_ratio: 0.4,
    selectable: true,
    disabled_reason_code: null,
    ...overrides,
  }
}

function useNodes(items: WorkspaceExecutionNodeItem[], overrides: Partial<WorkspaceExecutionNodeListResponse> = {}) {
  const data: WorkspaceExecutionNodeListResponse = {
    items,
    total: overrides.total ?? items.length,
    selectable_count: overrides.selectable_count ?? items.filter(item => item.selectable).length,
  }
  mocks.get.mockImplementation((url: string) => {
    if (url === '/workspaces/execution-nodes') return Promise.resolve({ data })
    return Promise.reject(new Error(`unexpected GET ${url}`))
  })
}

function mountDialog() {
  return mount(WorkspaceCreateWorkflowDialog, {
    props: { show: true },
    global: { mocks: { $t: (key: string) => key }, stubs: { RouterLink: true } },
  })
}

async function fillBasic(wrapper: ReturnType<typeof mountDialog>) {
  const inputs = wrapper.findAll('input')
  expect(inputs).toHaveLength(3)
  await inputs[0]!.setValue('Script workspace')
  await inputs[1]!.setValue('Automation')
  await inputs[2]!.setValue('Scripts')
}

async function fillAndWaitPreflight(wrapper: ReturnType<typeof mountDialog>, body: Record<string, unknown> = { name: 'Script workspace' }) {
  await fillBasic(wrapper)
  await vi.waitFor(() => expect(mocks.post).toHaveBeenCalledWith('/workspaces/preflight', body, expect.anything()))
  await vi.waitFor(() => expect(wrapper.text()).toContain(path))
}

function createdPayload() {
  const call = mocks.post.mock.calls.find(([url]) => url === '/workspaces')
  return call?.[1] as Record<string, unknown> | undefined
}

describe('WorkspaceCreateWorkflowDialog', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.auth.user.is_admin = true
    mocks.config.workspaceRootConfigured = true
    useNodes([])
    mocks.post.mockImplementation((url: string) => Promise.resolve({ data: url.endsWith('/preflight')
      ? {
          workspace_root_configured: true,
          name_blocked: false,
          resolved_project_path: path,
          path_auto_suffixed: true,
          target_node_id: 'node-a',
          resolved_node_id: 'node-a',
          resolved_node_name: '上海节点',
          allocation_mode: 'auto',
        }
      : { job_id: 'job-empty-workspace' } }))
    mocks.config.load.mockResolvedValue(undefined)
    mocks.listRepositories.mockResolvedValue({ items: [], total: 0 })
    mocks.getRepoGroupTree.mockResolvedValue({ items: [] })
  })

  it('previews an allocated path and queues a repository-free workspace without sending a path', async () => {
    const wrapper = mountDialog()
    await fillBasic(wrapper)
    await vi.waitFor(() => expect(wrapper.text()).toContain(path))
    expect(wrapper.text()).toContain('workspace_create.path_suffixed')

    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_repos')
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()

    expect(mocks.post).toHaveBeenCalledWith('/workspaces', {
      name: 'Script workspace', description: undefined, project_name: 'Automation', product_name: 'Scripts', repositories: [],
    })
    expect(wrapper.emitted('created')).toEqual([['job-empty-workspace']])
    wrapper.unmount()
  })

  it('blocks duplicate names without offering a continuation', async () => {
    mocks.post.mockResolvedValue({ data: { name_conflict: true, name_blocked: true, resolved_project_path: null } })
    const wrapper = mountDialog()
    await fillBasic(wrapper)
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(wrapper.get('[role="alert"]').text()).toContain('workspace_create.name_blocked')
    expect(wrapper.get('button.btn-primary').attributes('disabled')).toBeDefined()
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_basic')
    expect(mocks.post).not.toHaveBeenCalledWith('/workspaces', expect.anything())
    wrapper.unmount()
  })

  it('never renders a path preview for a regular creator', async () => {
    mocks.auth.user.is_admin = false
    const wrapper = mountDialog()
    await fillBasic(wrapper)
    await vi.waitFor(() => expect(mocks.post).toHaveBeenCalledWith('/workspaces/preflight', { name: 'Script workspace' }, expect.anything()))
    await flushPromises()
    expect(wrapper.text()).not.toContain(path)
    expect(wrapper.find('.wf-path-preview').exists()).toBe(false)
    wrapper.unmount()
  })

  it.each([true, false])('requires the configured root, admin=%s', async (isAdmin) => {
    mocks.config.workspaceRootConfigured = false
    mocks.auth.user.is_admin = isAdmin
    const wrapper = mountDialog()
    await fillBasic(wrapper)
    expect(wrapper.get('[role="alert"]').text()).toContain(isAdmin ? 'root_required_admin' : 'root_required_user')
    expect(wrapper.find('router-link-stub[to="/config/system/root"]').exists()).toBe(isAdmin)
    expect(wrapper.get('button.btn-primary').attributes('disabled')).toBeDefined()
    expect(mocks.post).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('hides node selection when no execution nodes are registered', async () => {
    useNodes([])
    const wrapper = mountDialog()
    await flushPromises()
    expect(wrapper.find('[data-execution-node-selector]').exists()).toBe(false)
    expect(wrapper.find('[data-multi-node]').exists()).toBe(false)
    expect(wrapper.find('[data-single-node]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('shows a compact auto-assigned summary for a single healthy node', async () => {
    useNodes([makeNode({ node_id: 'node-solo', display_name: '单节点' })])
    const wrapper = mountDialog()
    await flushPromises()
    const summary = wrapper.get('[data-single-node]')
    expect(summary.attributes('data-auto-selected')).toBe('true')
    expect(summary.text()).toContain('workspace_create.node_selector.single_summary')
    expect(summary.text()).toContain('node-solo')
    expect(summary.text()).toContain('workspace_create.node_selector.auto')
    expect(summary.text()).toContain('workspace_create.node_selector.health.healthy')
    expect(summary.text()).toContain('workspace_create.node_selector.quota_value')
    expect(summary.text()).toContain('workspace_create.node_selector.sessions_value')
    expect(wrapper.find('[data-multi-node]').exists()).toBe(false)
    expect(wrapper.find('[data-option="auto"]').exists()).toBe(false)

    await summary.get('[data-node-toggle]').trigger('click')
    expect(wrapper.get('[data-option="auto"]').attributes('aria-selected')).toBe('true')
    expect(wrapper.find('[data-node-id="node-solo"]').exists()).toBe(true)

    await fillAndWaitPreflight(wrapper)
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_repos')
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(mocks.post).toHaveBeenCalledWith('/workspaces/preflight', { name: 'Script workspace' }, expect.anything())
    expect(createdPayload()).toEqual({
      name: 'Script workspace', description: undefined, project_name: 'Automation', product_name: 'Scripts', repositories: [],
    })
    expect(wrapper.emitted('created')).toEqual([['job-empty-workspace']])
    wrapper.unmount()
  })

  it('defaults to auto and forwards a manually chosen target_node_id to preflight and creation', async () => {
    useNodes([
      makeNode({ node_id: 'node-a', display_name: '上海节点' }),
      makeNode({
        node_id: 'node-b',
        display_name: '北京节点',
        supported_backends: ['opencode', 'dsh'],
        agents: { opencode: { ok: true, error_code: null }, dsh: { ok: true, error_code: null } },
        workspace_count: 8,
        active_sessions: 4,
        heat_score: 48,
        heat_level: 'medium',
      }),
    ])
    const wrapper = mountDialog()
    await flushPromises()
    expect(wrapper.find('[data-multi-node]').exists()).toBe(true)
    expect(wrapper.get('[data-node-trigger]').text()).toContain('workspace_create.node_selector.auto')
    expect(wrapper.get('[data-node-trigger]').text()).toContain('workspace_create.node_selector.auto_hint')
    expect(wrapper.get('[data-node-trigger]').text()).toContain('2 / 2')

    await wrapper.get('[data-node-trigger]').trigger('click')
    expect(wrapper.get('.node-option[data-node-id="node-a"] [data-engines]').text()).toBe('OpenCode')
    expect(wrapper.get('.node-option[data-node-id="node-b"] [data-engines]').text()).toBe('OpenCode / DSH')
    await wrapper.get('[data-node-trigger]').trigger('click')

    await fillAndWaitPreflight(wrapper)
    expect(mocks.post).toHaveBeenCalledWith('/workspaces/preflight', { name: 'Script workspace' }, expect.anything())

    await wrapper.get('[data-node-trigger]').trigger('click')
    expect(wrapper.get('[data-option="auto"]').attributes('aria-selected')).toBe('true')
    await wrapper.get('[data-node-id="node-b"]').trigger('click')
    await vi.waitFor(() => expect(mocks.post).toHaveBeenCalledWith(
      '/workspaces/preflight',
      { name: 'Script workspace', target_node_id: 'node-b' },
      expect.anything(),
    ))
    await vi.waitFor(() => expect(wrapper.get('[data-node-trigger]').text()).toContain('北京节点'))
    await vi.waitFor(() => expect(wrapper.text()).toContain(path))

    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_repos')
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(createdPayload()).toEqual({
      name: 'Script workspace',
      description: undefined,
      project_name: 'Automation',
      product_name: 'Scripts',
      repositories: [],
      target_node_id: 'node-b',
    })
    wrapper.unmount()
  })

  it('greys out draining, disabled, unhealthy and quota-full nodes with reasons and never selects them', async () => {
    useNodes([
      makeNode({ node_id: 'node-ok', display_name: '可用节点' }),
      makeNode({
        node_id: 'node-draining', display_name: '排空节点', status: 'draining',
        selectable: false, disabled_reason_code: 'NODE_DRAINING',
      }),
      makeNode({
        node_id: 'node-disabled', display_name: '禁用节点', status: 'disabled', health_status: 'unknown',
        selectable: false, disabled_reason_code: 'NODE_DISABLED',
      }),
      makeNode({
        node_id: 'node-offline', display_name: '离线节点', health_status: 'unhealthy',
        selectable: false, disabled_reason_code: 'NODE_UNHEALTHY',
      }),
      makeNode({
        node_id: 'node-full', display_name: '满配额节点', workspace_count: 50, pending_workspace_count: 0,
        selectable: false, disabled_reason_code: 'NODE_WORKSPACE_QUOTA_EXCEEDED',
      }),
      makeNode({
        node_id: 'node-no-agent', display_name: '缺引擎节点',
        supported_backends: ['dsh'], agents: { dsh: { ok: true, error_code: null } },
        selectable: false, disabled_reason_code: 'NODE_AGENT_UNCONFIGURED',
      }),
    ])
    const wrapper = mountDialog()
    await flushPromises()
    await fillBasic(wrapper)
    await vi.waitFor(() => expect(wrapper.text()).toContain(path))
    await wrapper.get('[data-node-trigger]').trigger('click')

    const expected = [
      ['node-draining', 'NODE_DRAINING'],
      ['node-disabled', 'NODE_DISABLED'],
      ['node-offline', 'NODE_UNHEALTHY'],
      ['node-full', 'NODE_WORKSPACE_QUOTA_EXCEEDED'],
      ['node-no-agent', 'NODE_AGENT_UNCONFIGURED'],
    ] as const
    for (const [nodeId, code] of expected) {
      const option = wrapper.get(`.node-option[data-node-id="${nodeId}"]`)
      expect(option.attributes('disabled')).toBeDefined()
      expect(option.attributes('aria-disabled')).toBe('true')
      expect(option.attributes('data-selectable')).toBe('false')
      expect(option.text()).toContain(`workspace_create.node_selector.reasons.${code}`)
      expect(option.find('.reason-tag').attributes('data-reason-code')).toBe(code)
      await option.trigger('click')
    }
    await flushPromises()
    expect(mocks.post).not.toHaveBeenCalledWith('/workspaces/preflight', expect.objectContaining({ target_node_id: expect.any(String) }), expect.anything())
    expect(wrapper.get('.node-option[data-node-id="node-ok"]').attributes('disabled')).toBeUndefined()
    wrapper.unmount()
  })

  it('blocks continuing when all registered nodes are unavailable', async () => {
    useNodes([
      makeNode({ node_id: 'node-draining', display_name: '排空节点', status: 'draining', selectable: false, disabled_reason_code: 'NODE_DRAINING' }),
      makeNode({ node_id: 'node-full', display_name: '满配额节点', workspace_count: 50, selectable: false, disabled_reason_code: 'NODE_WORKSPACE_QUOTA_EXCEEDED' }),
    ], { selectable_count: 0 })
    const wrapper = mountDialog()
    await flushPromises()
    await fillBasic(wrapper)
    const banner = wrapper.get('[data-node-unavailable]')
    expect(banner.text()).toContain('workspace_create.node_selector.unavailable_title')
    expect(banner.text()).toContain('workspace_create.node_selector.reasons.NODE_DRAINING')
    expect(banner.text()).toContain('workspace_create.node_selector.reasons.NODE_WORKSPACE_QUOTA_EXCEEDED')
    expect(wrapper.find('[data-node-trigger]').exists()).toBe(false)
    expect(wrapper.get('button.btn-primary').attributes('disabled')).toBeDefined()
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_basic')
    expect(mocks.post).not.toHaveBeenCalledWith('/workspaces', expect.anything())
    wrapper.unmount()
  })

  it('blocks continuing when the only node is unavailable and shows its reason', async () => {
    useNodes([
      makeNode({ node_id: 'node-only', display_name: '唯一节点', status: 'enabled', health_status: 'unhealthy', selectable: false, disabled_reason_code: 'NODE_UNHEALTHY' }),
    ], { selectable_count: 0 })
    const wrapper = mountDialog()
    await flushPromises()
    await fillBasic(wrapper)
    const banner = wrapper.get('[data-node-unavailable]')
    expect(banner.text()).toContain('唯一节点')
    expect(banner.text()).toContain('node-only')
    expect(banner.text()).toContain('workspace_create.node_selector.reasons.NODE_UNHEALTHY')
    expect(wrapper.find('[data-single-node]').exists()).toBe(false)
    expect(wrapper.get('button.btn-primary').attributes('disabled')).toBeDefined()
    wrapper.unmount()
  })

  it('returns to step 0 and refreshes nodes when creation rejects with a node error code', async () => {
    useNodes([
      makeNode({ node_id: 'node-a', display_name: '上海节点' }),
      makeNode({ node_id: 'node-b', display_name: '北京节点' }),
    ])
    mocks.post.mockImplementation((url: string, body: Record<string, unknown>) => {
      if (url === '/workspaces') {
        return Promise.reject({ response: { data: { code: 'NODE_DRAINING', detail: '执行节点正在排空，暂不接受新工作区。' } } })
      }
      return Promise.resolve({ data: {
        workspace_root_configured: true,
        name_blocked: false,
        resolved_project_path: path,
        path_auto_suffixed: true,
        target_node_id: body?.target_node_id ?? 'node-a',
        resolved_node_id: body?.target_node_id ?? 'node-a',
        resolved_node_name: body?.target_node_id === 'node-b' ? '北京节点' : '上海节点',
        allocation_mode: body?.target_node_id ? 'manual' : 'auto',
      } })
    })
    const wrapper = mountDialog()
    await flushPromises()
    await fillAndWaitPreflight(wrapper)
    await wrapper.get('[data-node-trigger]').trigger('click')
    await wrapper.get('[data-node-id="node-b"]').trigger('click')
    await vi.waitFor(() => expect(mocks.post).toHaveBeenCalledWith(
      '/workspaces/preflight',
      { name: 'Script workspace', target_node_id: 'node-b' },
      expect.anything(),
    ))
    await vi.waitFor(() => expect(wrapper.text()).toContain(path))
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_repos')

    const nodeRequestsBefore = mocks.get.mock.calls.filter(([url]) => url === '/workspaces/execution-nodes').length
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()

    expect(createdPayload()).toEqual(expect.objectContaining({ target_node_id: 'node-b' }))
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_basic')
    expect(wrapper.get('.wf-node-notice').text()).toContain('workspace_create.node_selector.reasons.NODE_DRAINING')
    expect(wrapper.emitted('created')).toBeUndefined()
    const nodeRequestsAfter = mocks.get.mock.calls.filter(([url]) => url === '/workspaces/execution-nodes').length
    expect(nodeRequestsAfter).toBeGreaterThan(nodeRequestsBefore)
    wrapper.unmount()
  })

  it('stays on step 0 with a notice when preflight fails with a node error code', async () => {
    useNodes([
      makeNode({ node_id: 'node-a', display_name: '上海节点' }),
      makeNode({ node_id: 'node-b', display_name: '北京节点' }),
    ])
    mocks.post.mockImplementation((url: string, body: Record<string, unknown>) => {
      if (url === '/workspaces/preflight' && body?.target_node_id === 'node-b') {
        return Promise.reject({ response: { data: { code: 'NODE_UNHEALTHY', detail: '执行节点当前不健康，暂不可用。' } } })
      }
      return Promise.resolve({ data: {
        workspace_root_configured: true,
        name_blocked: false,
        resolved_project_path: path,
        path_auto_suffixed: true,
        target_node_id: 'node-a',
        resolved_node_id: 'node-a',
        resolved_node_name: '上海节点',
        allocation_mode: body?.target_node_id ? 'manual' : 'auto',
      } })
    })
    const wrapper = mountDialog()
    await flushPromises()
    await fillAndWaitPreflight(wrapper)
    await wrapper.get('[data-node-trigger]').trigger('click')
    await wrapper.get('[data-node-id="node-b"]').trigger('click')
    await vi.waitFor(() => expect(wrapper.find('.wf-node-notice').exists()).toBe(true))
    const nodeRequestsBefore = mocks.get.mock.calls.filter(([url]) => url === '/workspaces/execution-nodes').length
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_basic')
    expect(wrapper.get('.wf-node-notice').text()).toContain('workspace_create.node_selector.reasons.NODE_UNHEALTHY')
    const nodeRequestsAfter = mocks.get.mock.calls.filter(([url]) => url === '/workspaces/execution-nodes').length
    expect(nodeRequestsAfter).toBeGreaterThan(nodeRequestsBefore)
    wrapper.unmount()
  })
})
