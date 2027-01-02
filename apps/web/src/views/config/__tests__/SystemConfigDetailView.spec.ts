import { beforeEach, describe, expect, it, vi } from 'vitest'
import { defineComponent } from 'vue'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import BaseSelect from '@/components/BaseSelect.vue'
import FeatureConfigForm from '@/components/system-config/FeatureConfigForm.vue'
import SystemConfigDetailView from '../SystemConfigDetailView.vue'
import type { Capability, FeatureConfig, FeatureField } from '@/services/featureConfigApi'

const mocks = vi.hoisted(() => ({
  refresh: vi.fn(),
  push: vi.fn(),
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

const NodesPanelStub = defineComponent({
  name: 'ExecutionNodesPanel',
  emits: ['changed'],
  template: '<div data-testid="execution-nodes-panel"><button data-testid="nodes-changed" @click="$emit(\'changed\')">changed</button></div>',
})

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
        ExecutionNodesPanel: NodesPanelStub,
      },
    },
  })
}

describe('SystemConfigDetailView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.routeState.params.feature = 'agent'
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

  it('renders the unified Agent & Execution Nodes page with the node pool and hidden legacy OpenCode fields', async () => {
    const wrapper = mountView()
    await flushPromises()

    expect(wrapper.get('.title-row h2').text()).toBe('Agent 与执行节点')
    expect(wrapper.find('#feature-agent-opencode_url').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-opencode_username').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-opencode_password').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-backend').exists()).toBe(true)
    expect(wrapper.find('#feature-agent-dsh_url').exists()).toBe(false)
    expect(wrapper.getComponent(FeatureConfigForm).props('hideOpencodeSettings')).toBe(true)
    expect(wrapper.get('.diag-box').text()).toContain('OpenCode 执行节点集群在线健康（2/2 个启用节点健康，共 2 个节点）')

    wrapper.getComponent(BaseSelect).vm.$emit('update:modelValue', 'dsh')
    await wrapper.vm.$nextTick()
    expect(wrapper.find('#feature-agent-opencode_url').exists()).toBe(false)
    expect(wrapper.find('#feature-agent-dsh_url').exists()).toBe(true)

    expect(wrapper.find('[data-section="execution-nodes"]').exists()).toBe(true)
    expect(wrapper.find('[data-testid="execution-nodes-panel"]').exists()).toBe(true)
    await wrapper.get('[data-testid="nodes-changed"]').trigger('click')
    expect(mocks.refresh).toHaveBeenCalledWith(true)
    wrapper.unmount()
  })

  it('does not render the execution node pool on other system config targets', async () => {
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

    expect(wrapper.find('[data-section="execution-nodes"]').exists()).toBe(false)
    expect(wrapper.find('[data-testid="execution-nodes-panel"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('shows the managed workspace root notice and links to Agent & Execution Nodes when nodes exist', async () => {
    mocks.routeState.params.feature = 'root'
    mocks.services.value = []
    mocks.store.executionNodeCount = 2
    const wrapper = mountView()
    await flushPromises()

    const notice = wrapper.get('.managed-root-notice')
    expect(notice.text()).toContain('data_root')
    expect(notice.text()).toContain('2')
    expect(notice.text()).toContain('本地根目录仅用于传统非托管模式')
    await notice.get('.managed-root-link').trigger('click')
    expect(mocks.push).toHaveBeenCalledWith('/config/system/agent')
    expect(wrapper.get('.diag-desc').text()).toContain('data_root')
    wrapper.unmount()
  })
})
