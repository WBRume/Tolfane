<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted } from 'vue'
import { ExternalLink, Scale, X } from '@/components/icons'
import ExpertReviewDetail from '@/components/collaboration/ExpertReviewDetail.vue'
import { useExpertReviewCenter } from '@/composables/collaboration/useExpertReviewCenter'

const props = defineProps<{
  workspaceId: string
  version: string
  anchorTaskId: string
}>()

const emit = defineEmits<{
  close: []
  decided: []
  'select-version': [version: string]
  'open-task': [taskId: string, version?: string]
}>()

const center = useExpertReviewCenter({
  workspaceId: () => props.workspaceId,
  taskId: () => props.anchorTaskId,
  activeVersion: () => props.version,
  onDecided: () => emit('decided'),
})

const detail = computed(() => {
  const item = center.item.value
  if (!item || item.version !== props.version) return undefined
  return item
})

function onKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape') {
    event.stopPropagation()
    emit('close')
  }
}

onMounted(() => window.addEventListener('keydown', onKeydown, true))
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown, true))
</script>

<template>
  <Teleport to="body">
    <div class="diorama-conflict-backdrop" role="dialog" aria-modal="true" aria-label="协同冲突验收" @click.self="emit('close')">
      <section class="diorama-conflict-drawer">
        <header class="drawer-header">
          <div class="drawer-title-group">
            <span class="drawer-badge-icon" aria-hidden="true">
              <Scale :size="15" />
            </span>
            <div class="drawer-title-copy">
              <h3>协同冲突验收</h3>
              <span>看板内原地裁决，完成后自动同步白模状态</span>
            </div>
          </div>

          <div class="drawer-head-actions">
            <button
              v-if="anchorTaskId"
              type="button"
              class="drawer-jump-btn"
              @click="emit('open-task', anchorTaskId, version)"
            >
              <span>前往任务对话</span>
              <ExternalLink :size="12" />
            </button>
            <button
              type="button"
              class="drawer-close-btn"
              aria-label="关闭抽屉"
              @click="emit('close')"
            >
              <X :size="15" />
            </button>
          </div>
        </header>

        <div class="drawer-body">
          <ExpertReviewDetail
            v-if="detail"
            :item="detail"
            :current-task-id="anchorTaskId"
            v-model:bounds="center.bounds.value"
            :choice="center.choice.value"
            :note="center.note.value"
            :sending="center.sending.value"
            :can-confirm="center.canConfirm.value"
            :error="center.error.value"
            :related-open="center.relatedOpenEntry.value"
            :next-mine="center.nextMineEntry.value"
            :can-open-file="false"
            @update:choice="center.choice.value = $event"
            @update:note="center.note.value = $event"
            @confirm="center.confirm()"
            @select-version="emit('select-version', $event)"
            @open-task="id => emit('open-task', id, version)"
          />
          <div v-else class="drawer-state-box">
            <span>{{ center.error.value || '正在加载验收详情…' }}</span>
          </div>
        </div>
      </section>
    </div>
  </Teleport>
</template>

<style scoped>
.diorama-conflict-backdrop {
  position: fixed;
  inset: 0;
  z-index: 1250;
  background: rgba(15, 23, 42, 0.2);
  backdrop-filter: blur(4px);
  display: flex;
  justify-content: flex-end;
}

.diorama-conflict-drawer {
  width: min(760px, 92vw);
  height: 100%;
  background: #ffffff;
  border-left: 1px solid #e2e8f0;
  box-shadow: -16px 0 40px rgba(15, 23, 42, 0.14);
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.drawer-header {
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  padding: 13px 20px;
  border-bottom: 1px solid #e2e8f0;
  background: #ffffff;
}

.drawer-title-group {
  display: flex;
  align-items: center;
  gap: 10px;
  min-width: 0;
}

.drawer-badge-icon {
  width: 32px;
  height: 32px;
  border-radius: 10px;
  background: #f0f9ff;
  border: 1px solid #bae6fd;
  color: #0284c7;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
}

.drawer-title-copy h3 {
  margin: 0;
  font-size: 14.5px;
  font-weight: 600;
  color: #0f172a;
  line-height: 1.3;
}

.drawer-title-copy span {
  font-size: 11.5px;
  color: #64748b;
}

.drawer-head-actions {
  display: inline-flex;
  align-items: center;
  gap: 8px;
}

.drawer-jump-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 30px;
  padding: 0 12px;
  border-radius: 9999px;
  border: 1px solid #e2e8f0;
  background: #f8fafc;
  color: #334155;
  font-size: 12px;
  font-weight: 500;
  cursor: pointer;
  transition: all 150ms ease;
}

.drawer-jump-btn:hover {
  border-color: #bae6fd;
  background: #f0f9ff;
  color: #0369a1;
}

.drawer-close-btn {
  width: 30px;
  height: 30px;
  border-radius: 9999px;
  border: 1px solid transparent;
  background: transparent;
  color: #64748b;
  display: inline-grid;
  place-items: center;
  cursor: pointer;
}

.drawer-close-btn:hover {
  background: #f1f5f9;
  color: #0f172a;
}

.drawer-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  overflow: hidden;
}

.drawer-state-box {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  color: #64748b;
  font-size: 13px;
}
</style>
