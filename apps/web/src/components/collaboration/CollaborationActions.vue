<script setup lang="ts">
import { computed, proxyRefs, shallowRef, watch } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElTooltip } from 'element-plus'
import { RefreshCw, RotateCcw } from '@/components/icons'
import ToggleSwitch from '@/components/ToggleSwitch.vue'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import type { LocalCollaboration } from '@/composables/collaboration/useLocalCollaboration'
import { useCollaborationPresentation } from '@/composables/collaboration/useCollaborationPresentation'

const props = defineProps<{ controller: LocalCollaboration }>()
const { t } = useI18n()
const c = computed(() => proxyRefs(props.controller))
const ui = useCollaborationPresentation(() => props.controller)
const available = computed(() => c.value.available && Boolean(c.value.state) && c.value.state?.repository_configured !== false)
const disabled = computed(() => c.value.busy || c.value.leaving || c.value.loading)
const connectedParticipating = computed(() => c.value.participating && c.value.driver && c.value.state?.driver_connected !== false)
const mappingMissing = computed(() => c.value.state?.repositories.some(repo => !c.value.mappings[repo.task_repository_id]?.local_path?.trim()))
const deviceUnavailable = computed(() => c.value.enabled && !c.value.canReconnect)
const switchDisabled = computed(() => disabled.value || !connectedParticipating.value && (mappingMissing.value || deviceUnavailable.value))
const canHandoff = computed(() => connectedParticipating.value && c.value.driver && c.value.phase === 'READY'
  && Boolean(c.value.local?.local_changes?.length))
const canRecover = computed(() => connectedParticipating.value && available.value && ui.value?.action === 'recover'
  && (c.value.phase === 'RECOVERY_REQUIRED' || c.value.state?.joint?.allow !== false))
const connectForReview = computed(() => !connectedParticipating.value && c.value.state?.joint?.status === 'review')
const switchHint = computed(() => {
  if (connectedParticipating.value || c.value.loading) return ''
  if (mappingMissing.value) return t('collaboration.mappingRequired')
  return deviceUnavailable.value ? t('collaboration.ui.activeDeviceHint') : ''
})
const confirmingDisconnect = shallowRef(false)
watch(() => props.controller, () => { confirmingDisconnect.value = false })
async function toggleCollaboration(value: boolean) {
  if (switchDisabled.value) return
  if (!value) confirmingDisconnect.value = true
  else {
    const controller = c.value
    await controller.enable()
    if (controller === c.value && connectedParticipating.value && controller.state?.joint?.status === 'review' && !controller.error) {
      controller.view.page = 'review'
    }
  }
}
async function disconnect() {
  if (await c.value.leave()) confirmingDisconnect.value = false
}
async function receiveOnce() {
  if (mappingMissing.value) {
    c.value.view.page = 'settings'; return
  }
  await c.value.receiveOnce()
}
async function recover() {
  if (mappingMissing.value) {
    c.value.view.page = 'settings'; return
  }
  await c.value.recover()
}
</script>

<template>
  <div class="collaboration-actions">
    <button v-if="!c.participating && available && c.state?.joint?.allow !== false" class="session-button" type="button" :disabled="disabled" @click="receiveOnce">{{ t('collaboration.session.receive') }}</button>
    <ElTooltip v-if="available" :content="switchHint" :disabled="!switchHint" :trigger="['hover', 'focus']" placement="top" :show-after="80">
      <div class="collaboration-switch" :tabindex="switchHint ? 0 : undefined">
        <span>{{ t(connectForReview ? 'collaboration.connectForReview' : 'collaboration.connectionLabel') }}</span>
        <ToggleSwitch :model-value="connectedParticipating" :disabled="switchDisabled" :aria-label="t('collaboration.connectionLabel')" @update:model-value="toggleCollaboration" />
      </div>
    </ElTooltip>
    <button v-if="available && canHandoff" class="session-button" type="button" :disabled="disabled || c.blocked" @click="c.handoffLocalChanges()">{{ t('collaboration.ui.syncOnly') }}</button>
    <div v-if="connectedParticipating && c.driver && available" class="auto-receive" :title="t('collaboration.ui.autoReceiveHint')">
      <span>{{ t('collaboration.ui.autoReceive') }}</span>
      <ToggleSwitch :model-value="c.progressive" :disabled="c.busy || c.leaving" :aria-label="t('collaboration.ui.autoReceive')" @update:model-value="c.setProgressive" />
    </div>
    <!-- 最右侧单槽位互斥：正常态为常规刷新，异常需恢复态原地切换为异常恢复业务态图标 -->
    <ElTooltip v-if="canRecover && ui" :content="ui.actionLabel" placement="bottom" :show-after="120">
      <button
        class="icon-btn recovery-icon-btn"
        type="button"
        :disabled="disabled"
        :aria-label="ui.actionLabel"
        @click="recover"
      >
        <RotateCcw :size="15" />
      </button>
    </ElTooltip>
    <button v-else-if="c.available && c.state?.repository_configured !== false" class="icon-btn" type="button" :disabled="c.busy || c.leaving" :title="t('collaboration.refresh')" :aria-label="t('collaboration.refresh')" @click="c.refresh()">
      <RefreshCw class="w-4 h-4" />
    </button>
    <ConfirmActionModal :show="confirmingDisconnect" tone="primary" :title="t('collaboration.session.disconnect')" :message="t('collaboration.session.leaveHint')" :cancel-text="t('common.cancel')" :confirm-text="t('collaboration.session.disconnect')" :loading="c.busy || c.leaving" @cancel="confirmingDisconnect = false" @confirm="disconnect" />
  </div>
</template>

<style scoped>
.collaboration-actions { display: flex; align-items: center; flex-wrap: wrap; gap: 12px; }
.collaboration-switch { display: flex; align-items: center; gap: 8px; font-size: 12px; color: #475569; white-space: nowrap; }
.collaboration-switch[tabindex] { cursor: help; }
.session-button { flex: none; padding: 5px 14px; border: 1px solid #dbe5ef; border-radius: 9999px; color: #0284c7; background: #fff; font-size: 12px; line-height: 18px; cursor: pointer; white-space: nowrap; transition: background .15s, border-color .15s; }
.session-button:hover:not(:disabled) { background: #f0f9ff; border-color: #7dd3fc; }
.session-button:disabled { opacity: .5; cursor: default; }
.session-button:focus-visible { outline: 2px solid #0284c7; outline-offset: 2px; }
.auto-receive { display: flex; align-items: center; gap: 8px; font-size: 12px; color: var(--text-secondary, #64748b); }
.auto-receive > span { max-width: 160px; }
.icon-btn { width: 30px; height: 30px; border-radius: 9999px; display: grid; place-items: center; color: #64748b; background: transparent; border: 0; cursor: pointer; transition: background .15s, color .15s, border-color .15s, box-shadow .15s; }
.icon-btn:hover:not(:disabled) { background: #f1f5f9; color: #0f172a; }
.icon-btn:disabled { opacity: .5; cursor: default; }
.icon-btn:focus-visible { outline: 2px solid #0ea5e9; outline-offset: 2px; }
.recovery-icon-btn {
  border-radius: 9px;
  color: #dc2626;
  background: #ffffff;
  border: 1px solid #fecaca;
  box-shadow: 0 1px 2px rgba(220, 38, 38, 0.08), 0 0 0 3px rgba(254, 202, 202, 0.22);
}
.recovery-icon-btn:hover:not(:disabled) {
  background: #fef2f2;
  border-color: #f87171;
  color: #b91c1c;
  box-shadow: 0 2px 6px rgba(220, 38, 38, 0.14), 0 0 0 3px rgba(254, 202, 202, 0.32);
}
@media (max-width: 640px) {
  .collaboration-actions { gap: 6px; }
  .auto-receive { gap: 6px; font-size: 11px; }
  .auto-receive > span { max-width: 66px; line-height: 1.4; }
}
</style>
