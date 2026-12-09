<script setup lang="ts">
import { computed } from 'vue'
import { Database, ServerCog } from '@/components/icons'
import { bytes } from './storageFormat'
import type { StorageOverview } from './storageTypes'

const props = defineProps<{ overview: StorageOverview }>()
const node = computed(() => props.overview.node.status === 'online' ? props.overview.node : null)
const panels = computed(() => [
  {
    key: 'node', icon: ServerCog,
    volumes: node.value ? [{ id: node.value.node_id, path: node.value.data_root, capacity: node.value.capacity }] : [],
  },
  { key: 'local', icon: Database, volumes: props.overview.local.volumes },
])

const nodeMetrics = computed(() => {
  const stats = node.value
  return stats ? [
    { key: 'hot', value: stats.tasks.hot }, { key: 'cold', value: stats.tasks.cold },
    { key: 'retry_failed_count', value: stats.tasks.retry_failed_count }, { key: 'active_previews', value: stats.previews.active },
  ] : []
})
</script>

<template>
  <div class="capacity-grid">
    <section v-for="panel in panels" :key="panel.key" class="capacity-card">
      <h3><component :is="panel.icon" class="w-5 h-5" />{{ $t(`ops_storage.capacity.${panel.key}`) }}</h3>
      <article v-for="volume in panel.volumes" :key="volume.id" class="volume" :data-level="volume.capacity.status">
        <div class="volume-location">
          <code :title="volume.path">{{ volume.path }}</code>
          <span class="level">{{ $t(`ops_storage.capacity.${volume.capacity.status}`) }}</span>
        </div>
        <div class="watermark">
          <strong>{{ bytes(volume.capacity.used_bytes) }}</strong>
          <span> / {{ bytes(volume.capacity.total_bytes) }}</span>
          <b>{{ volume.capacity.used_percent }}%</b>
        </div>
        <div class="volume-track" role="progressbar" :aria-label="$t('ops_storage.capacity.used')"
          :aria-valuenow="volume.capacity.used_percent" :aria-valuemin="0" :aria-valuemax="100">
          <span :style="{ width: `${volume.capacity.used_percent}%` }" />
          <i v-if="volume.capacity.total_bytes && volume.capacity.gc_min_free_bytes"
            :style="{ right: `${Math.min(100, 100 * volume.capacity.gc_min_free_bytes / volume.capacity.total_bytes)}%` }"
            :title="$t('ops_storage.capacity.gc_reserve', { size: bytes(volume.capacity.gc_min_free_bytes) })" />
        </div>
        <div class="volume-details">
          <span>{{ $t('ops_storage.capacity.free', { size: bytes(volume.capacity.free_bytes) }) }}</span>
          <span v-if="volume.capacity.gc_min_free_bytes">{{ $t('ops_storage.capacity.gc_reserve', { size: bytes(volume.capacity.gc_min_free_bytes) }) }}</span>
          <span v-if="volume.capacity.inodes_total && volume.capacity.inodes_used != null">
            {{ $t('ops_storage.capacity.inodes', { used: volume.capacity.inodes_used.toLocaleString(), total: volume.capacity.inodes_total.toLocaleString(), percent: Math.round(100 * volume.capacity.inodes_used / volume.capacity.inodes_total) }) }}
          </span>
        </div>
      </article>

      <template v-if="panel.key === 'node'">
        <template v-if="node">
          <dl class="node-metrics">
            <div v-for="metric in nodeMetrics" :key="metric.key">
              <dt>{{ $t(`ops_storage.metrics.${metric.key}`) }}</dt><dd>{{ metric.value }}</dd>
            </div>
          </dl>
          <p>{{ $t('ops_storage.metrics.task_phases', { preparing: node.tasks.provisioning, transitioning: node.tasks.cooling_or_waking }) }}</p>
          <p v-if="node.strategy === 'xfs_reflink'" class="note">{{ $t('ops_storage.reflink_note') }}</p>
        </template>
        <div v-else class="node-unavailable" role="status">
          <p>{{ $t(`ops_storage.node_detail.${overview.node.status}`) }}</p>
          <code v-if="overview.node.status === 'unreachable'">{{ overview.node.error_code }}</code>
          <p>{{ $t('ops_storage.metrics.database', overview.database) }}</p>
        </div>
      </template>
      <template v-else>
        <p v-if="!panel.volumes.length">{{ $t('ops_storage.capacity.unavailable') }}</p>
        <ul class="local-directories">
          <li v-for="directory in overview.local.directories" :key="directory.key">
            <div>
              <span>{{ $t(`ops_storage.directories.${directory.key}`) }}</span>
              <code :title="directory.path">{{ directory.path }}</code>
            </div>
            <strong>{{ bytes(directory.usage?.bytes) }}<sup v-if="directory.usage?.complete === false">*</sup></strong>
          </li>
        </ul>
        <p v-if="overview.local.usage.status !== 'ready'">{{ $t(`ops_storage.scan_state.${overview.local.usage.status}`) }}</p>
      </template>
    </section>
  </div>
</template>

<style scoped>
.capacity-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 1rem; }
.capacity-card { background: #fff; border: 1px solid #e2eaf3; border-radius: 14px; padding: 1.05rem; min-width: 0; }
.capacity-card h3 { display: flex; align-items: center; gap: 0.48rem; margin: 0 0 0.85rem; font-size: 1rem; color: #0f172a; font-weight: 650; }
.capacity-card h3 svg { color: #3270ac; }
.volume + .volume { margin-top: 0.85rem; padding-top: 0.85rem; border-top: 1px solid #eef2f6; }
.volume-location, .watermark { display: flex; align-items: baseline; gap: 0.42rem; }
.volume-location { justify-content: space-between; }
code { font-size: 0.75rem; color: #52657a; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.level { color: #176949; background: #e9f6ef; border-radius: 6px; padding: 0.18rem 0.4rem; font-size: 0.72rem; white-space: nowrap; }
.watermark { margin: 0.55rem 0 0.4rem; font-variant-numeric: tabular-nums; }
.watermark strong { font-size: 1.55rem; font-weight: 720; color: #142741; }
.watermark span, .watermark b { color: #546579; font-size: 0.83rem; }
.watermark b { margin-left: auto; }
.volume-track { position: relative; height: 0.45rem; background: #e9eff7; border-radius: 6px; }
.volume-track span { display: block; height: 100%; background: #3a80d6; border-radius: inherit; }
.volume-track i { position: absolute; top: -0.17rem; height: 0.8rem; width: 2px; background: #64748b; }
[data-level='warning'] .level { background: #fff4e3; color: #975116; }
[data-level='warning'] .volume-track span { background: #da922b; }
[data-level='critical'] .level { background: #fff0ee; color: #b52621; }
[data-level='critical'] .volume-track span { background: #d6554e; }
.volume-details { display: flex; flex-wrap: wrap; gap: 0.25rem 0.8rem; color: #52657a; font-size: 0.75rem; margin-top: 0.5rem; }
.node-metrics { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 0.55rem; margin: 1rem 0 0.55rem; }
.node-metrics div { padding: 0.55rem; background: #f1f6fb; border-radius: 8px; }
.node-metrics dt, .capacity-card p { font-size: 0.78rem; color: #52657a; }
.node-metrics dd { margin: 0.16rem 0 0; color: #102845; font-size: 1.25rem; font-weight: 700; }
.capacity-card p { margin: 0.4rem 0 0; }
.note { padding: 0.55rem 0.65rem; border-radius: 8px; background: #f3f7fc; }
.local-directories { display: grid; list-style: none; padding: 0; margin: 0.65rem 0 0; }
.local-directories li { display: flex; align-items: center; justify-content: space-between; gap: 0.55rem; padding: 0.37rem 0; border-top: 1px solid #edf1f6; font-size: 0.78rem; }
.local-directories li div { display: grid; gap: 0.15rem; min-width: 0; color: #31445b; }
.local-directories strong { color: #1b3655; white-space: nowrap; }
.node-unavailable { padding: 0.75rem; border-radius: 8px; background: #f3f7fc; }
.node-unavailable p:first-child { margin-top: 0; }
@media (max-width: 900px) { .capacity-grid { grid-template-columns: 1fr; } }
@media (max-width: 460px) { .node-metrics { grid-template-columns: repeat(2, minmax(0, 1fr)); } }
</style>
