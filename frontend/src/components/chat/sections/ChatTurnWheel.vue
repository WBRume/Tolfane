<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ChevronDown, ChevronUp } from '@/components/icons'
import ChatTurnPreview from './ChatTurnPreview.vue'
import type { ChatTurn } from '@/composables/chat/message/useChatTurnNavigation'

const props = defineProps<{
  turns: ChatTurn[]
  readingId: string
  userId: string
  pending: boolean
  failed: boolean
  before: boolean
  after: boolean
  decisionActive?: boolean
  canMarkDecision: (turn: ChatTurn) => boolean
  loadPage: (direction: 'before' | 'after') => Promise<void>
  previewDetails: (id: string) => { reply: string; decision: boolean }
}>()
const emit = defineEmits<{ jump: [messageId: string]; focus: [messageId: string]; markDecision: [turn: ChatTurn] }>()
const { t } = useI18n()
const root = useTemplateRef<HTMLElement>('wheel')
const TICK_RADIUS = 5
const PREFETCH_DISTANCE = 15
const browsingId = ref('')
const previewId = ref('')
const activeId = computed(() => props.readingId || props.turns.at(-1)?.message_id)
const pivot = computed(() => {
  const index = props.turns.findIndex(turn => turn.message_id === (browsingId.value || activeId.value))
  return index >= 0 ? index : Math.max(0, props.turns.length - 1)
})
const ticks = computed(() => Array.from({ length: TICK_RADIUS * 2 + 1 }, (_, slot) => {
  const offset = slot - TICK_RADIUS
  return { offset, turn: props.turns[pivot.value + offset] }
}))
const preview = computed(() => props.turns.find(turn => turn.message_id === previewId.value))
const details = computed(() => preview.value ? props.previewDetails(preview.value.message_id) : null)

const hues = [154, 208, 273, 316, 21, 179, 33]
function tickColor(turn: ChatTurn) {
  if (turn.author.id === props.userId) return 'var(--el-color-primary)'
  let hash = 0
  for (const char of turn.author.id) hash = (hash * 31 + char.charCodeAt(0)) >>> 0
  return `hsl(${hues[hash % hues.length]} 51% 48%)`
}

function inspect(id: string) {
  if (props.decisionActive) return
  previewId.value = id
  emit('focus', id)
}

let stepSequence = 0

function closePreview() {
  if (props.decisionActive) return
  stepSequence++
  previewId.value = ''
  browsingId.value = ''
  emit('focus', '')
}

function jump(id: string) {
  if (props.decisionActive) return
  closePreview()
  emit('jump', id)
}

async function step(delta: number, keyboard = false) {
  if (props.decisionActive || !props.turns.length) return
  const sequence = ++stepSequence
  const previewIndex = keyboard ? props.turns.findIndex(turn => turn.message_id === previewId.value) : -1
  const selected = previewIndex >= 0 ? previewIndex : pivot.value
  const id = props.turns[selected]!.message_id
  const direction = delta < 0 ? 'before' : 'after'
  const hasPage = () => direction === 'before' ? props.before : props.after
  let nextIndex = selected + delta
  const remaining = () => direction === 'before' ? nextIndex : props.turns.length - 1 - nextIndex
  if (remaining() < TICK_RADIUS && hasPage() && (!props.failed || !props.turns[nextIndex])) {
    await props.loadPage(direction)
    await nextTick()
    if (sequence !== stepSequence || props.decisionActive) return
    const index = props.turns.findIndex(turn => turn.message_id === id)
    if (index < 0) return
    nextIndex = index + delta
  }
  const next = props.turns[nextIndex]
  if (!next) return
  browsingId.value = next.message_id
  inspect(next.message_id)

  // Keep enough loaded turns for the outer ticks while the next page is fetching.
  if (remaining() <= PREFETCH_DISTANCE && hasPage() && !props.pending && !props.failed) {
    void props.loadPage(direction)
  }

  if (!keyboard) return
  await nextTick()
  if (sequence !== stepSequence) return
  root.value?.querySelector<HTMLElement>(`[data-turn-id="${CSS.escape(next.message_id)}"]`)?.focus({ preventScroll: true })
}

let wheelDistance = 0
let wheelTime = 0
let exitTimer = 0
const cancelExit = () => window.clearTimeout(exitTimer)
const scheduleExit = () => {
  cancelExit()
  exitTimer = window.setTimeout(closePreview, 135)
}
function onWheel(event: WheelEvent) {
  if (!event.deltaY || event.ctrlKey) return
  event.preventDefault()
  if (performance.now() - wheelTime > 160 || Math.sign(wheelDistance) !== Math.sign(event.deltaY)) wheelDistance = 0
  wheelDistance += event.deltaY * (event.deltaMode === 1 ? 18 : 1)
  if (Math.abs(wheelDistance) < 24) return
  const delta = Math.sign(wheelDistance)
  wheelDistance = 0
  wheelTime = performance.now()
  void step(delta)
}

function onFocusOut(event: FocusEvent) {
  if (!root.value?.contains(event.relatedTarget as Node | null) && !root.value?.matches(':hover')) closePreview()
}

watch(() => props.turns, (turns) => {
  if (previewId.value && !turns.some(turn => turn.message_id === previewId.value)) closePreview()
})
onBeforeUnmount(() => {
  window.clearTimeout(exitTimer)
  emit('focus', '')
})
</script>

<template>
  <nav
    ref="wheel"
    class="chat-turn-wheel"
    :aria-label="t('chat.turns.navigation')"
    data-testid="chat-turn-wheel"
    @pointerenter="cancelExit"
    @pointerleave="scheduleExit"
    @focusout="onFocusOut"
    @keydown.esc.stop="closePreview"
  >
    <div class="turn-wheel-rail" :aria-busy="pending" @wheel="onWheel">
      <button
        type="button"
        class="turn-wheel-arrow"
        :disabled="!before && pivot === 0"
        :aria-label="t('chat.turns.earlier')"
        :title="t('chat.turns.earlier')"
        @click="step(-1, true)"
      ><ChevronUp /></button>
      <template v-for="{ offset, turn } in ticks" :key="turn?.message_id || `slot-${offset}`">
        <button
          v-if="turn"
          type="button"
          class="turn-wheel-tick"
          :class="{ 'is-current': turn.message_id === activeId, 'is-previewed': turn.message_id === previewId, 'is-shared': turn.is_pre_input }"
          :style="{
            '--turn-color': tickColor(turn),
            '--tick-length': `${26 - Math.abs(offset) * 4}px`,
            '--tick-opacity': 1 - Math.abs(offset) * .125,
          }"
          :data-turn-id="turn.message_id"
          :aria-label="`${turn.author.name || t('chat.turns.member')} · ${turn.input_excerpt || t('chat.turns.jump')}`"
          :aria-current="turn.message_id === activeId ? 'location' : undefined"
          :tabindex="offset === 0 ? 0 : -1"
          @pointerenter="inspect(turn.message_id)"
          @focus="inspect(turn.message_id)"
          @keydown.up.prevent="step(-1, true)"
          @keydown.down.prevent="step(1, true)"
          @click="jump(turn.message_id)"
        >
          <span class="turn-wheel-line" />
          <span v-if="turn.has_decision" class="turn-wheel-mark" />
        </button>
        <div v-else class="turn-wheel-gap" aria-hidden="true" />
      </template>
      <button
        type="button"
        class="turn-wheel-arrow"
        :disabled="!after && pivot >= turns.length - 1"
        :aria-label="t('chat.turns.later')"
        :title="t('chat.turns.later')"
        @click="step(1, true)"
      ><ChevronDown /></button>
    </div>
    <div v-if="preview" class="turn-preview-slot">
      <ChatTurnPreview
        :turn="preview"
        :reply="details?.reply || preview.reply_excerpt"
        :has-decision="Boolean(details?.decision || preview.has_decision)"
        :can-mark-decision="canMarkDecision(preview)"
        :own="preview.author.id === userId"
        :busy="Boolean(decisionActive)"
        @jump="jump(preview.message_id)"
        @mark-decision="emit('markDecision', preview)"
      />
    </div>
    <span v-if="failed" class="turn-wheel-status" role="status">{{ t('chat.turns.load_failed') }}</span>
  </nav>
</template>

<style scoped>
.chat-turn-wheel {
  --turn-row-height: 14px;
  position: absolute;
  top: 50%;
  inset-inline-end: 11px;
  transform: translateY(-50%);
  z-index: 5;
  color: var(--el-text-color-secondary);
}
.turn-wheel-rail { display: grid; justify-items: center; width: 36px; }
.turn-wheel-tick, .turn-wheel-arrow {
  position: relative;
  display: flex;
  align-items: center;
  width: 100%;
  padding: 0 4px;
  border: 0;
  border-radius: 5px;
  background: transparent;
  color: inherit;
  cursor: pointer;
  -webkit-tap-highlight-color: transparent;
}
.turn-wheel-tick, .turn-wheel-gap { height: var(--turn-row-height); }
.turn-wheel-tick:focus-visible, .turn-wheel-arrow:focus-visible { outline: 2px solid var(--el-color-primary); outline-offset: -1px; }
.turn-wheel-line {
  display: block;
  width: var(--tick-length, 10px);
  height: 2px;
  border-radius: 2px;
  background: color-mix(in srgb, var(--turn-color), var(--el-text-color-secondary) 38%);
  opacity: var(--tick-opacity, .5);
  transition: width .13s ease, opacity .13s ease;
}
.turn-wheel-tick.is-current .turn-wheel-line,
.turn-wheel-tick.is-previewed .turn-wheel-line {
  background: var(--turn-color);
  opacity: 1;
}
.turn-wheel-tick.is-shared .turn-wheel-line { box-shadow: 0 3px 0 var(--turn-color); transform: translateY(-1px); }
.turn-wheel-tick.is-previewed { background: var(--el-fill-color-light); }
.turn-wheel-mark {
  position: absolute;
  inset-inline-end: 1px;
  width: 4px;
  height: 4px;
  border-radius: 50%;
  background: var(--turn-color);
}
.turn-wheel-arrow { height: 19px; justify-content: center; opacity: .68; }
.turn-wheel-arrow:hover { opacity: 1; background: var(--el-fill-color-light); }
.turn-wheel-arrow:disabled { opacity: .16; pointer-events: none; }
.turn-wheel-arrow svg { width: 12px; height: 12px; }
.turn-preview-slot {
  position: absolute;
  inset-inline-end: 100%;
  top: 50%;
  translate: 0 -50%;
  width: min(284px, calc(100cqw - 60px));
  padding-inline-end: 5px;
}
.turn-wheel-status {
  position: absolute;
  inset-inline-end: 0;
  bottom: -18px;
  color: var(--el-text-color-secondary);
  font-size: 11px;
  white-space: nowrap;
  pointer-events: none;
}
@container chat-main (max-width: 520px) {
  .chat-turn-wheel { inset-inline-end: 5px; }
  .turn-wheel-rail { width: 30px; }
  .turn-wheel-tick { padding-inline: 2px; }
}
@media (prefers-reduced-motion: reduce) {
  .turn-wheel-line { transition: none; }
}
</style>
