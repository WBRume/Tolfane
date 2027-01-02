<script setup lang="ts">
import { Activity, FolderKanban, HeartIcon as Heart, ServerCog } from '@/components/icons'
import { quotaLevel, type ExecutionNodeSummary } from './executionNodeFormat'

defineProps<{
  summary: ExecutionNodeSummary
}>()
</script>

<template>
  <dl class="node-kpis">
    <div class="node-kpi" data-kpi="total" data-tone="total">
      <div class="kpi-head">
        <span class="kpi-icon"><ServerCog class="w-4 h-4" /></span>
        <dt class="kpi-label">{{ $t('ops_nodes.kpi.total') }}</dt>
      </div>
      <dd class="kpi-value">{{ summary.total }}</dd>
      <span class="kpi-sub">
        {{ $t('ops_nodes.kpi.total_hint', { enabled: summary.enabled, draining: summary.draining, disabled: summary.disabled }) }}
      </span>
    </div>

    <div class="node-kpi" data-kpi="healthy" data-tone="healthy">
      <div class="kpi-head">
        <span class="kpi-icon"><Heart class="w-4 h-4" /></span>
        <dt class="kpi-label">{{ $t('ops_nodes.kpi.healthy') }}</dt>
      </div>
      <dd class="kpi-value">{{ summary.healthy }}</dd>
      <span class="kpi-sub">
        {{ $t('ops_nodes.kpi.healthy_hint', { degraded: summary.degraded, unhealthy: summary.unhealthy, unknown: summary.unknown }) }}
      </span>
    </div>

    <div class="node-kpi" data-kpi="workspaces" data-tone="workspaces">
      <div class="kpi-head">
        <span class="kpi-icon"><FolderKanban class="w-4 h-4" /></span>
        <dt class="kpi-label">{{ $t('ops_nodes.kpi.workspaces') }}</dt>
      </div>
      <dd class="kpi-value">{{ summary.workspaceUsed }} / {{ summary.workspaceTotal }}</dd>
      <div
        class="kpi-meter"
        role="progressbar"
        :aria-label="$t('ops_nodes.kpi.workspaces')"
        :aria-valuenow="summary.workspacePercent"
        aria-valuemin="0"
        aria-valuemax="100"
      >
        <span
          class="kpi-meter-fill"
          :data-level="quotaLevel(summary.workspacePercent)"
          :style="{ width: summary.workspacePercent + '%' }"
        />
      </div>
      <span class="kpi-sub">{{ $t('ops_nodes.kpi.workspaces_hint', { percent: summary.workspacePercent }) }}</span>
    </div>

    <div class="node-kpi" data-kpi="sessions" data-tone="sessions">
      <div class="kpi-head">
        <span class="kpi-icon"><Activity class="w-4 h-4" /></span>
        <dt class="kpi-label">{{ $t('ops_nodes.kpi.sessions') }}</dt>
      </div>
      <dd class="kpi-value">{{ summary.sessionActive }} / {{ summary.sessionTotal }}</dd>
      <div
        class="kpi-meter"
        role="progressbar"
        :aria-label="$t('ops_nodes.kpi.sessions')"
        :aria-valuenow="summary.sessionPercent"
        aria-valuemin="0"
        aria-valuemax="100"
      >
        <span
          class="kpi-meter-fill"
          :data-level="quotaLevel(summary.sessionPercent)"
          :style="{ width: summary.sessionPercent + '%' }"
        />
      </div>
      <span class="kpi-sub">{{ $t('ops_nodes.kpi.sessions_hint', { percent: summary.sessionPercent }) }}</span>
    </div>
  </dl>
</template>

<style scoped>
.node-kpis {
  display: grid;
  grid-template-columns: repeat(4, minmax(0, 1fr));
  gap: 1rem;
  margin: 0;
}

.node-kpi {
  display: flex;
  flex-direction: column;
  gap: 0.5rem;
  min-width: 0;
  padding: 1rem 1.15rem;
  border-radius: var(--radius-xl, 16px);
  background: var(--color-surface-white, #ffffff);
  border: 1px solid #e2e8f0;
  box-shadow: var(--shadow-sm);
  transition:
    transform var(--transition-fast, 150ms ease),
    border-color var(--transition-fast, 150ms ease),
    box-shadow var(--transition-fast, 150ms ease);
}

.node-kpi:hover {
  transform: translateY(-1px);
  border-color: #bae6fd;
  box-shadow: 0 8px 20px -12px rgba(14, 165, 233, 0.22), 0 2px 6px -2px rgba(15, 23, 42, 0.04);
}

.kpi-head {
  display: flex;
  align-items: center;
  gap: 0.6rem;
}

.kpi-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 32px;
  flex-shrink: 0;
  border-radius: 9px;
  background: #eff6ff;
  border: 1px solid #dbeafe;
  color: #1d4ed8;
}

.node-kpi[data-tone='healthy'] .kpi-icon {
  background: #ecfdf5;
  border-color: #d1fae5;
  color: #059669;
}

.node-kpi[data-tone='workspaces'] .kpi-icon {
  background: var(--color-primary-50, #f0f9ff);
  border-color: var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-600, #0284c7);
}

.node-kpi[data-tone='sessions'] .kpi-icon {
  background: #fffbeb;
  border-color: #fde68a;
  color: #b45309;
}

.kpi-label {
  color: var(--color-text-muted, #64748b);
  font-size: 0.8125rem;
  font-weight: 500;
}

.kpi-value {
  margin: 0;
  font-size: 1.5rem;
  line-height: 1.85rem;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  color: var(--color-primary-900, #0c4a6e);
}

.node-kpi[data-tone='healthy'] .kpi-value {
  color: #047857;
}

.node-kpi[data-tone='sessions'] .kpi-value {
  color: #b45309;
}

.kpi-meter {
  height: 6px;
  border-radius: 9999px;
  background: #e2e8f0;
  overflow: hidden;
}

.kpi-meter-fill {
  display: block;
  height: 100%;
  border-radius: inherit;
  background: linear-gradient(90deg, #0ea5e9 0%, #3b82f6 100%);
  transition: width var(--transition-base, 250ms ease);
}

.kpi-meter-fill[data-level='warning'] {
  background: linear-gradient(90deg, #fbbf24 0%, #f59e0b 100%);
}

.kpi-meter-fill[data-level='critical'] {
  background: linear-gradient(90deg, #fb7185 0%, #e11d48 100%);
}

.kpi-sub {
  color: var(--color-text-muted, #64748b);
  font-size: 0.74rem;
  line-height: 1.45;
}

@media (max-width: 1080px) {
  .node-kpis {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
}

@media (max-width: 640px) {
  .node-kpis {
    grid-template-columns: 1fr;
  }
}
</style>
