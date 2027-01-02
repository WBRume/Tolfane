import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import ExecutionNodeSelector from '../ExecutionNodeSelector.vue'
import type { WorkspaceExecutionNodeItem } from '@/types/executionNode'

function makeNode(overrides: Partial<WorkspaceExecutionNodeItem> = {}): WorkspaceExecutionNodeItem {
  return {
    node_id: 'node-a',
    display_name: '上海节点',
    description: '主构建节点',
    storage_strategy: 'worktree',
    status: 'enabled',
    health_status: 'healthy',
    workspace_agent_ok: true,
    supported_backends: ['opencode'],
    agents: {
      opencode: { ok: true, error_code: null },
    },
    workspace_count: 4,
    pending_workspace_count: 1,
    max_workspaces: 50,
    active_sessions: 2,
    max_concurrent_sessions: 10,
    heat_score: 12,
    heat_level: 'low',
    disk_used_ratio: 0.4,
    selectable: true,
    disabled_reason_code: null,
    ...overrides,
  }
}

function mountSelector(props: {
  modelValue?: string
  nodes: WorkspaceExecutionNodeItem[]
  total?: number
  selectableCount?: number
  resolvedNodeName?: string | null
}) {
  const total = props.total ?? props.nodes.length
  const selectableCount = props.selectableCount ?? props.nodes.filter(node => node.selectable).length
  return mount(ExecutionNodeSelector, {
    props: {
      modelValue: props.modelValue ?? '',
      nodes: props.nodes,
      total,
      selectableCount,
      resolvedNodeName: props.resolvedNodeName ?? null,
    },
    global: { plugins: [createI18n({ legacy: false, locale: 'zh', messages: { zh } })] },
  })
}

describe('ExecutionNodeSelector', () => {
  it('renders a compact auto-assigned summary for one healthy node and expands on demand', async () => {
    const node = makeNode({ node_id: 'node-solo', display_name: '单节点', heat_score: 12 })
    const view = mountSelector({ nodes: [node] })

    const summary = view.get('[data-single-node]')
    expect(summary.text()).toContain('单节点')
    expect(summary.text()).toContain('node-solo')
    expect(summary.text()).toContain('自动分配（推荐）')
    expect(summary.text()).toContain('健康')
    expect(summary.text()).toContain('启用')
    expect(summary.text()).toContain('5 / 50')
    expect(summary.text()).toContain('2 / 10')
    expect(summary.text()).toContain('低 · 12')
    expect(view.find('[data-multi-node]').exists()).toBe(false)
    expect(view.find('.node-options').exists()).toBe(false)

    await view.get('[data-node-toggle]').trigger('click')
    expect(view.get('[data-option="auto"]').attributes('aria-selected')).toBe('true')
    const option = view.get('.node-option[data-node-id="node-solo"]')
    expect(option.attributes('disabled')).toBeUndefined()
    expect(option.get('[data-engines]').text()).toBe('OpenCode')
    await option.trigger('click')
    expect(view.emitted('update:modelValue')).toEqual([['node-solo']])
    view.unmount()
  })

  it('shows an explicit warning with the reason when the only node is unavailable', () => {
    const node = makeNode({
      node_id: 'node-only',
      display_name: '唯一节点',
      status: 'draining',
      selectable: false,
      disabled_reason_code: 'NODE_DRAINING',
    })
    const view = mountSelector({ nodes: [node] })
    const banner = view.get('[data-node-unavailable]')
    expect(banner.attributes('role')).toBe('alert')
    expect(banner.text()).toContain('当前无可用执行节点')
    expect(banner.text()).toContain('唯一节点')
    expect(banner.text()).toContain('执行节点正在排空，暂不接受新工作区')
    expect(view.find('[data-single-node]').exists()).toBe(false)
    expect(view.find('[data-node-toggle]').exists()).toBe(false)
    view.unmount()
  })

  it('lists every candidate with health, runtime status, quota, sessions and heat; disables unavailable nodes', async () => {
    const healthy = makeNode({
      node_id: 'node-a',
      display_name: '上海节点',
      heat_score: 88,
      heat_level: 'critical',
      disk_used_ratio: 0.72,
    })
    const draining = makeNode({
      node_id: 'node-b',
      display_name: '北京节点',
      storage_strategy: 'xfs_reflink',
      status: 'draining',
      health_status: 'degraded',
      workspace_count: 10,
      pending_workspace_count: 2,
      max_workspaces: 20,
      heat_score: 61,
      heat_level: 'high',
      selectable: false,
      disabled_reason_code: 'NODE_DRAINING',
    })
    const view = mountSelector({ nodes: [healthy, draining], resolvedNodeName: '上海节点' })

    expect(view.find('[data-multi-node]').exists()).toBe(true)
    const trigger = view.get('[data-node-trigger]')
    expect(trigger.text()).toContain('自动分配（推荐）')
    expect(trigger.text()).toContain('将分配到：上海节点')
    await trigger.trigger('click')

    const optionA = view.get('.node-option[data-node-id="node-a"]')
    expect(optionA.text()).toContain('上海节点')
    expect(optionA.text()).toContain('node-a')
    expect(optionA.text()).toContain('健康')
    expect(optionA.text()).toContain('启用')
    expect(optionA.text()).toContain('5 / 50')
    expect(optionA.text()).toContain('2 / 10')
    expect(optionA.text()).toContain('72%')
    expect(optionA.text()).toContain('过载 · 88')
    expect(optionA.attributes('disabled')).toBeUndefined()

    const optionB = view.get('.node-option[data-node-id="node-b"]')
    expect(optionB.attributes('disabled')).toBeDefined()
    expect(optionB.attributes('aria-disabled')).toBe('true')
    expect(optionB.text()).toContain('降级')
    expect(optionB.text()).toContain('排空')
    expect(optionB.text()).toContain('12 / 20')
    expect(optionB.text()).toContain('高 · 61')
    expect(optionB.text()).toContain('不可选：执行节点正在排空，暂不接受新工作区')
    expect(optionB.find('.reason-tag').attributes('data-reason-code')).toBe('NODE_DRAINING')

    await optionB.trigger('click')
    expect(view.emitted('update:modelValue')).toBeUndefined()
    await optionA.trigger('click')
    expect(view.emitted('update:modelValue')).toEqual([['node-a']])
    view.unmount()
  })

  it('shows every disabled reason when all nodes are unavailable', async () => {
    const nodes = [
      makeNode({ node_id: 'node-d', display_name: '排空节点', status: 'draining', selectable: false, disabled_reason_code: 'NODE_DRAINING' }),
      makeNode({ node_id: 'node-x', display_name: '禁用节点', status: 'disabled', selectable: false, disabled_reason_code: 'NODE_DISABLED' }),
      makeNode({ node_id: 'node-u', display_name: '离线节点', health_status: 'unhealthy', selectable: false, disabled_reason_code: 'NODE_UNHEALTHY' }),
      makeNode({ node_id: 'node-f', display_name: '满配额节点', selectable: false, disabled_reason_code: 'NODE_WORKSPACE_QUOTA_EXCEEDED' }),
      makeNode({ node_id: 'node-g', display_name: '未配引擎节点', selectable: false, disabled_reason_code: 'NODE_AGENT_UNCONFIGURED' }),
    ]
    const view = mountSelector({ nodes })
    const banner = view.get('[data-node-unavailable]')
    expect(banner.text()).toContain('当前无可用执行节点')
    expect(banner.text()).toContain('执行节点正在排空，暂不接受新工作区')
    expect(banner.text()).toContain('执行节点已禁用，不能承接新工作区')
    expect(banner.text()).toContain('执行节点当前不健康或离线')
    expect(banner.text()).toContain('执行节点工作区配额已满')
    expect(banner.text()).toContain('执行节点未配置当前默认 Agent 引擎，不能承接新工作区')
    expect(view.find('[data-node-trigger]').exists()).toBe(false)
    await view.get('.node-refresh-btn').trigger('click')
    expect(view.emitted('refresh')).toHaveLength(1)
    view.unmount()
  })

  it('shows supported agent engines on node options and localizes NODE_AGENT_UNCONFIGURED', async () => {
    const nodes = [
      makeNode({
        node_id: 'node-oc',
        display_name: 'OpenCode 节点',
        supported_backends: ['opencode'],
        agents: { opencode: { ok: true, error_code: null } },
      }),
      makeNode({
        node_id: 'node-dsh',
        display_name: 'DSH 节点',
        supported_backends: ['dsh'],
        agents: { dsh: { ok: true, error_code: null } },
      }),
      makeNode({
        node_id: 'node-dual',
        display_name: '双引擎节点',
        supported_backends: ['opencode', 'dsh'],
        agents: {
          opencode: { ok: true, error_code: null },
          dsh: { ok: true, error_code: null },
        },
      }),
      makeNode({
        node_id: 'node-missing',
        display_name: '缺引擎节点',
        supported_backends: ['dsh'],
        agents: { dsh: { ok: true, error_code: null } },
        selectable: false,
        disabled_reason_code: 'NODE_AGENT_UNCONFIGURED',
      }),
    ]
    const view = mountSelector({ nodes })
    await view.get('[data-node-trigger]').trigger('click')

    expect(view.get('.node-option[data-node-id="node-oc"] [data-engines]').text()).toBe('OpenCode')
    expect(view.get('.node-option[data-node-id="node-dsh"] [data-engines]').text()).toBe('DSH')
    expect(view.get('.node-option[data-node-id="node-dual"] [data-engines]').text()).toBe('OpenCode / DSH')
    const disabled = view.get('.node-option[data-node-id="node-missing"]')
    expect(disabled.attributes('disabled')).toBeDefined()
    expect(disabled.text()).toContain('执行节点未配置当前默认 Agent 引擎，不能承接新工作区')
    expect(disabled.find('.reason-tag').attributes('data-reason-code')).toBe('NODE_AGENT_UNCONFIGURED')
    view.unmount()
  })
})
