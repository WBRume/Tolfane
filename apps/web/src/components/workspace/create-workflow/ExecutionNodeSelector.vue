<!-- Execution node selector for the workspace creation wizard. -->
<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Check, ChevronDown, ExclamationTriangleIcon, RefreshCw } from '@/components/icons'
import { nodeAgentLabel } from '@/components/ops-nodes/executionNodeFormat'
import type { WorkspaceExecutionNodeItem } from '@/types/executionNode'

const props = withDefaults(defineProps<{
  /** '' / 'auto' means automatic placement; otherwise a concrete node_id. */
  modelValue: string
  nodes: WorkspaceExecutionNodeItem[]
  total: number
  selectableCount: number
  loading?: boolean
  resolvedNodeName?: string | null
  resolvedNodeId?: string | null
}>(), {
  loading: false,
  resolvedNodeName: null,
  resolvedNodeId: null,
})

const emit = defineEmits<{
  (e: 'update:modelValue', value: string): void
  (e: 'refresh'): void
}>()

const { t, te } = useI18n()
const rootRef = ref<HTMLElement | null>(null)
const open = ref(false)
const expanded = ref(false)
const listboxId = useId()

const isAuto = computed(() => !props.modelValue || props.modelValue === 'auto')
const singleNode = computed(() => (
  props.total === 1 && props.nodes.length === 1 ? props.nodes[0]! : null
))
const allUnavailable = computed(() => props.total > 0 && props.selectableCount <= 0)
const selectedNode = computed(() => (
  isAuto.value ? null : props.nodes.find(item => item.node_id === props.modelValue) ?? null
))
const resolvedLabel = computed(() => props.resolvedNodeName || props.resolvedNodeId || '')

function translateOptional(key: string, fallbackKey: string): string {
  if (typeof te === 'function' && !te(key)) return t(fallbackKey)
  return t(key)
}

function reasonLabel(item: WorkspaceExecutionNodeItem): string {
  const code = item.disabled_reason_code || 'NODE_UNAVAILABLE'
  return translateOptional(
    `workspace_create.node_selector.reasons.${code}`,
    'workspace_create.node_selector.reasons.NODE_UNAVAILABLE',
  )
}

function workspaceUsed(item: WorkspaceExecutionNodeItem): number {
  return item.workspace_count + item.pending_workspace_count
}

function supportedEnginesLabel(item: WorkspaceExecutionNodeItem): string {
  const backends = Array.isArray(item.supported_backends) ? item.supported_backends : []
  return backends.map(backend => nodeAgentLabel(backend, t, te)).join(' / ')
}

function heatLabel(item: WorkspaceExecutionNodeItem): string {
  return t(`workspace_create.node_selector.heat_levels.${item.heat_level}`)
}

function selectAuto() {
  emit('update:modelValue', '')
  open.value = false
  expanded.value = false
}

function selectNode(item: WorkspaceExecutionNodeItem) {
  if (!item.selectable) return
  emit('update:modelValue', item.node_id)
  open.value = false
  expanded.value = false
}

function toggleDropdown() {
  if (props.loading) return
  open.value = !open.value
}

function onDocumentPointerDown(event: PointerEvent) {
  if (!open.value) return
  if (rootRef.value && !rootRef.value.contains(event.target as Node)) open.value = false
}

watch(() => props.total, () => {
  open.value = false
  expanded.value = false
})

onMounted(() => {
  document.addEventListener('pointerdown', onDocumentPointerDown)
})

onBeforeUnmount(() => {
  document.removeEventListener('pointerdown', onDocumentPointerDown)
})
</script>

<template>
  <section
    v-if="total > 0 && nodes.length > 0"
    ref="rootRef"
    class="node-selector"
    data-execution-node-selector
    :aria-busy="loading ? 'true' : undefined"
    @keydown.esc="open = false"
  >
    <div class="node-selector-heading">
      <span class="node-selector-title">{{ $t('workspace_create.node_selector.label') }}</span>
      <button
        type="button"
        class="node-refresh-btn"
        data-node-refresh
        :disabled="loading"
        :title="$t('workspace_create.node_selector.refresh')"
        @click="emit('refresh')"
      >
        <RefreshCw class="w-3.5 h-3.5" :class="{ spin: loading }" aria-hidden="true" />
        <span>{{ $t('workspace_create.node_selector.refresh') }}</span>
      </button>
    </div>

    <!-- All nodes unavailable: block creation with explicit reasons. -->
    <div
      v-if="allUnavailable"
      class="node-unavailable"
      role="alert"
      data-node-unavailable
      data-all-unavailable
    >
      <div class="node-unavailable-title">
        <ExclamationTriangleIcon class="w-4 h-4" aria-hidden="true" />
        <strong>{{ $t('workspace_create.node_selector.unavailable_title') }}</strong>
      </div>
      <p class="node-unavailable-hint">{{ $t('workspace_create.node_selector.unavailable_hint') }}</p>
      <ul class="node-unavailable-list">
        <li v-for="item in nodes" :key="item.node_id" :data-disabled-node="item.node_id">
          <strong>{{ item.display_name }}</strong>
          <code>{{ item.node_id }}</code>
          <span class="reason-tag" :data-reason-code="item.disabled_reason_code || 'NODE_UNAVAILABLE'">
            {{ reasonLabel(item) }}
          </span>
        </li>
      </ul>
    </div>

    <!-- Single healthy node: compact summary line with optional expansion. -->
    <div
      v-else-if="singleNode"
      class="node-single"
      data-single-node
      :data-auto-selected="isAuto ? 'true' : 'false'"
    >
      <div class="node-single-line">
        <span class="node-single-target">
          <span class="node-auto-tag" data-selection-mode>
            {{ isAuto ? $t('workspace_create.node_selector.auto') : $t('workspace_create.node_selector.manual_selected') }}
          </span>
          <span class="node-single-caption">{{ $t('workspace_create.node_selector.single_summary', { name: singleNode.display_name }) }}</span>
          <code class="node-id">{{ singleNode.node_id }}</code>
        </span>
        <span class="node-single-meta">
          <span class="health-badge" :data-health="singleNode.health_status">
            <span class="health-dot" aria-hidden="true" />
            {{ $t(`workspace_create.node_selector.health.${singleNode.health_status}`) }}
          </span>
          <span class="status-text" :data-status="singleNode.status">
            {{ $t(`workspace_create.node_selector.status.${singleNode.status}`) }}
          </span>
          <span class="node-single-metric" data-metric="quota">
            {{ $t('workspace_create.node_selector.quota') }}
            {{ $t('workspace_create.node_selector.quota_value', { used: workspaceUsed(singleNode), max: singleNode.max_workspaces }) }}
          </span>
          <span class="node-single-metric" data-metric="sessions">
            {{ $t('workspace_create.node_selector.sessions') }}
            {{ $t('workspace_create.node_selector.sessions_value', { active: singleNode.active_sessions, max: singleNode.max_concurrent_sessions }) }}
          </span>
          <span class="node-single-metric metric-heat" data-metric="heat" :data-heat="singleNode.heat_level">
            {{ $t('workspace_create.node_selector.heat') }} {{ heatLabel(singleNode) }} · {{ singleNode.heat_score }}
          </span>
        </span>
        <button
          type="button"
          class="node-summary-toggle"
          :aria-expanded="expanded"
          :aria-controls="listboxId"
          data-node-toggle
          @click="expanded = !expanded"
        >
          {{ expanded ? $t('workspace_create.node_selector.collapse') : $t('workspace_create.node_selector.single_toggle') }}
          <ChevronDown class="w-3.5 h-3.5" :class="{ 'is-open': expanded }" aria-hidden="true" />
        </button>
      </div>

      <div
        v-if="expanded"
        :id="listboxId"
        class="node-options node-options-inline"
        role="listbox"
        :aria-label="$t('workspace_create.node_selector.options_title')"
      >
        <button
          type="button"
          role="option"
          class="node-option node-option-auto"
          :class="{ 'is-selected': isAuto }"
          data-option="auto"
          :aria-selected="isAuto"
          @click="selectAuto"
        >
          <span class="option-copy">
            <strong>{{ $t('workspace_create.node_selector.auto') }}</strong>
            <small>
              {{ resolvedLabel
                ? $t('workspace_create.node_selector.auto_resolved', { node: resolvedLabel })
                : $t('workspace_create.node_selector.auto_hint') }}
            </small>
          </span>
          <span class="option-check" aria-hidden="true">
            <Check v-if="isAuto" class="w-4 h-4" />
          </span>
        </button>
        <button
          type="button"
          role="option"
          class="node-option"
          :class="{ 'is-selected': modelValue === singleNode.node_id, 'is-disabled': !singleNode.selectable }"
          :data-node-id="singleNode.node_id"
          :data-selectable="singleNode.selectable ? 'true' : 'false'"
          :aria-selected="modelValue === singleNode.node_id"
          :aria-disabled="!singleNode.selectable"
          :disabled="!singleNode.selectable"
          @click="selectNode(singleNode)"
        >
          <span class="option-main">
            <span class="option-primary">
              <span class="option-identity">
                <strong class="option-name">{{ singleNode.display_name }}</strong>
                <code class="node-id">{{ singleNode.node_id }}</code>
                <span class="option-strategy">{{ singleNode.storage_strategy }}</span>
                <span v-if="supportedEnginesLabel(singleNode)" class="option-engines" data-engines>
                  {{ supportedEnginesLabel(singleNode) }}
                </span>
              </span>
              <span class="option-vitals">
                <span class="health-badge" :data-health="singleNode.health_status">
                  <span class="health-dot" aria-hidden="true" />
                  {{ $t(`workspace_create.node_selector.health.${singleNode.health_status}`) }}
                </span>
                <span class="status-text" :data-status="singleNode.status">
                  {{ $t(`workspace_create.node_selector.status.${singleNode.status}`) }}
                </span>
              </span>
            </span>
            <span class="option-metrics">
              <span data-metric="quota">
                {{ $t('workspace_create.node_selector.quota') }}
                <strong>{{ $t('workspace_create.node_selector.quota_value', { used: workspaceUsed(singleNode), max: singleNode.max_workspaces }) }}</strong>
              </span>
              <span class="metric-sep" aria-hidden="true">·</span>
              <span data-metric="sessions">
                {{ $t('workspace_create.node_selector.sessions') }}
                <strong>{{ $t('workspace_create.node_selector.sessions_value', { active: singleNode.active_sessions, max: singleNode.max_concurrent_sessions }) }}</strong>
              </span>
              <span class="metric-sep" aria-hidden="true">·</span>
              <span data-metric="disk">
                {{ $t('workspace_create.node_selector.disk') }}
                <strong>{{ singleNode.disk_used_ratio != null ? `${Math.round(singleNode.disk_used_ratio * 100)}%` : $t('workspace_create.node_selector.disk_unknown') }}</strong>
              </span>
              <span class="metric-sep" aria-hidden="true">·</span>
              <span class="metric-heat" data-metric="heat" :data-heat="singleNode.heat_level">
                {{ $t('workspace_create.node_selector.heat') }}
                <strong>{{ heatLabel(singleNode) }} · {{ singleNode.heat_score }}</strong>
              </span>
            </span>
            <span
              v-if="!singleNode.selectable"
              class="reason-tag"
              :data-reason-code="singleNode.disabled_reason_code || 'NODE_UNAVAILABLE'"
            >
              {{ $t('workspace_create.node_selector.disabled_option') }}：{{ reasonLabel(singleNode) }}
            </span>
          </span>
          <span class="option-check" aria-hidden="true">
            <Check v-if="modelValue === singleNode.node_id" class="w-4 h-4" />
          </span>
        </button>
      </div>
    </div>

    <!-- Multiple selectable nodes: dropdown selector. -->
    <div v-else class="node-multi" data-multi-node>
      <button
        type="button"
        class="node-selector-trigger"
        aria-haspopup="listbox"
        :aria-expanded="open"
        :aria-controls="listboxId"
        :disabled="loading"
        data-node-trigger
        @click="toggleDropdown"
      >
        <span class="trigger-copy">
          <template v-if="isAuto">
            <strong class="trigger-strong">{{ $t('workspace_create.node_selector.auto') }}</strong>
            <span class="trigger-note">
              · {{ resolvedLabel
                ? $t('workspace_create.node_selector.auto_resolved', { node: resolvedLabel })
                : $t('workspace_create.node_selector.auto_hint') }}
            </span>
          </template>
          <template v-else-if="selectedNode">
            <strong class="trigger-strong">{{ selectedNode.display_name }}</strong>
            <code class="node-id">{{ selectedNode.node_id }}</code>
            <span class="health-badge" :data-health="selectedNode.health_status">
              <span class="health-dot" aria-hidden="true" />
              {{ $t(`workspace_create.node_selector.health.${selectedNode.health_status}`) }}
            </span>
          </template>
          <template v-else>
            <strong class="trigger-strong">{{ $t('workspace_create.node_selector.auto') }}</strong>
            <span class="trigger-note">· {{ $t('workspace_create.node_selector.auto_hint') }}</span>
          </template>
        </span>
        <span class="trigger-tail">
          <code class="trigger-count">{{ selectableCount }} / {{ total }}</code>
          <ChevronDown class="w-4 h-4" :class="{ 'is-open': open }" aria-hidden="true" />
        </span>
      </button>

      <div
        v-if="open"
        :id="listboxId"
        class="node-options"
        role="listbox"
        :aria-label="$t('workspace_create.node_selector.options_title')"
      >
        <button
          type="button"
          role="option"
          class="node-option node-option-auto"
          :class="{ 'is-selected': isAuto }"
          data-option="auto"
          :aria-selected="isAuto"
          @click="selectAuto"
        >
          <span class="option-copy">
            <strong>{{ $t('workspace_create.node_selector.auto') }}</strong>
            <small>
              {{ resolvedLabel
                ? $t('workspace_create.node_selector.auto_resolved', { node: resolvedLabel })
                : $t('workspace_create.node_selector.auto_hint') }}
            </small>
          </span>
          <span class="option-check" aria-hidden="true">
            <Check v-if="isAuto" class="w-4 h-4" />
          </span>
        </button>

        <button
          v-for="item in nodes"
          :key="item.node_id"
          type="button"
          role="option"
          class="node-option"
          :class="{ 'is-selected': modelValue === item.node_id, 'is-disabled': !item.selectable }"
          :data-node-id="item.node_id"
          :data-selectable="item.selectable ? 'true' : 'false'"
          :aria-selected="modelValue === item.node_id"
          :aria-disabled="!item.selectable"
          :disabled="!item.selectable"
          @click="selectNode(item)"
        >
          <span class="option-main">
            <span class="option-primary">
              <span class="option-identity">
                <strong class="option-name">{{ item.display_name }}</strong>
                <code class="node-id">{{ item.node_id }}</code>
                <span class="option-strategy">{{ item.storage_strategy }}</span>
                <span v-if="supportedEnginesLabel(item)" class="option-engines" data-engines>
                  {{ supportedEnginesLabel(item) }}
                </span>
              </span>
              <span class="option-vitals">
                <span class="health-badge" :data-health="item.health_status">
                  <span class="health-dot" aria-hidden="true" />
                  {{ $t(`workspace_create.node_selector.health.${item.health_status}`) }}
                </span>
                <span class="status-text" :data-status="item.status">
                  {{ $t(`workspace_create.node_selector.status.${item.status}`) }}
                </span>
              </span>
            </span>
            <span class="option-metrics">
              <span data-metric="quota">
                {{ $t('workspace_create.node_selector.quota') }}
                <strong>{{ $t('workspace_create.node_selector.quota_value', { used: workspaceUsed(item), max: item.max_workspaces }) }}</strong>
              </span>
              <span class="metric-sep" aria-hidden="true">·</span>
              <span data-metric="sessions">
                {{ $t('workspace_create.node_selector.sessions') }}
                <strong>{{ $t('workspace_create.node_selector.sessions_value', { active: item.active_sessions, max: item.max_concurrent_sessions }) }}</strong>
              </span>
              <span class="metric-sep" aria-hidden="true">·</span>
              <span data-metric="disk">
                {{ $t('workspace_create.node_selector.disk') }}
                <strong>{{ item.disk_used_ratio != null ? `${Math.round(item.disk_used_ratio * 100)}%` : $t('workspace_create.node_selector.disk_unknown') }}</strong>
              </span>
              <span class="metric-sep" aria-hidden="true">·</span>
              <span class="metric-heat" data-metric="heat" :data-heat="item.heat_level">
                {{ $t('workspace_create.node_selector.heat') }}
                <strong>{{ heatLabel(item) }} · {{ item.heat_score }}</strong>
              </span>
            </span>
            <span
              v-if="!item.selectable"
              class="reason-tag"
              :data-reason-code="item.disabled_reason_code || 'NODE_UNAVAILABLE'"
            >
              {{ $t('workspace_create.node_selector.disabled_option') }}：{{ reasonLabel(item) }}
            </span>
          </span>
          <span class="option-check" aria-hidden="true">
            <Check v-if="modelValue === item.node_id" class="w-4 h-4" />
          </span>
        </button>
      </div>
    </div>
  </section>
</template>

<style scoped>
.node-selector {
  display: flex;
  flex-direction: column;
  gap: 0.35rem;
}

.node-selector-heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.6rem;
}

.node-selector-title {
  font-size: 0.8rem;
  font-weight: 600;
  color: #475569;
}

.node-refresh-btn {
  display: inline-flex;
  align-items: center;
  gap: 0.3rem;
  padding: 0.1rem 0.25rem;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: #64748b;
  font-size: 0.72rem;
  font-weight: 500;
  cursor: pointer;
  transition: color 0.15s ease;
}

.node-refresh-btn:hover:not(:disabled),
.node-refresh-btn:focus-visible {
  color: #0f172a;
}

.node-refresh-btn:focus-visible {
  outline: 1px solid #0ea5e9;
  outline-offset: 2px;
}

.node-refresh-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.node-id {
  padding: 0;
  border: none;
  background: transparent;
  color: #64748b;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.72rem;
  white-space: nowrap;
}

.health-badge {
  display: inline-flex;
  align-items: center;
  gap: 0.28rem;
  color: #64748b;
  font-size: 0.72rem;
  font-weight: 600;
  white-space: nowrap;
}

.health-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: #94a3b8;
  flex-shrink: 0;
}

.health-badge[data-health='healthy'] { color: #047857; }
.health-badge[data-health='healthy'] .health-dot { background: #10b981; }
.health-badge[data-health='degraded'] { color: #b45309; }
.health-badge[data-health='degraded'] .health-dot { background: #f59e0b; }
.health-badge[data-health='unhealthy'] { color: #b91c1c; }
.health-badge[data-health='unhealthy'] .health-dot { background: #ef4444; }
.health-badge[data-health='unknown'] .health-dot { background: #94a3b8; }

.status-text {
  color: #94a3b8;
  font-size: 0.7rem;
  font-weight: 500;
  white-space: nowrap;
}

.status-text[data-status='draining'] { color: #b45309; }
.status-text[data-status='disabled'] { color: #64748b; }

.node-single-line {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.35rem 0.55rem;
  min-height: 40px;
  box-sizing: border-box;
  padding: 0.5rem 0.75rem;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  background: #ffffff;
  transition: border-color 0.15s ease;
}

.node-single-line:focus-within {
  border-color: #0ea5e9;
}

.node-single-target {
  display: inline-flex;
  align-items: baseline;
  flex-wrap: wrap;
  gap: 0.4rem;
  min-width: 0;
}

.node-auto-tag {
  color: #64748b;
  font-size: 0.72rem;
  font-weight: 500;
  white-space: nowrap;
}

.node-single-caption {
  font-size: 0.8rem;
  font-weight: 600;
  color: #0f172a;
}

.node-single-meta {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.15rem 0.5rem;
  min-width: 0;
}

.node-single-metric {
  color: #64748b;
  font-size: 0.72rem;
  white-space: nowrap;
  font-variant-numeric: tabular-nums;
}

.node-summary-toggle {
  display: inline-flex;
  align-items: center;
  gap: 0.25rem;
  margin-left: auto;
  padding: 0.1rem 0.2rem;
  border: none;
  border-radius: 4px;
  background: transparent;
  color: #0284c7;
  font-size: 0.74rem;
  font-weight: 600;
  white-space: nowrap;
  flex-shrink: 0;
  cursor: pointer;
  transition: color 0.15s ease;
}

.node-summary-toggle:hover {
  color: #0369a1;
}

.node-summary-toggle:focus-visible {
  outline: 1px solid #0ea5e9;
  outline-offset: 2px;
}

.node-summary-toggle svg,
.node-selector-trigger svg,
.node-refresh-btn svg {
  transition: transform 0.16s ease;
}

.node-summary-toggle svg.is-open,
.node-selector-trigger svg.is-open {
  transform: rotate(180deg);
}

.node-selector-trigger {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.6rem;
  width: 100%;
  min-height: 40px;
  box-sizing: border-box;
  padding: 0.45rem 0.75rem;
  border: 1px solid #e2e8f0;
  border-radius: 8px;
  background: #ffffff;
  color: #0f172a;
  text-align: left;
  cursor: pointer;
  transition: border-color 0.15s ease;
}

.node-selector-trigger:hover:not(:disabled) {
  border-color: #cbd5e1;
}

.node-selector-trigger[aria-expanded='true'],
.node-selector-trigger[aria-expanded='true']:hover:not(:disabled),
.node-selector-trigger:focus-visible,
.node-selector-trigger:focus-visible:hover:not(:disabled) {
  border-color: #0ea5e9;
  outline: none;
  box-shadow: none;
}

.node-selector-trigger:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

.trigger-copy {
  display: flex;
  align-items: center;
  gap: 0.45rem;
  min-width: 0;
  flex: 1;
  overflow: hidden;
  font-size: 0.82rem;
}

.trigger-strong {
  flex-shrink: 0;
  color: #0f172a;
  font-size: 0.82rem;
  font-weight: 600;
  white-space: nowrap;
}

.trigger-note {
  min-width: 0;
  color: #64748b;
  font-size: 0.75rem;
  white-space: nowrap;
  overflow: hidden;
  text-overflow: ellipsis;
}

.trigger-copy .node-id,
.trigger-copy .health-badge {
  flex-shrink: 0;
}

.trigger-tail {
  display: inline-flex;
  align-items: center;
  gap: 0.45rem;
  flex-shrink: 0;
  color: #64748b;
}

.trigger-count {
  color: #94a3b8;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.72rem;
  font-variant-numeric: tabular-nums;
}

.node-options {
  display: flex;
  flex-direction: column;
  gap: 0.1rem;
  margin-top: 0.25rem;
  max-height: 240px;
  overflow-y: auto;
  box-sizing: border-box;
  padding: 0.3rem;
  border-radius: 8px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  box-shadow: 0 8px 24px -8px rgba(15, 23, 42, 0.12);
}

.node-options-inline {
  margin-top: 0.25rem;
}

.node-option {
  display: flex;
  align-items: flex-start;
  gap: 0.5rem;
  width: 100%;
  box-sizing: border-box;
  padding: 0.5rem 0.65rem;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: #0f172a;
  text-align: left;
  cursor: pointer;
  transition: background-color 0.15s ease;
}

.node-option:hover:not(:disabled) {
  background: #f8fafc;
}

.node-option.is-selected,
.node-option.is-selected:hover:not(:disabled) {
  background: #f1f5f9;
}

.node-option:disabled,
.node-option.is-disabled {
  cursor: not-allowed;
  background: transparent;
  opacity: 0.6;
}

.node-option:disabled .option-name,
.node-option.is-disabled .option-name {
  color: #64748b;
}

.node-option-auto {
  align-items: center;
}

.option-check {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 16px;
  height: 16px;
  margin-top: 0.05rem;
  color: #0284c7;
  flex-shrink: 0;
}

.node-option-auto .option-check {
  margin-top: 0;
}

.option-copy,
.option-main {
  display: flex;
  flex-direction: column;
  gap: 0.22rem;
  min-width: 0;
  flex: 1;
}

.option-copy {
  gap: 0.15rem;
}

.option-copy strong {
  color: #0f172a;
  font-size: 0.82rem;
  font-weight: 600;
}

.option-copy small {
  color: #64748b;
  font-size: 0.73rem;
}

.option-primary {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  flex-wrap: wrap;
}

.option-identity {
  display: inline-flex;
  align-items: baseline;
  flex-wrap: wrap;
  gap: 0.4rem;
  min-width: 0;
}

.option-name {
  color: #0f172a;
  font-size: 0.82rem;
  font-weight: 600;
}

.option-strategy {
  color: #94a3b8;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.68rem;
  white-space: nowrap;
}

.option-strategy::before {
  content: '·';
  margin-right: 0.3rem;
  color: #cbd5e1;
}

.option-engines {
  color: #64748b;
  font-size: 0.68rem;
  white-space: nowrap;
}

.option-engines::before {
  content: '·';
  margin-right: 0.3rem;
  color: #cbd5e1;
}

.option-vitals {
  display: inline-flex;
  align-items: center;
  gap: 0.5rem;
  flex-shrink: 0;
}

.option-metrics {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 0.1rem 0.4rem;
  color: #64748b;
  font-size: 0.72rem;
  font-variant-numeric: tabular-nums;
}

.option-metrics strong {
  font-weight: 600;
  color: #475569;
}

.metric-sep {
  color: #cbd5e1;
}

.metric-heat {
  color: #64748b;
}

.metric-heat strong {
  color: inherit;
}

.metric-heat[data-heat='high'] {
  color: #b45309;
}

.metric-heat[data-heat='critical'] {
  color: #b91c1c;
}

.reason-tag {
  padding: 0;
  border: none;
  background: transparent;
  color: #b91c1c;
  font-size: 0.72rem;
  font-weight: 500;
  line-height: 1.45;
}

.node-unavailable {
  display: flex;
  flex-direction: column;
  gap: 0.35rem;
  padding: 0.65rem 0.75rem;
  border-radius: 8px;
  border: 1px solid #fecaca;
  background: #fef2f2;
  color: #991b1b;
}

.node-unavailable-title {
  display: inline-flex;
  align-items: center;
  gap: 0.35rem;
  font-size: 0.8rem;
}

.node-unavailable-hint {
  margin: 0;
  font-size: 0.74rem;
  line-height: 1.5;
  color: #b91c1c;
}

.node-unavailable-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 0.25rem;
  font-size: 0.74rem;
}

.node-unavailable-list li {
  display: flex;
  align-items: baseline;
  flex-wrap: wrap;
  gap: 0.35rem;
}

.node-unavailable-list code {
  color: #991b1b;
  opacity: 0.75;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.7rem;
}

.spin {
  animation: node-spin 1s linear infinite;
}

@keyframes node-spin {
  to { transform: rotate(360deg); }
}

@media (prefers-reduced-motion: reduce) {
  .spin { animation: none; }
  .node-summary-toggle svg,
  .node-selector-trigger svg,
  .node-refresh-btn svg { transition: none; }
}
</style>
