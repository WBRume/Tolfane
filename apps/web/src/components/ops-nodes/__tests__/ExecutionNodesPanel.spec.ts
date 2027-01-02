import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import ExecutionNodeFormModal from '@/components/ops-nodes/ExecutionNodeFormModal.vue'
import { makeConnectionTestResult, makeExecutionNode } from '@/components/ops-nodes/__tests__/fixtures'
import ExecutionNodesPanel from '../ExecutionNodesPanel.vue'

const mocks = vi.hoisted(() => ({
  get: vi.fn(),
  post: vi.fn(),
  put: vi.fn(),
  patch: vi.fn(),
  delete: vi.fn(),
  auth: { user: { id: 'admin', is_admin: true } },
}))

vi.mock('@/utils/api', () => ({
  default: {
    get: mocks.get,
    post: mocks.post,
    put: mocks.put,
    patch: mocks.patch,
    delete: mocks.delete,
  },
  getApiServerUrl: () => '',
}))
vi.mock('@/stores/auth', () => ({ useAuthStore: () => mocks.auth }))

function mountPanel() {
  return mount(ExecutionNodesPanel, {
    global: {
      plugins: [createI18n({ legacy: false, locale: 'zh', messages: { zh } })],
      stubs: { teleport: true },
    },
  })
}

function activeConfirm(view: ReturnType<typeof mountPanel>) {
  return view.findAllComponents(ConfirmActionModal).find(component => component.props('show'))
}

describe('ExecutionNodesPanel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.auth.user.is_admin = true
    mocks.get.mockResolvedValue({ data: { items: [makeExecutionNode()], total: 1 } })
    mocks.patch.mockResolvedValue({ data: makeExecutionNode({ status: 'draining', revision: 4 }) })
    mocks.delete.mockResolvedValue({ data: { node_id: 'node-a', deleted: true } })
    mocks.post.mockResolvedValue({ data: makeConnectionTestResult() })
    mocks.put.mockResolvedValue({ data: makeExecutionNode() })
  })

  it('blocks non-admin access and makes no API requests', async () => {
    mocks.auth.user.is_admin = false
    const view = mountPanel()
    await flushPromises()
    expect(view.find('.mgmt-readonly-banner').exists()).toBe(true)
    expect(mocks.get).not.toHaveBeenCalled()
    expect(view.find('[data-node-id]').exists()).toBe(false)
    view.unmount()
  })

  it('renders the compact panel header, health, runtime status, endpoints, quota usage and heat', async () => {
    const healthy = makeExecutionNode()
    const degraded = makeExecutionNode({
      id: 'id-2',
      node_id: 'node-b',
      display_name: '北京节点',
      description: '边缘节点',
      storage_strategy: 'xfs_reflink',
      status: 'draining',
      revision: 5,
      workspace_agent_url: 'https://agent-b.example.test:8443/agent',
      opencode_url: 'https://opencode-b.example.test/oc',
      workspace_agent_timeout_seconds: 120,
      max_workspaces: 100,
      max_concurrent_sessions: 20,
      usage: {
        workspace_count: 2,
        pending_workspace_count: 1,
        active_sessions: 5,
        active_jobs: 6,
        pending_deletions: 0,
        disk_used_ratio: 0.82,
      },
      heat: {
        heat_score: 78,
        heat_level: 'high',
        workspace_usage_ratio: 0.03,
        session_usage_ratio: 0.25,
        disk_used_ratio: 0.82,
        hot_task_count: 5,
      },
      health: {
        ...makeExecutionNode().health,
        node_id: 'node-b',
        health_status: 'degraded',
        workspace_agent_ok: false,
        opencode_ok: true,
        workspace_agent_error_code: 'WORKSPACE_AGENT_AUTH_FAILED',
        workspace_agent_error: '工作区执行节点鉴权失败。',
        latency_ms: 180,
      },
      can_delete: false,
      delete_block_reason: '执行节点仍在使用中，无法删除：关联工作区 2 个',
    })
    mocks.get.mockResolvedValue({ data: { items: [healthy, degraded], total: 2 } })

    const view = mountPanel()
    await flushPromises()

    expect(view.get('.nodes-panel-head h3').text()).toBe('执行节点池')
    expect(view.find('.nodes-panel-head [data-action="refresh"]').exists()).toBe(true)
    expect(view.find('.nodes-panel-head [data-action="create"]').exists()).toBe(true)
    expect(mocks.get).toHaveBeenCalledWith(
      '/admin/execution-nodes',
      expect.objectContaining({ params: { refresh_health: false } }),
    )
    const rowA = view.get('[data-node-id="node-a"]')
    expect(rowA.text()).toContain('上海节点')
    expect(rowA.text()).toContain('node-a')
    expect(rowA.get('[data-status="enabled"]').text()).toContain('启用')
    expect(rowA.get('[data-health="healthy"]').text()).toContain('健康')
    expect(rowA.get('[data-strategy="worktree"]').text()).toContain('worktree')
    expect(rowA.text()).toContain('https://agent-a.example.test')
    expect(rowA.text()).toContain('https://opencode-a.example.test')
    expect(rowA.text()).toContain('5 / 50')
    expect(rowA.text()).toContain('已用 4 · 预占 1')
    expect(rowA.text()).toContain('2 / 10')
    expect(rowA.get('[data-heat="medium"]').text()).toContain('中')
    expect(rowA.get('[data-heat="medium"]').text()).toContain('52')
    expect(rowA.get('[data-endpoint="agent"]').text()).toContain('Agent')
    expect(rowA.get('[data-endpoint="agent"]').text()).toContain('正常')
    expect(rowA.get('[data-endpoint="opencode"]').text()).toContain('OpenCode')
    expect(rowA.get('[data-endpoint="opencode"]').text()).toContain('正常')

    const rowB = view.get('[data-node-id="node-b"]')
    expect(rowB.get('[data-status="draining"]').text()).toContain('排空')
    expect(rowB.get('[data-health="degraded"]').text()).toContain('降级')
    expect(rowB.get('[data-strategy="xfs_reflink"]').text()).toContain('xfs_reflink')
    expect(rowB.text()).toContain('https://agent-b.example.test:8443/agent')
    expect(rowB.text()).toContain('https://opencode-b.example.test/oc')
    expect(rowB.text()).toContain('3 / 100')
    expect(rowB.get('[data-endpoint="agent"]').text()).toContain('失败')
    expect(rowB.get('[data-endpoint="opencode"]').text()).toContain('正常')
    expect(rowB.get('[data-heat="high"]').text()).toContain('高')
    expect(rowB.get('[data-heat="high"]').text()).toContain('78')

    expect(view.get('[data-kpi="total"] .kpi-value').text()).toBe('2')
    expect(view.get('[data-kpi="healthy"] .kpi-value').text()).toBe('1')
    expect(view.get('[data-kpi="workspaces"] .kpi-value').text()).toBe('8 / 150')
    expect(view.get('[data-kpi="sessions"] .kpi-value').text()).toBe('7 / 30')
    view.unmount()
  })

  it('requests immediate health probes and emits changed after refreshing status', async () => {
    const view = mountPanel()
    await flushPromises()
    expect(view.emitted('changed')).toBeUndefined()
    mocks.get.mockClear()
    await view.get('[data-action="refresh"]').trigger('click')
    await flushPromises()
    expect(mocks.get).toHaveBeenCalledWith(
      '/admin/execution-nodes',
      expect.objectContaining({ params: { refresh_health: true } }),
    )
    expect(view.emitted('changed')).toHaveLength(1)
    view.unmount()
  })

  it('confirms draining, disabled and enabled switches, patches status with revision and emits changed', async () => {
    mocks.get.mockResolvedValue({ data: { items: [makeExecutionNode({ status: 'enabled', revision: 3 })], total: 1 } })
    mocks.patch
      .mockResolvedValueOnce({ data: makeExecutionNode({ status: 'draining', revision: 4 }) })
      .mockResolvedValueOnce({ data: makeExecutionNode({ status: 'disabled', revision: 5 }) })
      .mockResolvedValueOnce({ data: makeExecutionNode({ status: 'enabled', revision: 6 }) })

    const view = mountPanel()
    await flushPromises()

    await view.get('[data-node-id="node-a"] [data-action="status"][data-target="draining"]').trigger('click')
    let modal = activeConfirm(view)
    expect(modal).toBeTruthy()
    expect(modal!.props('title')).toContain('排空')
    expect(modal!.props('message')).toContain('不中断存量')
    expect(mocks.patch).not.toHaveBeenCalled()
    modal!.vm.$emit('confirm')
    await flushPromises()
    expect(mocks.patch).toHaveBeenNthCalledWith(1, '/admin/execution-nodes/node-a/status', {
      status: 'draining',
      revision: 3,
    })
    expect(view.find('[data-node-id="node-a"] [data-status="draining"]').exists()).toBe(true)
    expect(view.emitted('changed')).toHaveLength(1)

    await view.get('[data-node-id="node-a"] [data-action="status"][data-target="disabled"]').trigger('click')
    modal = activeConfirm(view)
    expect(modal).toBeTruthy()
    expect(modal!.props('message')).toContain('只读访问')
    expect(modal!.props('message')).toContain('运行中会话对账')
    modal!.vm.$emit('confirm')
    await flushPromises()
    expect(mocks.patch).toHaveBeenNthCalledWith(2, '/admin/execution-nodes/node-a/status', {
      status: 'disabled',
      revision: 4,
    })
    expect(view.find('[data-node-id="node-a"] [data-status="disabled"]').exists()).toBe(true)
    expect(view.emitted('changed')).toHaveLength(2)

    await view.get('[data-node-id="node-a"] [data-action="status"][data-target="enabled"]').trigger('click')
    modal = activeConfirm(view)
    expect(modal).toBeTruthy()
    expect(modal!.props('title')).toContain('启用')
    modal!.vm.$emit('confirm')
    await flushPromises()
    expect(mocks.patch).toHaveBeenNthCalledWith(3, '/admin/execution-nodes/node-a/status', {
      status: 'enabled',
      revision: 5,
    })
    expect(view.find('[data-node-id="node-a"] [data-status="enabled"]').exists()).toBe(true)
    expect(view.emitted('changed')).toHaveLength(3)
    view.unmount()
  })

  it('refuses protected nodes and surfaces 409 EXECUTION_NODE_IN_USE details', async () => {
    const protectedNode = makeExecutionNode({
      id: 'id-2',
      node_id: 'node-b',
      display_name: '受保护节点',
      can_delete: false,
      delete_block_reason: '执行节点仍在使用中，无法删除：关联工作区 2 个',
    })
    const busyNode = makeExecutionNode({
      id: 'id-3',
      node_id: 'node-c',
      display_name: '占用节点',
      can_delete: true,
      delete_block_reason: null,
      revision: 9,
    })
    mocks.get.mockResolvedValue({ data: { items: [protectedNode, busyNode], total: 2 } })
    mocks.delete.mockRejectedValueOnce({
      response: {
        status: 409,
        data: {
          detail: {
            code: 'EXECUTION_NODE_IN_USE',
            message: '执行节点仍在使用中，无法删除。',
            details: {
              workspace_count: 2,
              pending_workspace_count: 1,
              active_jobs: 3,
              pending_deletions: 0,
            },
          },
        },
      },
    })

    const view = mountPanel()
    await flushPromises()

    expect(view.get('[data-node-id="node-b"] [data-delete-blocked="true"]').attributes('title'))
      .toContain('关联工作区 2 个')
    await view.get('[data-node-id="node-b"] [data-action="delete"]').trigger('click')
    await flushPromises()
    expect(mocks.delete).not.toHaveBeenCalled()
    expect(activeConfirm(view)).toBeUndefined()
    expect(view.get('.nodes-notice').text()).toContain('关联工作区 2 个')

    await view.get('[data-node-id="node-c"] [data-action="delete"]').trigger('click')
    const modal = activeConfirm(view)
    expect(modal).toBeTruthy()
    modal!.vm.$emit('confirm')
    await flushPromises()
    expect(mocks.delete).toHaveBeenCalledWith('/admin/execution-nodes/node-c')
    const notice = view.get('.nodes-notice').text()
    expect(notice).toContain('关联工作区 2 个')
    expect(notice).toContain('创建中工作区 1 个')
    expect(notice).toContain('活跃作业 3 个')
    expect(view.find('[data-node-id="node-c"]').exists()).toBe(true)
    expect(view.emitted('changed')).toBeUndefined()
    view.unmount()
  })

  it('deletes an idle node after confirmation and emits changed', async () => {
    const view = mountPanel()
    await flushPromises()

    await view.get('[data-node-id="node-a"] [data-action="delete"]').trigger('click')
    expect(mocks.delete).not.toHaveBeenCalled()
    const modal = activeConfirm(view)
    expect(modal).toBeTruthy()
    expect(modal!.props('message')).toContain('node-a')
    modal!.vm.$emit('confirm')
    await flushPromises()
    expect(mocks.delete).toHaveBeenCalledWith('/admin/execution-nodes/node-a')
    expect(view.find('[data-node-id="node-a"]').exists()).toBe(false)
    expect(view.get('[data-kpi="total"] .kpi-value').text()).toBe('0')
    expect(view.emitted('changed')).toHaveLength(1)
    view.unmount()
  })

  it('runs a row connectivity test, renders diagnostics and emits changed', async () => {
    mocks.post.mockResolvedValue({
      data: makeConnectionTestResult({
        ok: false,
        health_status: 'degraded',
        workspace_agent: {
          ok: true,
          error_code: null,
          error: null,
          identity: {
            node_id: 'node-a',
            strategy: 'worktree',
            data_root: '/srv/workspaces',
            path_style: 'posix',
          },
          capacity: { total: 1024, used: 512, free: 512 },
        },
        opencode: {
          ok: false,
          error_code: 'OPENCODE_AUTH_FAILED',
          error: 'OpenCode 服务鉴权失败。',
        },
        latency_ms: 88,
        last_checked_at: '2026-12-02T01:02:03Z',
      }),
    })
    const view = mountPanel()
    await flushPromises()

    await view.get('[data-node-id="node-a"] [data-action="test"]').trigger('click')
    await flushPromises()
    expect(mocks.post).toHaveBeenCalledWith('/admin/execution-nodes/test-connection', {
      existing_node_id: 'node-a',
    })
    const diagnostics = view.get('[data-test-row="node-a"]')
    expect(diagnostics.get('[data-diagnostic-overall]').text()).toContain('降级')
    expect(diagnostics.get('[data-diagnostic="workspace-agent"]').text()).toContain('node-a')
    expect(diagnostics.get('[data-diagnostic="workspace-agent"]').text()).toContain('/srv/workspaces')
    expect(diagnostics.get('[data-diagnostic="opencode"]').text()).toContain('OPENCODE_AUTH_FAILED')
    expect(diagnostics.get('[data-diagnostic="opencode"]').text()).toContain('OpenCode 鉴权失败')
    expect(view.find('[data-node-id="node-a"] [data-health="degraded"]').exists()).toBe(true)
    expect(view.emitted('changed')).toHaveLength(1)
    view.unmount()
  })

  it('opens the create and edit form modals', async () => {
    const view = mountPanel()
    await flushPromises()
    const form = () => view.getComponent(ExecutionNodeFormModal)
    expect(form().props('show')).toBe(false)

    await view.get('[data-action="create"]').trigger('click')
    expect(form().props('show')).toBe(true)
    expect(form().props('node')).toBeNull()

    form().vm.$emit('close')
    await flushPromises()
    expect(form().props('show')).toBe(false)

    await view.get('[data-node-id="node-a"] [data-action="edit"]').trigger('click')
    expect(form().props('show')).toBe(true)
    expect(form().props('node')).toMatchObject({ node_id: 'node-a' })
    view.unmount()
  })

  it('emits changed after a node is saved from the form modal', async () => {
    const view = mountPanel()
    await flushPromises()

    await view.get('[data-action="create"]').trigger('click')
    const created = makeExecutionNode({
      id: 'id-new',
      node_id: 'node-new',
      display_name: '新节点',
      revision: 1,
    })
    view.getComponent(ExecutionNodeFormModal).vm.$emit('saved', created)
    await flushPromises()

    expect(view.find('[data-node-id="node-new"]').exists()).toBe(true)
    expect(view.getComponent(ExecutionNodeFormModal).props('show')).toBe(false)
    expect(view.emitted('changed')).toHaveLength(1)
    view.unmount()
  })
})
