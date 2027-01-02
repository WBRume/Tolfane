<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { BoltIcon as Bolt, Lock, Pencil, Trash2 } from '@/components/icons'
import type {
  ExecutionNodeConnectionTestResult,
  ExecutionNodeItem,
  ExecutionNodeStatus,
  NodeAgentSchema,
} from '@/types/executionNode'
import ExecutionNodeDiagnostics from './ExecutionNodeDiagnostics.vue'
import {
  STATUS_OPTIONS,
  agentEndpointAddress,
  formatDateTime,
  healthTone,
  nodeAgentEndpointEntries,
  nodeAgentLabel,
  percentOf,
  quotaLevel,
  statusTone,
} from './executionNodeFormat'

interface RowAgentEndpoint {
  name: string
  label: string
  url: string
  ok: boolean
  errorCode: string | null
  error: string | null
}

const props = withDefaults(defineProps<{
  nodes: ExecutionNodeItem[]
  statusBusy: string | null
  deleteBusy: string | null
  testingId: string | null
  rowTests: Record<string, ExecutionNodeConnectionTestResult>
  schemas?: NodeAgentSchema[]
}>(), {
  schemas: () => [],
})

const emit = defineEmits<{
  status: [node: ExecutionNodeItem, target: ExecutionNodeStatus]
  test: [node: ExecutionNodeItem]
  edit: [node: ExecutionNodeItem]
  delete: [node: ExecutionNodeItem]
  dismissTest: [nodeId: string]
}>()

const { t, te } = useI18n()

const rows = computed(() => props.nodes.map(node => {
  const usedWorkspaces = node.usage.workspace_count + node.usage.pending_workspace_count
  const agentEndpoints: RowAgentEndpoint[] = nodeAgentEndpointEntries(node.agent_endpoints).map(([name, endpoint]) => {
    const schema = props.schemas.find(item => item.name === name)
    const url = agentEndpointAddress(endpoint, schema)
    const health = node.health.agents?.[name]
    return {
      name,
      label: nodeAgentLabel(name, t, te, props.schemas),
      url,
      ok: Boolean(health?.ok),
      errorCode: health?.error_code ?? null,
      error: health?.error ?? null,
    }
  })
  return {
    node,
    testResult: props.rowTests[node.node_id] ?? null,
    usedWorkspaces,
    workspacePercent: percentOf(usedWorkspaces, node.max_workspaces),
    agentEndpoints,
  }
}))

function isBusy(node: ExecutionNodeItem): boolean {
  return props.statusBusy === node.node_id || props.deleteBusy === node.node_id
}

function endpointTitle(ok: boolean, code: string | null, error: string | null): string {
  if (ok) return t('ops_nodes.diagnostics.ok')
  return [code, error].filter(Boolean).join(' · ') || t('ops_nodes.health.fail')
}

function deleteBlockText(node: ExecutionNodeItem): string {
  return node.delete_block_reason || t('ops_nodes.delete.blocked_generic')
}
</script>

<template>
  <p v-if="!nodes.length" class="empty-table">{{ $t('ops_nodes.empty') }}</p>
  <div v-else class="table-scroll">
    <table class="storage-table node-table">
      <thead>
        <tr>
          <th scope="col">{{ $t('ops_nodes.table.node') }}</th>
          <th scope="col">{{ $t('ops_nodes.table.runtime_status') }}</th>
          <th scope="col">{{ $t('ops_nodes.table.health') }}</th>
          <th scope="col">{{ $t('ops_nodes.table.address') }}</th>
          <th scope="col">{{ $t('ops_nodes.table.quota') }}</th>
          <th scope="col">{{ $t('ops_nodes.table.load') }}</th>
          <th scope="col">{{ $t('ops_nodes.table.actions') }}</th>
        </tr>
      </thead>
      <tbody>
        <template v-for="row in rows" :key="row.node.node_id">
          <tr class="node-row" :data-node-id="row.node.node_id">
            <td data-col="node">
              <div class="node-identity">
                <strong class="node-name">{{ row.node.display_name }}</strong>
                <code class="node-id">{{ row.node.node_id }}</code>
              </div>
              <p v-if="row.node.description" class="node-desc">{{ row.node.description }}</p>
              <p v-if="row.node.data_root" class="node-root" :title="row.node.data_root">
                <span>{{ $t('ops_nodes.table.data_root') }}:</span>
                <code>{{ row.node.data_root }}</code>
              </p>
            </td>

            <td data-col="status">
              <span
                class="node-status-tag"
                :class="statusTone(row.node.status)"
                :data-status="row.node.status"
              >
                {{ $t('ops_nodes.status.' + row.node.status) }}
              </span>
              <span class="status-revision">rev {{ row.node.revision }}</span>
            </td>

            <td data-col="health">
              <span
                class="health-inline"
                :class="healthTone(row.node.health.health_status)"
                :data-health="row.node.health.health_status"
              >
                <span class="health-dot" aria-hidden="true" />
                {{ $t('ops_nodes.health.' + row.node.health.health_status) }}
              </span>
              <div class="health-endpoints">
                <span
                  class="endpoint"
                  :class="{ 'is-ok': row.node.health.workspace_agent_ok }"
                  data-endpoint="agent"
                  :title="endpointTitle(
                    row.node.health.workspace_agent_ok,
                    row.node.health.workspace_agent_error_code,
                    row.node.health.workspace_agent_error,
                  )"
                >
                  <span class="endpoint-dot" aria-hidden="true" />
                  {{ $t('ops_nodes.health.agent') }}
                  {{ $t(row.node.health.workspace_agent_ok ? 'ops_nodes.health.ok' : 'ops_nodes.health.fail') }}
                </span>
                <span
                  v-for="endpoint in row.agentEndpoints"
                  :key="endpoint.name"
                  class="endpoint"
                  :class="{ 'is-ok': endpoint.ok }"
                  :data-endpoint="endpoint.name"
                  :title="endpointTitle(endpoint.ok, endpoint.errorCode, endpoint.error)"
                >
                  <span class="endpoint-dot" aria-hidden="true" />
                  {{ endpoint.label }}
                  {{ $t(endpoint.ok ? 'ops_nodes.health.ok' : 'ops_nodes.health.fail') }}
                </span>
              </div>
              <div class="health-meta">
                <span>
                  {{ row.node.health.latency_ms != null
                    ? $t('ops_nodes.table.latency', { ms: row.node.health.latency_ms })
                    : $t('ops_nodes.table.latency_unknown') }}
                </span>
                <span v-if="row.node.health.last_checked_at">
                  · {{ $t('ops_nodes.table.last_checked', { time: formatDateTime(row.node.health.last_checked_at) }) }}
                </span>
              </div>
            </td>

            <td data-col="address">
              <span
                class="strategy-tag"
                :class="{ 'is-reflink': row.node.storage_strategy === 'xfs_reflink' }"
                :data-strategy="row.node.storage_strategy"
                :title="$t('ops_nodes.strategy_hint.' + row.node.storage_strategy)"
              >
                {{ $t('ops_nodes.strategy.' + row.node.storage_strategy) }}
              </span>
              <div class="node-urls">
                <div class="node-url-line" data-url="agent">
                  <span class="url-tag">{{ $t('ops_nodes.health.agent') }}</span>
                  <code class="node-url" :title="row.node.workspace_agent_url">{{ row.node.workspace_agent_url }}</code>
                </div>
                <div
                  v-for="endpoint in row.agentEndpoints"
                  :key="endpoint.name"
                  class="node-url-line"
                  :data-url="endpoint.name"
                >
                  <span class="url-tag">{{ endpoint.label }}</span>
                  <code class="node-url" :title="endpoint.url">{{ endpoint.url }}</code>
                </div>
              </div>
              <span class="node-timeout">
                {{ $t('ops_nodes.table.timeout', { seconds: row.node.workspace_agent_timeout_seconds }) }}
              </span>
            </td>

            <td data-col="quota">
              <div class="quota-numbers">
                <strong>{{ row.usedWorkspaces }} / {{ row.node.max_workspaces }}</strong>
                <span>{{ row.workspacePercent }}%</span>
              </div>
              <div
                class="quota-meter"
                role="progressbar"
                :aria-label="$t('ops_nodes.table.workspace_usage')"
                :aria-valuenow="row.workspacePercent"
                aria-valuemin="0"
                aria-valuemax="100"
              >
                <span
                  class="quota-meter-fill"
                  :data-level="quotaLevel(row.workspacePercent)"
                  :style="{ width: row.workspacePercent + '%' }"
                />
              </div>
              <div class="quota-detail">
                {{ $t('ops_nodes.table.workspace_detail', {
                  used: row.node.usage.workspace_count,
                  pending: row.node.usage.pending_workspace_count,
                }) }}
              </div>
            </td>

            <td data-col="load">
              <div class="quota-numbers">
                <strong>{{ row.node.usage.active_sessions }} / {{ row.node.max_concurrent_sessions }}</strong>
                <span>{{ $t('ops_nodes.table.active_sessions') }}</span>
              </div>
              <div class="quota-detail">
                {{ $t('ops_nodes.table.active_jobs', { jobs: row.node.usage.active_jobs }) }}
              </div>
              <div class="heat-row">
                <span class="heat-inline" :data-heat="row.node.heat.heat_level">
                  {{ $t('ops_nodes.heat.' + row.node.heat.heat_level) }} · {{ row.node.heat.heat_score }}
                </span>
                <span v-if="row.node.usage.disk_used_ratio != null" class="disk-ratio">
                  {{ $t('ops_nodes.table.disk_ratio', { percent: Math.round(row.node.usage.disk_used_ratio * 100) }) }}
                </span>
              </div>
            </td>

            <td class="node-actions-cell" data-col="actions">
              <div
                class="status-switch"
                role="group"
                :aria-label="$t('ops_nodes.status_switch.group', { name: row.node.display_name })"
              >
                <button
                  v-for="option in STATUS_OPTIONS"
                  :key="option"
                  type="button"
                  class="status-switch-btn"
                  :class="[`is-${option}`, { 'is-current': row.node.status === option }]"
                  data-action="status"
                  :data-target="option"
                  :disabled="row.node.status === option || isBusy(row.node) || testingId === row.node.node_id"
                  :title="$t('ops_nodes.status_switch.' + option + '_hint')"
                  @click="emit('status', row.node, option)"
                >
                  {{ $t('ops_nodes.status.' + option) }}
                </button>
              </div>
              <div class="row-actions">
                <button
                  type="button"
                  class="row-btn"
                  data-action="test"
                  :disabled="testingId === row.node.node_id || isBusy(row.node)"
                  @click="emit('test', row.node)"
                >
                  <Bolt class="w-3.5 h-3.5" />
                  <span>{{ $t(testingId === row.node.node_id ? 'ops_nodes.actions.testing' : 'ops_nodes.actions.test') }}</span>
                </button>
                <button
                  type="button"
                  class="row-btn"
                  data-action="edit"
                  :disabled="isBusy(row.node) || testingId === row.node.node_id"
                  @click="emit('edit', row.node)"
                >
                  <Pencil class="w-3.5 h-3.5" />
                  <span>{{ $t('ops_nodes.actions.edit') }}</span>
                </button>
                <span
                  v-if="!row.node.can_delete"
                  class="delete-blocked-wrap"
                  :title="deleteBlockText(row.node)"
                  data-delete-blocked="true"
                >
                  <button
                    type="button"
                    class="row-btn danger is-blocked"
                    data-action="delete"
                    aria-disabled="true"
                    :aria-label="deleteBlockText(row.node)"
                    :disabled="deleteBusy === row.node.node_id"
                    @click="emit('delete', row.node)"
                  >
                    <Lock class="w-3.5 h-3.5" />
                    <span>{{ $t('ops_nodes.actions.delete') }}</span>
                  </button>
                </span>
                <button
                  v-else
                  type="button"
                  class="row-btn danger"
                  data-action="delete"
                  :disabled="deleteBusy === row.node.node_id || isBusy(row.node) || testingId === row.node.node_id"
                  @click="emit('delete', row.node)"
                >
                  <Trash2 class="w-3.5 h-3.5" />
                  <span>{{ $t('ops_nodes.actions.delete') }}</span>
                </button>
              </div>
            </td>
          </tr>

          <tr v-if="row.testResult" class="node-test-row" :data-test-row="row.node.node_id">
            <td :colspan="7">
              <ExecutionNodeDiagnostics
                :result="row.testResult"
                :schemas="schemas"
                @close="emit('dismissTest', row.node.node_id)"
              />
            </td>
          </tr>
        </template>
      </tbody>
    </table>
  </div>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped src="../ops-storage/storageTables.css"></style>
<style scoped>
.node-table td {
  vertical-align: top;
  white-space: nowrap;
}

.node-table th,
.node-table td {
  padding: 0.75rem 0.5rem;
}

.node-table th:first-child,
.node-table td:first-child {
  padding-left: 0.9rem;
}

.node-table th:last-child,
.node-table td:last-child {
  padding-right: 0.75rem;
}

.node-identity {
  display: flex;
  align-items: center;
  gap: 0.45rem;
}

.node-name {
  color: var(--color-text-title, #0f172a);
  font-weight: 700;
  font-size: 0.86rem;
}

.node-id,
.node-url,
.node-root code {
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
}

.node-id {
  padding: 0.08rem 0.4rem;
  border-radius: 6px;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  color: #475569;
  font-size: 0.72rem;
}

.node-desc {
  margin: 0.35rem 0 0;
  max-width: 14.5rem;
  white-space: normal;
  color: var(--color-text-muted, #64748b);
  font-size: 0.76rem;
  line-height: 1.5;
}

.node-root {
  display: flex;
  align-items: center;
  gap: 0.3rem;
  margin: 0.3rem 0 0;
  max-width: 14.5rem;
  color: #64748b;
  font-size: 0.72rem;
}

.node-root code {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-size: 0.72rem;
}

.node-status-tag {
  display: inline-flex;
  align-items: center;
  padding: 0.14rem 0.45rem;
  border-radius: 4px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
  font-size: 0.72rem;
  font-weight: 700;
  white-space: nowrap;
}

.node-status-tag.blue {
  border-color: #bfdbfe;
  background: #eff6ff;
  color: #1d4ed8;
}

.node-status-tag.amber {
  border-color: #fde68a;
  background: #fffbeb;
  color: #b45309;
}

.node-status-tag.gray {
  border-color: #e2e8f0;
  background: #f8fafc;
  color: #475569;
}

.status-revision {
  display: block;
  margin-top: 0.3rem;
  color: #94a3b8;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.68rem;
  font-variant-numeric: tabular-nums;
}

.health-inline {
  display: inline-flex;
  align-items: center;
  gap: 0.35rem;
  color: #64748b;
  font-size: 0.76rem;
  font-weight: 700;
  white-space: nowrap;
}

.health-inline.green {
  color: #047857;
}

.health-inline.amber {
  color: #b45309;
}

.health-inline.red {
  color: #b91c1c;
}

.health-inline.gray {
  color: #64748b;
}

.health-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
  flex-shrink: 0;
}

.health-inline.green .health-dot {
  background: #10b981;
}

.health-inline.amber .health-dot {
  background: #f59e0b;
}

.health-inline.red .health-dot {
  background: #ef4444;
}

.health-inline.gray .health-dot {
  background: #94a3b8;
}

.health-endpoints {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.25rem 0.45rem;
  margin-top: 0.38rem;
}

.endpoint {
  display: inline-flex;
  align-items: center;
  gap: 0.28rem;
  padding: 0.1rem 0.35rem;
  border-radius: 4px;
  background: #fef2f2;
  color: #b91c1c;
  font-size: 0.68rem;
  font-weight: 600;
  white-space: nowrap;
}

.endpoint.is-ok {
  padding: 0;
  background: transparent;
  color: #475569;
  font-weight: 500;
}

.endpoint-dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: #ef4444;
  flex-shrink: 0;
}

.endpoint.is-ok .endpoint-dot {
  background: #10b981;
}

.health-meta {
  margin-top: 0.35rem;
  color: #94a3b8;
  font-size: 0.69rem;
  font-variant-numeric: tabular-nums;
}

.strategy-tag {
  display: inline-flex;
  align-items: center;
  padding: 0.1rem 0.42rem;
  border-radius: 4px;
  border: 1px solid #e2e8f0;
  background: #f1f5f9;
  color: #334155;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.69rem;
  font-weight: 600;
  white-space: nowrap;
}

.strategy-tag.is-reflink {
  border-color: #bae6fd;
  background: #f0f9ff;
  color: #0369a1;
}

.node-urls {
  display: flex;
  flex-direction: column;
  gap: 0.22rem;
  margin-top: 0.4rem;
  max-width: 12.5rem;
  min-width: 0;
}

.node-url-line {
  display: flex;
  align-items: baseline;
  gap: 0.28rem;
  min-width: 0;
}

.url-tag {
  flex-shrink: 0;
  color: #64748b;
  font-size: 0.64rem;
  font-weight: 700;
  line-height: 1.5;
  letter-spacing: 0.01em;
}

.node-url {
  flex: 1;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  color: #475569;
  font-size: 0.72rem;
}

.node-timeout {
  display: block;
  margin-top: 0.25rem;
  color: #94a3b8;
  font-size: 0.69rem;
}

.quota-numbers {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 0.75rem;
}

.quota-numbers strong {
  color: var(--color-text-title, #0f172a);
  font-size: 0.84rem;
  font-variant-numeric: tabular-nums;
}

.quota-numbers span {
  color: #64748b;
  font-size: 0.72rem;
  font-weight: 600;
  font-variant-numeric: tabular-nums;
}

.quota-meter {
  width: 6.5rem;
  height: 6px;
  margin-top: 0.4rem;
  border-radius: 3px;
  background: #e2e8f0;
  overflow: hidden;
}

.quota-meter-fill {
  display: block;
  height: 100%;
  border-radius: inherit;
  background: linear-gradient(90deg, #0ea5e9 0%, #3b82f6 100%);
  transition: width var(--transition-base, 250ms ease);
}

.quota-meter-fill[data-level='warning'] {
  background: linear-gradient(90deg, #fbbf24 0%, #f59e0b 100%);
}

.quota-meter-fill[data-level='critical'] {
  background: linear-gradient(90deg, #fb7185 0%, #e11d48 100%);
}

.quota-detail {
  margin-top: 0.3rem;
  color: #64748b;
  font-size: 0.7rem;
}

.heat-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.4rem;
  margin-top: 0.45rem;
}

.heat-inline {
  display: inline-flex;
  align-items: center;
  padding: 0.1rem 0.42rem;
  border-radius: 4px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #047857;
  font-size: 0.69rem;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.heat-inline[data-heat='medium'] {
  border-color: #bae6fd;
  background: #f0f9ff;
  color: #0369a1;
}

.heat-inline[data-heat='high'] {
  border-color: #fde68a;
  background: #fffbeb;
  color: #b45309;
}

.heat-inline[data-heat='critical'] {
  border-color: #fecaca;
  background: #fef2f2;
  color: #b91c1c;
}

.disk-ratio {
  color: #94a3b8;
  font-size: 0.69rem;
  font-variant-numeric: tabular-nums;
}

.node-actions-cell {
  min-width: 11.5rem;
}

.status-switch {
  display: inline-flex;
  align-items: center;
  padding: 2px;
  border-radius: 8px;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
}

.status-switch-btn {
  padding: 0.2rem 0.42rem;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: #64748b;
  font-size: 0.7rem;
  font-weight: 600;
  cursor: pointer;
  transition: background-color 150ms ease, color 150ms ease, box-shadow 150ms ease;
}

.status-switch-btn:hover:not(:disabled) {
  background: #ffffff;
  color: #0369a1;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.06);
}

.status-switch-btn.is-current {
  cursor: default;
  background: #ffffff;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.08);
  opacity: 1;
}

.status-switch-btn.is-current.is-enabled {
  color: #1d4ed8;
}

.status-switch-btn.is-current.is-draining {
  color: #92400e;
}

.status-switch-btn.is-current.is-disabled {
  color: #475569;
}

.status-switch-btn:disabled:not(.is-current) {
  opacity: 0.5;
  cursor: not-allowed;
}

.row-actions {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.3rem;
  margin-top: 0.5rem;
}

.row-btn {
  display: inline-flex;
  align-items: center;
  gap: 0.24rem;
  height: 28px;
  padding: 0 0.45rem;
  border-radius: 8px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #334155;
  font-size: 0.72rem;
  font-weight: 600;
  cursor: pointer;
  transition: all 150ms ease;
}

.row-btn:hover:not(:disabled) {
  border-color: #bae6fd;
  background: var(--color-primary-50, #f0f9ff);
  color: var(--color-primary-600, #0284c7);
}

.row-btn.danger:hover:not(:disabled) {
  border-color: #fecaca;
  background: #fef2f2;
  color: #b91c1c;
}

.row-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.row-btn.is-blocked {
  border-color: #fde68a;
  background: #fffbeb;
  color: #92400e;
  opacity: 1;
}

.row-btn.is-blocked:hover:not(:disabled) {
  border-color: #fcd34d;
  background: #fef3c7;
  color: #92400e;
}

.delete-blocked-wrap {
  display: inline-flex;
  cursor: help;
}

.node-test-row td {
  padding-top: 0;
  padding-bottom: 0.9rem;
  white-space: normal;
  background: rgba(248, 250, 252, 0.6);
}
</style>
