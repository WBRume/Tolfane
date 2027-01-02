<script setup lang="ts">
import { computed } from 'vue'
import { useI18n } from 'vue-i18n'
import { X } from '@/components/icons'
import type {
  ExecutionNodeConnectionTestResult,
  NodeAgentSchema,
} from '@/types/executionNode'
import {
  endpointErrorText,
  formatAgentDetailEntries,
  formatBytes,
  formatDateTime,
  healthTone,
  nodeAgentLabel,
  type AgentDetailEntry,
} from './executionNodeFormat'

interface AgentDiagnosticCard {
  name: string
  label: string
  ok: boolean
  errorCode: string | null
  errorText: string
  rawError: string | null
  version: string | null
  details: AgentDetailEntry[]
}

const props = withDefaults(defineProps<{
  result: ExecutionNodeConnectionTestResult
  schemas?: NodeAgentSchema[]
  closable?: boolean
}>(), {
  schemas: () => [],
  closable: true,
})

const emit = defineEmits<{ close: [] }>()
const { t, te } = useI18n()

const identity = computed(() => props.result.workspace_agent.identity)

const latencyText = computed(() => t('ops_nodes.diagnostics.latency', {
  ms: props.result.latency_ms ?? '—',
}))

const checkedText = computed(() => (
  props.result.last_checked_at
    ? t('ops_nodes.diagnostics.last_checked', { time: formatDateTime(props.result.last_checked_at) })
    : t('ops_nodes.diagnostics.never_checked')
))

const agentCapacityText = computed(() => {
  const capacity = props.result.workspace_agent.capacity
  if (!capacity) return '—'
  if (capacity.total == null && capacity.used == null && capacity.free == null) return '—'
  return t('ops_nodes.diagnostics.capacity_text', {
    used: formatBytes(capacity.used),
    total: formatBytes(capacity.total),
    free: formatBytes(capacity.free),
  })
})

const agentErrorText = computed(() => endpointErrorText(
  props.result.workspace_agent.error_code,
  props.result.workspace_agent.error,
  t,
  te,
))

const agentCards = computed<AgentDiagnosticCard[]>(() => (
  Object.entries(props.result.agents ?? {}).map(([name, health]) => {
    const errorText = endpointErrorText(health.error_code, health.error, t, te)
    return {
      name,
      label: nodeAgentLabel(name, t, te, props.schemas),
      ok: Boolean(health.ok),
      errorCode: health.error_code ?? null,
      errorText,
      rawError: health.error && health.error !== errorText ? health.error : null,
      version: health.version ?? null,
      details: formatAgentDetailEntries(health.details, t, te),
    }
  })
))
</script>

<template>
  <section class="node-diagnostics" :data-health="result.health_status" role="status" aria-live="polite">
    <header class="diag-head">
      <div class="diag-summary">
        <span class="diag-status-tag" :class="healthTone(result.health_status)" data-diagnostic-overall>
          <span class="diag-status-dot" aria-hidden="true" />
          {{ $t('ops_nodes.health.' + result.health_status) }}
        </span>
        <code class="diag-node">{{ result.node_id }}</code>
        <span class="diag-meta">{{ latencyText }}</span>
        <span class="diag-meta">{{ checkedText }}</span>
      </div>
      <button
        v-if="closable"
        type="button"
        class="diag-close"
        :aria-label="$t('ops_nodes.diagnostics.close')"
        @click="emit('close')"
      >
        <X class="w-3.5 h-3.5" />
      </button>
    </header>

    <div class="diag-grid">
      <article
        class="diag-card"
        :class="result.workspace_agent.ok ? 'is-ok' : 'is-fail'"
        data-diagnostic="workspace-agent"
      >
        <header class="diag-card-head">
          <span class="diag-dot" aria-hidden="true" />
          <strong>{{ $t('ops_nodes.diagnostics.workspace_agent') }}</strong>
          <span class="diag-state">
            {{ $t(result.workspace_agent.ok ? 'ops_nodes.diagnostics.ok' : 'ops_nodes.diagnostics.failed') }}
          </span>
        </header>
        <template v-if="result.workspace_agent.ok">
          <dl class="diag-list">
            <div>
              <dt>{{ $t('ops_nodes.diagnostics.node_id') }}</dt>
              <dd><code>{{ identity?.node_id || '—' }}</code></dd>
            </div>
            <div>
              <dt>{{ $t('ops_nodes.diagnostics.strategy') }}</dt>
              <dd><code>{{ identity?.strategy || result.storage_strategy }}</code></dd>
            </div>
            <div>
              <dt>{{ $t('ops_nodes.diagnostics.data_root') }}</dt>
              <dd><code class="diag-wrap">{{ identity?.data_root || '—' }}</code></dd>
            </div>
            <div>
              <dt>{{ $t('ops_nodes.diagnostics.path_style') }}</dt>
              <dd><code>{{ identity?.path_style || '—' }}</code></dd>
            </div>
            <div class="diag-list-wide">
              <dt>{{ $t('ops_nodes.diagnostics.capacity') }}</dt>
              <dd>{{ agentCapacityText }}</dd>
            </div>
          </dl>
        </template>
        <template v-else>
          <p class="diag-error-code">
            <code v-if="result.workspace_agent.error_code">{{ result.workspace_agent.error_code }}</code>
            <span>{{ agentErrorText }}</span>
          </p>
          <p
            v-if="result.workspace_agent.error && result.workspace_agent.error !== agentErrorText"
            class="diag-raw"
          >
            {{ result.workspace_agent.error }}
          </p>
        </template>
      </article>

      <article
        v-for="agent in agentCards"
        :key="agent.name"
        class="diag-card"
        :class="agent.ok ? 'is-ok' : 'is-fail'"
        :data-diagnostic="agent.name"
      >
        <header class="diag-card-head">
          <span class="diag-dot" aria-hidden="true" />
          <strong>{{ agent.label }}</strong>
          <span class="diag-state">
            {{ $t(agent.ok ? 'ops_nodes.diagnostics.ok' : 'ops_nodes.diagnostics.failed') }}
          </span>
        </header>
        <template v-if="agent.ok">
          <p class="diag-line">{{ $t('ops_nodes.diagnostics.agent_ok') }}</p>
          <p v-if="agent.version" class="diag-line">
            {{ $t('ops_nodes.diagnostics.version', { version: agent.version }) }}
          </p>
          <ul v-if="agent.details.length" class="diag-detail-list">
            <li
              v-for="detail in agent.details"
              :key="detail.key"
              class="diag-line diag-detail-line"
              :data-detail="detail.key"
            >
              {{ $t('ops_nodes.diagnostics.detail_line', { label: detail.label, value: detail.value }) }}
            </li>
          </ul>
        </template>
        <template v-else>
          <p class="diag-error-code">
            <code v-if="agent.errorCode">{{ agent.errorCode }}</code>
            <span>{{ agent.errorText }}</span>
          </p>
          <p v-if="agent.rawError" class="diag-raw">{{ agent.rawError }}</p>
        </template>
      </article>
    </div>
  </section>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped>
.node-diagnostics {
  display: flex;
  flex-direction: column;
  gap: 0.75rem;
  padding: 0.9rem 1rem;
  border-radius: var(--radius-lg, 12px);
  border: 1px solid #e2e8f0;
  background: #f8fafc;
}

.node-diagnostics[data-health='healthy'] {
  border-color: #a7f3d0;
  background: #f0fdf4;
}

.node-diagnostics[data-health='degraded'] {
  border-color: #fde68a;
  background: #fffbeb;
}

.node-diagnostics[data-health='unhealthy'] {
  border-color: #fecaca;
  background: #fef2f2;
}

.diag-head {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.75rem;
}

.diag-summary {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.45rem 0.75rem;
  min-width: 0;
}

.diag-status-tag {
  display: inline-flex;
  align-items: center;
  gap: 0.35rem;
  padding: 0.14rem 0.45rem;
  border-radius: 4px;
  border: 1px solid #e2e8f0;
  background: #f1f5f9;
  color: #475569;
  font-size: 0.72rem;
  font-weight: 700;
  white-space: nowrap;
}

.diag-status-tag.green {
  border-color: #a7f3d0;
  background: #ecfdf5;
  color: #047857;
}

.diag-status-tag.amber {
  border-color: #fde68a;
  background: #fffbeb;
  color: #b45309;
}

.diag-status-tag.red {
  border-color: #fecaca;
  background: #fef2f2;
  color: #b91c1c;
}

.diag-status-tag.gray {
  border-color: #e2e8f0;
  background: #f1f5f9;
  color: #475569;
}

.diag-status-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
  flex-shrink: 0;
}

.diag-node {
  padding: 0.1rem 0.45rem;
  border-radius: 6px;
  background: rgba(255, 255, 255, 0.8);
  border: 1px solid #e2e8f0;
  color: #334155;
  font-size: 0.74rem;
}

.diag-meta {
  color: #64748b;
  font-size: 0.74rem;
  font-variant-numeric: tabular-nums;
}

.diag-close {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  flex-shrink: 0;
  padding: 0;
  border: 1px solid transparent;
  border-radius: 7px;
  background: transparent;
  color: #64748b;
  cursor: pointer;
  transition: background-color 150ms ease, color 150ms ease;
}

.diag-close:hover {
  background: rgba(255, 255, 255, 0.9);
  border-color: #e2e8f0;
  color: #0f172a;
}

.diag-grid {
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(230px, 1fr));
  gap: 0.75rem;
}

.diag-card {
  min-width: 0;
  padding: 0.75rem 0.85rem;
  border-radius: 10px;
  background: #ffffff;
  border: 1px solid #e2e8f0;
}

.diag-card.is-ok {
  border-color: rgba(16, 185, 129, 0.3);
}

.diag-card.is-fail {
  border-color: rgba(239, 68, 68, 0.3);
}

.diag-card-head {
  display: flex;
  align-items: center;
  gap: 0.45rem;
  margin-bottom: 0.55rem;
  font-size: 0.8rem;
  color: #0f172a;
}

.diag-dot {
  width: 8px;
  height: 8px;
  flex-shrink: 0;
  border-radius: 50%;
  background: #ef4444;
}

.diag-card.is-ok .diag-dot {
  background: #10b981;
  box-shadow: 0 0 0 2.5px rgba(16, 185, 129, 0.18);
}

.diag-card.is-fail .diag-dot {
  background: #ef4444;
  box-shadow: 0 0 0 2.5px rgba(239, 68, 68, 0.16);
}

.diag-state {
  margin-left: auto;
  font-size: 0.72rem;
  font-weight: 600;
  color: #047857;
}

.diag-card.is-fail .diag-state {
  color: #b91c1c;
}

.diag-list {
  display: grid;
  grid-template-columns: repeat(2, minmax(0, 1fr));
  gap: 0.4rem 0.75rem;
  margin: 0;
}

.diag-list > div {
  min-width: 0;
}

.diag-list-wide {
  grid-column: 1 / -1;
}

.diag-list dt {
  margin-bottom: 0.1rem;
  color: #64748b;
  font-size: 0.7rem;
}

.diag-list dd {
  margin: 0;
  color: #1e293b;
  font-size: 0.76rem;
  line-height: 1.45;
}

.diag-list code,
.diag-error-code code {
  padding: 0.06rem 0.32rem;
  border-radius: 5px;
  background: #f1f5f9;
  color: #334155;
  font-size: 0.72rem;
}

.diag-wrap {
  display: inline-block;
  max-width: 100%;
  overflow-wrap: anywhere;
}

.diag-line {
  margin: 0;
  color: #1e293b;
  font-size: 0.78rem;
  line-height: 1.5;
}

.diag-detail-list {
  margin: 0.2rem 0 0;
  padding: 0;
  list-style: none;
  display: flex;
  flex-direction: column;
  gap: 0.1rem;
}

.diag-detail-line {
  color: #475569;
}

.diag-error-code {
  display: flex;
  align-items: flex-start;
  flex-wrap: wrap;
  gap: 0.35rem;
  margin: 0;
  color: #b91c1c;
  font-size: 0.78rem;
  line-height: 1.5;
}

.diag-raw {
  margin: 0.35rem 0 0;
  color: #64748b;
  font-size: 0.72rem;
  line-height: 1.45;
}

@media (max-width: 720px) {
  .diag-grid {
    grid-template-columns: 1fr;
  }
}
</style>
