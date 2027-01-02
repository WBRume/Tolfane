import { describe, expect, it } from 'vitest'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import {
  agentEndpointAddress,
  formatAgentDetailEntries,
  formatExecutionNodeError,
  nodeAgentLabel,
} from '../executionNodeFormat'
import {
  makeAgentEndpoint,
  makeAgentEndpointField,
  makeCustomWebhostEndpoint,
  makeCustomWebhostSchema,
  makeNodeAgentSchema,
} from './fixtures'

const i18n = createI18n({ legacy: false, locale: 'zh', messages: { zh } })
const t = i18n.global.t as unknown as (key: string, params?: Record<string, unknown>) => string
const te = i18n.global.te as unknown as (key: string) => boolean

describe('executionNodeFormat dynamic schema helpers', () => {
  it('resolves labels from schema short_label, then i18n, then raw backend name', () => {
    expect(nodeAgentLabel('custom-webhost', t, te, [makeCustomWebhostSchema()])).toBe('Custom')
    expect(nodeAgentLabel('dsh', t, te, [])).toBe('DSH')
    expect(nodeAgentLabel('unknown-agent', t, te, [])).toBe('unknown-agent')
  })

  it('extracts address by address_key, then url kind field, then endpoint.url fallback', () => {
    const custom = makeCustomWebhostSchema()
    expect(agentEndpointAddress(makeCustomWebhostEndpoint(), custom)).toBe('https://custom-a.example.test')

    const addressKeySchema = makeNodeAgentSchema({
      fields: [
        makeAgentEndpointField({ key: 'base_url', kind: 'url', address_key: true }),
        makeAgentEndpointField({ key: 'secondary_url', kind: 'url' }),
      ],
    })
    expect(agentEndpointAddress(
      makeAgentEndpoint({ base_url: 'https://primary.example.test', secondary_url: 'https://secondary.example.test' }),
      addressKeySchema,
    )).toBe('https://primary.example.test')

    const urlKindOnlySchema = makeNodeAgentSchema({
      fields: [makeAgentEndpointField({ key: 'secondary_url', kind: 'url' })],
    })
    expect(agentEndpointAddress(
      makeAgentEndpoint({ secondary_url: 'https://secondary.example.test', url: 'https://legacy.example.test' }),
      urlKindOnlySchema,
    )).toBe('https://secondary.example.test')

    expect(agentEndpointAddress(makeAgentEndpoint({ url: 'https://legacy.example.test' }), undefined))
      .toBe('https://legacy.example.test')
  })

  it('uses schema short_label for EXECUTION_NODE_IN_USE backend details', () => {
    const error = {
      response: {
        data: {
          detail: {
            code: 'EXECUTION_NODE_IN_USE',
            details: {
              backends: ['opencode', 'custom-webhost'],
              workspace_count: 2,
              pending_workspace_count: 0,
              active_jobs: 1,
            },
          },
        },
      },
    }
    expect(formatExecutionNodeError(error, 'ops_nodes.errors.update_failed', t, te, [makeCustomWebhostSchema()]))
      .toBe('执行节点仍有工作区或活跃作业正在使用 Agent 后端：OpenCode / Custom，无法移除。')
    expect(formatExecutionNodeError(error, 'ops_nodes.errors.update_failed', t, te))
      .toBe('执行节点仍有工作区或活跃作业正在使用 Agent 后端：OpenCode / custom-webhost，无法移除。')
  })

  it('formats known >detail keys/auth modes/booleans and passes through unknown keys', () => {
    const entries = formatAgentDetailEntries({
      username: 'opencode',
      auth_mode: 'cookie',
      has_token: true,
      region: 'eu-west',
      unknown_key: 'raw',
      disabled: false,
      nothing: null,
      blank: '',
    }, t, te)
    expect(entries).toEqual([
      { key: 'username', label: '用户名', value: 'opencode' },
      { key: 'auth_mode', label: '认证方式', value: 'Cookie 会话' },
      { key: 'has_token', label: '令牌', value: '已配置' },
      { key: 'region', label: '区域', value: 'eu-west' },
      { key: 'unknown_key', label: 'unknown_key', value: 'raw' },
      { key: 'disabled', label: 'disabled', value: '否' },
    ])
    expect(formatAgentDetailEntries({ auth_mode: 'token' }, t, te)[0]?.value).toBe('启动令牌')
    expect(formatAgentDetailEntries({ auth_mode: 'none' }, t, te)[0]?.value).toBe('无鉴权')
    expect(formatAgentDetailEntries(undefined, t, te)).toEqual([])
  })
})
