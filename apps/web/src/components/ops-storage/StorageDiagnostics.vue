<script setup lang="ts">
import { computed, shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { bytes, dateTime } from './storageFormat'
import type { ExecutionStorage, RetryTask, StorageTask } from './storageTypes'

const props = defineProps<{ node: ExecutionStorage; submitting: boolean; automaticHibernation: boolean }>()
defineEmits<{ hibernate: [task: StorageTask] }>()
const { t, te } = useI18n()

type Tab = 'hibernation' | 'top' | 'repositories'
const selected = shallowRef<Tab>('hibernation')
const tabs = computed<Tab[]>(() => props.node.strategy === 'xfs_reflink' ? ['hibernation', 'top', 'repositories'] : ['hibernation', 'top'])
const activeTab = computed(() => tabs.value.includes(selected.value) ? selected.value : 'hibernation')
const taskGroups = computed(() => [
  { key: 'retries', rows: props.node.hibernate_retries },
  { key: 'hot', rows: props.node.hot_tasks },
])

function label(group: string, value?: string | null) {
  const key = `ops_storage.${group}.${value}`
  return value ? (te(key) ? t(key) : value) : '—'
}

function phaseTone(phase?: string | null) {
  if (phase === 'HOT') return 'hot'
  if (phase === 'COLD') return 'cold'
  return 'transition'
}

function switchTab(event: KeyboardEvent) {
  if (!['ArrowRight', 'ArrowLeft', 'Home', 'End'].includes(event.key)) return
  const names = tabs.value
  const current = names.indexOf(activeTab.value)
  const index = event.key === 'Home' ? 0 : event.key === 'End' ? names.length - 1
    : (current + (event.key === 'ArrowRight' ? 1 : -1) + names.length) % names.length
  const next = names[index]
  if (!next) return
  event.preventDefault()
  selected.value = next
  const tablist = event.currentTarget as HTMLElement
  tablist.querySelector<HTMLButtonElement>(`#storage-tab-${next}`)?.focus()
}

function canHibernate(task: StorageTask) {
  return task.cold_phase === 'HOT' && Boolean(task.workspace_id && task.task_status)
    && !['RUNNING', 'PROVISIONING', 'AWAITING_INPUT'].includes(task.task_status ?? '')
}

function isRetry(task: StorageTask): task is RetryTask {
  return 'next_retry_at' in task
}
</script>

<template>
  <section class="storage-panel">
    <header class="panel-heading">
      <h3>{{ $t('ops_storage.diagnostics_title') }}</h3>
      <div class="storage-tabs" role="tablist" :aria-label="$t('ops_storage.diagnostics_title')" @keydown="switchTab">
        <button
          v-for="tab in tabs"
          :id="`storage-tab-${tab}`"
          :key="tab"
          type="button"
          role="tab"
          class="storage-tab-btn"
          :aria-selected="tab === activeTab"
          :tabindex="tab === activeTab ? 0 : -1"
          aria-controls="storage-diagnostic-panel"
          @click="selected = tab"
        >
          {{ $t(`ops_storage.tabs.${tab}`) }}
        </button>
      </div>
    </header>

    <div id="storage-diagnostic-panel" class="diagnostics-content" role="tabpanel" :aria-labelledby="`storage-tab-${activeTab}`">
      <template v-if="activeTab === 'hibernation'">
        <p class="policy-note" :data-enabled="automaticHibernation ? 'true' : 'false'">
          {{ $t(automaticHibernation ? 'ops_storage.auto_hibernation_on' : 'ops_storage.auto_hibernation_off') }}
        </p>
        <section v-for="group in taskGroups" :key="group.key" class="task-group">
          <h4 class="task-group-heading">
            <span>{{ $t(`ops_storage.task_groups.${group.key}`) }}</span>
            <span v-if="group.key === 'retries'" class="count-pill" :data-alert="group.rows.length > 0 ? 'true' : undefined">
              {{ group.rows.length }}
            </span>
          </h4>
          <p v-if="!group.rows.length" class="empty-table">{{ $t(`ops_storage.empty.${group.key}`) }}</p>
          <div v-else class="table-scroll">
            <table class="storage-table">
              <thead>
                <tr>
                  <th scope="col">{{ $t('ops_storage.fields.task') }}</th>
                  <th scope="col">{{ $t('ops_storage.fields.workspace') }}</th>
                  <th scope="col">{{ $t('ops_storage.fields.status') }}</th>
                  <th scope="col">{{ $t('ops_storage.fields.last_active') }}</th>
                  <th v-if="group.key === 'retries'" scope="col">{{ $t('ops_storage.fields.next_retry') }}</th>
                  <th v-else scope="col">{{ $t('ops_storage.fields.action') }}</th>
                </tr>
              </thead>
              <tbody>
                <tr v-for="task in group.rows" :key="task.task_id">
                  <td>
                    <RouterLink
                      v-if="task.workspace_id"
                      class="task-link"
                      :to="{ name: 'taskChat', params: { wsId: task.workspace_id, taskId: task.task_id } }"
                    >
                      {{ task.task_name || task.task_id }}
                    </RouterLink>
                    <span v-else class="cell-primary">{{ task.task_id }}</span>
                  </td>
                  <td class="cell-muted">{{ task.workspace_name || '—' }}</td>
                  <td>
                    <div class="status-stack">
                      <span class="cell-primary">{{ label('task_status', task.task_status) }}</span>
                      <span class="phase-pill" :data-tone="phaseTone(task.cold_phase)">{{ label('phase', task.cold_phase) }}</span>
                    </div>
                  </td>
                  <td class="cell-time">{{ dateTime(task.last_active_at) }}</td>
                  <td v-if="isRetry(task)">
                    <span class="attention-pill">{{ $t('ops_storage.retry_count', { count: task.retry_count }) }}</span>
                    <small class="cell-sub">{{ dateTime(task.next_retry_at) }}</small>
                  </td>
                  <td v-else>
                    <button
                      v-if="canHibernate(task)"
                      class="btn-micro hibernate-btn"
                      type="button"
                      :disabled="submitting"
                      @click="$emit('hibernate', task)"
                    >
                      {{ $t('ops_storage.hibernate') }}
                    </button>
                    <span v-else class="cell-muted">—</span>
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>
      </template>

      <template v-else-if="activeTab === 'top'">
        <p v-if="node.usage.status !== 'ready'" class="scan-note">{{ $t(`ops_storage.scan_state.${node.usage.status}`) }}</p>
        <p v-if="!node.top_tasks.length" class="empty-table">{{ $t('ops_storage.empty.top') }}</p>
        <div v-else class="table-scroll">
          <table class="storage-table">
            <thead>
              <tr>
                <th scope="col">{{ $t('ops_storage.fields.task') }}</th>
                <th scope="col">{{ $t('ops_storage.fields.status') }}</th>
                <th v-for="field in ['total', 'assets', 'snapshots_undo', 'snapshots_collaboration', 'snapshots_updates']" :key="field" scope="col">
                  {{ field === 'total' ? $t('ops_storage.fields.size') : $t(`ops_storage.directories.${field}`) }}
                </th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="task in node.top_tasks" :key="task.task_id">
                <td>
                  <RouterLink
                    v-if="task.workspace_id"
                    class="task-link"
                    :to="{ name: 'taskChat', params: { wsId: task.workspace_id, taskId: task.task_id } }"
                  >
                    {{ task.task_name || task.task_id }}
                  </RouterLink>
                  <span v-else class="cell-primary">{{ task.task_id }}</span>
                  <small v-if="task.workspace_name" class="cell-sub">{{ task.workspace_name }}</small>
                </td>
                <td>
                  <div class="status-stack">
                    <span class="cell-primary">{{ label('task_status', task.task_status) }}</span>
                    <span class="phase-pill" :data-tone="phaseTone(task.cold_phase)">{{ label('phase', task.cold_phase) }}</span>
                  </div>
                </td>
                <td class="cell-numeric"><strong class="cell-total">{{ bytes(task.bytes) }}</strong></td>
                <td class="cell-numeric">{{ bytes(task.assets) }}</td>
                <td class="cell-numeric">{{ bytes(task.snapshots_undo) }}</td>
                <td class="cell-numeric">{{ bytes(task.snapshots_collaboration) }}</td>
                <td class="cell-numeric">{{ bytes(task.snapshots_updates) }}</td>
              </tr>
            </tbody>
          </table>
        </div>
      </template>

      <template v-else>
        <p class="gc-summary">
          <span>{{ $t('ops_storage.gc.references', { time: dateTime(node.gc.last_references_at) }) }}</span>
          <span>{{ $t('ops_storage.gc.cleanup', { time: dateTime(node.gc.last_cleanup_at) }) }}</span>
          <span v-if="!node.gc.enabled || node.gc.deferred_reason" class="attention-pill">
            {{ label('gc', node.gc.enabled ? node.gc.deferred_reason : 'disabled') }}
          </span>
        </p>
        <p v-if="!node.repositories.length" class="empty-table">{{ $t('ops_storage.empty.repositories') }}</p>
        <div v-else class="table-scroll">
          <table class="storage-table">
            <thead>
              <tr>
                <th scope="col">{{ $t('ops_storage.fields.repository') }}</th>
                <th scope="col">{{ $t('ops_storage.fields.size') }}</th>
                <th scope="col">{{ $t('ops_storage.fields.templates') }}</th>
                <th scope="col">{{ $t('ops_storage.fields.refs') }}</th>
                <th scope="col">{{ $t('ops_storage.fields.last_heavy') }}</th>
                <th scope="col">{{ $t('ops_storage.fields.next_gc') }}</th>
              </tr>
            </thead>
            <tbody>
              <tr v-for="repo in node.repositories" :key="repo.repo_key">
                <td class="repo-label">
                  <strong class="repo-url" :title="repo.repo_url ?? repo.repo_key">{{ repo.repo_url || repo.repo_key }}</strong>
                  <small v-if="repo.current_dir" class="cell-sub repo-dir" :title="repo.current_dir">
                    {{ $t('ops_storage.gc.current') }} {{ repo.current_dir }}
                  </small>
                  <small v-if="repo.retired_dir" class="cell-sub repo-retired" :title="repo.retired_dir">
                    {{ $t('ops_storage.gc.retired') }} {{ repo.retired_dir }}
                  </small>
                </td>
                <td class="cell-numeric">{{ bytes(repo.bytes) }}</td>
                <td class="cell-numeric">{{ repo.template_count }} / {{ repo.template_limit }}</td>
                <td class="cell-numeric">{{ repo.active_task_refs }} / {{ repo.cold_task_refs }}</td>
                <td class="cell-time">{{ dateTime(repo.last_heavy_at) }}</td>
                <td class="cell-time">
                  {{ dateTime(repo.next_at) }}
                  <small v-if="repo.retry_heavy_at" class="cell-sub">
                    {{ $t('ops_storage.gc.retry', { time: dateTime(repo.retry_heavy_at) }) }}
                  </small>
                  <small v-if="repo.deferred_reason" class="cell-sub repo-retired">{{ repo.deferred_reason }}</small>
                </td>
              </tr>
            </tbody>
          </table>
        </div>
      </template>
    </div>
  </section>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped src="./storageTables.css"></style>
<style scoped>
/* 与任务会话 SessionHeader.vue 统一的分段胶囊切换器 */
.storage-tabs {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 3px;
  border-radius: var(--radius-full, 9999px);
  background: rgba(148, 163, 184, 0.16);
  max-width: 100%;
  overflow-x: auto;
}

.storage-tab-btn {
  border: none;
  background: transparent;
  color: var(--color-text-muted, #64748b);
  border-radius: var(--radius-full, 9999px);
  padding: 0.34rem 0.9rem;
  font-size: 0.78rem;
  font-weight: 500;
  white-space: nowrap;
  transition:
    background-color 0.18s ease,
    color 0.18s ease,
    box-shadow 0.18s ease,
    transform 0.18s cubic-bezier(0.22, 1, 0.36, 1);
}

.storage-tab-btn:hover {
  color: var(--color-text-body, #334155);
}

.storage-tab-btn[aria-selected='true'] {
  background: var(--color-surface-white, #ffffff);
  color: var(--color-primary-700, #0369a1);
  font-weight: 600;
  box-shadow: 0 1px 3px rgba(15, 23, 42, 0.12);
}

.storage-tab-btn:focus-visible {
  outline: 2px solid var(--color-primary-500, #0ea5e9);
  outline-offset: 1px;
}

.diagnostics-content {
  display: flex;
  flex-direction: column;
  gap: 1rem;
  padding: 1rem 0 0.5rem;
}

.policy-note,
.gc-summary {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.4rem 1.15rem;
  margin: 0 1.25rem;
  padding: 0.6rem 0.9rem;
  border-radius: 10px;
  background: #f8fafc;
  border: 1px solid #f1f5f9;
  color: var(--color-text-muted, #64748b);
  font-size: 0.78rem;
}

.policy-note[data-enabled='true'] {
  background: var(--color-primary-50, #f0f9ff);
  border-color: var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-900, #0c4a6e);
}

.task-group {
  display: flex;
  flex-direction: column;
  gap: 0.55rem;
}

.task-group-heading {
  display: flex;
  align-items: center;
  gap: 0.45rem;
  margin: 0 1.25rem;
  font-size: 0.875rem;
  font-weight: 700;
  color: var(--color-text-title, #0f172a);
}

.count-pill {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 1.35rem;
  padding: 0.08rem 0.45rem;
  border-radius: var(--radius-full, 9999px);
  background: #f1f5f9;
  color: #475569;
  font-size: 0.72rem;
  font-weight: 700;
}

.count-pill[data-alert='true'] {
  background: #fffbeb;
  border: 1px solid #fde68a;
  color: #b45309;
}

.task-link {
  color: var(--color-primary-600, #0284c7);
  font-weight: 600;
  text-decoration: none;
}

.task-link:hover {
  color: var(--color-primary-900, #0c4a6e);
  text-decoration: underline;
  text-underline-offset: 3px;
}

.cell-primary {
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
}

.cell-muted {
  color: var(--color-text-muted, #64748b);
}

.cell-sub {
  display: block;
  margin-top: 0.2rem;
  font-size: 0.75rem;
  color: var(--color-text-muted, #64748b);
}

.cell-time,
.cell-numeric {
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}

.cell-total {
  color: var(--color-primary-900, #0c4a6e);
  font-weight: 700;
}

.status-stack {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.4rem;
}

.phase-pill {
  display: inline-flex;
  align-items: center;
  padding: 0.1rem 0.5rem;
  border-radius: var(--radius-full, 9999px);
  font-size: 0.7rem;
  font-weight: 600;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #475569;
}

.phase-pill[data-tone='hot'] {
  background: var(--color-primary-50, #f0f9ff);
  border-color: var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-700, #0369a1);
}

.phase-pill[data-tone='transition'] {
  background: #fffbeb;
  border-color: #fde68a;
  color: #b45309;
}

.attention-pill {
  display: inline-flex;
  align-items: center;
  padding: 0.14rem 0.55rem;
  border-radius: var(--radius-full, 9999px);
  background: #fffbeb;
  border: 1px solid #fde68a;
  color: #b45309;
  font-size: 0.72rem;
  font-weight: 600;
}

.hibernate-btn {
  display: inline-flex;
  padding: 0.25rem 0.75rem;
  font-weight: 600;
}

.hibernate-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}

.repo-label {
  min-width: 14rem;
  max-width: 24rem;
}

.repo-url,
.repo-dir,
.repo-retired {
  display: block;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.repo-url {
  color: var(--color-text-title, #0f172a);
  font-weight: 600;
}

.repo-dir {
  font-family: var(--font-mono);
  font-size: 0.72rem;
}

.repo-retired {
  font-family: var(--font-mono);
  font-size: 0.72rem;
  color: #b45309;
  font-weight: 600;
}
</style>
