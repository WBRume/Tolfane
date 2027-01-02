import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import ExecutionNodeTable from '../ExecutionNodeTable.vue'
import {
  DEFAULT_AGENT_SCHEMAS,
  makeConnectionTestResult,
  makeCustomWebhostAgentHealth,
  makeCustomWebhostNode,
  makeCustomWebhostSchema,
} from './fixtures'
import type { ExecutionNodeConnectionTestResult } from '@/types/executionNode'

const i18n = createI18n({ legacy: false, locale: 'zh', messages: { zh } })

function mountTable(options: {
  rowTests?: Record<string, ExecutionNodeConnectionTestResult>
} = {}) {
  return mount(ExecutionNodeTable, {
    props: {
      nodes: [makeCustomWebhostNode()],
      schemas: [...DEFAULT_AGENT_SCHEMAS, makeCustomWebhostSchema()],
      statusBusy: null,
      deleteBusy: null,
      testingId: null,
      rowTests: options.rowTests ?? {},
    },
    global: { plugins: [i18n] },
  })
}

describe('ExecutionNodeTable', () => {
  it('renders a custom-webhost endpoint, health and address dynamically with the 7-column layout', () => {
    const view = mountTable()
    expect(view.findAll('thead th')).toHaveLength(7)

    const row = view.get('[data-node-id="node-custom"]')
    const endpoint = row.get('[data-endpoint="custom-webhost"]')
    expect(endpoint.text()).toContain('Custom')
    expect(endpoint.text()).toContain('正常')
    const address = row.get('[data-url="custom-webhost"]')
    expect(address.text()).toContain('Custom')
    expect(address.text()).toContain('https://custom-a.example.test')
    expect(row.find('[data-endpoint="opencode"]').exists()).toBe(false)
    view.unmount()
  })

  it('passes schemas to the row diagnostics panel and renders custom details', () => {
    const view = mountTable({
      rowTests: {
        'node-custom': makeConnectionTestResult({
          node_id: 'node-custom',
          agents: {
            'custom-webhost': makeCustomWebhostAgentHealth(),
          },
        }),
      },
    })
    const diagnostics = view.get('[data-test-row="node-custom"]')
    const card = diagnostics.get('[data-diagnostic="custom-webhost"]')
    expect(card.text()).toContain('Custom')
    expect(card.text()).toContain('服务连接正常')
    expect(card.text()).toContain('区域：eu-west')

    diagnostics.get('.diag-close').trigger('click')
    expect(view.emitted('dismissTest')).toEqual([['node-custom']])
    view.unmount()
  })
})
