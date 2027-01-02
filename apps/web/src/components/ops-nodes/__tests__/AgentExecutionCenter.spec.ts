import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import BaseSelect from '@/components/BaseSelect.vue'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import ExecutionNodeFormModal from '@/components/ops-nodes/ExecutionNodeFormModal.vue'
import {
  DEFAULT_AGENT_SCHEMAS,
  makeConnectionTestResult,
  makeCustomWebhostNode,
  makeCustomWebhostSchema,
  makeDshAgentHealth,
  makeDshEndpoint,
  makeDshNode,
  makeDualAgentNode,
  makeOpencodeNode,
} from '@/components/ops-nodes/__tests__/fixtures'
import AgentExecutionCenter from '../AgentExecutionCenter.vue'
import { featureConfigApi } from '@/services/featureConfigApi'
import type { Capability, FeatureConfig, FeatureField } from '@/services/featureConfigApi'
import type { ExecutionNodeItem, NodeAgentSchema } from '@/types/executionNode'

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

function agentConfig(
  engine = 'opencode',
  overrides: Partial<FeatureConfig> = {},
): FeatureConfig {
  return {
    feature: 'agent',
    title: 'Agent 与执行节点',
    revision: 2,
    configured: true,
    managed_by_execution_nodes: true,
    execution_node_count: 2,
    node_hosted_backends: ['opencode', 'dsh'],
    agent_schemas: DEFAULT_AGENT_SCHEMAS,
    fields: [
      field('backend', '默认 Agent 后端', {
        kind: 'select',
        value: engine,
        has_value: true,
        options: ['opencode', 'dsh', 'claude-code', 'mock'],
      }),
    ],
    ...overrides,
  }
}

function nodeList(items: ExecutionNodeItem[], schemas: NodeAgentSchema[] = DEFAULT_AGENT_SCHEMAS) {
  return { data: { items, total: items.length, agent_schemas: schemas } }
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
  engine = 'opencode',
  capability = agentCapability(engine === 'dsh' ? { mode: 'dsh' } : engine === 'claude-code' ? { mode: 'claude-code' } : {}),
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
    mocks.get.mockResolvedValue(nodeList([makeOpencodeNode()]))
    mocks.patch.mockResolvedValue({ data: makeOpencodeNode({ status: 'draining', revision: 4 }) })
    mocks.delete.mockResolvedValue({ data: { node_id: 'node-a', deleted: true } })
    mocks.post.mockResolvedValue({ data: makeConnectionTestResult() })
    mocks.put.mockResolvedValue({ data: makeOpencodeNode() })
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

  it('fuses all-healthy OpenCode node pool data into the header and engine policy strip', async () => {
    const second = makeOpencodeNode({
      id: 'id-2',
      node_id: 'node-b',
      display_name: '北京节点',
    })
    mocks.get.mockResolvedValue(nodeList([makeOpencodeNode(), second]))
    const view = mountCenter()
    await flushPromises()

    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('READY')
    expect(view.get('[data-testid="header-mode"]').text()).toBe('OpenCode v2 (Server)')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('OpenCode 执行节点集群在线健康 · 2/2 个启用节点健康')
    expect(view.get('[data-testid="engine-desc"]').text())
      .toContain('OpenCode 由下方执行节点池统一托管')
    expect(view.find('.reset-config').exists()).toBe(false)
    expect(view.text()).not.toContain('恢复环境配置')
    expect(view.find('#feature-agent-opencode_url').exists()).toBe(false)
    expect(view.find('#feature-agent-opencode_username').exists()).toBe(false)
    expect(view.find('#feature-agent-opencode_password').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(false)
    expect(view.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(view.findAll('[data-action="create"]')).toHaveLength(1)
    expect(view.find('[data-action="test-config"]').exists()).toBe(false)
    expect(view.find('[data-action="save-config"]').exists()).toBe(false)
    expect(view.find('[data-testid="legacy-notice"]').exists()).toBe(false)
    expect(view.find('[data-section="dsh-fields"]').exists()).toBe(false)
    view.unmount()
  })

  it('hosts DSH through the same node pool and computes DSH health from DSH-configured nodes only', async () => {
    const dshA = makeDshNode({ node_id: 'node-dsh-a', display_name: 'DSH 节点 A' })
    const dshB = makeDshNode({ node_id: 'node-dsh-b', display_name: 'DSH 节点 B' })
    const opencodeOnly = makeOpencodeNode({ node_id: 'node-oc', display_name: 'OpenCode 节点' })
    mocks.get.mockResolvedValue(nodeList([dshA, dshB, opencodeOnly]))
    const view = mountCenter(makeService('dsh'))
    await flushPromises()

    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('READY')
    expect(view.get('[data-testid="header-mode"]').text()).toBe('DSH (Web Host)')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('DSH 执行节点集群在线健康 · 2/2 个启用节点健康')
    expect(view.get('[data-testid="engine-desc"]').text())
      .toContain('DSH 由下方执行节点池统一托管')
    expect(view.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(view.findAll('[data-action="create"]')).toHaveLength(1)
    expect(view.find('[data-action="test-config"]').exists()).toBe(false)
    expect(view.find('[data-action="save-config"]').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_browser_token').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_browser_cookie').exists()).toBe(false)
    expect(view.find('[data-section="dsh-fields"]').exists()).toBe(false)
    expect(view.find('[data-testid="legacy-notice"]').exists()).toBe(false)
    view.unmount()
  })

  it('shows NOT_CONFIGURED with friendly guidance when no node has the selected DSH engine', async () => {
    mocks.get.mockResolvedValue(nodeList([makeOpencodeNode()]))
    const view = mountCenter(makeService('dsh'))
    await flushPromises()

    const status = view.get('[data-testid="header-status"]')
    expect(status.text()).toContain('未配置')
    expect(status.classes()).toContain('NOT_CONFIGURED')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('尚未在执行节点中配置 DSH · 共 1 个节点')
    const alert = view.get('[data-alert="cluster"]')
    expect(alert.text()).toContain('请在下方编辑现有节点或新增节点，勾选启用 DSH 并填写服务地址与凭据')
    expect(view.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(view.findAll('[data-action="create"]')).toHaveLength(1)
    expect(view.find('[data-action="test-config"]').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(false)
    view.unmount()
  })

  it('recomputes DSH status, NOT_CONFIGURED guidance and inline engine save/cancel live when switching engines', async () => {
    mocks.get.mockResolvedValue(nodeList([makeOpencodeNode()]))
    const view = mountCenter()
    await flushPromises()
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('OpenCode 执行节点集群在线健康 · 1/1 个启用节点健康')

    await selectEngine(view, 'dsh')
    expect(view.get('[data-testid="header-mode"]').text()).toBe('DSH (Web Host)')
    expect(view.get('[data-testid="header-status"]').text()).toContain('未配置')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('NOT_CONFIGURED')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('尚未在执行节点中配置 DSH · 共 1 个节点')
    expect(view.get('[data-alert="cluster"]').text()).toContain('勾选启用 DSH 并填写服务地址与凭据')
    expect(view.get('[data-action="save-engine"]').text()).toBe('保存引擎切换')
    expect(view.find('[data-action="cancel-engine"]').exists()).toBe(true)
    expect(view.find('[data-action="test-config"]').exists()).toBe(false)
    expect(view.find('[data-action="save-config"]').exists()).toBe(false)
    expect(view.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(view.findAll('[data-action="create"]')).toHaveLength(1)

    await view.get('[data-action="cancel-engine"]').trigger('click')
    expect(view.get('[data-testid="header-mode"]').text()).toBe('OpenCode v2 (Server)')
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.find('[data-action="save-engine"]').exists()).toBe(false)

    await selectEngine(view, 'dsh')
    const updatedConfig = agentConfig('dsh')
    const saveSpy = vi.spyOn(featureConfigApi, 'save').mockResolvedValue({
      data: { config: updatedConfig, applied: true, message: '' },
    } as Awaited<ReturnType<typeof featureConfigApi.save>>)
    try {
      await view.get('[data-action="save-engine"]').trigger('click')
      await flushPromises()
      expect(saveSpy).toHaveBeenCalledWith('agent', { revision: 2, values: { backend: 'dsh' } })
      expect(activeConfirm(view)).toBeUndefined()
      const savedEvents = view.emitted('saved')
      expect(savedEvents).toHaveLength(1)
      expect(savedEvents![0]![0]).toEqual(updatedConfig)
      expect(savedEvents![0]![1]).toBe(true)
    } finally {
      saveSpy.mockRestore()
    }
    view.unmount()
  })

  it('switching engines recalculates live DSH health from DSH-configured nodes', async () => {
    const dshDegraded = makeDshNode({
      node_id: 'node-dsh',
      display_name: 'DSH 节点',
      health: {
        ...makeDshNode().health,
        health_status: 'degraded',
        agents: {
          dsh: makeDshAgentHealth({ ok: false, error_code: 'DSH_AUTH_FAILED', error: 'DSH 服务鉴权失败。' }),
        },
      },
    })
    mocks.get.mockResolvedValue(nodeList([makeOpencodeNode(), dshDegraded]))
    const view = mountCenter()
    await flushPromises()
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('OpenCode 执行节点集群在线健康 · 1/1 个启用节点健康')

    await selectEngine(view, 'dsh')
    expect(view.get('[data-testid="header-status"]').text()).toContain('不可用')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('UNAVAILABLE')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('没有健康可用的 DSH 执行节点 · 启用 1 个 / 共 2 个节点')
    expect(view.get('[data-alert="cluster"]').text()).toContain('有 1 个启用节点异常')
    view.unmount()
  })

  it('reports partially degraded and unavailable OpenCode clusters with live summary and alert', async () => {
    const degraded = makeOpencodeNode({
      id: 'id-2',
      node_id: 'node-b',
      display_name: '北京节点',
      health: {
        ...makeOpencodeNode().health,
        health_status: 'degraded',
        workspace_agent_ok: false,
        workspace_agent_error_code: 'WORKSPACE_AGENT_AUTH_FAILED',
        workspace_agent_error: '工作区执行节点鉴权失败。',
      },
    })
    mocks.get.mockResolvedValue(nodeList([makeOpencodeNode(), degraded]))
    let view = mountCenter()
    await flushPromises()

    expect(view.get('[data-testid="header-status"]').text()).toContain('部分异常')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('DEGRADED')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('OpenCode 执行节点集群部分异常 · 1/2 个启用节点健康 · 共 2 个节点')
    const alert = view.get('[data-alert="cluster"]')
    expect(alert.text()).toContain('有 1 个启用节点异常')
    expect(alert.text()).toContain('降级 1')
    expect(alert.text()).toContain('行内测试连接')
    view.unmount()

    const unhealthy = makeOpencodeNode({
      health: {
        ...makeOpencodeNode().health,
        health_status: 'unhealthy',
        workspace_agent_ok: false,
        agents: {
          opencode: { ok: false, latency_ms: null, error_code: 'OPENCODE_UNREACHABLE', error: '无法连接 OpenCode 服务。', version: null },
        },
      },
    })
    mocks.get.mockResolvedValue(nodeList([unhealthy]))
    view = mountCenter()
    await flushPromises()
    expect(view.get('[data-testid="header-status"]').text()).toContain('不可用')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('UNAVAILABLE')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('没有健康可用的 OpenCode 执行节点 · 启用 1 个 / 共 1 个节点')
    expect(view.get('[data-alert="cluster"]').text()).toContain('离线 1')
    view.unmount()
  })

  it('falls back to capability.status while loading, then switches to live node state', async () => {
    let resolveList!: (value: unknown) => void
    mocks.get.mockReturnValueOnce(new Promise(resolve => { resolveList = resolve }))
    const view = mountCenter()
    await view.vm.$nextTick()

    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toContain('OpenCode 执行节点集群在线健康（2/2 个启用节点健康，共 2 个节点）')
    resolveList({ data: { items: [], total: 0 } })
    await flushPromises()

    expect(view.get('[data-testid="header-status"]').text()).toContain('未配置')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('尚未在执行节点中配置 OpenCode · 共 0 个节点')
    expect(view.get('[data-alert="cluster"]').text())
      .toContain('请在下方编辑现有节点或新增节点，勾选启用 OpenCode 并填写服务地址与凭据')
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

  it('renders dynamic multi-agent health, endpoints and addresses in the 7-column table', async () => {
    const healthy = makeOpencodeNode()
    const dual = makeDualAgentNode({
      id: 'id-2',
      node_id: 'node-b',
      display_name: '北京节点',
      description: '边缘双引擎节点',
      storage_strategy: 'xfs_reflink',
      status: 'enabled',
      revision: 5,
      workspace_agent_url: 'https://agent-b.example.test:8443/agent',
      agent_endpoints: {
        opencode: { ...makeDualAgentNode().agent_endpoints.opencode!, url: 'https://opencode-b.example.test/oc' },
        dsh: makeDshEndpoint({ url: 'https://dsh-b.example.test/dsh' }),
      },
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
        ...makeDualAgentNode().health,
        health_status: 'degraded',
        agents: {
          opencode: {
            ok: true,
            latency_ms: 20,
            error_code: null,
            error: null,
            version: '2.4.2',
            details: { username: 'opencode' },
          },
          dsh: { ok: false, latency_ms: 180, error_code: 'DSH_AUTH_FAILED', error: 'DSH 服务鉴权失败。', version: null },
        },
        latency_ms: 180,
      },
      can_delete: false,
      delete_block_reason: '执行节点仍在使用中，无法删除：关联工作区 2 个',
    })
    const dshOnly = makeDshNode({
      id: 'id-3',
      node_id: 'node-c',
      display_name: 'DSH 节点',
      description: '仅 DSH 节点',
      status: 'draining',
      revision: 2,
      workspace_agent_url: 'https://agent-c.example.test',
      agent_endpoints: {
        dsh: makeDshEndpoint({ url: 'https://dsh-c.example.test' }),
      },
    })
    mocks.get.mockResolvedValue(nodeList([healthy, dual, dshOnly]))

    const view = mountCenter()
    await flushPromises()

    expect(view.findAll('h3').map(heading => heading.text())).not.toContain('执行节点池')
    expect(view.get('.panel-heading h3').text()).toBe('执行节点列表')
    expect(view.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(view.findAll('[data-action="create"]')).toHaveLength(1)
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('OpenCode 执行节点集群在线健康 · 2/2 个启用节点健康')

    const rowA = view.get('[data-node-id="node-a"]')
    expect(rowA.text()).toContain('上海节点')
    expect(rowA.text()).toContain('node-a')
    expect(rowA.get('[data-status="enabled"]').text()).toContain('启用')
    expect(rowA.get('[data-health="healthy"]').text()).toContain('健康')
    expect(rowA.get('[data-strategy="worktree"]').text()).toContain('worktree')
    expect(rowA.get('[data-url="agent"]').text()).toContain('https://agent-a.example.test')
    expect(rowA.get('[data-url="opencode"]').text()).toContain('https://opencode-a.example.test')
    expect(rowA.text()).toContain('5 / 50')
    expect(rowA.text()).toContain('已用 4 · 预占 1')
    expect(rowA.text()).toContain('2 / 10')
    expect(rowA.get('[data-heat="medium"]').text()).toContain('中')
    expect(rowA.get('[data-heat="medium"]').text()).toContain('52')
    expect(rowA.get('[data-endpoint="agent"]').text()).toContain('Agent')
    expect(rowA.get('[data-endpoint="agent"]').text()).toContain('正常')
    expect(rowA.get('[data-endpoint="opencode"]').text()).toContain('OpenCode')
    expect(rowA.get('[data-endpoint="opencode"]').text()).toContain('正常')
    expect(rowA.find('[data-endpoint="dsh"]').exists()).toBe(false)

    const rowB = view.get('[data-node-id="node-b"]')
    expect(rowB.get('[data-health="degraded"]').text()).toContain('降级')
    expect(rowB.get('[data-strategy="xfs_reflink"]').text()).toContain('xfs_reflink')
    expect(rowB.get('[data-url="agent"]').text()).toContain('https://agent-b.example.test:8443/agent')
    expect(rowB.get('[data-url="opencode"]').text()).toContain('https://opencode-b.example.test/oc')
    expect(rowB.get('[data-url="opencode"]').text()).toContain('OpenCode')
    expect(rowB.get('[data-url="dsh"]').text()).toContain('https://dsh-b.example.test/dsh')
    expect(rowB.get('[data-url="dsh"]').text()).toContain('DSH')
    expect(rowB.text()).toContain('3 / 100')
    expect(rowB.get('[data-endpoint="opencode"]').text()).toContain('正常')
    expect(rowB.get('[data-endpoint="dsh"]').text()).toContain('DSH')
    expect(rowB.get('[data-endpoint="dsh"]').text()).toContain('失败')
    expect(rowB.get('[data-endpoint="dsh"]').attributes('title')).toContain('DSH_AUTH_FAILED')
    expect(rowB.get('[data-heat="high"]').text()).toContain('高')
    expect(rowB.get('[data-heat="high"]').text()).toContain('78')

    const rowC = view.get('[data-node-id="node-c"]')
    expect(rowC.get('[data-status="draining"]').text()).toContain('排空')
    expect(rowC.find('[data-endpoint="opencode"]').exists()).toBe(false)
    expect(rowC.get('[data-endpoint="dsh"]').text()).toContain('正常')
    expect(rowC.get('[data-url="dsh"]').text()).toContain('https://dsh-c.example.test')
    expect(rowC.find('[data-url="opencode"]').exists()).toBe(false)

    expect(view.get('[data-kpi="total"] .kpi-value').text()).toBe('3')
    expect(view.get('[data-kpi="healthy"] .kpi-value').text()).toBe('2')
    expect(view.get('[data-kpi="workspaces"] .kpi-value').text()).toBe('13 / 200')
    expect(view.get('[data-kpi="sessions"] .kpi-value').text()).toBe('9 / 40')
    view.unmount()
  })

  it('confirms status switches, patches revisions, emits refresh-capability and keeps header status live', async () => {
    mocks.get.mockResolvedValue(nodeList([makeOpencodeNode({ status: 'enabled', revision: 3 })]))
    mocks.patch
      .mockResolvedValueOnce({ data: makeOpencodeNode({ status: 'draining', revision: 4 }) })
      .mockResolvedValueOnce({ data: makeOpencodeNode({ status: 'disabled', revision: 5 }) })
      .mockResolvedValueOnce({ data: makeOpencodeNode({ status: 'enabled', revision: 6 }) })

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
    const protectedNode = makeOpencodeNode({
      id: 'id-2',
      node_id: 'node-b',
      display_name: '受保护节点',
      can_delete: false,
      delete_block_reason: '执行节点仍在使用中，无法删除：关联工作区 2 个',
    })
    const busyNode = makeOpencodeNode({
      id: 'id-3',
      node_id: 'node-c',
      display_name: '占用节点',
      can_delete: true,
      delete_block_reason: null,
      revision: 9,
    })
    mocks.get.mockResolvedValue(nodeList([protectedNode, busyNode]))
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
    expect(view.get('[data-testid="header-status"]').text()).toContain('未配置')
    expect(view.get('[data-testid="header-subtitle"]').text()).toContain('尚未在执行节点中配置 OpenCode · 共 0 个节点')
    expect(view.emitted('refresh-capability')).toHaveLength(1)
    view.unmount()
  })

  it('runs a row connectivity test, renders multi-agent diagnostics and updates live header health', async () => {
    mocks.get.mockResolvedValue(nodeList([makeDualAgentNode()]))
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
        agents: {
          opencode: {
            ok: true,
            latency_ms: 22,
            error_code: null,
            error: null,
            version: '2.4.2',
            details: { username: 'opencode' },
          },
          dsh: {
            ok: false,
            latency_ms: 88,
            error_code: 'DSH_AUTH_FAILED',
            error: 'DSH 服务鉴权失败。',
            version: null,
          },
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
    const opencode = diagnostics.get('[data-diagnostic="opencode"]')
    expect(opencode.text()).toContain('2.4.2')
    expect(opencode.text()).toContain('用户名：opencode')
    const dsh = diagnostics.get('[data-diagnostic="dsh"]')
    expect(dsh.text()).toContain('DSH_AUTH_FAILED')
    expect(dsh.text()).toContain('DSH 服务鉴权失败')
    expect(view.find('[data-node-id="node-a"] [data-health="degraded"]').exists()).toBe(true)
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.find('[data-alert="cluster"]').exists()).toBe(false)
    expect(view.emitted('refresh-capability')).toHaveLength(1)

    await selectEngine(view, 'dsh')
    expect(view.get('[data-testid="header-status"]').text()).toContain('不可用')
    expect(view.find('[data-alert="cluster"]').exists()).toBe(true)
    view.unmount()
  })

  it('opens create and edit form modals and updates header status after a node is saved', async () => {
    mocks.get.mockResolvedValue(nodeList([]))
    const view = mountCenter()
    await flushPromises()
    expect(view.get('[data-testid="header-status"]').text()).toContain('未配置')
    const form = () => view.getComponent(ExecutionNodeFormModal)
    expect(form().props('show')).toBe(false)

    await view.get('[data-action="create"]').trigger('click')
    expect(form().props('show')).toBe(true)
    expect(form().props('node')).toBeNull()
    expect(form().props('schemas')).toEqual(DEFAULT_AGENT_SCHEMAS)

    form().vm.$emit('close')
    await flushPromises()
    expect(form().props('show')).toBe(false)

    await view.get('[data-action="create"]').trigger('click')
    const created = makeOpencodeNode({
      id: 'id-new',
      node_id: 'node-new',
      display_name: '新节点',
      revision: 1,
    })
    form().vm.$emit('saved', created)
    await flushPromises()

    expect(view.find('[data-node-id="node-new"]').exists()).toBe(true)
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('OpenCode 执行节点集群在线健康 · 1/1 个启用节点健康')
    expect(form().props('show')).toBe(false)
    expect(view.emitted('refresh-capability')).toHaveLength(1)

    await view.get('[data-node-id="node-new"] [data-action="edit"]').trigger('click')
    expect(form().props('show')).toBe(true)
    expect(form().props('node')).toMatchObject({ node_id: 'node-new' })
    view.unmount()
  })

  it('renders a third custom-webhost schema dynamically from the node list API and syncs header on engine switch', async () => {
    const customSchema = makeCustomWebhostSchema()
    const allSchemas = [...DEFAULT_AGENT_SCHEMAS, customSchema]
    const custom = makeCustomWebhostNode()
    const opencodeNode = makeOpencodeNode()
    mocks.get.mockResolvedValue(nodeList([opencodeNode, custom], allSchemas))
    const config = agentConfig('opencode', {
      agent_schemas: [],
      node_hosted_backends: ['opencode', 'dsh'],
      fields: [
        field('backend', '默认 Agent 后端', {
          kind: 'select',
          value: 'opencode',
          has_value: true,
          options: ['opencode', 'dsh', 'custom-webhost', 'claude-code', 'mock'],
          option_labels: { 'custom-webhost': 'Custom Web Host' },
        }),
      ],
    })
    const service = {
      feature: 'agent',
      title: 'Agent 与执行节点',
      config,
      capability: agentCapability(),
    }
    const view = mountCenter(service)
    await flushPromises()

    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('OpenCode 执行节点集群在线健康 · 1/1 个启用节点健康')
    const customRow = view.get('[data-node-id="node-custom"]')
    expect(customRow.get('[data-endpoint="custom-webhost"]').text()).toContain('Custom')
    expect(customRow.get('[data-endpoint="custom-webhost"]').text()).toContain('正常')
    expect(customRow.get('[data-url="custom-webhost"]').text()).toContain('https://custom-a.example.test')
    expect(customRow.get('[data-url="custom-webhost"]').text()).toContain('Custom')

    await selectEngine(view, 'custom-webhost')
    expect(view.get('[data-testid="header-mode"]').text()).toBe('Custom Web Host')
    expect(view.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(view.get('[data-testid="header-status"]').classes()).toContain('READY')
    expect(view.get('[data-testid="header-subtitle"]').text())
      .toBe('Custom 执行节点集群在线健康 · 1/1 个启用节点健康')
    expect(view.get('[data-testid="engine-desc"]').text()).toContain('Custom 由下方执行节点池统一托管')
    expect(view.find('[data-testid="legacy-notice"]').exists()).toBe(false)
    expect(view.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(view.findAll('[data-action="create"]')).toHaveLength(1)
    const form = view.getComponent(ExecutionNodeFormModal)
    expect(form.props('schemas')).toEqual(allSchemas)
    view.unmount()
  })

  it('keeps legacy local engines simple with inline save and existing-node notice', async () => {
    mocks.get.mockResolvedValue(nodeList([makeOpencodeNode()]))
    const view = mountCenter()
    await flushPromises()

    await selectEngine(view, 'claude-code')
    expect(view.get('[data-testid="header-mode"]').text()).toBe('Claude Code CLI')
    expect(view.get('[data-testid="engine-desc"]').text()).toContain('Claude Code CLI 为已废弃的本机引擎')
    const legacyNotice = view.get('[data-testid="legacy-notice"]')
    expect(legacyNotice.text()).toContain('当前默认引擎为 Claude Code CLI')
    expect(legacyNotice.text()).toContain('存量托管工作区')
    expect(view.find('[data-action="save-engine"]').exists()).toBe(true)
    expect(view.find('[data-action="cancel-engine"]').exists()).toBe(true)
    expect(view.find('#feature-agent-opencode_url').exists()).toBe(false)
    expect(view.find('#feature-agent-dsh_url').exists()).toBe(false)
    expect(view.find('[data-node-id="node-a"]').exists()).toBe(true)
    expect(view.find('.panel-heading [data-action="create"]').exists()).toBe(true)

    const updatedConfig = agentConfig('claude-code')
    const saveSpy = vi.spyOn(featureConfigApi, 'save').mockResolvedValue({
      data: { config: updatedConfig, applied: true, message: '' },
    } as Awaited<ReturnType<typeof featureConfigApi.save>>)
    try {
      await view.get('[data-action="save-engine"]').trigger('click')
      await flushPromises()
      expect(saveSpy).toHaveBeenCalledWith('agent', { revision: 2, values: { backend: 'claude-code' } })
      expect(view.emitted('saved')).toHaveLength(1)
    } finally {
      saveSpy.mockRestore()
    }

    await selectEngine(view, 'opencode')
    await selectEngine(view, 'mock')
    expect(view.get('[data-testid="header-mode"]').text()).toBe('Mock')
    expect(view.find('[data-action="test-config"]').exists()).toBe(true)
    expect(view.find('[data-action="save-config"]').exists()).toBe(true)
    expect(view.find('[data-action="refresh"]').exists()).toBe(false)
    view.unmount()
  })
})
