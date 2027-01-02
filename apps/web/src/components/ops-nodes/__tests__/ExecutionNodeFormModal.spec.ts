import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import ExecutionNodeFormModal from '../ExecutionNodeFormModal.vue'
import { makeConnectionTestResult, makeExecutionNode } from './fixtures'

const mocks = vi.hoisted(() => ({
  get: vi.fn(),
  post: vi.fn(),
  put: vi.fn(),
  patch: vi.fn(),
  delete: vi.fn(),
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

function mountModal(options: { show?: boolean; node?: ReturnType<typeof makeExecutionNode> | null } = {}) {
  return mount(ExecutionNodeFormModal, {
    props: { show: options.show ?? true, node: options.node ?? null },
    global: {
      plugins: [createI18n({ legacy: false, locale: 'zh', messages: { zh } })],
      stubs: { teleport: true },
    },
  })
}

describe('ExecutionNodeFormModal', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.put.mockResolvedValue({ data: makeExecutionNode({ display_name: '新名称', revision: 8 }) })
    mocks.post.mockResolvedValue({ data: makeExecutionNode({ node_id: 'new-node', display_name: '新节点' }) })
  })

  it('never backfills masked credentials and omits blank secrets on update', async () => {
    const node = makeExecutionNode({
      revision: 7,
      usage: {
        workspace_count: 2,
        pending_workspace_count: 1,
        active_sessions: 1,
        active_jobs: 1,
        pending_deletions: 0,
        disk_used_ratio: 0.2,
      },
    })
    const view = mountModal({ node })
    const token = view.get('[data-field="workspace_agent_token"]').element as HTMLInputElement
    const password = view.get('[data-field="opencode_password"]').element as HTMLInputElement
    expect(token.value).toBe('')
    expect(password.value).toBe('')
    expect(token.placeholder).toContain('********')
    expect(token.placeholder).toContain('留空保持原凭据')
    expect(password.placeholder).toContain('********')
    expect(password.placeholder).toContain('留空保持原凭据')
    expect((view.get('[data-field="node_id"]').element as HTMLInputElement).disabled).toBe(true)
    expect(view.get('button[data-strategy="worktree"]').attributes('disabled')).toBeDefined()
    expect(view.get('[data-field-hint="strategy_locked"]').text()).toContain('无法修改存储策略')

    await view.get('[data-field="display_name"]').setValue('新名称')
    await view.get('form').trigger('submit')
    await flushPromises()

    expect(mocks.put).toHaveBeenCalledTimes(1)
    const [url, payload] = mocks.put.mock.calls[0]!
    expect(url).toBe('/admin/execution-nodes/node-a')
    expect(payload).toMatchObject({
      node_id: 'node-a',
      display_name: '新名称',
      revision: 7,
      storage_strategy: 'worktree',
      max_workspaces: 50,
      max_concurrent_sessions: 10,
    })
    expect(payload).not.toHaveProperty('workspace_agent_token')
    expect(payload).not.toHaveProperty('opencode_password')
    expect(payload).not.toHaveProperty('clear_opencode_password')
    expect(JSON.stringify(payload)).not.toContain('********')
    expect(view.emitted('saved')).toHaveLength(1)
    view.unmount()
  })

  it('submits newly typed credentials and clears plaintext inputs immediately after saving', async () => {
    mocks.put.mockResolvedValue({ data: makeExecutionNode({ display_name: '上海节点', revision: 3 }) })
    const view = mountModal({ node: makeExecutionNode({ revision: 2 }) })
    await view.get('[data-field="workspace_agent_token"]').setValue('fresh-agent-token')
    await view.get('[data-field="opencode_password"]').setValue('fresh-password')
    await view.get('form').trigger('submit')
    await flushPromises()

    const [, payload] = mocks.put.mock.calls[0]!
    expect(payload).toMatchObject({
      workspace_agent_token: 'fresh-agent-token',
      opencode_password: 'fresh-password',
      revision: 2,
    })
    expect(payload).not.toHaveProperty('clear_opencode_password')
    expect(view.emitted('saved')).toHaveLength(1)
    expect((view.get('[data-field="workspace_agent_token"]').element as HTMLInputElement).value).toBe('')
    expect((view.get('[data-field="opencode_password"]').element as HTMLInputElement).value).toBe('')
    view.unmount()
  })

  it('sends clear_opencode_password=true when clearing the stored password', async () => {
    mocks.put.mockResolvedValue({
      data: makeExecutionNode({ revision: 5, opencode_password_configured: false, opencode_password_masked: '' }),
    })
    mocks.post.mockResolvedValue({
      data: makeConnectionTestResult({
        ok: true,
        health_status: 'healthy',
        opencode: { ok: true, error_code: null, error: null },
      }),
    })
    const view = mountModal({ node: makeExecutionNode({ revision: 4 }) })
    await view.get('[data-field="opencode_password"]').setValue('will-be-cleared')
    const toggle = view.get('[data-field="clear_opencode_password"] input[type="checkbox"]')
    await toggle.setValue(true)
    const passwordInput = view.get('[data-field="opencode_password"]').element as HTMLInputElement
    expect(passwordInput.disabled).toBe(true)
    expect(passwordInput.value).toBe('')

    await view.get('[data-action="test-connection"]').trigger('click')
    await flushPromises()
    expect(mocks.post).toHaveBeenCalledWith('/admin/execution-nodes/test-connection', expect.objectContaining({
      existing_node_id: 'node-a',
      clear_opencode_password: true,
    }))
    const [, testPayload] = mocks.post.mock.calls[0]!
    expect(testPayload).not.toHaveProperty('opencode_password')
    expect(testPayload).not.toHaveProperty('workspace_agent_token')

    await view.get('form').trigger('submit')
    await flushPromises()
    const [, payload] = mocks.put.mock.calls[0]!
    expect(payload).toMatchObject({ revision: 4, clear_opencode_password: true })
    expect(payload).not.toHaveProperty('opencode_password')
    view.unmount()
  })

  it('tests connectivity with existing_node_id, shows dual diagnostics and flags stale drafts', async () => {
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
            data_root: '/srv/data',
            path_style: 'posix',
          },
          capacity: { total: 1000, used: 250, free: 750 },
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
    const view = mountModal({ node: makeExecutionNode({ revision: 4 }) })
    await view.get('[data-action="test-connection"]').trigger('click')
    await flushPromises()

    expect(mocks.post).toHaveBeenCalledWith('/admin/execution-nodes/test-connection', expect.objectContaining({
      existing_node_id: 'node-a',
      node_id: 'node-a',
      storage_strategy: 'worktree',
      workspace_agent_url: 'https://agent-a.example.test',
      workspace_agent_timeout_seconds: 300,
      opencode_url: 'https://opencode-a.example.test',
      opencode_username: 'opencode',
      clear_opencode_password: false,
    }))
    const [, payload] = mocks.post.mock.calls[0]!
    expect(payload).not.toHaveProperty('workspace_agent_token')
    expect(payload).not.toHaveProperty('opencode_password')

    const agent = view.get('[data-test-result] [data-diagnostic="workspace-agent"]')
    expect(agent.text()).toContain('node-a')
    expect(agent.text()).toContain('/srv/data')
    expect(agent.text()).toContain('连接正常')
    const opencode = view.get('[data-test-result] [data-diagnostic="opencode"]')
    expect(opencode.text()).toContain('OPENCODE_AUTH_FAILED')
    expect(opencode.text()).toContain('OpenCode 鉴权失败')
    expect(view.find('[data-testid="test-stale"]').exists()).toBe(false)

    await view.get('[data-field="workspace_agent_url"]').setValue('https://agent-new.example.test')
    expect(view.get('[data-testid="test-stale"]').text()).toContain('配置已变更，建议重新测试连通性')
    view.unmount()
  })

  it('creates a node with required credentials and the initial status', async () => {
    const view = mountModal({ node: null })
    expect(view.find('[data-field="clear_opencode_password"]').exists()).toBe(false)
    await view.get('[data-field="node_id"]').setValue('new-node')
    await view.get('[data-field="display_name"]').setValue('新节点')
    await view.get('[data-field="workspace_agent_url"]').setValue('https://agent-new.example.test')
    await view.get('[data-field="workspace_agent_token"]').setValue('new-secret-token')
    await view.get('[data-field="opencode_url"]').setValue('https://opencode-new.example.test')
    await view.get('form').trigger('submit')
    await flushPromises()

    expect(mocks.post).toHaveBeenCalledWith('/admin/execution-nodes', expect.objectContaining({
      node_id: 'new-node',
      display_name: '新节点',
      storage_strategy: 'worktree',
      status: 'enabled',
      workspace_agent_url: 'https://agent-new.example.test',
      workspace_agent_token: 'new-secret-token',
      workspace_agent_timeout_seconds: 300,
      opencode_url: 'https://opencode-new.example.test',
      opencode_username: 'opencode',
      opencode_password: '',
      max_workspaces: 50,
      max_concurrent_sessions: 10,
    }))
    const [, payload] = mocks.post.mock.calls[0]!
    expect(payload).not.toHaveProperty('clear_opencode_password')
    expect(view.emitted('saved')).toHaveLength(1)
    view.unmount()
  })

  it('rejects submitting the masked placeholder as a credential', async () => {
    const view = mountModal({ node: makeExecutionNode() })
    await view.get('[data-field="workspace_agent_token"]').setValue('********')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(mocks.put).not.toHaveBeenCalled()
    expect(view.get('.form-message.is-error').text()).toContain('********')
    view.unmount()
  })
})
