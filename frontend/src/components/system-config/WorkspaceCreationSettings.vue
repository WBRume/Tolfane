<script setup lang="ts">
import { computed, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus'
import BaseSelect from '@/components/BaseSelect.vue'
import ToggleSwitch from '@/components/ToggleSwitch.vue'
import { useSystemConfigStore, type WorkspaceCreatePolicy } from '@/stores/systemConfig'
import { formatApiError } from '@/utils/error'

const props = defineProps<{ setting: 'create-policy' | 'duplicate-name' }>()
const { t } = useI18n()
const settings = useSystemConfigStore()
const saving = shallowRef(false)
const policy = shallowRef<WorkspaceCreatePolicy>('admin_only')
const allowDuplicates = shallowRef(false)
const options = computed(() => (['admin_only', 'authorized_users'] as const)
  .map(value => ({ value, label: t(`system_config.${value}`) })))

watch(() => [props.setting, settings.workspaceCreatePolicy, settings.workspaceAllowDuplicateName], () => {
  policy.value = settings.workspaceCreatePolicy
  allowDuplicates.value = settings.workspaceAllowDuplicateName
}, { immediate: true })

async function save() {
  if (saving.value) return
  saving.value = true
  try {
    if (props.setting === 'create-policy') await settings.updateWorkspaceCreatePolicy(policy.value)
    else await settings.updateWorkspaceAllowDuplicateName(allowDuplicates.value)
    ElMessage.success(t('system_config.saved'))
  } catch (error) {
    ElMessage.error(formatApiError(error, t('management.common.operation_failed'), t))
  } finally {
    saving.value = false
  }
}
</script>

<template>
  <section class="creation-settings">
    <template v-if="setting === 'create-policy'">
      <BaseSelect v-model="policy" :options="options" :aria-label="$t('system_config.workspace_create_policy')"
        :disabled="saving || !settings.loaded" />
      <RouterLink v-if="policy === 'authorized_users'" class="user-management-link" to="/ops/users">
        {{ $t('system_config.authorize_users') }} →
      </RouterLink>
    </template>
    <div v-else class="duplicate-setting">
      <label for="workspace-allow-duplicate-name">{{ $t('system_config.workspace_allow_duplicate_name') }}</label>
      <ToggleSwitch id="workspace-allow-duplicate-name" v-model="allowDuplicates" :disabled="saving || !settings.loaded" />
    </div>
    <div class="setting-actions">
      <button type="button" class="btn-primary" :disabled="saving || !settings.loaded" @click="save">
        {{ $t(saving ? 'system_config.saving' : 'system_config.save') }}
      </button>
    </div>
  </section>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped>
.creation-settings { display: grid; gap: 1rem; padding: 1.3rem; border-radius: 12px; background: #fff; }
.creation-settings :deep(.base-select) { max-width: 22rem; }
.duplicate-setting { display: flex; align-items: center; justify-content: space-between; gap: 1rem; }
.setting-actions { display: flex; justify-content: flex-end; }
.user-management-link { color: #1d4ed8; width: fit-content; text-decoration: underline; font-size: 0.875rem; }
</style>
