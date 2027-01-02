import { computed, onScopeDispose, shallowRef } from 'vue'
import {
  deleteExecutionNode,
  listExecutionNodes,
  testExecutionNodeConnection,
  updateExecutionNodeStatus,
} from '@/services/executionNodeApi'
import type {
  ExecutionNodeAgentHealth,
  ExecutionNodeConnectionTestResult,
  ExecutionNodeItem,
  ExecutionNodeStatus,
  NodeAgentSchema,
} from '@/types/executionNode'
import { computeExecutionNodeSummary } from '@/components/ops-nodes/executionNodeFormat'

export function useExecutionNodes() {
  const items = shallowRef<ExecutionNodeItem[]>([])
  const agentSchemas = shallowRef<NodeAgentSchema[]>([])
  const loading = shallowRef(false)
  const probing = shallowRef(false)
  const failure = shallowRef<unknown>(null)
  const statusBusy = shallowRef<string | null>(null)
  const deleteBusy = shallowRef<string | null>(null)
  const testingId = shallowRef<string | null>(null)
  const rowTests = shallowRef<Record<string, ExecutionNodeConnectionTestResult>>({})
  let abort: AbortController | null = null

  const summary = computed(() => computeExecutionNodeSummary(items.value))

  function upsertNode(node: ExecutionNodeItem) {
    const index = items.value.findIndex(item => item.node_id === node.node_id)
    if (index < 0) {
      items.value = [...items.value, node]
      return
    }
    const next = items.value.slice()
    next[index] = node
    items.value = next
  }

  function applyTestResult(nodeId: string, result: ExecutionNodeConnectionTestResult) {
    const current = items.value.find(item => item.node_id === nodeId)
    if (!current) return
    const agents: Record<string, ExecutionNodeAgentHealth> = {}
    for (const [name, health] of Object.entries(result.agents ?? {})) {
      const entry: ExecutionNodeAgentHealth = {
        ok: Boolean(health.ok),
        latency_ms: health.latency_ms ?? null,
        error_code: health.error_code ?? null,
        error: health.error ?? null,
        version: health.version ?? null,
      }
      if (health.details) entry.details = { ...health.details }
      agents[name] = entry
    }
    upsertNode({
      ...current,
      health: {
        health_status: result.health_status,
        workspace_agent_ok: result.workspace_agent.ok,
        workspace_agent_error_code: result.workspace_agent.error_code,
        workspace_agent_error: result.workspace_agent.error,
        agents,
        latency_ms: result.latency_ms,
        last_checked_at: result.last_checked_at,
        last_healthy_at: result.ok ? result.last_checked_at : current.health.last_healthy_at,
        consecutive_failures: result.ok ? 0 : current.health.consecutive_failures + 1,
      },
    })
  }

  async function load(refreshHealth = false) {
    abort?.abort()
    const controller = new AbortController()
    abort = controller
    loading.value = true
    probing.value = refreshHealth
    failure.value = null
    try {
      const response = await listExecutionNodes(refreshHealth, controller.signal)
      if (abort !== controller) return
      items.value = response.items
      agentSchemas.value = response.agent_schemas ?? []
    } catch (error) {
      if (abort !== controller || controller.signal.aborted) return
      failure.value = error
    } finally {
      if (abort === controller) {
        loading.value = false
        probing.value = false
      }
    }
  }

  async function updateStatus(nodeId: string, status: ExecutionNodeStatus, revision: number) {
    if (statusBusy.value) throw new Error('execution node status update already in progress')
    statusBusy.value = nodeId
    try {
      const updated = await updateExecutionNodeStatus(nodeId, { status, revision })
      upsertNode(updated)
      return updated
    } finally {
      statusBusy.value = null
    }
  }

  async function removeNode(nodeId: string) {
    if (deleteBusy.value) throw new Error('execution node delete already in progress')
    deleteBusy.value = nodeId
    try {
      await deleteExecutionNode(nodeId)
      items.value = items.value.filter(item => item.node_id !== nodeId)
      const nextTests = { ...rowTests.value }
      delete nextTests[nodeId]
      rowTests.value = nextTests
    } finally {
      deleteBusy.value = null
    }
  }

  async function testNode(node: ExecutionNodeItem) {
    if (testingId.value) return null
    testingId.value = node.node_id
    try {
      const result = await testExecutionNodeConnection({ existing_node_id: node.node_id })
      rowTests.value = { ...rowTests.value, [node.node_id]: result }
      applyTestResult(node.node_id, result)
      return result
    } finally {
      if (testingId.value === node.node_id) testingId.value = null
    }
  }

  function dismissTest(nodeId: string) {
    if (!(nodeId in rowTests.value)) return
    const nextTests = { ...rowTests.value }
    delete nextTests[nodeId]
    rowTests.value = nextTests
  }

  function clear() {
    abort?.abort()
    abort = null
    items.value = []
    agentSchemas.value = []
    loading.value = false
    probing.value = false
    failure.value = null
    statusBusy.value = null
    deleteBusy.value = null
    testingId.value = null
    rowTests.value = {}
  }

  onScopeDispose(clear)

  return {
    items,
    agentSchemas,
    loading,
    probing,
    failure,
    statusBusy,
    deleteBusy,
    testingId,
    rowTests,
    summary,
    load,
    clear,
    upsertNode,
    updateStatus,
    removeNode,
    testNode,
    dismissTest,
  }
}
