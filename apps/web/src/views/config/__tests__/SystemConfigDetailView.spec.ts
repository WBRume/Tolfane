import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import BaseSelect from '@/components/BaseSelect.vue'
import FeatureConfigForm from '@/components/system-config/FeatureConfigForm.vue'
import AgentExecutionCenter from '@/components/ops-nodes/AgentExecutionCenter.vue'
import { makeExecutionNode } from '@/components/ops-nodes/__tests__/fixtures'
import SystemConfigDetailView from '../SystemConfigDetailView.vue'
import type { Capability, FeatureConfig, FeatureField } from '@/services/featureConfigApi'

const mocks = vi.hoisted(() => ({
  refresh: vi.fn(),
  push: vi.fn(),
  apiGet: vi.fn(),
  apiPost: vi.fn(),
  apiPut: vi.fn(),
  apiPatch: vi.fn(),
  apiDelete: vi.fn(),
  routeState: { params: { feature: 'agent' } } as { params: { feature: string } },
  services: { value: [] as unknown[] },
  store: null as any,
}))

vi.mock('vue-router', () => ({
  useRoute: () => mocks.routeState,
  useRouter: () => ({ push: mocks.push }),
}))

vi.mock('@/stores/auth', () => ({
  useAuthStore: () => ({ user: { id: 'admin', is_admin: true } }),
}))

vi.mock('@/utils/api', () => ({
  default: {
    get: mocks.apiGet,
    post: mocks.apiPost,
    put: mocks.apiPut,
    patch: mocks.apiPatch,
    delete: mocks.apiDelete,
  },
  getApiServerUrl: () => '',
}))

vi.mock('@/stores/systemConfig', async () => {
  const { reactive, ref } = await import('vue')
  mocks.store = reactive({
    projectProductManagementEnabled: ref(true),
    workspaceRootDir: ref(''),
    managedWorkspaceBase: ref(''),
    workspaceRootConfigured: ref(false),
    workspaceCreatePolicy: ref('admin_only'),
    workspaceAllowDuplicateName: ref(false),
    executionNodeCount: ref(0),
    loaded: ref(true),
    load: vi.fn(async () => {}),
    updateProjectProductManagementEnabled: vi.fn(async () => {}),
    updateWorkspaceRootDir: vi.fn(async () => {}),
    updateWorkspaceCreatePolicy: vi.fn(async () => {}),
    updateWorkspaceAllowDuplicateName: vi.fn(async () => {}),
  })
  return { useSystemConfigStore: () => mocks.store }
})

vi.mock('@/composables/useServiceCapabilities', async () => {
  const { computed } = await import('vue')
  return {
    serviceFeatures: ['speech', 'search', 'oauth', 'agent'],
    useServiceCapabilities: () => ({
      services: computed(() => mocks.services.value),
      loading: computed(() => false),
      refresh: mocks.refresh,
      applySaved: vi.fn(),
    }),
  }
})

const i18n = createI18n({ legacy: false, locale: 'zh', messages: { zh } })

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

function agentConfig(): FeatureConfig {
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
        value: 'opencode',
        has_value: true,
        options: ['opencode', 'dsh'],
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
    ],
  }
}

function agentCapability(): Capability {
  return {
    feature: 'agent',
    title: 'Agent 与执行节点',
    status: 'READY',
    mode: 'opencode',
    explanation: 'OpenCode 执行节点集群在线健康（2/2 个启用节点健康，共 2 个节点）',
    guidance: '可在下方执行节点池中动态维护节点、热切换排空或测试连通性',
    facts: {},
    checked_at: '2026-12-02T00:00:00Z',
  }
}

function mountView() {
  return mount(SystemConfigDetailView, {
    global: {
      plugins: [i18n],
      stubs: {
        teleport: true,
        'el-tooltip': true,
      },
    },
  })
}

describe('SystemConfigDetailView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.routeState.params.feature = 'agent'
    mocks.apiGet.mockResolvedValue({ data: { items: [makeExecutionNode()], total: 1 } })
    mocks.services.value = [{
      feature: 'agent',
      title: 'Agent 与执行节点',
      config: agentConfig(),
      capability: agentCapability(),
    }]
    mocks.store.executionNodeCount = 0
    mocks.store.workspaceRootConfigured = false
    mocks.store.workspaceRootDir = ''
    mocks.store.managedWorkspaceBase = ''
  })

  it('renders the fused Agent execution center without legacy header, sidebar, restore action or deprecated OpenCode fields', async () => {
    const wrapper = mountView()
    await flushPromises()

    expect(wrapper.findComponent(AgentExecutionCenter).exists()).toBe(true)
    expect(wrapper.findComponent(FeatureConfigForm).exists()).toBe(false)
    expect(wrapper.find('.agent-center-header').exists()).toBe(true)
    expect(wrapper.get('.agent-title-row h2').text()).toBe('Agent 与执行节点')

    expect(wrapper.find('.detail-header-card').exists()).toBe(false)
    expect(wrapper.find('.detail-grid').exists()).toBe(false)
    expect(wrapper.find('.detail-sidebar').exists()).toBe(false)
    expect(wrapper.find('.diag-card').exists()).toBe(false)
    expect(wrapper.find('.diag-box').exists()).toBe(false)
    expect(wrapper.find('.reset-config').exists()).toBe(false)
    expect(wrapper.text()).not.toContain('恢复环境配置')

    expect(wrapper.find('#feature-agent-backend').exists()).toBe(true)
    expect(wrapper.find('#feature-agent-opencode_url').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-opencode_username').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-opencode_password').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-dsh_url').exists()).toBe(false)

    expect(wrapper.findAll('[data-action="refresh"]')).toHaveLength(1)
    expect(wrapper.findAll('[data-action="create"]')).toHaveLength(1)
    expect(wrapper.findAll('button').filter(button => button.text() === '刷新状态')).toHaveLength(1)
    expect(wrapper.get('[data-testid="header-status"]').text()).toContain('已就绪')
    expect(wrapper.get('[data-testid="header-subtitle"]').text())
      .toBe('OpenCode 执行节点集群在线健康 · 1/1 个启用节点健康')
    expect(wrapper.get('[data-testid="engine-desc"]').text()).toContain('OpenCode 由下方执行节点池统一托管')

    expect(wrapper.find('[data-section="execution-nodes"]').exists()).toBe(true)
    expect(wrapper.find('[data-node-id="node-a"]').exists()).toBe(true)
    expect(wrapper.get('[data-kpi="total"] .kpi-value').text()).toBe('1')
    expect(wrapper.get('.panel-heading h3').text()).toBe('执行节点列表')

    mocks.refresh.mockClear()
    await wrapper.get('[data-action="refresh"]').trigger('click')
    await flushPromises()
    expect(mocks.refresh).toHaveBeenCalledWith(true)

    wrapper.getComponent(BaseSelect).vm.$emit('update:modelValue', 'dsh')
    await wrapper.vm.$nextTick()
    expect(wrapper.find('#feature-agent-opencode_url').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-opencode_username').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-opencode_password').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-dsh_url').exists()).toBe(false)
    expect(wrapper.find('[data-section="dsh-fields"]').exists()).toBe(false)
    expect(wrapper.find('[data-action="refresh"]').exists()).toBe(true)
    expect(wrapper.findAll('[data-action="create"]')).toHaveLength(1)
    expect(wrapper.find('[data-action="test-config"]').exists()).toBe(false)
    expect(wrapper.find('[data-action="save-config"]').exists()).toBe(false)
    expect(wrapper.find('[data-action="save-engine"]').exists()).toBe(true)
    expect(wrapper.get('[data-testid="header-status"]').text()).toContain('未配置')
    expect(wrapper.get('[data-testid="header-status"]').classes()).toContain('NOT_CONFIGURED')
    expect(wrapper.get('[data-testid="header-subtitle"]').text())
      .toBe('尚未在执行节点中配置 DSH · 共 1 个节点')
    expect(wrapper.get('[data-testid="engine-desc"]').text()).toContain('DSH 由下方执行节点池统一托管')
    expect(wrapper.get('[data-alert="cluster"]').text())
      .toContain('请在下方编辑现有节点或新增节点，勾选启用 DSH 并填写服务地址与凭据')
    wrapper.unmount()
  })

  it('keeps standard layout and FeatureConfigForm for non-agent configuration targets', async () => {
    mocks.routeState.params.feature = 'speech'
    mocks.services.value = [{
      feature: 'speech',
      title: '语音输入',
      config: {
        feature: 'speech',
        title: '语音输入',
        revision: 0,
        configured: false,
        fields: [field('mode', '识别模式', { kind: 'select', value: 'off', options: ['off', 'api'] })],
      },
      capability: {
        ...agentCapability(),
        feature: 'speech',
        title: '语音输入',
        status: 'DISABLED',
        mode: 'off',
        explanation: '语音输入已停用',
        guidance: '',
      },
    }]
    const wrapper = mountView()
    await flushPromises()

    expect(wrapper.findComponent(AgentExecutionCenter).exists()).toBe(false)
    expect(wrapper.find('.agent-center-header').exists()).toBe(false)
    expect(wrapper.find('[data-section="execution-nodes"]').exists()).toBe(false)
    expect(wrapper.findComponent(FeatureConfigForm).exists()).toBe(true)
    expect(wrapper.find('.detail-header-card').exists()).toBe(true)
    expect(wrapper.find('.detail-grid').exists()).toBe(true)
    expect(wrapper.find('.detail-sidebar').exists()).toBe(true)
    expect(wrapper.get('.title-row h2').text()).toBe('语音输入')
    expect(wrapper.find('.diag-box').exists()).toBe(true)
    expect(mocks.apiGet).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('shows the managed workspace root notice and links to Agent & Execution Nodes when nodes exist', async () => {
    mocks.routeState.params.feature = 'root'
    mocks.services.value = []
    mocks.store.executionNodeCount = 2
    const wrapper = mountView()
    await flushPromises()

    expect(wrapper.findComponent(AgentExecutionCenter).exists()).toBe(false)
    expect(wrapper.find('.detail-header-card').exists()).toBe(true)
    const notice = wrapper.get('.managed-root-notice')
    expect(notice.text()).toContain('data_root')
    expect(notice.text()).toContain('2')
    expect(notice.text()).toContain('本地根目录仅用于传统非托管模式')
    await notice.get('.managed-root-link').trigger('click')
    expect(mocks.push).toHaveBeenCalledWith('/config/system/agent')
    expect(wrapper.get('.diag-desc').text()).toContain('data_root')
    expect(mocks.apiGet).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})
