<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, proxyRefs, ref, watch } from 'vue'
import CollaborationJointCard from './CollaborationJointCard.vue'
import type { LocalCollaboration } from '@/composables/collaboration/useLocalCollaboration'

/** 会话级已读集合：同一版本协同状态点过「知道了」或已触发动作后，不再重复自动轻吐。 */
const dismissedAttentionKeys = new Set<string>()

const props = defineProps<{
  controller: LocalCollaboration
  workspaceId: string
  taskId: string
  anchorEl: HTMLElement | null
  drawerOpen?: boolean
}>()

const emit = defineEmits<{
  'open-review': [version?: string]
  'open-workspace-reviews': []
  'open-diff': []
  'visible-change': [visible: boolean]
}>()

const c = computed(() => proxyRefs(props.controller))
const joint = computed(() => c.value.state?.joint || null)

const hasVisibleJoint = computed(() => {
  const j = joint.value
  if (!j) return false
  if (j.expert || j.delivery) return true
  if (j.status === 'verified' || j.status === 'pending') return false
  return true
})

const readyDeliveryKey = computed(() => {
  if (!joint.value?.allow || c.value.phase !== 'READY') return ''
  return (joint.value.delivery?.repositories || [])
    .map((repo) => {
      const local = c.value.local?.deliveries?.[repo.repository]
      if (!repo.tree || !local || local.tree !== repo.tree) return ''
      return `${repo.repository}:${local.branch}:${local.tree}`
    })
    .filter(Boolean)
    .join('|')
})

const attentionKey = computed(() => {
  const j = joint.value
  if (!j || !hasVisibleJoint.value || !props.workspaceId || !props.taskId) return ''
  const deliveryPart = j.delivery
    ? `${j.delivery.version}:${j.delivery.status}:${j.delivery.repositories.map(r => `${r.target}:${r.tree || ''}`).join(',')}`
    : ''
  const expertPart = j.expert ? `${j.expert.version}:${j.expert.status}` : ''
  return `${props.workspaceId}:${props.taskId}:${j.version}:${j.status}:${j.accepted ? 1 : 0}:${deliveryPart}:${readyDeliveryKey.value}:${expertPart}`
})

const autoPeek = ref(false)
const hoverOpen = ref(false)
const popoverStyle = ref<Record<string, string>>({})
const arrowLeft = ref(360)
const teleportTarget = computed(() =>
  typeof document !== 'undefined' && document.getElementById('desktop-workspace-panel')
    ? '#desktop-workspace-panel'
    : 'body',
)

let hoverOpenTimer: ReturnType<typeof setTimeout> | undefined
let hoverCloseTimer: ReturnType<typeof setTimeout> | undefined

const isVisible = computed(() =>
  Boolean(
    hasVisibleJoint.value
    && !props.drawerOpen
    && (hoverOpen.value || (autoPeek.value && attentionKey.value && !dismissedAttentionKeys.has(attentionKey.value))),
  ),
)

const isDismissible = computed(() => Boolean(autoPeek.value && !hoverOpen.value))

function updatePosition() {
  const anchor = props.anchorEl
  if (!anchor || typeof window === 'undefined') return
  const rect = anchor.getBoundingClientRect()
  const width = Math.min(496, Math.max(320, window.innerWidth - 24))
  const desiredLeft = rect.right - width + 116
  const left = Math.min(window.innerWidth - width - 14, Math.max(14, desiredLeft))
  const top = rect.bottom + 10
  const anchorCenter = rect.left + rect.width / 2
  arrowLeft.value = Math.min(width - 22, Math.max(18, Math.round(anchorCenter - left - 5)))
  popoverStyle.value = {
    top: `${Math.round(top)}px`,
    left: `${Math.round(left)}px`,
    width: `${Math.round(width)}px`,
  }
}

function dismissCurrent() {
  if (attentionKey.value) dismissedAttentionKeys.add(attentionKey.value)
  autoPeek.value = false
  hoverOpen.value = false
  clearTimers()
}

function clearTimers() {
  clearTimeout(hoverOpenTimer)
  clearTimeout(hoverCloseTimer)
  hoverOpenTimer = undefined
  hoverCloseTimer = undefined
}

function scheduleHoverOpen() {
  clearTimeout(hoverCloseTimer)
  hoverCloseTimer = undefined
  if (!hasVisibleJoint.value || props.drawerOpen || hoverOpen.value) return
  clearTimeout(hoverOpenTimer)
  hoverOpenTimer = setTimeout(() => {
    hoverOpen.value = true
    void nextTick(updatePosition)
  }, 180)
}

function scheduleHoverClose() {
  clearTimeout(hoverOpenTimer)
  hoverOpenTimer = undefined
  if (!hoverOpen.value) return
  clearTimeout(hoverCloseTimer)
  hoverCloseTimer = setTimeout(() => {
    hoverOpen.value = false
  }, 220)
}

function handleKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape' && isVisible.value) {
    dismissCurrent()
  }
}

function handleWindowLayout() {
  if (isVisible.value) updatePosition()
}

// 状态跃迁时按版本自动轻吐 1 次
watch(
  attentionKey,
  (key) => {
    if (!key) {
      autoPeek.value = false
      return
    }
    if (!dismissedAttentionKeys.has(key) && !props.drawerOpen) {
      autoPeek.value = true
      void nextTick(updatePosition)
    }
  },
  { immediate: true },
)

// 打开抽屉时立即收起浮卡（避免浮层叠加）
watch(
  () => props.drawerOpen,
  (open) => {
    if (open) {
      hoverOpen.value = false
      clearTimers()
    }
  },
)

watch(
  isVisible,
  (shown) => {
    emit('visible-change', shown)
    if (shown) {
      void nextTick(updatePosition)
      window.addEventListener('resize', handleWindowLayout)
      window.addEventListener('keydown', handleKeydown)
    } else {
      window.removeEventListener('resize', handleWindowLayout)
      window.removeEventListener('keydown', handleKeydown)
    }
  },
  { immediate: true },
)

watch(
  () => props.anchorEl,
  (el, prev) => {
    if (prev) {
      prev.removeEventListener('mouseenter', scheduleHoverOpen)
      prev.removeEventListener('mouseleave', scheduleHoverClose)
    }
    if (el) {
      el.addEventListener('mouseenter', scheduleHoverOpen)
      el.addEventListener('mouseleave', scheduleHoverClose)
      if (isVisible.value) void nextTick(updatePosition)
    }
  },
  { immediate: true },
)

function handleOpenReview(version?: string) {
  dismissCurrent()
  emit('open-review', version)
}

function handleOpenWorkspaceReviews() {
  dismissCurrent()
  emit('open-workspace-reviews')
}

function handleOpenDiff() {
  dismissCurrent()
  emit('open-diff')
}

onBeforeUnmount(() => {
  clearTimers()
  if (props.anchorEl) {
    props.anchorEl.removeEventListener('mouseenter', scheduleHoverOpen)
    props.anchorEl.removeEventListener('mouseleave', scheduleHoverClose)
  }
  window.removeEventListener('resize', handleWindowLayout)
  window.removeEventListener('keydown', handleKeydown)
  emit('visible-change', false)
})
</script>

<template>
  <Teleport :to="teleportTarget">
    <div
      v-if="isVisible"
      class="collaboration-anchor-popover"
      :style="popoverStyle"
      data-testid="collaboration-anchor-popover"
      role="region"
      aria-label="协同校验速览"
      @mouseenter="scheduleHoverOpen"
      @mouseleave="scheduleHoverClose"
    >
      <span class="popover-arrow" :style="{ left: `${arrowLeft}px` }" aria-hidden="true" />
      <CollaborationJointCard
        :controller="controller"
        :workspace-id="workspaceId"
        :task-id="taskId"
        popover
        :dismissible="isDismissible"
        @dismiss="dismissCurrent"
        @open-review="handleOpenReview"
        @open-workspace-reviews="handleOpenWorkspaceReviews"
        @open-diff="handleOpenDiff"
      />
    </div>
  </Teleport>
</template>

<style scoped>
.collaboration-anchor-popover {
  position: fixed;
  z-index: 38;
  border-radius: 10px;
  border: 1px solid #d5e3f0;
  background: #ffffff;
  box-shadow:
    0 18px 38px -12px rgba(15, 23, 42, 0.18),
    0 4px 12px -4px rgba(15, 23, 42, 0.06),
    0 0 0 1px rgba(14, 165, 233, 0.05);
}

.popover-arrow {
  position: absolute;
  top: -6px;
  width: 10px;
  height: 10px;
  background: #ffffff;
  border-left: 1px solid #d5e3f0;
  border-top: 1px solid #d5e3f0;
  transform: rotate(45deg);
  pointer-events: none;
}
</style>
