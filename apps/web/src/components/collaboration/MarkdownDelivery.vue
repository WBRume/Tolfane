<script setup lang="ts">
import { computed, onUnmounted, shallowRef, watch } from 'vue'
import { ElMessage } from 'element-plus'
import { AlertTriangle, Download, FileText, RefreshCw } from '@/components/icons'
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
const statusTone = computed(() => {
  if (failed.value) return 'is-rose'
  const status = result.value?.status
  if (status === 'clear') return 'is-emerald'
  if (status === 'conflict') return 'is-amber'
  if (status === 'writing') return 'is-blue'
  return 'is-neutral'
})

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
    if (request === revision) {
      await downloadTaskExport(
        new Blob([bytes], { type: 'text/markdown;charset=utf-8' }),
        props.path.split('/').pop()!,
      )
    }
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
      <div class="versions" role="tablist" aria-label="文稿视图">
        <button type="button" class="ver-tab" :aria-pressed="!combined" @click="combined = false">本任务</button>
        <button type="button" class="ver-tab" :aria-pressed="combined" @click="combined = true">合稿 · {{ result.authors.length }}</button>
      </div>
      <span class="doc-status-pill" :class="[statusTone, { warn: !ready || failed }]" role="status">
        <i class="status-dot" aria-hidden="true" />
        <span>{{ failed ? '合稿已失效' : labels[result.status] }}</span>
      </span>
    </template>
    <span v-else class="doc-status-pill is-rose warn" role="status">
      <i class="status-dot" aria-hidden="true" />
      <span>合稿暂不可用</span>
    </span>

    <div class="toolbar-actions">
      <button
        type="button"
        class="tool-icon-btn"
        aria-label="刷新合稿"
        title="刷新合稿"
        :disabled="busy"
        @click="refresh"
      >
        <RefreshCw :size="13" />
      </button>
      <button
        v-if="result && repository === 'workspace'"
        type="button"
        class="tool-leave-btn"
        :disabled="busy"
        @click="leaving = true"
      >
        退出共写
      </button>
      <button
        v-if="result && combined"
        class="btn-primary tool-export-btn"
        type="button"
        :disabled="failed || busy || !ready"
        @click="download"
      >
        <Download :size="13" />
        <span>导出合稿</span>
      </button>
    </div>
  </div>

  <section v-if="result && combined" class="document-body">
    <div v-if="result.issues.length" class="issue-stack">
      <article v-for="(issue, index) in result.issues" :key="index" class="issue-card">
        <div class="issue-head">
          <AlertTriangle :size="14" class="issue-icon" />
          <strong class="issue-reason">{{ issue.reason }}</strong>
        </div>
        <div v-if="issue.passages.length" class="issue-passages">
          <blockquote v-for="(part, position) in issue.passages" :key="position" class="issue-quote-card">
            <div class="issue-quote-meta">
              <FileText :size="11" />
              <span class="issue-quote-title">{{ part.title }}</span>
              <span class="issue-quote-line">第 {{ part.line }} 行</span>
            </div>
            <p class="issue-quote-text">{{ part.quote }}</p>
          </blockquote>
        </div>
      </article>
    </div>

    <div class="document-sheet">
      <ChatMessageMarkdown v-if="result.text.length <= 48000" :source="result.text" disable-images />
      <pre v-else class="document-raw">{{ result.text }}</pre>
    </div>
  </section>
  <slot v-else />

  <ConfirmActionModal
    v-if="leaving"
    :show="leaving"
    title="退出共写"
    message="保留本任务的独立稿，其他任务的合稿将移除你的章节。"
    confirm-text="退出共写"
    cancel-text="取消"
    :loading="busy"
    @cancel="leaving = false"
    @confirm="leave"
  />
</template>

<style scoped>
.document-toolbar {
  flex: none;
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 10px;
  min-height: 44px;
  padding: 7px 14px;
  background: #ffffff;
  border-bottom: 1px solid #e2e8f0;
  font-size: 12px;
}

.versions {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  padding: 3px;
  border-radius: 9999px;
  background: #f1f5f9;
}

.ver-tab {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: 0;
  border-radius: 9999px;
  padding: 4px 12px;
  background: transparent;
  color: #64748b;
  font: inherit;
  font-weight: 500;
  cursor: pointer;
  transition: background 150ms ease, color 150ms ease, box-shadow 150ms ease;
}

.ver-tab:hover {
  color: #0f172a;
}

.ver-tab[aria-pressed='true'] {
  background: #ffffff;
  color: var(--color-primary-600, #0284c7);
  font-weight: 600;
  box-shadow: 0 1px 3px rgba(15, 23, 42, 0.08);
}

.doc-status-pill {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 10px;
  border-radius: 9999px;
  font-size: 11.5px;
  font-weight: 600;
  margin-right: auto;
  background: #f1f5f9;
  color: #475569;
}

.doc-status-pill.is-emerald {
  background: #ecfdf5;
  color: #047857;
}

.doc-status-pill.is-amber {
  background: #fef3c7;
  color: #b45309;
}

.doc-status-pill.is-blue {
  background: #e0f2fe;
  color: #0369a1;
}

.doc-status-pill.is-rose {
  background: #ffe4e6;
  color: #be123c;
}

.status-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  background: currentColor;
  flex-shrink: 0;
}

.toolbar-actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
}

.tool-icon-btn {
  display: inline-grid;
  place-items: center;
  width: 28px;
  height: 28px;
  border: 1px solid transparent;
  border-radius: 9999px;
  background: transparent;
  color: #64748b;
  cursor: pointer;
  transition: background 150ms ease, color 150ms ease;
}

.tool-icon-btn:hover:enabled {
  background: #f1f5f9;
  color: #0f172a;
}

.tool-leave-btn {
  display: inline-flex;
  align-items: center;
  height: 28px;
  padding: 0 11px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #475569;
  font: inherit;
  font-weight: 500;
  cursor: pointer;
  transition: border-color 150ms ease, background 150ms ease, color 150ms ease;
}

.tool-leave-btn:hover:enabled {
  border-color: #fecaca;
  background: #fef2f2;
  color: #dc2626;
}

.tool-export-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 28px;
  padding: 0 13px;
  border-radius: 9999px;
  border: 0;
  background: var(--color-primary-600, #0284c7);
  color: #ffffff;
  font: inherit;
  font-weight: 600;
  cursor: pointer;
  transition: background 150ms ease;
}

.tool-export-btn:hover:enabled {
  background: var(--color-primary-700, #0369a1);
}

.document-toolbar button:disabled {
  opacity: 0.45;
  cursor: not-allowed;
}

/* ─── 合稿阅读区 ─── */
.document-body {
  flex: 1;
  min-height: 0;
  overflow: auto;
  padding: 18px 22px 28px;
  background: #f8fafc;
  display: flex;
  flex-direction: column;
  gap: 16px;
  overflow-wrap: anywhere;
}

.issue-stack {
  display: flex;
  flex-direction: column;
  gap: 10px;
}

.issue-card {
  border-radius: 12px;
  border: 1px solid #fde68a;
  background: #ffffff;
  overflow: hidden;
  box-shadow: 0 1px 3px rgba(15, 23, 42, 0.04);
}

.issue-head {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 10px 14px;
  background: #fffbeb;
  border-bottom: 1px solid #fef3c7;
}

.issue-icon {
  color: #d97706;
  flex-shrink: 0;
}

.issue-reason {
  font-size: 13px;
  font-weight: 600;
  color: #92400e;
  line-height: 1.45;
}

.issue-passages {
  padding: 10px 12px;
  display: grid;
  grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
  gap: 8px;
}

.issue-quote-card {
  margin: 0;
  padding: 9px 11px;
  border-radius: 9px;
  border: 1px solid #edf2f7;
  background: #f8fafc;
  display: flex;
  flex-direction: column;
  gap: 5px;
}

.issue-quote-meta {
  display: flex;
  align-items: center;
  gap: 5px;
  font-size: 11px;
  color: #64748b;
}

.issue-quote-title {
  font-weight: 600;
  color: #334155;
}

.issue-quote-line {
  margin-left: auto;
  font-family: var(--font-mono);
  font-size: 10.5px;
  color: #94a3b8;
}

.issue-quote-text {
  margin: 0;
  font-size: 12.5px;
  line-height: 1.6;
  color: #1e293b;
  white-space: pre-wrap;
}

.document-sheet {
  padding: 20px 24px;
  border-radius: 12px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  line-height: 1.7;
  color: #1e293b;
}

.document-raw {
  margin: 0;
  font: inherit;
  white-space: pre-wrap;
}
</style>
