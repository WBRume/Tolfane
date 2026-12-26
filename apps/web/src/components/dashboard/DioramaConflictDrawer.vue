<script setup lang="ts">
import { computed, ref } from 'vue'
import { ExternalLink, Scale } from '@/components/icons'
import AppSideDrawer from '@/components/AppSideDrawer.vue'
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

/** 复用标准三段式抽屉（与任务会话中的冲突验收抽屉保持一致：默认 2 档宽幅便于多列方案对比，支持 1/2/3 档调节） */
const drawerLevel = ref(2)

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
</script>

<template>
  <AppSideDrawer
    :show="true"
    title="协同冲突验收"
    v-model:level="drawerLevel"
    resizable
    class="diorama-conflict-side-drawer"
    @close="emit('close')"
  >
    <template #icon>
      <span class="drawer-badge-icon" aria-hidden="true">
        <Scale :size="15" />
      </span>
    </template>

    <template #title>
      <span class="drawer-title-text">协同冲突验收</span>
    </template>

    <template #actions>
      <button
        v-if="anchorTaskId"
        type="button"
        class="drawer-jump-btn"
        @click="emit('open-task', anchorTaskId, version)"
      >
        <span>前往任务对话</span>
        <ExternalLink :size="12" />
      </button>
    </template>

    <div class="drawer-body">
      <ExpertReviewDetail
        v-if="detail"
        :item="detail"
        :current-task-id="anchorTaskId"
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
  </AppSideDrawer>
</template>

<style scoped>
.drawer-badge-icon {
  width: 28px;
  height: 28px;
  border-radius: 7px;
  background: #f0f9ff;
  border: 1px solid #bae6fd;
  color: #0284c7;
  display: inline-grid;
  place-items: center;
  flex-shrink: 0;
}

.drawer-title-text {
  font-size: 14.5px;
  font-weight: 600;
  color: #0f172a;
}

.drawer-jump-btn {
  display: inline-flex;
  align-items: center;
  gap: 5px;
  height: 30px;
  padding: 0 11px;
  border-radius: 6px;
  border: 1px solid #e2e8f0;
  background: #ffffff;
  color: #334155;
  font-size: 12px;
  font-weight: 500;
  white-space: nowrap;
  cursor: pointer;
  transition: border-color 150ms ease, background-color 150ms ease, color 150ms ease;
}

.drawer-jump-btn:hover {
  border-color: #bae6fd;
  background: #f0f9ff;
  color: #0369a1;
}

.drawer-body {
  flex: 1;
  min-height: 0;
  min-width: 0;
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
