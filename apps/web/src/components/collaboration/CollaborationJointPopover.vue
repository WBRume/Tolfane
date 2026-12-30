<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, proxyRefs, ref, watch } from 'vue'
import CollaborationJointCard from './CollaborationJointCard.vue'
import type { LocalCollaboration } from '@/composables/collaboration/useLocalCollaboration'
import { jointAttention } from '@/composables/collaboration/useCollaborationPresentation'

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
  const stack = j.path_a?.stack
  if (j.expert || j.delivery || j.verification?.length || stack?.reason || stack?.candidates?.length) return true
  if (j.status === 'verified' || j.status === 'pending') return false
  return true
})

const scope = computed(() => JSON.stringify([c.value.viewerId, props.workspaceId, props.taskId]))
const attentionKey = computed(() => {
  const current = joint.value
  if (!current || !props.taskId || !props.workspaceId) return ''
  const issue = jointAttention(current)
  if (!issue) return ''
  const conflicts = current.delivery?.repositories.flatMap(repo => repo.files) ?? []
  const paths = conflicts.length ? conflicts : current.paths
  return JSON.stringify([issue, [...new Set(paths)].sort()])
})
const resolved = computed(() => joint.value?.delivery?.status === 'merged'
  || (c.value.phase === 'READY' && joint.value?.allow === true && !attentionKey.value))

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
    && props.anchorEl
    && (hoverOpen.value || autoPeek.value),
  ),
)

let autoCloseTimer: ReturnType<typeof setTimeout> | undefined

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
  autoPeek.value = false
  hoverOpen.value = false
  clearTimers()
}

function clearTimers() {
  clearTimeout(autoCloseTimer)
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

// During a new turn the same issue can pass through "checking". A verified
// receipt or merge resolves it. Viewing the drawer already counts as seeing it.
watch(
  [scope, attentionKey, resolved, () => props.drawerOpen, () => Boolean(props.anchorEl), hasVisibleJoint],
  ([identity, issue, complete, inDrawer, anchored, visible]) => {
    dismissCurrent()
    const key = 'collaboration.attention:' + identity
    if (complete) sessionStorage.removeItem(key)
    if (!issue || !visible || !anchored || sessionStorage.getItem(key) === issue) return
    sessionStorage.setItem(key, issue)
    if (inDrawer) return
    autoPeek.value = true
    autoCloseTimer = setTimeout(() => { autoPeek.value = false }, 6500)
  },
  { immediate: true },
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
        :dismissible="autoPeek"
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
