import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import BaseSelect from '@/components/BaseSelect.vue'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import ExecutionNodeFormModal from '@/components/ops-nodes/ExecutionNodeFormModal.vue'
import { makeConnectionTestResult, makeExecutionNode } from '@/components/ops-nodes/__tests__/fixtures'
import AgentExecutionCenter from '../AgentExecutionCenter.vue'
import { featureConfigApi } from '@/services/featureConfigApi'
import type { Capability, FeatureConfig, FeatureField } from '@/services/featureConfigApi'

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

const field = (key: string, label: string, overrides: Partial<FeatureField> = {}): FeatureField => ({
  key,
  label,
  kind: 'text',
  value: '',
  has_value: false,
  source: 'environment',
  options: [],
  minimum: 0,
  maximum: 4096,
  hint: '',
  ...overrides,
})

function agentConfig(engine: 'opencode' | 'dsh' = 'opencode', overrides: Partial<FeatureConfig> = {}): FeatureConfig {
  return {
    feature: 'agent',
    title: 'Agent 与执行节点',
    revision: 2,
    configured: true,
    managed_by_execution_nodes: true,
    execution_node_count: 2,
    fields: [
      field('backend', '默认 Agent 后端', {
        kind: 'select',
        value: engine,
        has_value: true,
        options: ['opencode', 'dsh', 'claude-code', 'mock'],
      }),
      field('opencode_url', 'OpenCode 服务地址', {
        kind: 'url',
        value: 'http://old-global:4097',
        has_value: true,
        visible_when: { backend: ['opencode'] },
      }),
      field('opencode_username', 'OpenCode 用户名', {
        value: 'opencode',
        has_value: true,
        visible_when: { backend: ['opencode'] },
      }),
      field('opencode_password', 'OpenCode 密码', {
        kind: 'secret',
        visible_when: { backend: ['opencode'] },
      }),
      field('dsh_url', 'DSH Web Host 地址', {
        kind: 'url',
        value: 'http://dsh-global:3080',
        has_value: true,
        visible_when: { backend: ['dsh'] },
      }),
      field('dsh_browser_token', 'DSH 浏览器令牌', {
        kind: 'secret',
        value: '********',
        has_value: true,
        visible_when: { backend: ['dsh'] },
      }),
      field('dsh_browser_cookie', 'DSH 会话 Cookie', {
        kind: 'secret',
        visible_when: { backend: ['dsh'] },
      }),
    ],
    ...overrides,
  }
}

function agentCapability(overrides: Partial<Capability> = {}): Capability {
  return {
    feature: 'agent',
    title: 'Agent 与执行节点',
    status: 'READY',
    mode: 'opencode',
    explanation: 'OpenCode 执行节点集群在线健康（2/2 个启用节点健康，共 2 个节点）',
    guidance: '可在下方执行节点池中动态维护节点、热切换排空或测试连通性',
    facts: {},
    checked_at: '2026-12-02T00:00:00Z',
    ...overrides,
  }
}

function makeService(
  engine: 'opencode' | 'dsh' = 'opencode',
  capability = agentCapability(engine === 'dsh' ? { mode: 'dsh' } : {}),
  configOverrides: Partial<FeatureConfig> = {},
) {
  return {
    feature: 'agent',
    title: 'Agent 与执行节点',
    config: agentConfig(engine, configOverrides),
    capability,
  }
}

function mountCenter(service = makeService()) {
  return mount(AgentExecutionCenter, {
    props: { service, serviceLoading: false },
    global: {
      plugins: [createI18n({ legacy: false, locale: 'zh', messages: { zh } })],
      stubs: { teleport: true, 'el-tooltip': true },
    },
  })
}

async function selectEngine(view: ReturnType<typeof mountCenter>, engine: string) {
  view.getComponent(BaseSelect).vm.$emit('update:modelValue', engine)
  await view.vm.$nextTick()
}

function activeConfirm(view: ReturnType<typeof mountCenter>) {
  return view.findAllComponents(ConfirmActionModal).find(component => component.props('show'))
}

describe('AgentExecutionCenter', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.auth.user.is_admin = true
    mocks.get.mockResolvedValue({ data: { items: [makeExecutionNode()], total: 1 } })
    mocks.patch.mockResolvedValue({ data: makeExecutionNode({ status: 'draining', revision: 4 }) })
    mocks.delete.mockResolvedValue({ data: { node_id: 'node-a', deleted: true } })
    mocks.post.mockResolvedValue({ data: makeConnectionTestResult() })
    mocks.put.mockResolvedValue({ data: makeExecutionNode() })
  })

  it('blocks non-admin access and makes no execution node API requests', async () => {
    mocks.auth.user.is_admin = false
    const view = mountCenter()
    await flushPromises()
    expect(view.find('.mgmt-readonly-banner').exists()).toBe(true)
    expect(mocks.get).not.toHaveBeenCalled()
    expect(mocks.post).not.toHaveBeenCalled()
    expect(view.find('[data-node-id]').exists()).toBe(false)
    expect(view.find('[data-testid="agent-execution-center"]').exists()).toBe(false)
    view.unmount()
  })

  it('fuses all-healthy node pool data into the header status and subtitle', async () => {
    const second = makeExecutionNode({
      id: 'id-2',
      node_id: 'node-b',
      display_name: '北京节点',
      health: { ...makeExecutionNode().health, node_id: 'node-b' },
    })
    mocks.get.mockResolvedValue({ data: { items: [makeExecutionNode(), second], total: 2 } })
    const view = mountCenter()
    await flushPromises()

    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('READY')
    expect(view.get('[data-testid="header-mode"]').text()).toBe('OpenCode v2 Server')
    expect(view.get('[data-testid="header-subtitle"]').text()).toBe('2/2 个启用节点在线健康 · 共 2 个节点')
    expect(view.get('[data-testid="engine-desc"]').text())
      .toContain('托管工作区与会话按配额与健康态调度至下方执行节点池；单节点地址配置已由各执行节点独立承载')
    expect(view.find('.reset-config').exists()).toBe(false)
    expect(view.text()).not.toContain('恢复环境配置')
    expect(view.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(view.findAll('[data-action="create"]')).toHaveLength(1)
    expect(view.find('[data-testid="legacy-notice"]').exists()).toBe(false)
    view.unmount()
  })

  it('reports partially degraded clusters with live summary and alert guidance', async () => {
    const degraded = makeExecutionNode({
      id: 'id-2',
      node_id: 'node-b',
      display_name: '北京节点',
      health: {
        ...makeExecutionNode().health,
        node_id: 'node-b',
        health_status: 'degraded',
        workspace_agent_ok: false,
        workspace_agent_error_code: 'WORKSPACE_AGENT_AUTH_FAILED',
        workspace_agent_error: '工作区执行节点鉴权失败。',
      },
    })
    mocks.get.mockResolvedValue({ data: { items: [makeExecutionNode(), degraded], total: 2 } })
    const view = mountCenter()
    await flushPromises()

    expect(view.get('[data-testid="header-status"]').text()).toContain('部分异常')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('DEGRADED')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('1/2 个启用节点在线健康，部分启用节点降级或离线 · 共 2 个节点')
    const alert = view.get('[data-alert="cluster"]')
    expect(alert.text()).toContain('有 1 个启用节点异常')
    expect(alert.text()).toContain('降级 1')
    expect(alert.text()).toContain('行内测试连接')
    view.unmount()
  })

  it('reports unavailable clusters when no healthy enabled node remains', async () => {
    const unhealthy = makeExecutionNode({
      health: {
        ...makeExecutionNode().health,
        health_status: 'unhealthy',
        workspace_agent_ok: false,
        opencode_ok: false,
      },
    })
    mocks.get.mockResolvedValue({ data: { items: [unhealthy], total: 1 } })
    const view = mountCenter()
    await flushPromises()

    expect(view.get('[data-testid="header-status"]').text()).toContain('不可用')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('UNAVAILABLE')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('没有可用的健康启用节点 · 启用 1 个，共 1 个节点')
    expect(view.get('[data-alert="cluster"]').text()).toContain('离线 1')
    view.unmount()
  })

  it('falls back to capability.status while nodes are loading, then switches to live cluster state', async () => {
    let resolveList!: (value: unknown) => void
    mocks.get.mockReturnValueOnce(new Promise(resolve => { resolveList = resolve }))
    const view = mountCenter()
    await view.vm.$nextTick()

    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toContain('OpenCode 执行节点集群在线健康（2/2 个启用节点健康，共 2 个节点）')
    resolveList({ data: { items: [], total: 0 } })
    await flushPromises()

    expect(view.get('[data-testid="header-status"]').text()).toContain('不可用')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toContain('暂未注册执行节点 · 新增执行节点后即可调度托管工作区')
    view.unmount()
  })

  it('uses the single header refresh action to trigger both node probes and capability refresh', async () => {
    const view = mountCenter()
    await flushPromises()
    expect(view.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(view.find('[data-action="test-config"]').exists()).toBe(false)
    expect(view.find('[data-action="save-config"]').exists()).toBe(false)
    expect(view.text()).not.toContain('保存并应用')
    expect(view.emitted('refresh-capability')).toBeUndefined()

    mocks.get.mockClear()
    await view.get('[data-action="refresh"]').trigger('click')
    expect(view.emitted('refresh-capability')).toHaveLength(1)
    expect(mocks.get).toHaveBeenCalledWith(
      '/admin/execution-nodes',
      expect.objectContaining({ params: { refresh_health: true } }),
    )
    await flushPromises()
    expect(view.get('[data-action="refresh"]').text()).toContain('刷新状态')
    view.unmount()
  })

  it('shows inline save and cancel when switching a saved DSH engine back to OpenCode', async () => {
    const view = mountCenter(makeService('dsh'))
    await flushPromises()

    expect(view.get('[data-testid="header-mode"]').text()).toBe('DSH')
    expect(view.find('[data-action="test-config"]').exists()).toBe(true)
    expect(view.find('[data-action="save-config"]').exists()).toBe(true)
    expect(view.find('[data-action="save-engine"]').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(true)

    await selectEngine(view, 'opencode')
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(false)
    expect(view.find('[data-action="refresh"]').exists()).toBe(true)
    expect(view.get('[data-action="save-engine"]').text()).toBe('保存引擎切换')
    expect(view.find('[data-action="cancel-engine"]').exists()).toBe(true)

    await view.get('[data-action="cancel-engine"]').trigger('click')
    expect(view.find('[data-action="save-engine"]').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(true)

    await selectEngine(view, 'opencode')
    const updatedConfig = agentConfig('opencode')
    const saveSpy = vi.spyOn(featureConfigApi, 'save').mockResolvedValue({
      data: { config: updatedConfig, applied: true, message: '' },
    } as Awaited<ReturnType<typeof featureConfigApi.save>>)
    try {
      await view.get('[data-action="save-engine"]').trigger('click')
      await flushPromises()
      expect(saveSpy).toHaveBeenCalledWith('agent', { revision: 2, values: { backend: 'opencode' } })
      const savedEvents = view.emitted('saved')
      expect(savedEvents).toHaveLength(1)
      expect(savedEvents![0]![0]).toEqual(updatedConfig)
      expect(savedEvents![0]![1]).toBe(true)
    } finally {
      saveSpy.mockRestore()
    }
    view.unmount()
  })

  it('never renders restore-environment settings or deprecated single-node OpenCode fields', async () => {
    const view = mountCenter()
    await flushPromises()

    expect(view.find('.reset-config').exists()).toBe(false)
    expect(view.text()).not.toContain('恢复环境配置')
    expect(view.find('#feature-agent-opencode_url').exists()).toBe(false)
    expect(view.find('#feature-agent-opencode_username').exists()).toBe(false)
    expect(view.find('#feature-agent-opencode_password').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_browser_token').exists()).toBe(false)
    expect(view.find('[data-section="agent-engine"]').exists()).toBe(true)
    expect(view.find('#feature-agent-backend').exists()).toBe(true)

    await selectEngine(view, 'dsh')
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(true)
    expect(view.find('#feature-agent-dsh_browser_token').exists()).toBe(true)
    expect(view.find('#feature-agent-dsh_browser_cookie').exists()).toBe(true)
    expect(view.find('#feature-agent-opencode_url').exists()).toBe(false)
    expect(view.get('[data-testid="engine-desc"]').text()).toContain('DSH Web Host 引擎通过下方地址与凭据直连')

    await selectEngine(view, 'opencode')
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(false)
    expect(view.find('#feature-agent-opencode_url').exists()).toBe(false)
    expect(view.find('[data-action="refresh"]').exists()).toBe(true)
    expect(view.find('[data-action="save-config"]').exists()).toBe(false)
    view.unmount()
  })

  it('tests draft DSH settings, supports secret clear and confirms address changes before saving', async () => {
    const view = mountCenter()
    await flushPromises()
    await selectEngine(view, 'dsh')

    await view.get('#feature-agent-dsh_url').setValue('http://dsh-new:3080')
    await view.get('#feature-agent-dsh_browser_token').setValue('new-token')
    expect(view.get('[data-field="dsh_browser_token"]').text()).toContain('保存后使用新凭据。')

    await view.get('#feature-agent-dsh_browser_cookie').setValue('temp-cookie')
    const cookieField = view.get('[data-field="dsh_browser_cookie"]')
    await cookieField.get('[data-action="clear-secret"]').trigger('click')
    expect(cookieField.text()).toContain('保存后清除凭据，环境值也将被覆盖。')

    const expectedPatch = {
      revision: 2,
      values: {
        backend: 'dsh',
        dsh_url: 'http://dsh-new:3080',
        dsh_browser_token: 'new-token',
        dsh_browser_cookie: '',
      },
    }
    const testSpy = vi.spyOn(featureConfigApi, 'test').mockResolvedValue({
      data: agentCapability({ status: 'READY', mode: 'dsh', explanation: 'DSH Web Host 连接成功', guidance: '' }),
    } as Awaited<ReturnType<typeof featureConfigApi.test>>)
    const saveSpy = vi.spyOn(featureConfigApi, 'save').mockResolvedValue({
      data: { config: agentConfig('dsh'), applied: true, message: '' },
    } as Awaited<ReturnType<typeof featureConfigApi.save>>)
    try {
      await view.get('[data-action="test-config"]').trigger('click')
      await flushPromises()
      expect(testSpy).toHaveBeenCalledWith('agent', expectedPatch)
      const result = view.get('[data-testid="test-result"]')
      expect(result.text()).toContain('已就绪')
      expect(result.text()).toContain('DSH Web Host 连接成功')

      await view.get('[data-action="save-config"]').trigger('click')
      await flushPromises()
      expect(saveSpy).not.toHaveBeenCalled()
      const modal = activeConfirm(view)
      expect(modal).toBeTruthy()
      expect(modal!.props('title')).toContain('确认更换 Agent 服务地址')
      expect(modal!.props('message')).toContain('OpenCode / DSH 服务切换')
      modal!.vm.$emit('confirm')
      await flushPromises()
      expect(saveSpy).toHaveBeenCalledWith('agent', expectedPatch)
      expect(view.emitted('saved')).toHaveLength(1)
    } finally {
      testSpy.mockRestore()
      saveSpy.mockRestore()
    }
    view.unmount()
  })

  it('renders the fused header, KPI strip and full node table without a duplicate pool heading', async () => {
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

    const view = mountCenter()
    await flushPromises()

    expect(view.findAll('h3').map(heading => heading.text())).not.toContain('执行节点池')
    expect(view.find('.nodes-panel-head').exists()).toBe(false)
    expect(view.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(view.findAll('[data-action="create"]')).toHaveLength(1)
    expect(view.get('.panel-heading h3').text()).toBe('执行节点列表')
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-subtitle"]').text()).toBe('1/1 个启用节点在线健康 · 共 2 个节点')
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

  it('confirms status switches, patches revisions, emits refresh-capability and keeps header status live', async () => {
    mocks.get.mockResolvedValue({ data: { items: [makeExecutionNode({ status: 'enabled', revision: 3 })], total: 1 } })
    mocks.patch
      .mockResolvedValueOnce({ data: makeExecutionNode({ status: 'draining', revision: 4 }) })
      .mockResolvedValueOnce({ data: makeExecutionNode({ status: 'disabled', revision: 5 }) })
      .mockResolvedValueOnce({ data: makeExecutionNode({ status: 'enabled', revision: 6 }) })

    const view = mountCenter()
    await flushPromises()
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')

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
    expect(view.get('[data-testid="header-status"]').text()).toContain('不可用')
    expect(view.emitted('refresh-capability')).toHaveLength(1)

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
    expect(view.emitted('refresh-capability')).toHaveLength(2)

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
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.emitted('refresh-capability')).toHaveLength(3)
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

    const view = mountCenter()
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
    expect(view.emitted('refresh-capability')).toBeUndefined()
    view.unmount()
  })

  it('deletes an idle node after confirmation and updates KPIs and header status immediately', async () => {
    const view = mountCenter()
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
    expect(view.get('[data-testid="header-status"]').text()).toContain('不可用')
    expect(view.get('[data-testid="header-subtitle"]').text()).toContain('暂未注册执行节点')
    expect(view.emitted('refresh-capability')).toHaveLength(1)
    view.unmount()
  })

  it('runs a row connectivity test, renders diagnostics, updates header and emits refresh-capability', async () => {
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
    const view = mountCenter()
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
    expect(view.get('[data-testid="header-status"]').text()).toContain('不可用')
    expect(view.find('[data-alert="cluster"]').exists()).toBe(true)
    expect(view.emitted('refresh-capability')).toHaveLength(1)
    view.unmount()
  })

  it('opens create and edit form modals and updates header status after a node is saved', async () => {
    mocks.get.mockResolvedValue({ data: { items: [], total: 0 } })
    const view = mountCenter()
    await flushPromises()
    expect(view.get('[data-testid="header-status"]').text()).toContain('不可用')
    const form = () => view.getComponent(ExecutionNodeFormModal)
    expect(form().props('show')).toBe(false)

    await view.get('[data-action="create"]').trigger('click')
    expect(form().props('show')).toBe(true)
    expect(form().props('node')).toBeNull()

    form().vm.$emit('close')
    await flushPromises()
    expect(form().props('show')).toBe(false)

    await view.get('[data-action="create"]').trigger('click')
    const created = makeExecutionNode({
      id: 'id-new',
      node_id: 'node-new',
      display_name: '新节点',
      revision: 1,
    })
    form().vm.$emit('saved', created)
    await flushPromises()

    expect(view.find('[data-node-id="node-new"]').exists()).toBe(true)
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-subtitle"]').text()).toBe('1/1 个启用节点在线健康 · 共 1 个节点')
    expect(form().props('show')).toBe(false)
    expect(view.emitted('refresh-capability')).toHaveLength(1)

    await view.get('[data-node-id="node-new"] [data-action="edit"]').trigger('click')
    expect(form().props('show')).toBe(true)
    expect(form().props('node')).toMatchObject({ node_id: 'node-new' })
    view.unmount()
  })

  it('keeps legacy execution nodes maintainable when the default engine is non-OpenCode', async () => {
    const view = mountCenter(makeService('dsh'))
    await flushPromises()

    expect(view.get('[data-testid="header-mode"]').text()).toBe('DSH')
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.find('[data-action="refresh"]').exists()).toBe(false)
    expect(view.find('[data-action="save-config"]').exists()).toBe(true)
    expect(view.get('[data-testid="legacy-notice"]').text())
      .toContain('当前默认引擎为 DSH，以下执行节点仍负责存量 OpenCode 工作区的路由与运维。')
    expect(view.find('[data-node-id="node-a"]').exists()).toBe(true)
    expect(view.findAll('[data-action="create"]')).toHaveLength(1)
    expect(view.get('.panel-heading [data-action="create"]').text()).toContain('新增执行节点')
    expect(view.find('.agent-engine-card #feature-agent-dsh_url').exists()).toBe(true)
    view.unmount()
  })
})
