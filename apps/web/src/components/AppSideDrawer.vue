<script setup lang="ts">
import { computed, getCurrentInstance, nextTick, onBeforeUnmount, shallowRef, useId, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { X, ChevronLeft, ChevronRight } from '@/components/icons'

defineOptions({ inheritAttrs: false })

const instance = getCurrentInstance()
let i18nT: ((key: string) => string) | null = null
try {
  i18nT = useI18n().t
} catch {
  i18nT = null
}
function translate(key: string): string {
  if (i18nT) return i18nT(key)
  const globalT = instance?.appContext.config.globalProperties.$t as ((k: string) => string) | undefined
  if (typeof globalT === 'function') return globalT(key)
  return key
}

const props = withDefaults(defineProps<{
  show: boolean
  title?: string
  width?: string
  closeOnOverlay?: boolean
  level?: number // 0-3
  resizable?: boolean
  hideClose?: boolean
  embedded?: boolean
  hideHeader?: boolean
  keepHandleVisible?: boolean
  keepAlive?: boolean
}>(), {
  title: '',
  width: 'min(980px, 88vw)',
  closeOnOverlay: true,
  level: 1,
  resizable: false,
  hideClose: false,
  embedded: false,
  hideHeader: false,
  keepHandleVisible: false,
  keepAlive: false,
})

const emit = defineEmits<{
  close: []
  'update:level': [value: number]
}>()

const panelRef = shallowRef<HTMLElement | null>(null)
const titleId = useId()
let returnFocus: HTMLElement | null = null

const isModalOpen = computed(() => !props.embedded && props.show)

const focusable = () => [...(panelRef.value?.querySelectorAll<HTMLElement>('button:not([disabled]), input:not([disabled]), textarea:not([disabled]), select:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])') || [])]
  .filter(element => !element.closest('[hidden], [aria-hidden="true"]') && getComputedStyle(element).display !== 'none' && getComputedStyle(element).visibility !== 'hidden')

const handleKeydown = (event: KeyboardEvent) => {
  if (!isModalOpen.value || event.defaultPrevented || !panelRef.value) return
  if (document.activeElement && !panelRef.value.contains(document.activeElement) && document.activeElement !== document.body) return
  if (event.key === 'Escape') { event.preventDefault(); emit('close'); return }
  if (event.key !== 'Tab') return
  const items = focusable(), first = items[0], last = items[items.length - 1]
  if (!first) { event.preventDefault(); panelRef.value.focus(); return }
  if (event.shiftKey && (document.activeElement === first || document.activeElement === panelRef.value)) { event.preventDefault(); last?.focus() }
  else if (!event.shiftKey && (document.activeElement === last || document.activeElement === panelRef.value)) { event.preventDefault(); first.focus() }
}

watch(isModalOpen, async (open, _, onCleanup) => {
  let current = true
  onCleanup(() => { current = false })
  if (open) {
    returnFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null
    window.addEventListener('keydown', handleKeydown)
    await nextTick()
    if (current && panelRef.value?.isConnected) (focusable()[0] || panelRef.value)?.focus()
  } else {
    window.removeEventListener('keydown', handleKeydown)
    if (returnFocus?.isConnected) returnFocus.focus()
    returnFocus = null
  }
}, { immediate: true })

onBeforeUnmount(() => {
  window.removeEventListener('keydown', handleKeydown)
  if (returnFocus?.isConnected) returnFocus.focus()
})

const panelStyle = computed(() => {
  if (props.resizable) {
    return {} // Handled by CSS classes
  }
  return {
    width: props.width,
  }
})

const panelClasses = computed(() => [
  {
    'is-resizable': props.resizable,
    'is-transitioning': isTransitioning.value,
    'is-embedded': props.embedded,
    'is-open': props.show,
    'keep-handle': props.embedded && props.keepHandleVisible,
    'no-header': props.hideHeader,
  },
  props.resizable && props.level > 0 ? `level-${props.level}` : '',
])

const handleOverlayClick = () => {
  if (props.closeOnOverlay) {
    emit('close')
  }
}

const handleExpand = () => {
  if (props.level < 3) {
    emit('update:level', props.level + 1)
  }
}

const handleCollapse = () => {
  if (props.level > 1) {
    emit('update:level', props.level - 1)
  } else {
    emit('close')
  }
}

const isTransitioning = shallowRef(false)
function onTransitionStart() { isTransitioning.value = true }
function onTransitionEnd() { isTransitioning.value = false }
</script>

<template>
  <template v-if="!embedded">
    <div
      v-if="keepAlive || show"
      v-show="show"
      v-bind="$attrs"
      class="side-drawer-overlay"
      :data-open="show"
      @click.self="handleOverlayClick"
    >
      <aside
        ref="panelRef"
        role="dialog"
        aria-modal="true"
        :aria-labelledby="hideHeader ? undefined : titleId"
        tabindex="-1"
        class="side-drawer-panel glass-panel"
        :class="panelClasses"
        :style="panelStyle"
        @transitionstart="onTransitionStart"
        @transitionend="onTransitionEnd"
      >
        <!-- Side Handles for Triple Stage -->
        <div v-if="resizable" class="drawer-side-handles">
          <slot name="handles" :level="level" :expand="handleExpand" :collapse="handleCollapse">
            <div class="handle-group">
              <button
                class="handle-btn expand-btn"
                type="button"
                :disabled="level >= 3"
                @click="handleExpand"
                :title="translate('common.expand')"
              >
                <ChevronLeft :size="20" />
              </button>

              <div class="handle-divider"></div>

              <button
                class="handle-btn collapse-btn"
                type="button"
                @click="handleCollapse"
                :title="level <= 1 ? translate('common.close') : translate('common.collapse')"
              >
                <ChevronRight :size="20" />
              </button>
            </div>
          </slot>
        </div>

        <header v-if="!hideHeader" class="side-drawer-header">
          <div class="side-drawer-title">
            <slot name="icon" />
            <slot name="title">
              <span :id="titleId">{{ title }}</span>
            </slot>
          </div>
          <div class="side-drawer-actions">
            <slot name="actions" />
            <button v-if="!hideClose" type="button" class="side-drawer-close" :aria-label="translate('common.close')" @click="emit('close')">
              <X class="w-4 h-4" />
            </button>
          </div>
        </header>
        <div v-show="show" class="side-drawer-body">
          <slot />
        </div>
      </aside>
    </div>
  </template>

  <aside
    v-else
    v-bind="$attrs"
    ref="panelRef"
    class="side-drawer-panel glass-panel"
    :class="panelClasses"
    :style="panelStyle"
    @transitionstart="onTransitionStart"
    @transitionend="onTransitionEnd"
  >
    <div v-if="resizable" class="drawer-side-handles">
      <slot name="handles" :level="level" :expand="handleExpand" :collapse="handleCollapse">
        <div class="handle-group">
          <button
            class="handle-btn expand-btn"
            type="button"
            :disabled="level >= 3"
            @click="handleExpand"
            :title="translate('common.expand')"
          >
            <ChevronLeft :size="20" />
          </button>

          <div class="handle-divider"></div>

          <button
            class="handle-btn collapse-btn"
            type="button"
            @click="handleCollapse"
            :title="level <= 1 ? translate('common.close') : translate('common.collapse')"
          >
            <ChevronRight :size="20" />
          </button>
        </div>
      </slot>
    </div>

    <header v-if="!hideHeader" v-show="show" class="side-drawer-header">
      <div class="side-drawer-title">
        <slot name="icon" />
        <slot name="title">
          <span :id="titleId">{{ title }}</span>
        </slot>
      </div>
      <div class="side-drawer-actions">
        <slot name="actions" />
        <button v-if="!hideClose" type="button" class="side-drawer-close" :aria-label="translate('common.close')" @click="emit('close')">
          <X class="w-4 h-4" />
        </button>
      </div>
    </header>
    <div v-show="show" class="side-drawer-body">
      <slot />
    </div>
  </aside>
</template>

<style scoped>
.side-drawer-overlay {
  position: fixed;
  top: var(--desktop-titlebar-height, 0px);
  right: 0;
  bottom: 0;
  left: 0;
  z-index: 42;
  display: flex;
  justify-content: flex-end;
  background: rgba(15, 23, 42, 0.28);
  contain: layout style paint;
}

.side-drawer-panel {
  height: 100%;
  border: none;
  border-left: 1px solid rgba(15, 23, 42, 0.12);
  border-radius: 20px 0 0 20px;
  background: #ffffff;
  display: flex;
  flex-direction: column;
  overflow: visible;
  box-shadow: -24px 0 64px rgba(15, 23, 42, 0.14);
  transition: width 0.28s cubic-bezier(0.4, 0, 0.2, 1);
  position: relative;
  will-change: width;
  contain: layout style;
}

.side-drawer-panel.is-transitioning {
  contain: none;
}

/* Embedded (non-modal) triple-stage drawer */
.side-drawer-panel.is-embedded {
  position: absolute;
  top: 0;
  right: 0;
  bottom: 0;
  height: auto;
  border-left: 1px solid rgba(2, 132, 199, 0.12);
  background: rgba(255, 255, 255, 0.97);
  backdrop-filter: none;
  -webkit-backdrop-filter: none;
  box-shadow: -8px 0 24px rgba(15, 23, 42, 0.1);
  transition: width 0.28s ease, opacity 0.28s ease, transform 0.28s ease, right 0.35s cubic-bezier(0.16, 1, 0.3, 1);
  z-index: 40;
}

.side-drawer-panel.is-embedded:not(.is-open):not(.keep-handle) {
  width: 0;
  opacity: 0;
  pointer-events: none;
  transform: translateX(14px);
}

.side-drawer-panel.is-embedded.is-open {
  opacity: 1;
  pointer-events: auto;
  transform: translateX(0);
}

/* Triple Stage Widths */
.side-drawer-panel.is-resizable.level-1 {
  width: clamp(680px, 48vw, 860px);
}
.side-drawer-panel.is-resizable.level-2 {
  width: clamp(860px, 72vw, 1280px);
}
.side-drawer-panel.is-resizable.level-3 {
  width: calc(100% - 250px);
}

/* Side Handles */
.drawer-side-handles {
  position: absolute;
  left: -40px;
  top: 50%;
  transform: translateY(-50%);
  width: 40px;
  background: rgba(255, 255, 255, 0.94);
  border: 1px solid rgba(14, 165, 233, 0.14);
  border-right: none;
  border-radius: 16px 0 0 16px;
  display: flex;
  flex-direction: column;
  padding: 12px 0;
  box-shadow: -8px 2px 24px rgba(15, 23, 42, 0.06);
  z-index: 20;
}

.handle-group {
  display: flex;
  flex-direction: column;
  gap: 8px;
  align-items: center;
}

.handle-divider {
  width: 24px;
  height: 1px;
  background: rgba(148, 163, 184, 0.2);
  margin: 4px 0;
}

.handle-btn,
.drawer-side-handles :deep(.handle-btn) {
  width: 32px;
  height: 32px;
  border-radius: 9999px;
  border: 1px solid transparent;
  background: transparent;
  color: #64748B;
  display: flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
}

.handle-btn:hover:not(:disabled),
.drawer-side-handles :deep(.handle-btn:hover:not(:disabled)) {
  background: #f1f5f9;
  color: #0ea5e9;
  border-color: rgba(14, 165, 233, 0.2);
}

.handle-btn:disabled,
.drawer-side-handles :deep(.handle-btn:disabled) {
  opacity: 0.3;
  cursor: not-allowed;
}

.side-drawer-header {
  padding: 14px 16px;
  border-bottom: 1px solid rgba(15, 23, 42, 0.08);
  border-top-left-radius: 20px;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
}

.side-drawer-title {
  min-width: 0;
  display: inline-flex;
  align-items: center;
  gap: 8px;
  color: var(--color-primary-700);
  font-weight: 600;
}

.side-drawer-title span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}

.side-drawer-title :slotted(svg) {
  flex: 0 0 auto;
}

.side-drawer-actions {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  flex: 0 0 auto;
}

.side-drawer-close {
  width: 30px;
  height: 30px;
  border: 1px solid rgba(148, 163, 184, 0.35);
  border-radius: 9999px;
  background: transparent;
  color: #475569;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  cursor: pointer;
  transition: background-color 0.15s ease, color 0.15s ease;
}

.side-drawer-close:hover {
  background: #f1f5f9;
  color: #0f172a;
}

.side-drawer-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  border-bottom-left-radius: 20px;
  contain: layout size;
}

.side-drawer-panel.no-header .side-drawer-body {
  border-radius: 20px 0 0 20px;
}

.w-4 {
  width: 16px;
  height: 16px;
}

@media (max-width: 1600px) {
  .side-drawer-panel.is-resizable.level-1 {
    width: min(70vw, 860px);
  }
  .side-drawer-panel.is-resizable.level-2 {
    width: min(82vw, 1180px);
  }
}

@media (max-width: 1200px) {
  .side-drawer-panel:not(.is-resizable) {
    width: 100vw !important;
    border-radius: 0;
  }
  .side-drawer-panel:not(.is-resizable) .side-drawer-header,
  .side-drawer-panel:not(.is-resizable) .side-drawer-body {
    border-radius: 0;
  }

  .side-drawer-panel.is-resizable.level-1 {
    width: min(82vw, 900px);
  }
  .side-drawer-panel.is-resizable.level-2 {
    width: min(90vw, 1040px);
  }
  .side-drawer-panel.is-resizable.level-3 {
    width: 100%;
    border-radius: 0;
  }
  .side-drawer-panel.is-resizable.level-3 .side-drawer-header,
  .side-drawer-panel.is-resizable.level-3 .side-drawer-body {
    border-radius: 0;
  }
}
</style>
