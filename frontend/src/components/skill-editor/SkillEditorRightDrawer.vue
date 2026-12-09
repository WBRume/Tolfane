<script setup lang="ts">
import { proxyRefs, shallowRef, watch, onBeforeUnmount } from 'vue'
import { ChevronRight, ChevronLeft, Info, Loader2, Maximize2, Minimize2 } from '@/components/icons'
import { VueMonacoEditor, VueMonacoDiffEditor } from '@guolao/vue-monaco-editor'
import AppSideDrawer from '@/components/AppSideDrawer.vue'
import SkillEditorSidebar from './SkillEditorSidebar.vue'
import SkillDiffFileList from './SkillDiffFileList.vue'
import SkillReadonlyFileTree from './SkillReadonlyFileTree.vue'
import type { SkillEditorViewModel } from '@/composables/useSkillEditorViewModel'
import type * as Monaco from 'monaco-editor'

const props = defineProps<{ vm: SkillEditorViewModel }>()
const vm = proxyRefs(props.vm)

// Workaround for @guolao/vue-monaco-editor diff widget crash on unmount
const diffWidgetRef = shallowRef<Monaco.editor.IStandaloneDiffEditor | null>(null)
const handleDiffMount = (editor: Monaco.editor.IStandaloneDiffEditor) => {
  diffWidgetRef.value = editor
}

watch(() => vm.rightDrawerTab, (newTab, oldTab) => {
  if (oldTab === 'diff' && newTab !== 'diff') {
    if (diffWidgetRef.value) {
      diffWidgetRef.value.setModel(null)
    }
  }
})
watch(() => vm.rightDrawerLevel, (newLevel, oldLevel) => {
  if (oldLevel >= 2 && newLevel < 2) {
    if (diffWidgetRef.value) {
      diffWidgetRef.value.setModel(null)
    }
  }
})

onBeforeUnmount(() => {
  if (diffWidgetRef.value) {
    diffWidgetRef.value.setModel(null)
  }
})
</script>

<template>
  <AppSideDrawer
    embedded
    hide-header
    resizable
    keep-handle-visible
    :show="vm.isRightDrawerOpen"
    :level="vm.rightDrawerLevel"
    class="skill-right-drawer"
  >
    <template #handles>
      <div class="handle-group">
        <button
          v-if="vm.isRightDrawerOpen && vm.rightDrawerLevel >= 2"
          type="button"
          class="handle-btn"
          @click="vm.toggleDrawerFullWidth"
          :title="vm.rightDrawerLevel === 3 ? $t('common.restore') : $t('common.maximize')"
        >
          <Minimize2 v-if="vm.rightDrawerLevel === 3" :size="18" />
          <Maximize2 v-else :size="18" />
        </button>

        <button
          v-if="vm.isRightDrawerOpen"
          type="button"
          class="handle-btn"
          @click="vm.toggleRightDrawer"
          :title="$t('common.close')"
        >
          <ChevronRight :size="20" />
        </button>
        <button
          v-else
          type="button"
          class="handle-btn"
          @click="vm.toggleRightDrawer"
          :title="$t('common.open')"
        >
          <ChevronLeft :size="20" />
        </button>
      </div>
    </template>

    <div class="drawer-panel-extended">
      <!-- Always render the sidebar, its width is fixed or flex-shrink: 0 -->
      <div class="drawer-sidebar-col custom-scrollbar">
        <SkillEditorSidebar :vm="props.vm" />
      </div>

      <!-- Only render the viewer column if level >= 2 -->
      <div v-if="vm.rightDrawerLevel >= 2" class="drawer-viewer-col">
        <!-- Diff Mode -->
        <template v-if="vm.rightDrawerTab === 'diff'">
          <div class="diff-viewer-layout">
            <SkillDiffFileList :vm="props.vm" class="diff-list-col" />
            <div class="diff-editor-col">
              <template v-if="vm.diffPayload.loaded">
                <VueMonacoDiffEditor
                  v-if="!vm.diffPayload.isBinary"
                  :original="vm.diffPayload.original"
                  :modified="vm.diffPayload.modified"
                  :language="vm.drawerActiveLanguage"
                  theme="vs"
                  :options="vm.diffEditorOptions"
                  width="100%"
                  height="100%"
                  @mount="handleDiffMount"
                />
                <div v-else class="binary-placeholder glass-panel">
                  <Info class="w-12 h-12 text-slate-300 mx-auto mb-3" />
                  <p>{{ $t('skills.editor.binary_diff_unsupported') }}</p>
                </div>
              </template>
              <div v-else-if="!vm.diffLoading" class="diff-loading-placeholder glass-panel">
                <Loader2 class="w-8 h-8 spin text-primary" />
                <p>{{ $t('skills.editor.loading_diff') }}</p>
              </div>
            </div>
          </div>
        </template>

        <!-- History Mode -->
        <template v-if="vm.rightDrawerTab === 'history'">
          <div class="diff-viewer-layout">
            <SkillReadonlyFileTree
              :nodes="vm.drawerFileTree"
              :active-path="vm.drawerActiveFilePath"
              :loading="vm.drawerTreeLoading"
              @select="vm.openDrawerFile"
              class="diff-list-col"
            />
            <div class="diff-editor-col">
              <template v-if="vm.drawerActiveFilePath">
                <VueMonacoEditor
                  v-if="!vm.drawerIsBinary"
                  v-model:value="vm.drawerFileContent"
                  :language="vm.drawerActiveLanguage"
                  theme="vs"
                  :options="{ ...vm.editorOptions, readOnly: true }"
                  width="100%"
                  height="100%"
                />
                <div v-else class="binary-placeholder glass-panel">
                  <Info class="w-12 h-12 text-slate-300 mx-auto mb-3" />
                </div>
              </template>
              <div v-else class="diff-loading-placeholder glass-panel">
                <p>{{ $t('skills.editor.empty_state_desc') }}</p>
              </div>
            </div>
          </div>
        </template>
      </div>
    </div>
  </AppSideDrawer>
</template>

<style scoped>
.skill-right-drawer.side-drawer-panel.is-embedded {
  top: 76px;
  right: -340px;
  width: 340px;
  background: linear-gradient(135deg, rgba(255, 255, 255, 0.98) 0%, rgba(248, 250, 252, 0.98) 100%);
  z-index: 20;
}

.skill-right-drawer.side-drawer-panel.is-embedded.is-open {
  right: 0;
}

.skill-right-drawer.side-drawer-panel.is-embedded.is-resizable.level-1 {
  width: 340px;
}

.skill-right-drawer.side-drawer-panel.is-embedded.is-resizable.level-2 {
  width: 65vw;
}

.skill-right-drawer.side-drawer-panel.is-embedded.is-resizable.level-3 {
  width: calc(100vw - 64px);
}

.drawer-panel-extended {
  flex: 1;
  display: flex;
  height: 100%;
  overflow: hidden;
}

.drawer-sidebar-col {
  flex: 0 0 340px;
  padding: 1rem;
  overflow-y: auto;
  border-right: 1px solid rgba(0, 0, 0, 0.08);
}

.skill-right-drawer.level-1 .drawer-sidebar-col {
  flex: 1;
  border-right: none;
}

.drawer-viewer-col {
  flex: 1;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  background: var(--color-surface-white);
}

.diff-viewer-layout {
  display: flex;
  height: 100%;
}

.diff-list-col {
  width: 250px;
  border-right: 1px solid var(--color-border);
  background: #f8fafc;
  display: flex;
  flex-direction: column;
  flex-shrink: 0;
}

.diff-editor-col {
  flex: 1;
  position: relative;
  display: flex;
  flex-direction: column;
}

.binary-placeholder, .diff-loading-placeholder {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  height: 100%;
  color: #64748b;
}
</style>
