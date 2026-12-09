<script setup lang="ts">
import { computed, ref } from 'vue'
import { useI18n } from 'vue-i18n'
import { bytes, dateTime } from './storageFormat'
import type { ExecutionStorage, RetryTask, StorageTask } from './storageTypes'

const props = defineProps<{ node: ExecutionStorage; submitting: boolean; automaticHibernation: boolean }>()
defineEmits<{ hibernate: [task: StorageTask] }>()
const { t, te } = useI18n()

type Tab = 'hibernation' | 'top' | 'repositories'
const selected = ref<Tab>('hibernation')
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
    <header class="panel-heading"><h3>{{ $t('ops_storage.diagnostics_title') }}</h3></header>
    <div class="storage-tabs" role="tablist" :aria-label="$t('ops_storage.diagnostics_title')" @keydown="switchTab">
      <button v-for="tab in tabs" :id="`storage-tab-${tab}`" :key="tab" type="button" role="tab"
        :aria-selected="tab === activeTab" :tabindex="tab === activeTab ? 0 : -1" aria-controls="storage-diagnostic-panel" @click="selected = tab">
        {{ $t(`ops_storage.tabs.${tab}`) }}
      </button>
    </div>

    <div id="storage-diagnostic-panel" class="diagnostics-content" role="tabpanel" :aria-labelledby="`storage-tab-${activeTab}`">
      <template v-if="activeTab === 'hibernation'">
        <p class="small-note">{{ $t(automaticHibernation ? 'ops_storage.auto_hibernation_on' : 'ops_storage.auto_hibernation_off') }}</p>
        <section v-for="group in taskGroups" :key="group.key" class="task-group">
          <h4>{{ $t(`ops_storage.task_groups.${group.key}`) }} <span v-if="group.key === 'retries'">{{ group.rows.length }}</span></h4>
          <p v-if="!group.rows.length" class="empty-table">{{ $t(`ops_storage.empty.${group.key}`) }}</p>
          <div v-else class="table-scroll">
            <table class="storage-table">
              <thead><tr>
                <th scope="col">{{ $t('ops_storage.fields.task') }}</th>
                <th scope="col">{{ $t('ops_storage.fields.workspace') }}</th>
                <th scope="col">{{ $t('ops_storage.fields.status') }}</th>
                <th scope="col">{{ $t('ops_storage.fields.last_active') }}</th>
                <th v-if="group.key === 'retries'" scope="col">{{ $t('ops_storage.fields.next_retry') }}</th>
                <th v-else scope="col">{{ $t('ops_storage.fields.action') }}</th>
              </tr></thead>
              <tbody><tr v-for="task in group.rows" :key="task.task_id">
                <td>
                  <RouterLink v-if="task.workspace_id" :to="{ name: 'taskChat', params: { wsId: task.workspace_id, taskId: task.task_id } }">{{ task.task_name || task.task_id }}</RouterLink>
                  <span v-else>{{ task.task_id }}</span>
                </td>
                <td>{{ task.workspace_name || '—' }}</td>
                <td>{{ label('task_status', task.task_status) }} <small>{{ label('phase', task.cold_phase) }}</small></td>
                <td>{{ dateTime(task.last_active_at) }}</td>
                <td v-if="isRetry(task)"><span class="attention">{{ $t('ops_storage.retry_count', { count: task.retry_count }) }}</span><small>{{ dateTime(task.next_retry_at) }}</small></td>
                <td v-else>
                  <button v-if="canHibernate(task)" class="btn-secondary" type="button" :disabled="submitting" @click="$emit('hibernate', task)">{{ $t('ops_storage.hibernate') }}</button>
                  <span v-else>—</span>
                </td>
              </tr></tbody>
            </table>
          </div>
        </section>
      </template>

      <template v-else-if="activeTab === 'top'">
        <p v-if="node.usage.status !== 'ready'" class="small-note">{{ $t(`ops_storage.scan_state.${node.usage.status}`) }}</p>
        <p v-if="!node.top_tasks.length" class="empty-table">{{ $t('ops_storage.empty.top') }}</p>
        <div v-else class="table-scroll"><table class="storage-table">
          <thead><tr>
            <th scope="col">{{ $t('ops_storage.fields.task') }}</th>
            <th scope="col">{{ $t('ops_storage.fields.status') }}</th>
            <th v-for="field in ['total', 'assets', 'snapshots_undo', 'snapshots_collaboration', 'snapshots_updates']" :key="field" scope="col">{{ field === 'total' ? $t('ops_storage.fields.size') : $t(`ops_storage.directories.${field}`) }}</th>
          </tr></thead>
          <tbody><tr v-for="task in node.top_tasks" :key="task.task_id">
            <td>
              <RouterLink v-if="task.workspace_id" :to="{ name: 'taskChat', params: { wsId: task.workspace_id, taskId: task.task_id } }">{{ task.task_name || task.task_id }}</RouterLink>
              <span v-else>{{ task.task_id }}</span><small v-if="task.workspace_name">{{ task.workspace_name }}</small>
            </td>
            <td>{{ label('task_status', task.task_status) }} <small>{{ label('phase', task.cold_phase) }}</small></td>
            <td><strong>{{ bytes(task.bytes) }}</strong></td><td>{{ bytes(task.assets) }}</td>
            <td>{{ bytes(task.snapshots_undo) }}</td><td>{{ bytes(task.snapshots_collaboration) }}</td><td>{{ bytes(task.snapshots_updates) }}</td>
          </tr></tbody>
        </table></div>
      </template>

      <template v-else>
        <p class="small-note gc-summary">
          <span>{{ $t('ops_storage.gc.references', { time: dateTime(node.gc.last_references_at) }) }}</span>
          <span>{{ $t('ops_storage.gc.cleanup', { time: dateTime(node.gc.last_cleanup_at) }) }}</span>
          <span v-if="!node.gc.enabled || node.gc.deferred_reason" class="attention">{{ label('gc', node.gc.enabled ? node.gc.deferred_reason : 'disabled') }}</span>
        </p>
        <p v-if="!node.repositories.length" class="empty-table">{{ $t('ops_storage.empty.repositories') }}</p>
        <div v-else class="table-scroll"><table class="storage-table">
          <thead><tr>
            <th scope="col">{{ $t('ops_storage.fields.repository') }}</th><th scope="col">{{ $t('ops_storage.fields.size') }}</th>
            <th scope="col">{{ $t('ops_storage.fields.templates') }}</th><th scope="col">{{ $t('ops_storage.fields.refs') }}</th>
            <th scope="col">{{ $t('ops_storage.fields.last_heavy') }}</th><th scope="col">{{ $t('ops_storage.fields.next_gc') }}</th>
          </tr></thead>
          <tbody><tr v-for="repo in node.repositories" :key="repo.repo_key">
            <td class="repo-label">
              <strong :title="repo.repo_url ?? repo.repo_key">{{ repo.repo_url || repo.repo_key }}</strong>
              <small v-if="repo.current_dir" :title="repo.current_dir">{{ $t('ops_storage.gc.current') }} {{ repo.current_dir }}</small>
              <small v-if="repo.retired_dir" class="attention" :title="repo.retired_dir">{{ $t('ops_storage.gc.retired') }} {{ repo.retired_dir }}</small>
            </td>
            <td>{{ bytes(repo.bytes) }}</td><td>{{ repo.template_count }} / {{ repo.template_limit }}</td>
            <td>{{ repo.active_task_refs }} / {{ repo.cold_task_refs }}</td>
            <td>{{ dateTime(repo.last_heavy_at) }}</td>
            <td>{{ dateTime(repo.next_at) }}
              <small v-if="repo.retry_heavy_at">{{ $t('ops_storage.gc.retry', { time: dateTime(repo.retry_heavy_at) }) }}</small>
              <small v-if="repo.deferred_reason" class="attention">{{ repo.deferred_reason }}</small>
            </td>
          </tr></tbody>
        </table></div>
      </template>
    </div>
  </section>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped src="./storageTables.css"></style>
<style scoped>
.storage-tabs { display: flex; gap: 0.36rem; overflow-x: auto; border-bottom: 1px solid #e7edf5; padding: 0 1rem; }
.storage-tabs button { background: transparent; border: 0; border-bottom: 2px solid transparent; padding: 0.6rem; color: #52657a; font-size: 0.82rem; white-space: nowrap; }
.storage-tabs button[aria-selected='true'] { color: #1962aa; border-color: #4083c8; font-weight: 650; }
.diagnostics-content { display: grid; gap: 0.7rem; padding: 0.8rem 0 0.4rem; }
.small-note { margin: 0; padding: 0 1rem; color: #52657a; font-size: 0.78rem; }
.task-group h4 { font-size: 0.86rem; margin: 0.15rem 1rem 0.55rem; color: #213a58; }
.task-group h4 span { margin-left: 0.3rem; color: #a65817; }
.storage-table td a { color: #1765ad; text-decoration: underline; text-underline-offset: 2px; }
.storage-table td small { display: block; color: #52657a; margin-top: 0.17rem; }
.storage-table td .attention, .attention { color: #98510e; }
.gc-summary { display: flex; gap: 0.38rem 1rem; flex-wrap: wrap; }
.repo-label { min-width: 13rem; max-width: 21rem; }
.repo-label strong, .repo-label small { display: block; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
