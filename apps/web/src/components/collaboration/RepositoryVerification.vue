<script setup lang="ts">
import { ref } from 'vue'
import { repositoryVerification } from '@/services/collaborationApi'
import type { VerificationProfile } from '@/types/collaboration'

const props = defineProps<{ workspaceId: string; repositoryId: string; name: string }>()
const emit = defineEmits<{ changed: [] }>()
const draft = ref<VerificationProfile>()
const editable = ref(false)
const override = ref(false)
const busy = ref(false)
const error = ref('')
async function sync(profile?: VerificationProfile | null) {
  if (busy.value) return
  busy.value = true
  error.value = ''
  try {
    const data = await repositoryVerification(props.workspaceId, props.repositoryId, profile)
    editable.value = data.editable
    override.value = Boolean(data.profile)
    draft.value = data.profile ?? { enabled: false, compile: '', tests: '', timeout_seconds: 120 }
    if (profile !== undefined) emit('changed')
  } catch {
    error.value = profile === undefined ? '无法读取验证设置，请重试' : '未能更新，请核对验证命令和超时时间'
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <details class="verify-config" @toggle="($event.target as HTMLDetailsElement).open && sync()">
    <summary>构建验证设置 · {{ name }}</summary>
    <form v-if="draft" @submit.prevent="sync(draft)" @click.stop>
      <small>{{ override ? '使用工作区设置' : '跟随仓库 .tolfane/verify.yaml' }}</small>
      <fieldset :disabled="busy || !editable">
        <label><input v-model="draft.enabled" type="checkbox" /> 启用组合验证</label>
        <template v-if="draft.enabled">
          <label>编译或类型检查<input v-model.trim="draft.compile" type="text" maxlength="1024" /></label>
          <label>受影响单测<input v-model.trim="draft.tests" type="text" maxlength="1024" placeholder="{files} 代表变更文件列表" /></label>
          <label>超时（秒）<input v-model.number="draft.timeout_seconds" type="number" min="1" max="1800" required /></label>
        </template>
        <div v-if="editable">
          <button type="submit" :disabled="draft.enabled && !(draft.compile || draft.tests)">保存</button>
          <button v-if="override" type="button" @click="sync(null)">跟随仓库</button>
        </div>
      </fieldset>
    </form>
    <span v-if="error" role="alert">{{ error }}</span>
  </details>
</template>

<style scoped>
details { font-size: 12px; color: var(--el-text-color-secondary); overflow-wrap: anywhere; }
summary, button { cursor: pointer; color: var(--el-color-primary); }
fieldset { border: none; padding: 0; margin: 4px 0; min-width: 0; display: grid; gap: 6px; color: var(--el-text-color-primary); }
input:not([type="checkbox"]) { display: block; width: 100%; padding: 5px; border: 1px solid var(--el-border-color); border-radius: 5px; background: var(--el-bg-color); }
button { padding: 3px 12px 3px 0; }
button:disabled { opacity: .5; }
[role="alert"] { color: var(--el-color-danger); }
</style>
