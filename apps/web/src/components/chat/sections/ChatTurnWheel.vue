<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, shallowRef, useTemplateRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ChevronDown, ChevronUp } from '@/components/icons'
import ChatTurnPreview from './ChatTurnPreview.vue'
import {
  DRUM_HEIGHT,
  TICK_RADIUS,
  computeDialProjection,
  createTurnColorAssigner,
  useTurnWheelMotion,
} from './turnWheelMotion'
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
const PREFETCH_DISTANCE = 15

const browsingId = shallowRef('')
const previewId = shallowRef('')
const pointerInside = shallowRef(false)
const focusInside = shallowRef(false)

const motion = useTurnWheelMotion()
const colorAssigner = createTurnColorAssigner()

// 按会话内协作者去重分配互异颜色，人数较少时保证每人颜色明显区分且翻页不跳变
watch(
  [() => props.turns, () => props.userId],
  ([turns, userId]) => {
    colorAssigner.sync(turns.map(turn => turn.author.id), userId)
  },
  { immediate: true, flush: 'sync' },
)

const activeId = computed(() => props.readingId || props.turns.at(-1)?.message_id || '')
const pivot = computed(() => {
  const index = props.turns.findIndex(turn => turn.message_id === (browsingId.value || activeId.value))
  return index >= 0 ? index : Math.max(0, props.turns.length - 1)
})
const pivotTurnId = computed(() => props.turns[pivot.value]?.message_id || '')

const preview = computed(() => props.turns.find(turn => turn.message_id === previewId.value))
const details = computed(() => (preview.value ? props.previewDetails(preview.value.message_id) : null))

const previewOffset = computed<number | null>(() => {
  if (!previewId.value) return null
  const idx = props.turns.findIndex(turn => turn.message_id === previewId.value)
  if (idx < 0) return null
  const offset = idx - pivot.value
  return Math.abs(offset) <= TICK_RADIUS ? offset : null
})

const isEngaged = computed(() =>
  pointerInside.value
  || focusInside.value
  || Boolean(previewId.value)
  || motion.isAnimating.value,
)

const visibleTicks = computed(() => {
  const vOffset = motion.visualOffset.value
  const hovered = previewOffset.value
  const list: Array<{
    offset: number
    turn: ChatTurn
    isCurrent: boolean
    isPreviewed: boolean
    isCenter: boolean
    style: Record<string, string | number>
  }> = []

  for (let offset = -TICK_RADIUS; offset <= TICK_RADIUS; offset++) {
    const turn = props.turns[pivot.value + offset]
    if (!turn) continue
    const projection = computeDialProjection(offset, vOffset, hovered)
    const color = colorAssigner.resolve(turn.author.id, props.userId)
    const isCurrent = turn.message_id === activeId.value
    const isPreviewed = turn.message_id === previewId.value
    list.push({
      offset,
      turn,
      isCurrent,
      isPreviewed,
      isCenter: offset === 0,
      style: {
        '--turn-color': color,
        '--tick-x': `${projection.x}px`,
        '--tick-y': `${projection.y}px`,
        '--tick-rot': `${projection.rotate}deg`,
        '--tick-w': `${projection.width}px`,
        '--tick-opacity': projection.opacity,
        '--tick-scale-y': projection.scaleY,
        '--tick-slot': offset + TICK_RADIUS,
        zIndex: isPreviewed ? 3 : isCurrent ? 2 : 1,
      },
    })
  }
  return list
})

const lensState = computed(() => {
  if (previewOffset.value === null || !preview.value) {
    return {
      visible: false,
      style: {
        '--lens-x': '0px',
        '--lens-y': '0px',
        '--lens-color': 'var(--color-primary-500, var(--el-color-primary))',
      },
    }
  }
  const projection = computeDialProjection(previewOffset.value, motion.visualOffset.value, previewOffset.value)
  const color = colorAssigner.resolve(preview.value.author.id, props.userId)
  return {
    visible: true,
    style: {
      '--lens-x': `${projection.x}px`,
      '--lens-y': `${projection.y}px`,
      '--lens-color': color,
    },
  }
})

const drumStyle = { '--drum-height': `${DRUM_HEIGHT}px` }

// 同步监听中心轮次 ID 变更，在 DOM 更新前无缝叠加视觉相位，避免分页前插跳帧
watch(
  pivotTurnId,
  (nextId, prevId) => {
    if (!nextId || !prevId || nextId === prevId) return
    const prevIdx = props.turns.findIndex(turn => turn.message_id === prevId)
    const nextIdx = props.turns.findIndex(turn => turn.message_id === nextId)
    if (prevIdx < 0 || nextIdx < 0) {
      motion.reset()
      return
    }
    const delta = nextIdx - prevIdx
    if (delta !== 0 && Math.abs(delta) <= TICK_RADIUS + 2) {
      motion.spin(delta)
    }
  },
  { flush: 'sync' },
)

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
  const hasPage = () => (direction === 'before' ? props.before : props.after)
  let nextIndex = selected + delta
  const remaining = () => (direction === 'before' ? nextIndex : props.turns.length - 1 - nextIndex)
  if (remaining() < TICK_RADIUS && hasPage() && (!props.failed || !props.turns[nextIndex])) {
    await props.loadPage(direction)
    await nextTick()
    if (sequence !== stepSequence || props.decisionActive) return
    const index = props.turns.findIndex(turn => turn.message_id === id)
    if (index < 0) return
    nextIndex = index + delta
  }
  const next = props.turns[nextIndex]
  if (!next) {
    if (!hasPage()) motion.bumpEdge(delta < 0 ? -1 : 1)
    return
  }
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

function onPointerEnter() {
  pointerInside.value = true
  cancelExit()
}

function onPointerLeave() {
  pointerInside.value = false
  scheduleExit()
}

function onFocusIn() {
  focusInside.value = true
  cancelExit()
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
  if (!root.value?.contains(event.relatedTarget as Node | null)) {
    focusInside.value = false
    if (!root.value?.matches(':hover')) closePreview()
  }
}

watch(() => props.turns, (turns) => {
  if (previewId.value && !turns.some(turn => turn.message_id === previewId.value)) closePreview()
})

onBeforeUnmount(() => {
  window.clearTimeout(exitTimer)
  motion.reset()
  emit('focus', '')
})
</script>

<template>
  <nav
    ref="wheel"
    class="chat-turn-wheel"
    :aria-label="t('chat.turns.navigation')"
    data-testid="chat-turn-wheel"
    @pointerenter="onPointerEnter"
    @pointerleave="onPointerLeave"
    @focusin="onFocusIn"
    @focusout="onFocusOut"
    @keydown.esc.stop="closePreview"
  >
    <div
      class="turn-wheel-rail"
      :class="{
        'is-engaged': isEngaged,
        'is-pending': pending,
        'is-spinning': motion.isAnimating.value,
      }"
      :aria-busy="pending"
      @wheel="onWheel"
    >
      <button
        type="button"
        class="turn-wheel-arrow is-up"
        :disabled="!before && pivot === 0"
        :aria-label="t('chat.turns.earlier')"
        :title="t('chat.turns.earlier')"
        @click="step(-1, true)"
      >
        <ChevronUp class="turn-wheel-arrow-icon" />
      </button>

      <div class="turn-wheel-drum" :style="drumStyle">
        <span
          class="turn-wheel-lens"
          :class="{ 'is-visible': lensState.visible }"
          :style="lensState.style"
          aria-hidden="true"
        />

        <button
          v-for="tick in visibleTicks"
          :key="tick.turn.message_id"
          type="button"
          class="turn-wheel-tick"
          :class="{
            'is-current': tick.isCurrent,
            'is-previewed': tick.isPreviewed,
            'is-center': tick.isCenter,
            'is-shared': tick.turn.is_pre_input,
          }"
          :style="tick.style"
          :data-turn-id="tick.turn.message_id"
          :aria-label="`${tick.turn.author.name || t('chat.turns.member')} · ${tick.turn.input_excerpt || t('chat.turns.jump')}`"
          :aria-current="tick.isCurrent ? 'location' : undefined"
          :tabindex="tick.isCenter ? 0 : -1"
          @pointerenter="inspect(tick.turn.message_id)"
          @focus="inspect(tick.turn.message_id)"
          @keydown.up.prevent="step(-1, true)"
          @keydown.down.prevent="step(1, true)"
          @click="jump(tick.turn.message_id)"
        >
          <span v-if="tick.isCurrent" class="turn-wheel-current-dot" aria-hidden="true" />
          <span class="turn-wheel-line" />
          <span v-if="tick.turn.has_decision" class="turn-wheel-mark" aria-hidden="true" />
        </button>
      </div>

      <button
        type="button"
        class="turn-wheel-arrow is-down"
        :disabled="!after && pivot >= turns.length - 1"
        :aria-label="t('chat.turns.later')"
        :title="t('chat.turns.later')"
        @click="step(1, true)"
      >
        <ChevronDown class="turn-wheel-arrow-icon" />
      </button>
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
/* ─── D1 · 精密表盘（零边框、零背景、左凸微弧指针盘） ─── */
.chat-turn-wheel {
  --wheel-width: 42px;
  --tick-width-scale: 1;
  --arc-x-scale: 1;
  position: absolute;
  top: 50%;
  inset-inline-end: 6px;
  transform: translateY(-50%);
  z-index: 5;
  color: var(--color-text-muted, var(--el-text-color-secondary));
  user-select: none;
}

.turn-wheel-rail {
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 3px;
  width: var(--wheel-width);
  padding: 2px 0;
  background: transparent;
  border: 0;
  box-shadow: none;
}

.turn-wheel-drum {
  position: relative;
  width: 100%;
  height: var(--drum-height, 152px);
  overflow: visible;
}

/* 左侧弧缘极简三角指针（无框无底，悬停时沿弧面滑行并直指浮动卡片） */
.turn-wheel-lens {
  position: absolute;
  top: 50%;
  inset-inline-start: 0;
  width: 0;
  height: 0;
  margin-top: -3.5px;
  border-top: 3.5px solid transparent;
  border-bottom: 3.5px solid transparent;
  border-right: 4.5px solid var(--lens-color, var(--color-primary-500, var(--el-color-primary)));
  transform: translate3d(calc(var(--lens-x, 0px) * var(--arc-x-scale, 1) + 4px), var(--lens-y, 0px), 0) scale(0.6);
  opacity: 0;
  pointer-events: none;
  filter: drop-shadow(0 0 5px color-mix(in srgb, var(--lens-color, #0ea5e9) 52%, transparent));
  transition:
    transform 155ms cubic-bezier(0.22, 1, 0.36, 1),
    opacity 130ms ease,
    border-right-color 140ms ease;
}

.turn-wheel-lens.is-visible {
  opacity: 1;
  transform: translate3d(calc(var(--lens-x, 0px) * var(--arc-x-scale, 1)), var(--lens-y, 0px), 0) scale(1);
}

/* 滚轮物理惯性旋转期间交由 RAF 逐帧直驱，避免 CSS 位移插值产生拖影 */
.turn-wheel-rail.is-spinning .turn-wheel-lens {
  transition: opacity 100ms ease, border-right-color 130ms ease;
}

/* 单个轮次刻度：沿微弧坐标与切线倾角排布 */
.turn-wheel-tick {
  position: absolute;
  top: 50%;
  left: 0;
  width: 100%;
  height: 16px;
  margin-top: -8px;
  padding: 0;
  border: 0;
  background: transparent;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transform:
    translate3d(calc(var(--tick-x, 0px) * var(--arc-x-scale, 1)), var(--tick-y, 0px), 0)
    rotate(var(--tick-rot, 0deg));
  -webkit-tap-highlight-color: transparent;
  will-change: transform;
}

.turn-wheel-tick:focus-visible {
  outline: none;
}

.turn-wheel-tick:focus-visible .turn-wheel-line {
  box-shadow: 0 0 0 2px #ffffff, 0 0 0 3.5px var(--color-primary-500, var(--el-color-primary));
}

.turn-wheel-line {
  position: relative;
  display: block;
  width: calc(var(--tick-w, 12px) * var(--tick-width-scale, 1));
  height: 2.4px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--turn-color) 48%, #94a3b8);
  opacity: var(--tick-opacity, 0.55);
  transform: scaleY(var(--tick-scale-y, 1));
  transition:
    width 155ms cubic-bezier(0.22, 1, 0.36, 1),
    height 150ms ease,
    background-color 150ms ease,
    box-shadow 150ms ease;
}

.turn-wheel-rail.is-engaged .turn-wheel-line {
  background: color-mix(in srgb, var(--turn-color) 76%, #64748b);
}

.turn-wheel-tick.is-current .turn-wheel-line {
  height: 3px;
  background: var(--turn-color);
  opacity: max(var(--tick-opacity, 0.6), 0.88);
  box-shadow: 0 0 8px color-mix(in srgb, var(--turn-color) 46%, transparent);
}

.turn-wheel-tick.is-previewed .turn-wheel-line {
  height: 3.2px;
  background: var(--turn-color);
  opacity: 1;
  transform: scaleY(1);
  box-shadow: 0 0 11px color-mix(in srgb, var(--turn-color) 60%, transparent);
}

.turn-wheel-rail.is-spinning .turn-wheel-line {
  transition: background-color 120ms ease;
}

/* 异步分页加载中：刻度自身柔和顺序流光（无外框无底色） */
@keyframes wheel-tick-shimmer {
  0%, 100% { filter: brightness(1); }
  50% { filter: brightness(1.38) saturate(1.4); }
}

.turn-wheel-rail.is-pending .turn-wheel-line {
  animation: wheel-tick-shimmer 1.12s ease-in-out infinite;
  animation-delay: calc(var(--tick-slot, 0) * 65ms);
}

/* 协作共编：沿弧线平行的精致双轨微线 */
.turn-wheel-tick.is-shared .turn-wheel-line {
  height: 4.5px;
  background: transparent;
  box-shadow: none;
}

.turn-wheel-tick.is-shared .turn-wheel-line::before,
.turn-wheel-tick.is-shared .turn-wheel-line::after {
  content: '';
  position: absolute;
  left: 0;
  right: 0;
  height: 1.45px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--turn-color) 52%, #94a3b8);
  transition: background-color 150ms ease, box-shadow 150ms ease;
}

.turn-wheel-tick.is-shared .turn-wheel-line::before { top: 0; }
.turn-wheel-tick.is-shared .turn-wheel-line::after { bottom: 0; }

.turn-wheel-rail.is-engaged .turn-wheel-tick.is-shared .turn-wheel-line::before,
.turn-wheel-rail.is-engaged .turn-wheel-tick.is-shared .turn-wheel-line::after {
  background: color-mix(in srgb, var(--turn-color) 78%, #64748b);
}

.turn-wheel-tick.is-shared.is-current .turn-wheel-line::before,
.turn-wheel-tick.is-shared.is-current .turn-wheel-line::after,
.turn-wheel-tick.is-shared.is-previewed .turn-wheel-line::before,
.turn-wheel-tick.is-shared.is-previewed .turn-wheel-line::after {
  background: var(--turn-color);
  box-shadow: 0 0 7px color-mix(in srgb, var(--turn-color) 45%, transparent);
}

/* 当前阅读位置指示圆珠：紧贴刻度左端 */
.turn-wheel-current-dot {
  position: absolute;
  inset-inline-end: calc(50% + var(--tick-w, 12px) * var(--tick-width-scale, 1) / 2 + 3px);
  width: 4px;
  height: 4px;
  border-radius: 50%;
  background: var(--turn-color);
  box-shadow: 0 0 6px color-mix(in srgb, var(--turn-color) 50%, transparent);
  pointer-events: none;
}

/* 已标记决策：紧贴刻度右端的暖琥珀小菱钻 */
.turn-wheel-mark {
  position: absolute;
  inset-inline-start: calc(50% + var(--tick-w, 12px) * var(--tick-width-scale, 1) / 2 + 3px);
  width: 4px;
  height: 4px;
  border-radius: 1px;
  background: var(--color-accent-amber, #f59e0b);
  opacity: max(var(--tick-opacity, 0.55), 0.65);
  transform: rotate(45deg);
  pointer-events: none;
}

/* 上下精雕微箭头：顺着微弧末端自然右收，无背景底色 */
.turn-wheel-arrow {
  position: relative;
  display: flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 18px;
  margin-inline-start: 8px;
  padding: 0;
  border: 0;
  background: transparent;
  color: #94a3b8;
  opacity: 0.48;
  cursor: pointer;
  -webkit-tap-highlight-color: transparent;
  transition:
    color 150ms ease,
    opacity 160ms ease,
    transform 170ms cubic-bezier(0.22, 1, 0.36, 1);
}

.turn-wheel-rail.is-engaged .turn-wheel-arrow:not(:disabled) {
  opacity: 0.88;
  color: #64748b;
}

.turn-wheel-arrow:not(:disabled):hover {
  opacity: 1;
  color: var(--color-primary-600, var(--el-color-primary));
}

.turn-wheel-arrow.is-up:not(:disabled):hover {
  transform: translate(-1px, -2px);
}

.turn-wheel-arrow.is-down:not(:disabled):hover {
  transform: translate(-1px, 2px);
}

.turn-wheel-arrow:not(:disabled):active {
  transform: scale(0.88);
}

.turn-wheel-arrow:focus-visible {
  outline: 2px solid var(--color-primary-500, var(--el-color-primary));
  outline-offset: -1px;
  border-radius: 999px;
}

.turn-wheel-arrow:disabled {
  opacity: 0.14;
  cursor: default;
  pointer-events: none;
}

.turn-wheel-arrow-icon {
  width: 12px;
  height: 12px;
}

/* ─── 浮动预览卡片插槽（保持 ChatTurnPreview 原样） ─── */
.turn-preview-slot {
  position: absolute;
  inset-inline-end: 100%;
  top: 50%;
  translate: 0 -50%;
  width: min(284px, calc(100cqw - 60px));
  padding-inline-end: 8px;
}

.turn-wheel-status {
  position: absolute;
  inset-inline-end: 0;
  bottom: -20px;
  color: var(--color-text-muted, var(--el-text-color-secondary));
  font-size: 11px;
  white-space: nowrap;
  pointer-events: none;
}

@container chat-main (max-width: 520px) {
  .chat-turn-wheel {
    --wheel-width: 32px;
    --tick-width-scale: 0.78;
    --arc-x-scale: 0.7;
    inset-inline-end: 4px;
  }
  .turn-wheel-arrow {
    margin-inline-start: 5px;
    width: 20px;
    height: 16px;
  }
  .turn-preview-slot {
    padding-inline-end: 6px;
  }
}

@media (prefers-reduced-motion: reduce) {
  .turn-wheel-lens,
  .turn-wheel-line,
  .turn-wheel-arrow,
  .turn-wheel-rail.is-pending .turn-wheel-line {
    transition: none;
    animation: none;
  }
}
</style>
