<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import { ArrowLeft, AlertTriangle } from '@/components/icons'
import BaseSelect from '@/components/BaseSelect.vue'
import { collaborationApi } from '@/services/collaborationApi'
import type { ParallelFile, ParallelPreview } from '@/types/collaboration'
import CodeComparison from './CodeComparison.vue'

const props = defineProps<{
  workspaceId: string; taskId: string; snapshot: string; path: string; peers: ParallelFile[]
}>()
const emit = defineEmits<{ close: []; refresh: [] }>()
const peerId = shallowRef(props.peers[0]?.peer_id)
const peer = computed(() => props.peers.find(item => item.peer_id === peerId.value))
const options = computed(() => props.peers.map(item => ({ value: item.peer_id, label: item.name })))
const preview = shallowRef<ParallelPreview>()
const failed = shallowRef(false)
const combined = shallowRef(false)
const label = computed(() => {
  switch (preview.value?.status) {
    case 'different_base': return '基线不同'
    case 'conflict': return '文本冲突'
    case 'structural': return '新增、删除或权限冲突'
    default: return ''
  }
})
watch([() => props.taskId, () => props.snapshot, peerId, () => peer.value?.peer_snapshot_id, () => props.path],
  async (_, __, cleanup) => {
    preview.value = undefined
    failed.value = false
    combined.value = false
    if (!peer.value) { emit('close'); return }
    const abort = new AbortController()
    cleanup(() => abort.abort())
    try {
      const result = await collaborationApi(props.workspaceId, props.taskId).parallelPreview(props.snapshot, peer.value, abort.signal)
      if (!abort.signal.aborted) preview.value = result
    } catch {
      if (!abort.signal.aborted) failed.value = true
    }
  }, { immediate: true })
</script>

<template>
  <header class="parallel-header">
    <button type="button" @click="emit('close')"><ArrowLeft :size="14" />本任务</button>
    <strong :title="path">{{ path }}</strong>
    <BaseSelect v-if="peers.length > 1" v-model="peerId" class="peer" size="sm" aria-label="并行任务" :options="options" />
    <span v-else class="peer" :title="peer?.name">{{ peer?.name }}</span>
  </header>
  <div v-if="failed" role="status" class="message">无法读取当前版本<button type="button" @click="emit('refresh')">刷新差异</button></div>
  <div v-else-if="!preview" role="status" class="message">正在比较…</div>
  <div v-else-if="preview.status === 'unsupported'" role="status" class="message">暂时无法预演此文件</div>
  <CodeComparison v-else :path="path" hide-path word-wrap disable-annotations :left-text="preview.mine ?? ''" :left-exists="preview.mine != null"
    :right-text="(combined ? preview.combined : preview.other) ?? ''" :right-exists="combined || preview.other != null"
    left-label="本任务" :right-label="combined ? '合并预演 · 只读' : '并行任务'">
    <template #tools>
      <span v-if="label" class="warning" role="status"><AlertTriangle :size="14" />{{ label }}</span>
      <button v-else-if="preview.status === 'combined'" type="button" :aria-pressed="combined" @click="combined = !combined">
        {{ combined ? '对比两任务' : '合并预演' }}
      </button>
    </template>
  </CodeComparison>
</template>

<style scoped>
.parallel-header, button, .warning, .message { display:flex; align-items:center; gap:6px; font-size:12px; }
.parallel-header { padding:5px 12px; min-height:38px; gap:12px; border-bottom:1px solid #e2e8f0; color:#334155; flex-wrap:wrap; }
strong,span.peer { min-width:0; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
strong { flex:1 1 100px; }
.peer { max-width:min(230px, 55%); color:#475569; }
button { border:0; border-radius:6px; background:transparent; color:var(--color-primary-700, #0369a1); cursor:pointer; padding:5px 7px; white-space:nowrap; }
button:hover, button[aria-pressed=true] { background:var(--color-primary-50, #f0f9ff); }
.warning { color:#92400e; }
.message { flex:1; justify-content:center; color:#64748b; }
</style>
