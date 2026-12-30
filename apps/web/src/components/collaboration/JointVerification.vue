<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { collaborationApi } from '@/services/collaborationApi'
import type { CollaborationRepository, JointAssessment } from '@/types/collaboration'
import ShadowEvidence from './ShadowEvidence.vue'
import RepositoryVerification from './RepositoryVerification.vue'

const props = defineProps<{
  workspaceId: string; taskId: string; repositories: CollaborationRepository[]; assessment: JointAssessment
}>()
const emit = defineEmits<{ refresh: [] }>()
const stack = computed(() => props.assessment.path_a?.stack)
const name = (id?: string) => (id && stack.value?.names?.[id]) || '上游任务'
const busy = ref(false)
const error = ref('')
const reports = computed(() => [...new Map((props.assessment.verification ?? []).map(r => [r.version, r])).values()])
watch(() => reports.value.some(r => r.status === 'pending'), (pending, _, cleanup) => {
  if (!pending) return
  const timer = window.setInterval(() => emit('refresh'), 4000)
  cleanup(() => window.clearInterval(timer))
}, { immediate: true })
async function choose(parent: string | null) {
  const version = props.assessment.path_a?.version
  if (!version || busy.value) return
  busy.value = true
  error.value = ''
  try {
    await collaborationApi(props.workspaceId, props.taskId).setParent(version, parent)
  } catch {
    error.value = '当前无法调整依赖，请在本轮完成后核对权限和最新版本'
  } finally {
    busy.value = false
    emit('refresh')
  }
}
</script>

<template>
  <div v-if="reports.length || stack?.reason || stack?.candidates?.length" class="verification">
    <template v-if="stack">
      <div v-if="stack.reason === 'withdrawn'">{{ name(stack.previous) }} 已撤回，下轮从目标分支继续，保留本任务改动</div>
      <div v-else-if="stack.reason === 'merged'">上游改动已进入目标分支，已解除叠栈</div>
      <div v-else-if="stack.reason === 'manual_exit'">已解除依赖，下轮独立开发</div>
      <div v-else-if="stack.parent">
        {{ stack.installed ? '当前基于' : '下轮基于' }} {{ name(stack.parent) }} 的稳定版本
        <button type="button" :disabled="busy" @click.stop="choose(null)">解除叠栈</button>
      </div>
      <template v-if="!stack.parent">
        <div v-for="option in stack.candidates" :key="option.task">
          {{ name(option.task) }} · {{ { provider: '提供接口', caller: '调用本任务接口', method: '同时修改同一方法' }[option.source] }}
          <span v-if="option.receiving">，正在本地交付，默认等合入后同步</span>
          <button type="button" :disabled="busy" @click.stop="choose(option.task)">基于该任务叠栈继续</button>
        </div>
      </template>
      <span v-if="error" role="alert">{{ error }}</span>
    </template>
    <ShadowEvidence v-for="report in reports" :key="report.version" :report="report"
      :checked="assessment.integration_verified" />
    <RepositoryVerification v-for="repo in repositories" :key="repo.repository_id" :workspace-id="workspaceId"
      :repository-id="repo.repository_id" :name="repo.repo_slug" @changed="emit('refresh')" />
  </div>
</template>

<style scoped>
.verification { display: grid; gap: 5px; margin: 6px 0; font-size: 12px; line-height: 1.6; min-width: 0; overflow-wrap: anywhere; }
button { color: var(--el-color-primary); cursor: pointer; margin-left: 6px; }
[role="alert"] { color: var(--el-color-danger); }
</style>
