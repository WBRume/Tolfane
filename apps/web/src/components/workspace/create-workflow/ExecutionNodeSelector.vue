<!-- Execution node selector for the workspace creation wizard. -->
<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, useId, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Check, ChevronDown, ExclamationTriangleIcon, RefreshCw, ServerCog } from '@/components/icons'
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
      <span class="node-selector-title">
        <ServerCog class="w-4 h-4" aria-hidden="true" />
        {{ $t('workspace_create.node_selector.label') }}
      </span>
      <button
        type="button"
        class="node-refresh-btn"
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
          <span class="node-single-caption">{{ $t('workspace_create.node_selector.single_summary', { name: singleNode.display_name }) }}</span>
          <code class="node-id">{{ singleNode.node_id }}</code>
        </span>
        <span class="node-auto-pill" data-selection-mode>
          {{ isAuto ? $t('workspace_create.node_selector.auto') : $t('workspace_create.node_selector.manual_selected') }}
        </span>
        <span class="node-badge health-badge" :data-health="singleNode.health_status">
          <span class="health-dot" aria-hidden="true" />
          {{ $t(`workspace_create.node_selector.health.${singleNode.health_status}`) }}
        </span>
        <span class="node-badge status-pill" :data-status="singleNode.status">
          {{ $t(`workspace_create.node_selector.status.${singleNode.status}`) }}
        </span>
        <span class="node-badge heat-pill" :data-heat="singleNode.heat_level">
          {{ $t('workspace_create.node_selector.heat') }} {{ heatLabel(singleNode) }} · {{ singleNode.heat_score }}
        </span>
        <span class="node-single-metric" data-metric="quota">
          {{ $t('workspace_create.node_selector.quota') }}
          {{ $t('workspace_create.node_selector.quota_value', { used: workspaceUsed(singleNode), max: singleNode.max_workspaces }) }}
        </span>
        <span class="node-single-metric" data-metric="sessions">
          {{ $t('workspace_create.node_selector.sessions') }}
          {{ $t('workspace_create.node_selector.sessions_value', { active: singleNode.active_sessions, max: singleNode.max_concurrent_sessions }) }}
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
          <span class="option-check" aria-hidden="true"><Check v-if="isAuto" class="w-3.5 h-3.5" /></span>
          <span class="option-copy">
            <strong>{{ $t('workspace_create.node_selector.auto') }}</strong>
            <small>
              {{ resolvedLabel
                ? $t('workspace_create.node_selector.auto_resolved', { node: resolvedLabel })
                : $t('workspace_create.node_selector.auto_hint') }}
            </small>
          </span>
        </button>
        <button
          type="button"
          role="option"
          class="node-option"
          :class="{ 'is-selected': modelValue === singleNode.node_id, 'is-disabled': !singleNode.selectable }"
          :data-node-id="singleNode.node_id"
          :aria-selected="modelValue === singleNode.node_id"
          :aria-disabled="!singleNode.selectable"
          :disabled="!singleNode.selectable"
          @click="selectNode(singleNode)"
        >
          <span class="option-check" aria-hidden="true"><Check v-if="modelValue === singleNode.node_id" class="w-3.5 h-3.5" /></span>
          <span class="option-main">
            <span class="option-title">
              <strong>{{ singleNode.display_name }}</strong>
              <code class="node-id">{{ singleNode.node_id }}</code>
            </span>
            <span class="option-badges">
              <span class="node-badge health-badge" :data-health="singleNode.health_status">
                <span class="health-dot" aria-hidden="true" />
                {{ $t(`workspace_create.node_selector.health.${singleNode.health_status}`) }}
              </span>
              <span class="node-badge status-pill" :data-status="singleNode.status">
                {{ $t(`workspace_create.node_selector.status.${singleNode.status}`) }}
              </span>
              <span class="node-badge heat-pill" :data-heat="singleNode.heat_level">
                {{ heatLabel(singleNode) }} · {{ singleNode.heat_score }}
              </span>
            </span>
            <span class="option-metrics">
              <span>{{ $t('workspace_create.node_selector.quota') }}
                {{ $t('workspace_create.node_selector.quota_value', { used: workspaceUsed(singleNode), max: singleNode.max_workspaces }) }}
              </span>
              <span>{{ $t('workspace_create.node_selector.sessions') }}
                {{ $t('workspace_create.node_selector.sessions_value', { active: singleNode.active_sessions, max: singleNode.max_concurrent_sessions }) }}
              </span>
            </span>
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
            <strong>{{ $t('workspace_create.node_selector.auto') }}</strong>
            <small>
              {{ resolvedLabel
                ? $t('workspace_create.node_selector.auto_resolved', { node: resolvedLabel })
                : $t('workspace_create.node_selector.auto_hint') }}
            </small>
          </template>
          <template v-else-if="selectedNode">
            <span class="option-title">
              <strong>{{ selectedNode.display_name }}</strong>
              <code class="node-id">{{ selectedNode.node_id }}</code>
            </span>
            <small class="trigger-badges">
              <span class="node-badge health-badge" :data-health="selectedNode.health_status">
                <span class="health-dot" aria-hidden="true" />
                {{ $t(`workspace_create.node_selector.health.${selectedNode.health_status}`) }}
              </span>
              <span class="node-badge status-pill" :data-status="selectedNode.status">
                {{ $t(`workspace_create.node_selector.status.${selectedNode.status}`) }}
              </span>
              <span class="node-badge heat-pill" :data-heat="selectedNode.heat_level">
                {{ heatLabel(selectedNode) }} · {{ selectedNode.heat_score }}
              </span>
            </small>
          </template>
          <template v-else>
            <strong>{{ $t('workspace_create.node_selector.auto') }}</strong>
            <small>{{ $t('workspace_create.node_selector.auto_hint') }}</small>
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
          <span class="option-check" aria-hidden="true"><Check v-if="isAuto" class="w-3.5 h-3.5" /></span>
          <span class="option-copy">
            <strong>{{ $t('workspace_create.node_selector.auto') }}</strong>
            <small>
              {{ resolvedLabel
                ? $t('workspace_create.node_selector.auto_resolved', { node: resolvedLabel })
                : $t('workspace_create.node_selector.auto_hint') }}
            </small>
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
          <span class="option-check" aria-hidden="true"><Check v-if="modelValue === item.node_id" class="w-3.5 h-3.5" /></span>
          <span class="option-main">
            <span class="option-title">
              <strong>{{ item.display_name }}</strong>
              <code class="node-id">{{ item.node_id }}</code>
            </span>
            <span class="option-desc" v-if="item.description">{{ item.description }}</span>
            <span class="option-badges">
              <span class="node-badge health-badge" :data-health="item.health_status">
                <span class="health-dot" aria-hidden="true" />
                {{ $t(`workspace_create.node_selector.health.${item.health_status}`) }}
              </span>
              <span class="node-badge status-pill" :data-status="item.status">
                {{ $t(`workspace_create.node_selector.status.${item.status}`) }}
              </span>
              <span class="node-badge heat-pill" :data-heat="item.heat_level">
                {{ $t('workspace_create.node_selector.heat') }} {{ heatLabel(item) }} · {{ item.heat_score }}
              </span>
              <span class="node-badge strategy-badge">{{ item.storage_strategy }}</span>
            </span>
            <span class="option-metrics">
              <span data-metric="quota">
                <em>{{ $t('workspace_create.node_selector.quota') }}</em>
                <strong>{{ $t('workspace_create.node_selector.quota_value', { used: workspaceUsed(item), max: item.max_workspaces }) }}</strong>
              </span>
              <span data-metric="sessions">
                <em>{{ $t('workspace_create.node_selector.sessions') }}</em>
                <strong>{{ $t('workspace_create.node_selector.sessions_value', { active: item.active_sessions, max: item.max_concurrent_sessions }) }}</strong>
              </span>
              <span data-metric="disk">
                <em>{{ $t('workspace_create.node_selector.disk') }}</em>
                <strong>{{ item.disk_used_ratio != null ? `${Math.round(item.disk_used_ratio * 100)}%` : $t('workspace_create.node_selector.disk_unknown') }}</strong>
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
        </button>
      </div>
    </div>
  </section>
</template>

<style scoped>
.node-selector {
  display: flex;
  flex-direction: column;
  gap: 0.55rem;
  padding: 0.85rem 0.95rem;
  border-radius: 12px;
  border: 1px solid #dbeafe;
  background: linear-gradient(180deg, rgba(240, 249, 255, 0.72), rgba(255, 255, 255, 0.92));
}

.node-selector-heading {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.6rem;
}

.node-selector-title {
  display: inline-flex;
  align-items: center;
  gap: 0.4rem;
  font-size: 0.82rem;
  font-weight: 700;
  color: #0c4a6e;
}

.node-refresh-btn {
  display: inline-flex;
  align-items: center;
  gap: 0.3rem;
  padding: 0.2rem 0.55rem;
  border-radius: 7px;
  border: 1px solid #cbd5e1;
  background: #ffffff;
  color: #475569;
  font-size: 0.72rem;
  font-weight: 600;
  cursor: pointer;
}

.node-refresh-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
}

.node-id {
  padding: 0.05rem 0.38rem;
  border-radius: 5px;
  background: #f1f5f9;
  border: 1px solid #e2e8f0;
  color: #475569;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.72rem;
}

.node-single-line {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.4rem 0.6rem;
}

.node-single-target {
  display: inline-flex;
  align-items: center;
  gap: 0.4rem;
  min-width: 0;
}

.node-single-caption {
  font-size: 0.8rem;
  font-weight: 600;
  color: #1e293b;
}

.node-auto-pill {
  display: inline-flex;
  align-items: center;
  padding: 0.12rem 0.45rem;
  border-radius: 4px;
  background: #f0f9ff;
  border: 1px solid #bae6fd;
  color: #0369a1;
  font-size: 0.7rem;
  font-weight: 700;
}

.node-badge {
  display: inline-flex;
  align-items: center;
  gap: 0.28rem;
  padding: 0.1rem 0.2rem;
  border-radius: 4px;
  color: #475569;
  font-size: 0.7rem;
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

.health-badge {
  padding: 0.08rem 0.1rem;
  background: transparent;
  color: #64748b;
  font-weight: 700;
}

.health-badge[data-health='healthy'] { color: #047857; }
.health-badge[data-health='healthy'] .health-dot { background: #10b981; }
.health-badge[data-health='degraded'] { color: #b45309; }
.health-badge[data-health='degraded'] .health-dot { background: #f59e0b; }
.health-badge[data-health='unhealthy'] {
  padding: 0.08rem 0.38rem;
  background: #fef2f2;
  color: #b91c1c;
}
.health-badge[data-health='unhealthy'] .health-dot { background: #ef4444; }

.status-pill {
  padding: 0.1rem 0.4rem;
  border: 1px solid #e2e8f0;
  border-radius: 4px;
  background: #f1f5f9;
  color: #475569;
  font-weight: 700;
}

.status-pill[data-status='enabled'] { border-color: #bfdbfe; background: #eff6ff; color: #1d4ed8; }
.status-pill[data-status='draining'] { border-color: #fde68a; background: #fffbeb; color: #b45309; }
.status-pill[data-status='disabled'] { border-color: #e2e8f0; background: #f8fafc; color: #475569; }

.heat-pill {
  padding: 0.1rem 0.4rem;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #047857;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}

.heat-pill[data-heat='low'] { background: #f8fafc; border-color: #e2e8f0; color: #047857; }
.heat-pill[data-heat='medium'] { background: #f0f9ff; border-color: #bae6fd; color: #0369a1; }
.heat-pill[data-heat='high'] { background: #fffbeb; border-color: #fde68a; color: #b45309; }
.heat-pill[data-heat='critical'] { background: #fef2f2; border-color: #fecaca; color: #b91c1c; }

.node-single-metric {
  font-size: 0.72rem;
  color: #475569;
  white-space: nowrap;
}

.node-summary-toggle {
  display: inline-flex;
  align-items: center;
  gap: 0.25rem;
  margin-left: auto;
  padding: 0.18rem 0.5rem;
  border-radius: 7px;
  border: 1px solid #cbd5e1;
  background: #ffffff;
  color: #0369a1;
  font-size: 0.72rem;
  font-weight: 600;
  cursor: pointer;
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
  gap: 0.7rem;
  width: 100%;
  padding: 0.62rem 0.75rem;
  border-radius: 10px;
  border: 1px solid #cbd5e1;
  background: #ffffff;
  color: #0f172a;
  text-align: left;
  cursor: pointer;
  transition: border-color 0.15s ease, box-shadow 0.15s ease;
}

.node-selector-trigger:hover:not(:disabled) {
  border-color: #7dd3fc;
  box-shadow: 0 0 0 3px rgba(14, 165, 233, 0.1);
}

.node-selector-trigger:disabled {
  opacity: 0.6;
  cursor: not-allowed;
}

.trigger-copy {
  display: flex;
  flex-direction: column;
  gap: 0.18rem;
  min-width: 0;
  font-size: 0.82rem;
}

.trigger-copy small {
  color: #64748b;
  font-size: 0.73rem;
}

.trigger-badges {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.3rem;
}

.trigger-tail {
  display: inline-flex;
  align-items: center;
  gap: 0.45rem;
  flex-shrink: 0;
  color: #64748b;
}

.trigger-count {
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.72rem;
}

.node-options {
  display: flex;
  flex-direction: column;
  gap: 0.4rem;
  padding: 0.4rem;
  border-radius: 10px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  box-shadow: 0 10px 26px -18px rgba(15, 23, 42, 0.35);
}

.node-options-inline {
  margin-top: 0.5rem;
}

.node-option {
  display: flex;
  align-items: flex-start;
  gap: 0.55rem;
  width: 100%;
  padding: 0.58rem 0.62rem;
  border-radius: 9px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #0f172a;
  text-align: left;
  cursor: pointer;
  transition: border-color 0.15s ease, background-color 0.15s ease;
}

.node-option:hover:not(:disabled) {
  border-color: #7dd3fc;
  background: #f0f9ff;
}

.node-option.is-selected {
  border-color: #38bdf8;
  background: #f0f9ff;
  box-shadow: inset 0 0 0 1px rgba(56, 189, 248, 0.35);
}

.node-option:disabled,
.node-option.is-disabled {
  cursor: not-allowed;
  background: #f8fafc;
  border-color: #e2e8f0;
  color: #94a3b8;
}

.node-option:disabled .option-title strong,
.node-option.is-disabled .option-title strong {
  color: #94a3b8;
}

.option-check {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 18px;
  height: 18px;
  margin-top: 0.1rem;
  border-radius: 50%;
  border: 1.5px solid #cbd5e1;
  color: #ffffff;
  background: #ffffff;
  flex-shrink: 0;
}

.node-option.is-selected .option-check {
  border-color: #0ea5e9;
  background: #0ea5e9;
}

.node-option-auto {
  align-items: center;
}

.option-copy,
.option-main {
  display: flex;
  flex-direction: column;
  gap: 0.25rem;
  min-width: 0;
  flex: 1;
  font-size: 0.8rem;
}

.option-copy small,
.option-desc {
  color: #64748b;
  font-size: 0.73rem;
}

.option-title {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.4rem;
}

.option-badges {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.3rem;
}

.strategy-badge {
  padding: 0.08rem 0.38rem;
  border: 1px solid #e2e8f0;
  background: #f1f5f9;
  color: #334155;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.68rem;
  font-weight: 600;
}

.option-metrics {
  display: flex;
  flex-wrap: wrap;
  gap: 0.3rem 0.9rem;
  color: #475569;
  font-size: 0.73rem;
}

.option-metrics > span {
  display: inline-flex;
  align-items: center;
  gap: 0.3rem;
}

.option-metrics em {
  font-style: normal;
  color: #64748b;
}

.option-metrics strong {
  font-weight: 700;
  color: #1e293b;
  font-variant-numeric: tabular-nums;
}

.node-option:disabled .option-metrics strong,
.node-option:disabled .option-metrics em {
  color: #94a3b8;
}

.reason-tag {
  display: inline-flex;
  align-items: center;
  align-self: flex-start;
  padding: 0.12rem 0.45rem;
  border-radius: 4px;
  border: 1px solid #fecaca;
  background: #fef2f2;
  color: #b91c1c;
  font-size: 0.72rem;
  font-weight: 600;
}

.node-unavailable {
  display: flex;
  flex-direction: column;
  gap: 0.45rem;
  padding: 0.7rem 0.8rem;
  border-radius: 10px;
  border: 1px solid #fecaca;
  background: #fef2f2;
  color: #991b1b;
}

.node-unavailable-title {
  display: inline-flex;
  align-items: center;
  gap: 0.4rem;
  font-size: 0.82rem;
}

.node-unavailable-hint {
  margin: 0;
  font-size: 0.76rem;
  line-height: 1.5;
  color: #b91c1c;
}

.node-unavailable-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 0.32rem;
  font-size: 0.75rem;
}

.node-unavailable-list li {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.4rem;
}

.node-unavailable-list code {
  padding: 0.04rem 0.35rem;
  border-radius: 5px;
  background: rgba(255, 255, 255, 0.7);
  border: 1px solid #fecaca;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, monospace);
  font-size: 0.7rem;
}

.node-unavailable-list .reason-tag {
  background: #ffffff;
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
