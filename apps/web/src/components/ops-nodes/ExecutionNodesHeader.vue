<script setup lang="ts">
import { Plus, RefreshCw } from '@/components/icons'

defineProps<{
  loading: boolean
  probing: boolean
}>()

defineEmits<{
  refresh: []
  create: []
}>()
</script>

<template>
  <header class="nodes-heading mgmt-page-header">
    <div class="heading-copy">
      <h2>{{ $t('ops_nodes.title') }}</h2>
      <p class="mgmt-subtitle">{{ $t('ops_nodes.subtitle') }}</p>
    </div>
    <div class="heading-actions">
      <button
        type="button"
        class="nodes-action-btn"
        data-action="refresh"
        :disabled="loading"
        :title="$t('ops_nodes.refresh_hint')"
        @click="$emit('refresh')"
      >
        <RefreshCw class="w-4 h-4" :class="{ spin: loading }" />
        <span>{{ $t(probing ? 'ops_nodes.refreshing' : 'ops_nodes.refresh') }}</span>
      </button>
      <button
        type="button"
        class="btn-primary nodes-primary-btn"
        data-action="create"
        @click="$emit('create')"
      >
        <Plus class="w-4 h-4" />
        <span>{{ $t('ops_nodes.create') }}</span>
      </button>
    </div>
  </header>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped>
.nodes-heading {
  align-items: center;
  flex-wrap: wrap;
  margin-bottom: 0;
}

.heading-copy {
  display: flex;
  flex-direction: column;
  gap: 0.35rem;
  min-width: 0;
}

.heading-copy h2 {
  margin: 0;
}

.nodes-heading .mgmt-subtitle {
  margin: 0;
  font-size: 0.8125rem;
  color: var(--color-text-muted, #64748b);
}

.heading-actions {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.6rem;
}

.nodes-action-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 0.42rem;
  height: 36px;
  padding: 0 0.9rem;
  border-radius: 10px;
  background: var(--color-surface-white, #ffffff);
  color: var(--color-text-body, #334155);
  border: 1px solid #e2e8f0;
  font-size: 0.8125rem;
  font-weight: 600;
  box-shadow: var(--shadow-sm);
  transition: all var(--transition-fast, 150ms ease);
}

.nodes-action-btn:hover:not(:disabled) {
  background: var(--color-primary-50, #f0f9ff);
  border-color: #bae6fd;
  color: var(--color-primary-600, #0284c7);
  transform: translateY(-1px);
}

.nodes-action-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
  transform: none;
  box-shadow: none;
}

.nodes-primary-btn {
  height: 36px;
  padding: 0 0.95rem;
  border-radius: 10px;
  font-size: 0.8125rem;
}
</style>
