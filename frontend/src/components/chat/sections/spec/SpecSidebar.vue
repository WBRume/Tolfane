<script setup lang="ts">
import { defineAsyncComponent, h, proxyRefs, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { Brain, FileText, GitFork } from '@/components/icons'
import AppSideDrawer from '@/components/AppSideDrawer.vue'
import PlanDocsPanel from '@/components/chat/PlanDocsPanel.vue'
import { useDiagnosisDocs } from '@/composables/useDiagnosisDocs'
import DiagnosisDocsPanel from './DiagnosisDocsPanel.vue'
import DiagnosisCodePathPanel from './DiagnosisCodePathPanel.vue'
import type { ChatViewVm } from '@/composables/chat/useChatViewModel'

/**
 * Spec 文档抽屉（复用公共三段式抽屉 AppSideDrawer）：侧把手控制 1-3 级宽度、标签页切换与面板编排。
 * 研发态任务 → 需求文档 / 计划文档；问题定位任务 → 诊断文档 / 代码路径
 * （诊断数据在本组件自治加载，随抽屉展开拉取、随会话切换失效）。
 */
const props = defineProps<{
  vm: ChatViewVm
}>()

const { t } = useI18n()
const DocReviewWorkbench = defineAsyncComponent({
  loader: () => import('@/components/doc-review/DocReviewWorkbench.vue'),
  loadingComponent: () => h('p', { class: 'spec-empty', role: 'status' }, t('common.loading')),
  errorComponent: () => h('p', { class: 'spec-empty', role: 'alert' }, t('doc_review.document_load_failed')),
})

// 折叠抽屉或切换标签时保留当前任务的文档状态。
const openedSpecTaskId = shallowRef<string>()
watch(
  () => [props.vm.currentTask?.id, props.vm.isSpecPanelOpen && props.vm.specDrawerTab === 'spec_doc'] as const,
  ([taskId, visible], previous) => {
    if (visible || taskId !== previous?.[0]) openedSpecTaskId.value = visible ? taskId : undefined
  },
  { immediate: true },
)

const diagDocs = proxyRefs(useDiagnosisDocs({
  wsId: () => String(props.vm.route.params.wsId || ''),
  taskId: () => String(props.vm.currentTask?.id || ''),
}))

// 打开诊断抽屉时加载文档与代码路径
watch(
  () => [props.vm.isDiagnosisTask, props.vm.specDrawerLevel],
  () => {
    if (props.vm.isDiagnosisTask && props.vm.specDrawerLevel > 0) {
      void diagDocs.loadDocs()
      void diagDocs.loadCodePath()
    }
  },
)

function onLevelChange(nextLevel: number) {
  if (nextLevel > props.vm.specDrawerLevel) {
    props.vm.handleExpandDrawer()
  } else if (nextLevel < props.vm.specDrawerLevel) {
    props.vm.handleCollapseDrawer()
  }
}

function closeDrawer() {
  props.vm.specDrawerLevel = 0
}
</script>

<template>
  <AppSideDrawer
    v-if="props.vm.currentTask && (props.vm.isSpecDrawerAvailable || props.vm.isDiagnosisTask || props.vm.isPdfSpec)"
    keep-alive
    hide-header
    resizable
    :show="props.vm.isSpecPanelOpen"
    :level="props.vm.specDrawerLevel"
    class="spec-drawer"
    @update:level="onLevelChange"
    @close="closeDrawer"
  >
    <div class="spec-body" v-show="props.vm.isSpecPanelOpen && props.vm.currentTask">
      <!-- 问题定位任务：诊断文档 / 代码路径 -->
      <div v-if="props.vm.isDiagnosisTask" class="spec-tabbar">
        <button
          class="tab-item"
          :class="{ active: props.vm.specDrawerTab === 'diag_docs' }"
          @click="props.vm.specDrawerTab = 'diag_docs'"
        >
          <FileText :size="14" />
          <span>{{ t('diagnosis.docs_tab') }}</span>
        </button>
        <button
          class="tab-item"
          :class="{ active: props.vm.specDrawerTab === 'diag_code' }"
          @click="props.vm.specDrawerTab = 'diag_code'"
        >
          <GitFork :size="14" />
          <span>{{ t('diagnosis.code_path_tab') }}</span>
        </button>
      </div>
      <!-- 研发态任务：需求文档 / 计划文档 -->
      <div v-else class="spec-tabbar">
        <button
          class="tab-item"
          :class="{ active: props.vm.specDrawerTab === 'spec_doc' }"
          @click="props.vm.specDrawerTab = 'spec_doc'"
        >
          <div v-show="props.vm.specDrawerTab === 'spec_doc' && props.vm.currentTaskHasSpec" class="pulse-dot-inline"></div>
          <FileText :size="14" />
          <span>{{ t('chat.spec_drawer_tab_requirement') }}</span>
        </button>
        <button
          class="tab-item"
          :class="{ active: props.vm.specDrawerTab === 'plan_docs' }"
          @click="props.vm.specDrawerTab = 'plan_docs'"
        >
          <div v-show="props.vm.specDrawerTab === 'plan_docs'" class="pulse-dot-inline"></div>
          <Brain :size="14" />
          <span>{{ t('chat.spec_drawer_tab_plan_docs') }}</span>
        </button>
      </div>
      <div class="spec-tab-panels">
        <!-- 问题定位：诊断文档面板 -->
        <div
          v-if="props.vm.isDiagnosisTask"
          class="spec-tab-panel"
          v-show="props.vm.specDrawerTab === 'diag_docs'"
        >
          <DiagnosisDocsPanel :model="diagDocs" />
        </div>

        <!-- 问题定位：代码路径面板 -->
        <div
          v-if="props.vm.isDiagnosisTask"
          class="spec-tab-panel"
          v-show="props.vm.specDrawerTab === 'diag_code'"
        >
          <DiagnosisCodePathPanel :model="diagDocs" />
        </div>

        <!-- 研发态：需求文档 -->
        <div
          v-if="!props.vm.isDiagnosisTask && props.vm.currentTaskHasSpec && openedSpecTaskId === props.vm.currentTask.id"
          class="spec-tab-panel"
          v-show="props.vm.specDrawerTab === 'spec_doc'"
        >
          <DocReviewWorkbench
            :key="props.vm.currentTask.id"
            :ws-id="String(props.vm.route.params.wsId || '')"
            :task-id="props.vm.currentTask.id"
            :initial-asset-id="props.vm.activeInitialSpecAssetId || undefined"
            :readonly="true"
            :bootstrap-status="props.vm.specBootstrap"
            compact
          />
        </div>
        <!-- 研发态：计划文档 -->
        <div
          v-if="!props.vm.isDiagnosisTask"
          class="spec-tab-panel"
          v-show="props.vm.specDrawerTab === 'plan_docs'"
        >
          <PlanDocsPanel
            :ws-id="String(props.vm.route.params.wsId || '')"
            :task-id="props.vm.currentTask.id"
            :readonly="!props.vm.canEditPlanDocs"
            :visible="props.vm.isSpecPanelOpen && props.vm.specDrawerTab === 'plan_docs'"
          />
        </div>
      </div>
    </div>
    <div class="spec-empty" v-show="!props.vm.currentTask">
      {{ t('chat.spec_drawer_empty') }}
    </div>
  </AppSideDrawer>
</template>

<style scoped>
.spec-tabbar {
  display: flex;
  align-items: center;
  gap: 4px;
  padding: 4px;
  margin: 12px 16px;
  background: #f1f5f9;
  border-radius: 9999px;
  border: 1px solid rgba(14, 165, 233, 0.08);
  flex-shrink: 0;
}

.spec-tabbar .tab-item {
  flex: 1;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 6px;
  padding: 7px 14px;
  border-radius: 9999px;
  background: transparent;
  border: 1px solid transparent;
  color: #64748B;
  font-size: 0.82rem;
  font-weight: 600;
  cursor: pointer;
  transition: all 0.25s cubic-bezier(0.4, 0, 0.2, 1);
  position: relative;
}

.spec-tabbar .tab-item:hover {
  background: rgba(255, 255, 255, 0.6);
  color: #0ea5e9;
}

.spec-tabbar .tab-item:active {
  transform: scale(0.97);
}

.spec-tabbar .tab-item.active {
  background: white;
  color: #0ea5e9;
  border-color: rgba(14, 165, 233, 0.12);
  box-shadow: 0 4px 12px rgba(15, 23, 42, 0.08);
  transform: translateY(-1px);
}

.pulse-dot-inline {
  width: 6px;
  height: 6px;
  background: #0ea5e9;
  border-radius: 50%;
  margin-right: -2px;
}

.spec-body {
  flex: 1;
  min-height: 0;
  display: flex;
  flex-direction: column;
  padding: 0;
  background: #fff;
}

.spec-tab-panels {
  flex: 1;
  min-height: 0;
  display: flex;
}

.spec-tab-panel {
  flex: 1;
  min-height: 0;
  animation: fadeIn 0.2s ease-out;
}

@keyframes fadeIn {
  from { opacity: 0; transform: translateY(4px); }
  to { opacity: 1; transform: translateY(0); }
}

.spec-empty {
  padding: 14px;
  color: var(--color-text-muted);
  font-size: 0.8rem;
}

.spec-body :deep(.doc-review-workbench) {
  height: 100%;
}

.spec-body :deep(.plan-docs-panel) {
  height: 100%;
}
</style>
