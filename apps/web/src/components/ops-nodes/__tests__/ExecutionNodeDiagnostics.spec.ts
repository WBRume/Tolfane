import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import ExecutionNodeDiagnostics from '../ExecutionNodeDiagnostics.vue'
import {
  DEFAULT_AGENT_SCHEMAS,
  makeConnectionTestResult,
  makeCustomWebhostAgentHealth,
  makeCustomWebhostSchema,
  makeDshAgentHealth,
  makeOpencodeAgentHealth,
} from './fixtures'
import type { ExecutionNodeAgentHealth, NodeAgentSchema } from '@/types/executionNode'

const i18n = createI18n({ legacy: false, locale: 'zh', messages: { zh } })

function mountDiagnostics(
  agents: Record<string, ExecutionNodeAgentHealth>,
  schemas: NodeAgentSchema[] = [...DEFAULT_AGENT_SCHEMAS, makeCustomWebhostSchema()],
) {
  return mount(ExecutionNodeDiagnostics, {
    props: {
      result: makeConnectionTestResult({ agents }),
      schemas,
    },
    global: { plugins: [i18n] },
  })
}

describe('ExecutionNodeDiagnostics', () => {
  it('renders dynamic cards, versions and non-sensitive details for built-in and custom agents', () => {
    const view = mountDiagnostics({
      opencode: makeOpencodeAgentHealth(),
      dsh: makeDshAgentHealth({ details: { auth_mode: 'none' } }),
      'custom-webhost': makeCustomWebhostAgentHealth(),
    })

    const opencode = view.get('[data-diagnostic="opencode"]')
    expect(opencode.text()).toContain('OpenCode')
    expect(opencode.text()).toContain('服务连接正常')
    expect(opencode.text()).toContain('版本 2.4.2')
    expect(opencode.get('[data-detail="username"]').text()).toBe('用户名：opencode')

    const dsh = view.get('[data-diagnostic="dsh"]')
    expect(dsh.text()).toContain('DSH')
    expect(dsh.get('[data-detail="auth_mode"]').text()).toBe('认证方式：无鉴权')

    const custom = view.get('[data-diagnostic="custom-webhost"]')
    expect(custom.get('strong').text()).toBe('Custom')
    expect(custom.text()).toContain('服务连接正常')
    expect(custom.get('[data-detail="region"]').text()).toBe('区域：eu-west')
    view.unmount()
  })

  it('maps common detail keys, auth modes and booleans while displaying unknown keys as-is', () => {
    const view = mountDiagnostics({
      'custom-webhost': makeCustomWebhostAgentHealth({
        details: {
          username: 'alice',
          auth_mode: 'token',
          has_token: true,
          region: 'ap-east',
          custom_flag: false,
          skipped: null,
          empty: '',
        },
      }),
    })
    const card = view.get('[data-diagnostic="custom-webhost"]')
    expect(card.get('[data-detail="username"]').text()).toBe('用户名：alice')
    expect(card.get('[data-detail="auth_mode"]').text()).toBe('认证方式：启动令牌')
    expect(card.get('[data-detail="has_token"]').text()).toBe('令牌：已配置')
    expect(card.get('[data-detail="region"]').text()).toBe('区域：ap-east')
    expect(card.get('[data-detail="custom_flag"]').text()).toBe('custom_flag：否')
    expect(card.find('[data-detail="skipped"]').exists()).toBe(false)
    expect(card.find('[data-detail="empty"]').exists()).toBe(false)
    view.unmount()
  })

  it('shows error_code and localized error text on failure', () => {
    const view = mountDiagnostics({
      'custom-webhost': makeCustomWebhostAgentHealth({
        ok: false,
        error_code: 'CUSTOM_AUTH_FAILED',
        error: '自定义服务鉴权失败。',
        details: { region: 'eu-west' },
      }),
    })
    const card = view.get('[data-diagnostic="custom-webhost"]')
    expect(card.text()).toContain('连接失败')
    expect(card.text()).toContain('CUSTOM_AUTH_FAILED')
    expect(card.text()).toContain('自定义服务鉴权失败。')
    expect(card.find('[data-detail="region"]').exists()).toBe(false)
    view.unmount()
  })
})
