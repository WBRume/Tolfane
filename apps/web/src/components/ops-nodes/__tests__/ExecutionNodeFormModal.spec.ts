import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import ExecutionNodeFormModal from '../ExecutionNodeFormModal.vue'
import {
  DEFAULT_AGENT_SCHEMAS,
  makeConnectionTestResult,
  makeCustomWebhostNode,
  makeCustomWebhostSchema,
  makeDshNode,
  makeDualAgentNode,
  makeExecutionNode,
} from './fixtures'
import type { ExecutionNodeItem, NodeAgentSchema } from '@/types/executionNode'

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

function mountModal(options: {
  show?: boolean
  node?: ExecutionNodeItem | null
  schemas?: NodeAgentSchema[]
} = {}) {
  return mount(ExecutionNodeFormModal, {
    props: {
      show: options.show ?? true,
      node: options.node ?? null,
      schemas: options.schemas ?? DEFAULT_AGENT_SCHEMAS,
    },
    global: {
      plugins: [createI18n({ legacy: false, locale: 'zh', messages: { zh } })],
      stubs: { teleport: true },
    },
  })
}

function inputValue(view: ReturnType<typeof mountModal>, selector: string): string {
  return (view.get(selector).element as HTMLInputElement).value
}

async function fillNodeBasics(view: ReturnType<typeof mountModal>, nodeId = 'new-node') {
  await view.get('[data-field="node_id"]').setValue(nodeId)
  await view.get('[data-field="display_name"]').setValue('新节点')
  await view.get('[data-field="workspace_agent_url"]').setValue('https://agent-new.example.test')
  await view.get('[data-field="workspace_agent_token"]').setValue('new-secret-token')
}

describe('ExecutionNodeFormModal', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.put.mockResolvedValue({ data: makeExecutionNode({ display_name: '新名称', revision: 8 }) })
    mocks.post.mockResolvedValue({ data: makeExecutionNode({ node_id: 'new-node', display_name: '新节点' }) })
  })

  it('edits a dual-engine node, never backfills masked credentials and omits blank secrets on update', async () => {
    const node = makeDualAgentNode({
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

    expect((view.get('[data-field="opencode_enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect((view.get('[data-field="dsh_enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect(inputValue(view, '[data-field="opencode_url"]')).toBe('https://opencode-a.example.test')
    expect(inputValue(view, '[data-field="opencode_username"]')).toBe('opencode')
    expect(inputValue(view, '[data-field="dsh_url"]')).toBe('https://dsh-a.example.test')
    expect(inputValue(view, '[data-field="workspace_agent_token"]')).toBe('')
    expect(inputValue(view, '[data-field="opencode_password"]')).toBe('')
    expect(inputValue(view, '[data-field="dsh_browser_token"]')).toBe('')
    expect(inputValue(view, '[data-field="dsh_browser_cookie"]')).toBe('')

    const token = view.get('[data-field="workspace_agent_token"]').element as HTMLInputElement
    expect(token.placeholder).toContain('********')
    expect(token.placeholder).toContain('留空保持原凭据')
    const password = view.get('[data-field="opencode_password"]').element as HTMLInputElement
    expect(password.placeholder).toContain('********')
    expect(password.placeholder).toContain('留空保持原凭据')
    const dshToken = view.get('[data-field="dsh_browser_token"]').element as HTMLInputElement
    expect(dshToken.placeholder).toContain('********')
    expect(dshToken.placeholder).toContain('留空保持原凭据')
    const dshCookie = view.get('[data-field="dsh_browser_cookie"]').element as HTMLInputElement
    expect(dshCookie.placeholder).toContain('********')
    expect(dshCookie.placeholder).toContain('留空保持原凭据')

    expect(view.find('[data-clear-field="opencode.password"]').exists()).toBe(true)
    expect(view.find('[data-clear-field="dsh.browser_token"]').exists()).toBe(true)
    expect(view.find('[data-clear-field="dsh.browser_cookie"]').exists()).toBe(true)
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
      agent_endpoints: {
        opencode: {
          enabled: true,
          url: 'https://opencode-a.example.test',
          username: 'opencode',
        },
        dsh: {
          enabled: true,
          url: 'https://dsh-a.example.test',
        },
      },
    })
    expect(payload).not.toHaveProperty('workspace_agent_token')
    expect(payload).not.toHaveProperty('opencode_url')
    expect(payload).not.toHaveProperty('opencode_password')
    expect(payload).not.toHaveProperty('clear_opencode_password')
    expect(payload.agent_endpoints.opencode).not.toHaveProperty('password')
    expect(payload.agent_endpoints.opencode).not.toHaveProperty('clear_password')
    expect(payload.agent_endpoints.dsh).not.toHaveProperty('browser_token')
    expect(payload.agent_endpoints.dsh).not.toHaveProperty('browser_cookie')
    expect(payload.agent_endpoints.dsh).not.toHaveProperty('clear_browser_token')
    expect(payload.agent_endpoints.dsh).not.toHaveProperty('clear_browser_cookie')
    expect(JSON.stringify(payload)).not.toContain('********')
    expect(view.emitted('saved')).toHaveLength(1)
    view.unmount()
  })

  it('submits newly typed credentials and clears plaintext inputs immediately after saving', async () => {
    mocks.put.mockResolvedValue({ data: makeDualAgentNode({ display_name: '上海节点', revision: 3 }) })
    const view = mountModal({ node: makeDualAgentNode({ revision: 2 }) })
    await view.get('[data-field="workspace_agent_token"]').setValue('fresh-agent-token')
    await view.get('[data-field="opencode_password"]').setValue('fresh-password')
    await view.get('[data-field="dsh_browser_token"]').setValue('fresh-dsh-token')
    await view.get('[data-field="dsh_browser_cookie"]').setValue('fresh-dsh-cookie')
    await view.get('form').trigger('submit')
    await flushPromises()

    const [, payload] = mocks.put.mock.calls[0]!
    expect(payload).toMatchObject({
      workspace_agent_token: 'fresh-agent-token',
      revision: 2,
      agent_endpoints: {
        opencode: {
          enabled: true,
          url: 'https://opencode-a.example.test',
          username: 'opencode',
          password: 'fresh-password',
        },
        dsh: {
          enabled: true,
          url: 'https://dsh-a.example.test',
          browser_token: 'fresh-dsh-token',
          browser_cookie: 'fresh-dsh-cookie',
        },
      },
    })
    expect(payload.agent_endpoints.opencode).not.toHaveProperty('clear_password')
    expect(payload.agent_endpoints.dsh).not.toHaveProperty('clear_browser_token')
    expect(payload.agent_endpoints.dsh).not.toHaveProperty('clear_browser_cookie')
    expect(view.emitted('saved')).toHaveLength(1)
    expect(inputValue(view, '[data-field="workspace_agent_token"]')).toBe('')
    expect(inputValue(view, '[data-field="opencode_password"]')).toBe('')
    expect(inputValue(view, '[data-field="dsh_browser_token"]')).toBe('')
    expect(inputValue(view, '[data-field="dsh_browser_cookie"]')).toBe('')
    view.unmount()
  })

  it('clears the OpenCode password independently and disables its input', async () => {
    mocks.put.mockResolvedValue({
      data: makeDualAgentNode({
        revision: 5,
        agent_endpoints: {
          ...makeDualAgentNode().agent_endpoints,
          opencode: {
            ...makeDualAgentNode().agent_endpoints.opencode!,
            has_password: false,
            password_masked: '',
          },
        },
      }),
    })
    const view = mountModal({ node: makeDualAgentNode({ revision: 4 }) })
    await view.get('[data-field="opencode_password"]').setValue('will-be-cleared')
    await view.get('[data-clear-field="opencode.password"] input[type="checkbox"]').setValue(true)
    const passwordInput = view.get('[data-field="opencode_password"]').element as HTMLInputElement
    expect(passwordInput.disabled).toBe(true)
    expect(passwordInput.value).toBe('')
    expect((view.get('[data-field="dsh_browser_token"]').element as HTMLInputElement).disabled).toBe(false)
    expect((view.get('[data-field="dsh_browser_cookie"]').element as HTMLInputElement).disabled).toBe(false)

    mocks.post.mockResolvedValueOnce({ data: makeConnectionTestResult() })
    await view.get('[data-action="test-connection"]').trigger('click')
    await flushPromises()
    expect(mocks.post).toHaveBeenCalledWith('/admin/execution-nodes/test-connection', expect.objectContaining({
      existing_node_id: 'node-a',
      agent_endpoints: expect.objectContaining({
        opencode: {
          enabled: true,
          url: 'https://opencode-a.example.test',
          username: 'opencode',
          clear_password: true,
        },
        dsh: {
          enabled: true,
          url: 'https://dsh-a.example.test',
        },
      }),
    }))
    const [, testPayload] = mocks.post.mock.calls[0]!
    expect(testPayload.agent_endpoints.opencode).not.toHaveProperty('password')
    expect(testPayload.agent_endpoints.dsh).not.toHaveProperty('clear_browser_token')
    expect(testPayload).not.toHaveProperty('opencode_password')
    expect(testPayload).not.toHaveProperty('clear_opencode_password')
    expect(testPayload).not.toHaveProperty('workspace_agent_token')

    await view.get('form').trigger('submit')
    await flushPromises()
    const [, payload] = mocks.put.mock.calls[0]!
    expect(payload.agent_endpoints.opencode).toMatchObject({ clear_password: true })
    expect(payload.agent_endpoints.opencode).not.toHaveProperty('password')
    expect(payload.agent_endpoints.dsh).not.toHaveProperty('browser_token')
    view.unmount()
  })

  it('clears DSH token and cookie independently and disables only the cleared inputs', async () => {
    const view = mountModal({ node: makeDualAgentNode({ revision: 6 }) })
    await view.get('[data-field="dsh_browser_token"]').setValue('tmp-token')
    await view.get('[data-clear-field="dsh.browser_token"] input[type="checkbox"]').setValue(true)
    const tokenInput = view.get('[data-field="dsh_browser_token"]').element as HTMLInputElement
    const cookieInput = view.get('[data-field="dsh_browser_cookie"]').element as HTMLInputElement
    expect(tokenInput.disabled).toBe(true)
    expect(tokenInput.value).toBe('')
    expect(cookieInput.disabled).toBe(false)
    expect((view.get('[data-field="opencode_password"]').element as HTMLInputElement).disabled).toBe(false)

    await view.get('[data-field="dsh_browser_cookie"]').setValue('tmp-cookie')
    await view.get('[data-clear-field="dsh.browser_cookie"] input[type="checkbox"]').setValue(true)
    expect(cookieInput.disabled).toBe(true)
    expect(cookieInput.value).toBe('')

    await view.get('form').trigger('submit')
    await flushPromises()
    const [, payload] = mocks.put.mock.calls[0]!
    expect(payload.agent_endpoints.opencode).not.toHaveProperty('clear_password')
    expect(payload.agent_endpoints.dsh).toEqual({
      enabled: true,
      url: 'https://dsh-a.example.test',
      clear_browser_token: true,
      clear_browser_cookie: true,
    })
    view.unmount()
  })

  it('blocks test and submit until at least one Agent backend is enabled', async () => {
    const view = mountModal({ node: null })
    expect((view.get('[data-field="opencode_enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect((view.get('[data-field="dsh_enabled"]').element as HTMLInputElement).checked).toBe(false)
    expect(view.find('[data-backend-fields="dsh"]').exists()).toBe(false)
    expect(view.find('[data-clear-field="opencode.password"]').exists()).toBe(false)

    await fillNodeBasics(view)
    await view.get('[data-field="opencode_enabled"]').setValue(false)
    expect(view.find('[data-backend-fields="opencode"]').exists()).toBe(false)
    expect(view.find('[data-field="opencode_url"]').exists()).toBe(false)

    await view.get('[data-action="test-connection"]').trigger('click')
    await flushPromises()
    expect(view.get('.form-message.is-error').text()).toContain('至少启用一个 Agent 后端')
    expect(mocks.post).not.toHaveBeenCalled()

    await view.get('form').trigger('submit')
    await flushPromises()
    expect(view.get('.form-message.is-error').text()).toContain('至少启用一个 Agent 后端')
    expect(mocks.put).not.toHaveBeenCalled()
    expect(mocks.post).not.toHaveBeenCalled()
    view.unmount()
  })

  it('creates an OpenCode-only node with the unified agent_endpoints payload', async () => {
    const view = mountModal({ node: null })
    expect(view.find('[data-backend-fields="opencode"]').exists()).toBe(true)
    expect(view.find('[data-backend-fields="dsh"]').exists()).toBe(false)
    await fillNodeBasics(view)
    await view.get('[data-field="opencode_url"]').setValue('https://opencode-new.example.test')
    await view.get('[data-field="opencode_password"]').setValue('oc-secret')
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
      agent_endpoints: {
        opencode: {
          enabled: true,
          url: 'https://opencode-new.example.test',
          username: 'opencode',
          password: 'oc-secret',
        },
      },
      max_workspaces: 50,
      max_concurrent_sessions: 10,
    }))
    const [, payload] = mocks.post.mock.calls[0]!
    expect(payload).not.toHaveProperty('opencode_url')
    expect(payload).not.toHaveProperty('opencode_username')
    expect(payload).not.toHaveProperty('opencode_password')
    expect(payload.agent_endpoints).not.toHaveProperty('dsh')
    expect(payload.agent_endpoints.opencode).not.toHaveProperty('clear_password')
    expect(view.emitted('saved')).toHaveLength(1)
    expect(inputValue(view, '[data-field="opencode_password"]')).toBe('')
    expect(inputValue(view, '[data-field="workspace_agent_token"]')).toBe('')
    view.unmount()
  })

  it('creates a DSH-only node after disabling OpenCode', async () => {
    const view = mountModal({ node: null })
    await fillNodeBasics(view, 'dsh-node')
    await view.get('[data-field="opencode_enabled"]').setValue(false)
    await view.get('[data-field="dsh_enabled"]').setValue(true)
    expect(view.find('[data-backend-fields="opencode"]').exists()).toBe(false)
    expect(view.find('[data-backend-fields="dsh"]').exists()).toBe(true)
    await view.get('[data-field="dsh_url"]').setValue('https://dsh-new.example.test')
    await view.get('[data-field="dsh_browser_token"]').setValue('dsh-token')
    await view.get('[data-field="dsh_browser_cookie"]').setValue('dsh-cookie')
    await view.get('form').trigger('submit')
    await flushPromises()

    expect(mocks.post).toHaveBeenCalledWith('/admin/execution-nodes', expect.objectContaining({
      node_id: 'dsh-node',
      agent_endpoints: {
        dsh: {
          enabled: true,
          url: 'https://dsh-new.example.test',
          browser_token: 'dsh-token',
          browser_cookie: 'dsh-cookie',
        },
      },
    }))
    const [, payload] = mocks.post.mock.calls[0]!
    expect(payload.agent_endpoints).not.toHaveProperty('opencode')
    expect(inputValue(view, '[data-field="dsh_browser_token"]')).toBe('')
    expect(inputValue(view, '[data-field="dsh_browser_cookie"]')).toBe('')
    view.unmount()
  })

  it('creates a dual-engine node with OpenCode and DSH enabled together', async () => {
    const view = mountModal({ node: null })
    await fillNodeBasics(view, 'dual-node')
    await view.get('[data-field="opencode_url"]').setValue('https://opencode-dual.example.test')
    await view.get('[data-field="dsh_enabled"]').setValue(true)
    await view.get('[data-field="dsh_url"]').setValue('https://dsh-dual.example.test')
    await view.get('[data-field="dsh_browser_token"]').setValue('dual-token')
    await view.get('form').trigger('submit')
    await flushPromises()

    const [, payload] = mocks.post.mock.calls[0]!
    expect(payload.agent_endpoints).toEqual({
      opencode: {
        enabled: true,
        url: 'https://opencode-dual.example.test',
        username: 'opencode',
      },
      dsh: {
        enabled: true,
        url: 'https://dsh-dual.example.test',
        browser_token: 'dual-token',
      },
    })
    expect(inputValue(view, '[data-field="dsh_browser_token"]')).toBe('')
    view.unmount()
  })

  it('edits a DSH-only node without re-enabling OpenCode', async () => {
    const view = mountModal({ node: makeDshNode({ revision: 3 }) })
    expect((view.get('[data-field="opencode_enabled"]').element as HTMLInputElement).checked).toBe(false)
    expect((view.get('[data-field="dsh_enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect(view.find('[data-backend-fields="opencode"]').exists()).toBe(false)
    expect(view.find('[data-clear-field="dsh.browser_token"]').exists()).toBe(true)

    await view.get('form').trigger('submit')
    await flushPromises()
    const [, payload] = mocks.put.mock.calls[0]!
    expect(payload.agent_endpoints).toEqual({
      dsh: {
        enabled: true,
        url: 'https://dsh-a.example.test',
      },
    })
    expect(payload.agent_endpoints).not.toHaveProperty('opencode')
    view.unmount()
  })

  it('tests multi-agent connectivity with existing_node_id and renders dynamic diagnostics', async () => {
    mocks.post.mockResolvedValueOnce({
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
        agents: {
          opencode: {
            ok: true,
            latency_ms: 20,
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
    const view = mountModal({ node: makeDualAgentNode({ revision: 4 }) })
    await view.get('[data-action="test-connection"]').trigger('click')
    await flushPromises()

    expect(mocks.post).toHaveBeenCalledWith('/admin/execution-nodes/test-connection', expect.objectContaining({
      existing_node_id: 'node-a',
      node_id: 'node-a',
      storage_strategy: 'worktree',
      workspace_agent_url: 'https://agent-a.example.test',
      workspace_agent_timeout_seconds: 300,
      agent_endpoints: {
        opencode: {
          enabled: true,
          url: 'https://opencode-a.example.test',
          username: 'opencode',
        },
        dsh: {
          enabled: true,
          url: 'https://dsh-a.example.test',
        },
      },
    }))
    const [, payload] = mocks.post.mock.calls[0]!
    expect(payload).not.toHaveProperty('workspace_agent_token')
    expect(payload).not.toHaveProperty('opencode_url')
    expect(payload.agent_endpoints.opencode).not.toHaveProperty('password')
    expect(payload.agent_endpoints.dsh).not.toHaveProperty('browser_token')
    expect(payload.agent_endpoints.dsh).not.toHaveProperty('browser_cookie')

    const agent = view.get('[data-test-result] [data-diagnostic="workspace-agent"]')
    expect(agent.text()).toContain('node-a')
    expect(agent.text()).toContain('/srv/data')
    expect(agent.text()).toContain('连接正常')
    const opencode = view.get('[data-test-result] [data-diagnostic="opencode"]')
    expect(opencode.text()).toContain('服务连接正常')
    expect(opencode.text()).toContain('用户名：opencode')
    expect(opencode.text()).toContain('版本 2.4.2')
    const dsh = view.get('[data-test-result] [data-diagnostic="dsh"]')
    expect(dsh.text()).toContain('DSH_AUTH_FAILED')
    expect(dsh.text()).toContain('DSH 服务鉴权失败')
    expect(view.find('[data-testid="test-stale"]').exists()).toBe(false)

    await view.get('[data-field="workspace_agent_url"]').setValue('https://agent-new.example.test')
    expect(view.get('[data-testid="test-stale"]').text()).toContain('配置已变更，建议重新测试连通性')

    mocks.post.mockResolvedValueOnce({
      data: makeConnectionTestResult({
        agents: {
          opencode: {
            ok: true,
            latency_ms: 20,
            error_code: null,
            error: null,
            version: '2.4.2',
            details: { username: 'opencode' },
          },
          dsh: {
            ok: true,
            latency_ms: 16,
            error_code: null,
            error: null,
            version: null,
            details: { auth_mode: 'none' },
          },
        },
      }),
    })
    await view.get('[data-action="test-connection"]').trigger('click')
    await flushPromises()
    const dshOk = view.get('[data-test-result] [data-diagnostic="dsh"]')
    expect(dshOk.text()).toContain('服务连接正常')
    expect(dshOk.text()).toContain('认证方式：无鉴权')
    expect(view.find('[data-testid="test-stale"]').exists()).toBe(false)
    view.unmount()
  })

  it('surfaces 409 EXECUTION_NODE_IN_USE backend details when removing an in-use backend', async () => {
    mocks.put.mockRejectedValueOnce({
      response: {
        status: 409,
        data: {
          detail: {
            code: 'EXECUTION_NODE_IN_USE',
            message: '执行节点仍有工作区或活跃作业正在使用 Agent 后端：opencode，无法移除。',
            details: {
              backends: ['opencode'],
              workspace_count: 2,
              active_jobs: 1,
              pending_workspace_count: 0,
            },
          },
        },
      },
    })
    const view = mountModal({ node: makeDualAgentNode({ revision: 4 }) })
    await view.get('[data-field="opencode_enabled"]').setValue(false)
    await view.get('form').trigger('submit')
    await flushPromises()

    expect(mocks.put).toHaveBeenCalledTimes(1)
    const [, payload] = mocks.put.mock.calls[0]!
    expect(payload.agent_endpoints).not.toHaveProperty('opencode')
    expect(payload.agent_endpoints.dsh).toMatchObject({
      enabled: true,
      url: 'https://dsh-a.example.test',
    })
    const error = view.get('.form-message.is-error').text()
    expect(error).toContain('执行节点仍有工作区或活跃作业正在使用 Agent 后端：OpenCode，无法移除。')
    expect(view.get('[data-action="save"]').attributes('disabled')).toBeUndefined()
    view.unmount()
  })

  it('keeps user-entered input when the parent passes a fresh schemas array reference while open', async () => {
    const view = mountModal({ node: null, schemas: [...DEFAULT_AGENT_SCHEMAS] })
    await fillNodeBasics(view, 'keep-input-node')
    await view.get('[data-field="opencode_url"]').setValue('https://opencode-keep.example.test')
    await view.get('[data-field="opencode_password"]').setValue('typed-secret')
    await view.get('[data-field="dsh_enabled"]').setValue(true)
    await view.get('[data-field="dsh_url"]').setValue('https://dsh-keep.example.test')

    await view.setProps({ schemas: [...DEFAULT_AGENT_SCHEMAS] })
    await flushPromises()

    expect(inputValue(view, '[data-field="node_id"]')).toBe('keep-input-node')
    expect(inputValue(view, '[data-field="display_name"]')).toBe('新节点')
    expect(inputValue(view, '[data-field="workspace_agent_token"]')).toBe('new-secret-token')
    expect(inputValue(view, '[data-field="opencode_url"]')).toBe('https://opencode-keep.example.test')
    expect(inputValue(view, '[data-field="opencode_password"]')).toBe('typed-secret')
    expect((view.get('[data-field="dsh_enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect(inputValue(view, '[data-field="dsh_url"]')).toBe('https://dsh-keep.example.test')
    expect(view.findAll('[data-backend-card]').map(card => card.attributes('data-backend-card')))
      .toEqual(['opencode', 'dsh'])

    // A genuinely new schema is appended without touching existing drafts.
    await view.setProps({ schemas: [...DEFAULT_AGENT_SCHEMAS, makeCustomWebhostSchema()] })
    await flushPromises()
    expect(view.findAll('[data-backend-card]').map(card => card.attributes('data-backend-card')))
      .toEqual(['opencode', 'dsh', 'custom-webhost'])
    expect((view.get('[data-field="custom-webhost_enabled"]').element as HTMLInputElement).checked).toBe(false)
    expect(inputValue(view, '[data-field="opencode_url"]')).toBe('https://opencode-keep.example.test')
    expect(inputValue(view, '[data-field="opencode_password"]')).toBe('typed-secret')
    expect((view.get('[data-field="dsh_enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect(inputValue(view, '[data-field="dsh_url"]')).toBe('https://dsh-keep.example.test')
    view.unmount()
  })

  it('rejects submitting the masked placeholder as a credential', async () => {
    const view = mountModal({ node: makeExecutionNode() })
    await view.get('[data-field="opencode_password"]').setValue('********')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(mocks.put).not.toHaveBeenCalled()
    expect(view.get('.form-message.is-error').text()).toContain('********')
    view.unmount()
  })

  it('renders a third custom-webhost backend card from schemas, validates dynamically and submits it', async () => {
    const schemas = [...DEFAULT_AGENT_SCHEMAS, makeCustomWebhostSchema()]
    const view = mountModal({ node: null, schemas })

    expect(view.findAll('[data-backend-card]').map(card => card.attributes('data-backend-card')))
      .toEqual(['opencode', 'dsh', 'custom-webhost'])
    const customCard = view.get('[data-backend-card="custom-webhost"]')
    expect(customCard.text()).toContain('Custom Web Host')
    expect(customCard.text()).toContain('第三方 Web Agent，由执行节点托管。')
    expect((view.get('[data-field="custom-webhost_enabled"]').element as HTMLInputElement).checked).toBe(false)
    expect(view.find('[data-backend-fields="custom-webhost"]').exists()).toBe(false)

    await fillNodeBasics(view, 'custom-node')
    await view.get('[data-field="opencode_enabled"]').setValue(false)
    await view.get('[data-field="custom-webhost_enabled"]').setValue(true)
    expect(view.find('[data-backend-fields="custom-webhost"]').exists()).toBe(true)
    expect(view.find('[data-backend-fields="opencode"]').exists()).toBe(false)
    expect(view.find('[data-agent-field="custom-webhost.url"]').exists()).toBe(true)
    expect(view.find('[data-agent-field="custom-webhost.region"]').exists()).toBe(true)
    expect(view.find('[data-agent-field="custom-webhost.api_token"]').exists()).toBe(true)
    expect(view.get('[data-field="custom-webhost_url"]').attributes('type')).toBe('url')
    expect(view.get('[data-field="custom-webhost_url"]').attributes('maxlength')).toBe('500')
    expect(view.get('[data-field="custom-webhost_region"]').attributes('type')).toBe('text')
    expect(inputValue(view, '[data-field="custom-webhost_region"]')).toBe('eu-west')
    expect(view.get('[data-field="custom-webhost_api_token"]').attributes('type')).toBe('password')

    await view.get('form').trigger('submit')
    await flushPromises()
    expect(mocks.post).not.toHaveBeenCalled()
    expect(view.get('.form-message.is-error').text()).toContain('Custom 服务地址为必填项。')

    await view.get('[data-field="custom-webhost_url"]').setValue('ftp://custom.example.test')
    await view.get('form').trigger('submit')
    await flushPromises()
    expect(view.get('.form-message.is-error').text()).toContain('请输入有效的 Custom 服务地址 HTTP(S) 地址')

    await view.get('[data-field="custom-webhost_url"]').setValue(' https://custom.example.test ')
    await view.get('[data-field="custom-webhost_region"]').setValue(' eu-west-1 ')
    await view.get('[data-field="custom-webhost_api_token"]').setValue('custom-secret')
    await view.get('form').trigger('submit')
    await flushPromises()

    expect(mocks.post).toHaveBeenCalledWith('/admin/execution-nodes', expect.objectContaining({
      node_id: 'custom-node',
      agent_endpoints: {
        'custom-webhost': {
          enabled: true,
          url: 'https://custom.example.test',
          region: 'eu-west-1',
          api_token: 'custom-secret',
        },
      },
    }))
    const [, payload] = mocks.post.mock.calls[0]!
    expect(payload.agent_endpoints).not.toHaveProperty('opencode')
    expect(payload.agent_endpoints).not.toHaveProperty('dsh')
    expect(inputValue(view, '[data-field="custom-webhost_api_token"]')).toBe('')
    view.unmount()
  })

  it('masks an existing custom-webhost secret, toggles clear_api_token and omits blank secrets on update', async () => {
    const schemas = [...DEFAULT_AGENT_SCHEMAS, makeCustomWebhostSchema()]
    const node = makeCustomWebhostNode({ revision: 2 })
    const view = mountModal({ node, schemas })

    expect(view.findAll('[data-backend-card]').map(card => card.attributes('data-backend-card')))
      .toEqual(['opencode', 'dsh', 'custom-webhost'])
    expect((view.get('[data-field="opencode_enabled"]').element as HTMLInputElement).checked).toBe(false)
    expect((view.get('[data-field="dsh_enabled"]').element as HTMLInputElement).checked).toBe(false)
    expect((view.get('[data-field="custom-webhost_enabled"]').element as HTMLInputElement).checked).toBe(true)
    expect(inputValue(view, '[data-field="custom-webhost_url"]')).toBe('https://custom-a.example.test')
    expect(inputValue(view, '[data-field="custom-webhost_region"]')).toBe('eu-west')
    expect(inputValue(view, '[data-field="custom-webhost_api_token"]')).toBe('')
    const tokenInput = view.get('[data-field="custom-webhost_api_token"]').element as HTMLInputElement
    expect(tokenInput.placeholder).toContain('********')
    expect(tokenInput.placeholder).toContain('留空保持原凭据')

    const clearRow = view.get('[data-clear-field="custom-webhost.api_token"]')
    expect(clearRow.text()).toContain('清空 API Token')
    await view.get('[data-field="custom-webhost_api_token"]').setValue('temp-token')
    await view.get('[data-clear-field="custom-webhost.api_token"] input[type="checkbox"]').setValue(true)
    expect(tokenInput.disabled).toBe(true)
    expect(tokenInput.value).toBe('')
    expect(tokenInput.placeholder).toContain('将清空已存凭据')

    mocks.put.mockResolvedValueOnce({ data: makeCustomWebhostNode({ revision: 3 }) })
    await view.get('form').trigger('submit')
    await flushPromises()
    const [, payload] = mocks.put.mock.calls[0]!
    expect(payload.agent_endpoints).toEqual({
      'custom-webhost': {
        enabled: true,
        url: 'https://custom-a.example.test',
        region: 'eu-west',
        clear_api_token: true,
      },
    })
    expect(payload.agent_endpoints['custom-webhost']).not.toHaveProperty('api_token')
    expect(JSON.stringify(payload)).not.toContain('********')
    expect(inputValue(view, '[data-field="custom-webhost_api_token"]')).toBe('')
    expect(
      (view.get('[data-clear-field="custom-webhost.api_token"] input[type="checkbox"]').element as HTMLInputElement)
        .checked,
    ).toBe(false)
    expect(tokenInput.disabled).toBe(false)
    view.unmount()
  })
})
