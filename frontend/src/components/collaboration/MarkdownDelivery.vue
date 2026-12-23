<script setup lang="ts">
import { computed, onUnmounted, shallowRef, watch } from 'vue'
import { ElMessage } from 'element-plus'
import { Download, RefreshCw } from '@/components/icons'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import ChatMessageMarkdown from '@/components/chat/ChatMessageMarkdown.vue'
import { downloadTaskExport } from '@/composables/collaboration/useTaskFileExport'
import { collaborationApi, type DocumentReview } from '@/services/collaborationApi'

const props = defineProps<{
  workspaceId: string
  taskId: string
  path: string
  repository: string
  enabled: boolean
}>()
const remote = computed(() => collaborationApi(props.workspaceId, props.taskId))
const target = computed(() => ({ repository: props.repository, path: props.path }))
const result = shallowRef<DocumentReview | null>(null)
const combined = shallowRef(false)
const busy = shallowRef(false)
const leaving = shallowRef(false)
const failed = shallowRef(false)
const eligible = computed(() => props.enabled && /\.(md|markdown)$/i.test(props.path))
const labels: Record<DocumentReview['status'], string> = {
  solo: '等待其他任务加入',
  writing: '正在共写',
  unfinished: '有任务尚未完成',
  unknown: '内容待核对',
  conflict: '存在待确认的分歧',
  clear: '未发现矛盾',
}
const ready = computed(() => result.value?.status === 'clear')
let revision = 0
let timer: ReturnType<typeof setTimeout> | undefined

async function refresh() {
  const request = ++revision
  clearTimeout(timer)
  busy.value = true
  failed.value = false
  try {
    const review = await remote.value.document(target.value)
    if (revision !== request) return
    result.value = review
    if (review?.status === 'writing') timer = setTimeout(refresh, 5000)
  } catch {
    if (revision === request) failed.value = true
  } finally {
    if (revision === request) busy.value = false
  }
}

function reset() {
  revision++
  clearTimeout(timer)
  result.value = null
  failed.value = busy.value = combined.value = leaving.value = false
}
watch([eligible, target, remote], () => {
  reset()
  if (eligible.value) void refresh()
}, { immediate: true })
onUnmounted(reset)

async function download() {
  if (!result.value || busy.value || !ready.value) return
  const request = ++revision
  busy.value = true
  try {
    const bytes = await remote.value.downloadDocument(target.value, result.value.version)
    if (request === revision) downloadTaskExport(new Blob([bytes], { type: 'text/markdown' }), props.path.split('/').pop()!)
  } catch {
    if (request !== revision) return
    ElMessage.warning('未导出，正在重新核对合稿')
    await refresh()
  } finally {
    if (request === revision) busy.value = false
  }
}

async function leave() {
  const request = ++revision
  clearTimeout(timer)
  busy.value = true
  try {
    await remote.value.leaveDocument(target.value)
    if (request === revision) reset()
  } catch {
    if (request === revision) {
      leaving.value = busy.value = false
      ElMessage.warning('退出失败，请由任务创建者在本轮结束后重试')
    }
  }
}
</script>

<template>
  <div v-if="result || failed" class="document-toolbar">
    <template v-if="result">
      <div class="versions">
        <button type="button" :aria-pressed="!combined" @click="combined = false">本任务</button>
        <button type="button" :aria-pressed="combined" @click="combined = true">合稿 · {{ result.authors.length }}</button>
      </div>
      <span :class="{ warn: !ready || failed }" role="status">{{ failed ? '合稿已失效' : labels[result.status] }}</span>
    </template>
    <span v-else>合稿暂不可用</span>
    <button type="button" aria-label="刷新合稿" title="刷新合稿" :disabled="busy" @click="refresh"><RefreshCw :size="13" /></button>
    <button v-if="result && repository === 'workspace'" type="button" :disabled="busy" @click="leaving = true">退出共写</button>
    <button v-if="result && combined" class="btn-primary" type="button" :disabled="failed || busy || !ready" @click="download">
      <Download :size="14" />导出合稿
    </button>
  </div>
  <section v-if="result && combined" class="document-body">
    <article v-for="(issue, index) in result.issues" :key="index">
      <b>{{ issue.reason }}</b>
      <blockquote v-for="(part, position) in issue.passages" :key="position">
        <small>{{ part.title }} · 第 {{ part.line }} 行</small>{{ part.quote }}
      </blockquote>
    </article>
    <ChatMessageMarkdown v-if="result.text.length <= 48000" :source="result.text" disable-images />
    <pre v-else>{{ result.text }}</pre>
  </section>
  <slot v-else />
  <ConfirmActionModal
    v-if="leaving" :show="leaving" title="退出共写" message="保留本任务的独立稿，其他任务的合稿将移除你的章节。"
    confirm-text="退出共写" cancel-text="取消" :loading="busy" @cancel="leaving = false" @confirm="leave"
  />
</template>

<style scoped>
.document-toolbar { flex: none; display: flex; align-items: center; flex-wrap: wrap; gap: 6px; padding: 7px 10px; border-bottom: 1px solid #e2e8f0; font-size: 12px; }
.document-toolbar button { display: inline-flex; align-items: center; gap: 5px; padding: 5px 8px; border: 0; border-radius: 6px; font: inherit; cursor: pointer; }
.document-toolbar :where(button:not(.btn-primary)) { background: transparent; color: #475569; }
.document-toolbar button:not(.btn-primary):hover { background: #e2e8f0; }
.versions { display: flex; border-radius: 8px; background: #f1f5f9; padding: 3px; }
.document-toolbar [aria-pressed="true"] { background: white; color: #0369a1; font-weight: 600; box-shadow: 0 1px 3px #0f172a1a; }
.document-toolbar span { margin-right: auto; color: #047857; }
.document-toolbar .warn { color: #92400e; }
.document-toolbar button:disabled { opacity: .45; cursor: not-allowed; }
.document-body { flex: 1; min-height: 0; overflow: auto; padding: 16px; line-height: 1.65; overflow-wrap: anywhere; }
.document-body article { margin-bottom: 16px; padding: 12px; border-radius: 8px; background: #fffbeb; color: #78350f; }
.document-body blockquote { margin: 10px 0 0; padding-left: 10px; border-left: 2px solid #fbbf24; }
.document-body small { display: block; }
.document-body pre { font: inherit; white-space: pre-wrap; }
</style>
