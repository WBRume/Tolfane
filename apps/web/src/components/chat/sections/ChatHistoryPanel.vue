<script setup lang="ts">
import { computed, onBeforeUnmount, shallowRef, useTemplateRef, watch } from 'vue'
import { ElMessage } from 'element-plus'
import { useI18n } from 'vue-i18n'
import { ArrowDown, Loader2 } from '@/components/icons'
import ChatMessageBubble from '@/components/chat/ChatMessageBubble.vue'
import DecisionMarkPopover from '@/components/chat/DecisionMarkPopover.vue'
import ReadingResumeBanner from '@/components/chat/reading/ReadingResumeBanner.vue'
import ChatTurnWheel from './ChatTurnWheel.vue'
import { liveTurnPreview, useChatTurnNavigation, type ChatTurn } from '@/composables/chat/message/useChatTurnNavigation'
import { mapHistoryMessages, type ChatMessageFields } from '@/composables/chat/shared/messageIdentity'
import type { ChatDecisionPayload } from '@/composables/useChatDecision'
import { searchApi } from '@/services/searchApi'
import { useAuthStore } from '@/stores/auth'
import type { Ref } from 'vue'
import type { ChatViewVm } from '@/composables/chat/useChatViewModel'

/**
 * 对话历史区：续读提示、分页加载、返回最新与消息列表。
 * 滚动容器 DOM 与滚动恢复逻辑归视图模型（useChatWorkbenchScroll/useChatHistory），
 * 经 containerRef 注入；消息级动作（撤销）冒泡给视图。
 */
const props = defineProps<{
  vm: ChatViewVm
  containerRef: Ref<HTMLElement | null>
  suspendTurnWheel?: boolean
}>()

const emit = defineEmits<{
  (event: 'undo-request', message: Record<string, any>): void
}>()

const { t } = useI18n()
const auth = useAuthStore()
const panelRoot = useTemplateRef<HTMLElement>('panelRoot')
let scrollIdleTimer: number | undefined
const turns = useChatTurnNavigation({
  path: () => {
    const wsId = props.vm.route.params.wsId
    const taskId = props.vm.currentTask?.id
    return auth.user?.id && wsId && taskId ? `/workspaces/${wsId}/tasks/${taskId}/history/turns` : ''
  },
  session: () => `${auth.user?.id || ''}:${props.vm.currentTask?.session_generation ?? ''}:${props.vm.currentTask?.session_revision ?? ''}`,
  changes: () => props.vm.chatTurnChanges,
  anchored: () => props.vm.historyAnchored,
  highlighted: () => props.vm.highlightedMessageId,
  messages: () => props.vm.messages,
  container: () => props.containerRef.value,
  jump: (id) => props.vm.jumpToTurn(id),
})
const previewDetails = (id: string) => liveTurnPreview(props.vm.messages, id)

const turnDecision = shallowRef<{ messageId: string; source: ChatMessageFields | null } | null>(null)
let decisionRequest: AbortController | undefined
const decisionActive = computed(() => Boolean(turnDecision.value || props.vm.chatDecisionSaving))
const findDecisionSource = (id: string): ChatMessageFields | undefined => props.vm.messages.find(message => message.id === id)
const canMarkTurn = (turn: ChatTurn) => {
  if (turn.has_decision || !turn.input_excerpt.trim() || !props.vm.canManageTaskStatus) return false
  const source = findDecisionSource(turn.message_id)
  return !source || props.vm.canMarkMessageAsDecision(source)
}
const closeTurnDecision = () => {
  decisionRequest?.abort()
  turnDecision.value = null
}
watch([() => props.vm.route.params.wsId, () => props.vm.currentTask?.id, () => auth.user?.id, () => props.vm.canManageTaskStatus],
  closeTurnDecision, { flush: 'sync' })

const openTurnDecision = async (turn: ChatTurn) => {
  if (decisionActive.value || !canMarkTurn(turn)) return
  const workspace = String(props.vm.route.params.wsId || '')
  const task = String(props.vm.currentTask?.id || '')
  if (!workspace || !task) return
  const draft = { messageId: turn.message_id, source: null }
  turnDecision.value = draft
  const controller = new AbortController()
  decisionRequest = controller
  try {
    let source = findDecisionSource(draft.messageId)
    if (!source) {
      const window = await searchApi.context(workspace, task, draft.messageId, controller.signal, { before: 0, after: 0 })
      source = mapHistoryMessages(window.messages).find(message => message.id === draft.messageId)
    }
    if (turnDecision.value !== draft) return
    if (source?.decision_id) {
      turns.markDecision(draft.messageId)
      ElMessage.info(t('chat.decision.marked'))
    } else if (source && props.vm.canMarkMessageAsDecision(source)) {
      turnDecision.value = { ...draft, source }
      return
    } else ElMessage.warning(t('chat.decision.unavailable'))
    closeTurnDecision()
  } catch {
    if (turnDecision.value !== draft) return
    closeTurnDecision()
    ElMessage.warning(t('chat.turns.load_failed'))
  } finally {
    if (decisionRequest === controller) decisionRequest = undefined
  }
}

const submitTurnDecision = async (payload: ChatDecisionPayload) => {
  const draft = turnDecision.value
  if (!draft?.source || props.vm.chatDecisionSaving || !props.vm.canMarkMessageAsDecision(draft.source)) return
  if (await props.vm.submitMessageDecision(draft.messageId, payload) && turnDecision.value === draft) {
    turns.markDecision(draft.messageId)
    closeTurnDecision()
  }
}
const resumeDegraded = computed(() => props.vm.showResumeBanner
  && (props.vm.readingSyncState === 'stale' || props.vm.readingSyncState === 'offline'))
const showLatestButton = computed(() => props.vm.historyAnchored || !props.vm.chatAtBottom || resumeDegraded.value)
const resumeManualScroll = () => {
  props.vm.resumeManualHistoryScroll()
  turns.resumeReading()
}
const onChatWheel = (event: WheelEvent) => {
  resumeManualScroll()
  if (event.deltaY > 0) props.vm.handleChatScroll(event.deltaY)
}

// 滑动期间在容器外层标记 is-scrolling，避免鼠标经过气泡时连续触发操作胶囊淡入淡出。
// 标记挂在 panelRoot 而非 .chat-history 上，避免触发滚动容器自身的 MutationObserver。
const onChatScroll = () => {
  const root = panelRoot.value
  if (root) {
    if (!root.classList.contains('is-scrolling')) root.classList.add('is-scrolling')
    window.clearTimeout(scrollIdleTimer)
    scrollIdleTimer = window.setTimeout(() => {
      panelRoot.value?.classList.remove('is-scrolling')
    }, 140)
  }
  props.vm.handleChatScroll?.()
  turns.syncReading()
}

onBeforeUnmount(() => {
  window.clearTimeout(scrollIdleTimer)
  closeTurnDecision()
})
</script>

<template>
  <div ref="panelRoot" class="chat-history-panel-root" :class="{ 'has-turn-wheel': turns.visible.value }">
    <ReadingResumeBanner
      v-if="props.vm.currentTask && !props.vm.historyAnchored && props.vm.showResumeBanner"
      :unread-count="props.vm.readingUnreadSnapshot"
      :sync-state="props.vm.readingSyncState"
      :resuming="props.vm.resumingHistory"
      @resume="props.vm.resumeFromLastRead"
      @close="props.vm.closeResumeBanner"
    />
    <div
      class="chat-history"
      :ref="props.containerRef"
      @scroll.passive="onChatScroll"
      @wheel.passive="onChatWheel"
      @pointerdown.passive="resumeManualScroll"
    >
      <div v-if="props.vm.loadingMore" class="loading-more-hint">
        <Loader2 class="w-4 h-4 spin" />
        <span>{{ t('common.loading') }}</span>
      </div>
      <div v-else-if="props.vm.hasMore" class="load-more-hint" @click="props.vm.loadOlderMessages">
        · {{ t('common.load_more') }}
      </div>
      <template v-for="msg in props.vm.messages" :key="msg.id">
        <!-- 会话分隔线：每次初始化产生 -->
        <div
          v-if="msg.message_type === 'init_reason'"
          class="session-separator"
          :class="{ 'is-highlighted': props.vm.highlightedMessageId === msg.id }"
          :data-message-id="msg.id"
        >
          <div class="separator-line"></div>
          <div class="separator-content">
            <span class="separator-time">{{ props.vm.formatTime(msg.created_at) }}</span>
            <span v-if="msg.content" class="separator-reason">{{ msg.content }}</span>
          </div>
          <div class="separator-line"></div>
        </div>
        <!-- 普通消息气泡 -->
        <ChatMessageBubble
          v-else
          :msg="msg"
          :vm="props.vm"
          @undo-request="emit('undo-request', $event)"
          @decision-marked="turns.markDecision"
        />
      </template>

      <slot name="after-messages" />

      <div v-if="props.vm.messages.length === 0" class="chat-empty-hint">
        <template v-if="props.vm.historyLoading">
          <Loader2 class="w-5 h-5 spin" />
          <p>{{ t('common.loading') }}</p>
        </template>
        <p v-else>{{ t('chat.session_empty') }}</p>
      </div>
    </div>
    <button
      v-if="showLatestButton && !props.suspendTurnWheel"
      type="button"
      class="chat-return-latest"
      :class="{ 'has-new': props.vm.historyHasNew }"
      :disabled="props.vm.returningLatest"
      data-testid="chat-return-latest"
      @click="props.vm.returnToLatest(resumeDegraded)"
    >
      <Loader2 v-if="props.vm.returningLatest" class="spin" aria-hidden="true" />
      <ArrowDown v-else aria-hidden="true" />
      {{ t('reading.return_latest') }}
    </button>
    <ChatTurnWheel
      v-if="turns.visible.value && !props.suspendTurnWheel"
      :key="`${props.vm.currentTask?.id}:${props.vm.historyAnchored}`"
      :turns="turns.entries.value"
      :reading-id="turns.readingId.value"
      :user-id="auth.user?.id || ''"
      :pending="turns.pending.value"
      :failed="turns.pagingFailed.value"
      :before="Boolean(turns.older.value)"
      :after="Boolean(turns.newer.value)"
      :decision-active="decisionActive"
      :can-mark-decision="canMarkTurn"
      :load-page="turns.loadDirection"
      :preview-details="previewDetails"
      @jump="turns.jump"
      @focus="turns.setFocus"
      @mark-decision="openTurnDecision"
    />
    <DecisionMarkPopover
      v-if="turnDecision?.source"
      show
      as-dialog
      :message="turnDecision.source"
      :saving="props.vm.chatDecisionSaving"
      @close="closeTurnDecision"
      @submit="submitTurnDecision"
    />
  </div>
</template>

<style scoped>
/* ─── Chat History Panel Root ─── */
.chat-history-panel-root {
  flex: 1;
  min-width: 0;
  min-height: 0;
  display: flex;
  flex-direction: column;
  position: relative;
  overflow: hidden;
}

/* ─── Chat History ─── */
.chat-history {
  flex: 1;
  min-width: 0;
  min-height: 0;
  overflow-y: auto;
  background-color: var(--chat-surface-bg, #f7f9fc);
  contain: layout style;
  will-change: scroll-position;
  padding: var(--space-6);
  /* 悬浮工具栏下的首屏让位；滚动时保留实底滚动画布 */
  padding-top: calc(var(--chat-overlay-inset, 0px) + var(--space-6));
  display: flex;
  flex-direction: column;
  gap: 18px;
}
.has-turn-wheel .chat-history { padding-inline-end: 54px; }
.chat-return-latest {
  position: absolute;
  inset-inline-end: 24px;
  bottom: calc(var(--chat-actions-inset, 0px) + var(--chat-actions-fade-height, 0px) + 10px);
  z-index: 21;
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 6px 11px;
  min-height: 32px;
  border: 1px solid var(--el-border-color);
  border-radius: 999px;
  background: var(--el-bg-color-overlay);
  color: var(--el-text-color-primary);
  box-shadow: 0 2px 10px rgb(15 23 42 / 10%);
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
}
.chat-return-latest:hover { color: var(--el-color-primary); border-color: var(--el-color-primary-light-5); }
.chat-return-latest:focus-visible { outline: 2px solid var(--el-color-primary); outline-offset: 2px; }
.chat-return-latest:disabled { opacity: .65; cursor: wait; }
.chat-return-latest svg { width: 14px; height: 14px; }
.chat-return-latest.has-new::after {
  content: '';
  width: 5px;
  height: 5px;
  border-radius: 50%;
  background: var(--el-color-primary);
}
@container chat-main (max-width: 520px) {
  .has-turn-wheel .chat-history { padding-inline-end: 39px; padding-inline-start: 12px; }
  .chat-return-latest { inset-inline-end: 14px; }
}
.chat-history-panel-root.is-scrolling :deep(.message-actions-pill) {
  transition: none;
}
.chat-history-panel-root.is-scrolling :deep(.message-wrapper:hover .message-actions-pill:not(.is-visible)) {
  opacity: 0;
  pointer-events: none;
}
.chat-empty-hint {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 8px;
  color: var(--color-text-muted);
  font-size: 0.9rem;
}

/* ─── Session Separator ─── */
.session-separator {
  display: flex;
  align-items: center;
  gap: 12px;
  padding: 8px 0;
  width: 100%;
  max-width: 100%;
}
.separator-line {
  flex: 1;
  height: 1px;
  background: linear-gradient(to right, transparent, #CBD5E1, transparent);
}
.separator-content {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 2px;
  flex-shrink: 0;
}
.separator-time {
  font-size: 0.75rem;
  color: #94A3B8;
  white-space: nowrap;
}
.separator-reason {
  font-size: 0.8rem;
  color: #64748B;
  font-weight: 500;
  max-width: 300px;
  text-align: center;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.session-separator.is-highlighted {
  animation: context-reference-pulse 1.3s ease-in-out 2;
}
@keyframes context-reference-pulse {
  0% { filter: drop-shadow(0 0 0 rgba(14, 165, 233, 0)); }
  45% { filter: drop-shadow(0 0 12px rgba(14, 165, 233, 0.45)); }
  100% { filter: drop-shadow(0 0 0 rgba(14, 165, 233, 0)); }
}

</style>
