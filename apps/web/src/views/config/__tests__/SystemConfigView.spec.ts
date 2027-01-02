import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import SystemConfigView from '../SystemConfigView.vue'

const mocks = vi.hoisted(() => ({
  push: vi.fn(),
  refresh: vi.fn(),
  services: { value: [] as unknown[] },
  readyCount: { value: 1 },
  store: null as any,
}))

vi.mock('vue-router', () => ({
  useRouter: () => ({ push: mocks.push }),
}))

vi.mock('@/stores/auth', () => ({
  useAuthStore: () => ({ user: { id: 'admin', is_admin: true } }),
}))

vi.mock('@/stores/systemConfig', async () => {
  const { reactive, ref } = await import('vue')
  mocks.store = reactive({
    projectProductManagementEnabled: ref(false),
    workspaceRootDir: ref(''),
    managedWorkspaceBase: ref(''),
    workspaceRootConfigured: ref(true),
    workspaceCreatePolicy: ref('admin_only'),
    workspaceAllowDuplicateName: ref(false),
    executionNodeCount: ref(0),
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
      error: computed(() => ''),
      readyCount: computed(() => mocks.readyCount.value),
      refresh: mocks.refresh,
    }),
  }
})

const i18n = createI18n({ legacy: false, locale: 'zh', messages: { zh } })

function mountView() {
  return mount(SystemConfigView, {
    global: {
      plugins: [i18n],
      stubs: { teleport: true },
    },
  })
}

describe('SystemConfigView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.store.executionNodeCount = 2
    mocks.store.managedWorkspaceBase = ''
    mocks.store.workspaceRootDir = ''
    mocks.services.value = [{
      feature: 'agent',
      title: 'Agent 与执行节点',
      config: { feature: 'agent' },
      capability: {
        feature: 'agent',
        title: 'Agent 与执行节点',
        status: 'READY',
        mode: 'opencode',
        explanation: 'OpenCode 执行节点集群在线健康（2/2 个启用节点健康，共 2 个节点）',
        guidance: '可在下方执行节点池中动态维护节点、热切换排空或测试连通性',
        facts: {},
        checked_at: '',
      },
    }]
  })

  it('shows the Agent & Execution Nodes card with cluster diagnostics and per-node root path', async () => {
    const wrapper = mountView()
    await flushPromises()

    const cards = wrapper.findAll('.hub-feature-card')
    const agentCard = cards.find(card => card.text().includes('Agent 与执行节点'))
    expect(agentCard).toBeTruthy()
    expect(agentCard!.text()).toContain('OpenCode 执行节点集群在线健康（2/2 个启用节点健康，共 2 个节点）')

    const rootCard = cards.find(card => card.find('.card-name').text() === '工作区根目录')
    expect(rootCard).toBeTruthy()
    expect(rootCard!.find('.setting-value').text()).toBe('按执行节点独立管理（2 个节点）')
    wrapper.unmount()
  })

  it('keeps the single managed base path visible when available', async () => {
    mocks.store.managedWorkspaceBase = '/srv/workspaces'
    const wrapper = mountView()
    await flushPromises()

    const rootCard = wrapper.findAll('.hub-feature-card')
      .find(card => card.find('.card-name').text() === '工作区根目录')
    expect(rootCard!.find('.setting-value').text()).toBe('/srv/workspaces')
    wrapper.unmount()
  })
})
