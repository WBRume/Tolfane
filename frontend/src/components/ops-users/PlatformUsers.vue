<script setup lang="ts">
import { computed, onMounted, shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus'
import BaseSelect from '@/components/BaseSelect.vue'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import { useAuthStore } from '@/stores/auth'
import { formatApiError } from '@/utils/error'
import PlatformUserTable from './PlatformUserTable.vue'
import { usePlatformUsers, type PlatformUser, type UserFilter, type UserPermissions } from './usePlatformUsers'

const { t } = useI18n()
const auth = useAuthStore()
const { keyword, filter, page, pageSize, accounts, loading, failure, savingUser, load, update } = usePlatformUsers()
const pendingAdmin = shallowRef<{ user: PlatformUser; enabled: boolean } | null>(null)
const roleOptions = computed(() => (['all', 'admin', 'workspace_creator', 'member'] as UserFilter[])
  .map(value => ({ value, label: t(`ops_users.filters.${value}`) })))
const pageCount = computed(() => Math.max(1, Math.ceil((accounts.value?.total ?? 0) / pageSize)))
const metrics = computed(() => [
  { title: t('ops_users.total_users'), value: accounts.value?.summary.total_users },
  { title: t('ops_users.admin'), value: accounts.value?.summary.admin_count },
  { title: t('ops_users.authorized_creators'), value: accounts.value?.summary.workspace_creator_count },
])

async function save(user: PlatformUser, changes: UserPermissions) {
  try {
    await update(user, changes)
    ElMessage.success(t('ops_users.saved'))
  } catch (error) {
    ElMessage.error(formatApiError(error, t('management.common.operation_failed'), t))
  }
}

function requestAdmin(user: PlatformUser, enabled: boolean) {
  if (user.id !== auth.user?.id && !savingUser.value) pendingAdmin.value = { user, enabled }
}

async function confirmAdmin() {
  const request = pendingAdmin.value
  if (!request || savingUser.value) return
  await save(request.user, { is_admin: request.enabled })
  pendingAdmin.value = null
}

onMounted(() => { void load() })
</script>

<template>
  <section class="platform-users">
    <h2>{{ $t('ops_users.title') }}</h2>
    <dl class="user-metrics">
      <div v-for="metric in metrics" :key="metric.title">
        <dt>{{ metric.title }}</dt><dd>{{ metric.value ?? '–' }}</dd>
      </div>
    </dl>
    <div class="users-panel">
      <div class="user-filters">
        <input v-model="keyword" type="search" class="mgmt-input"
          :aria-label="$t('ops_users.search')" :placeholder="$t('ops_users.search')" />
        <BaseSelect v-model="filter" :options="roleOptions" :aria-label="$t('ops_users.role_filter')" />
      </div>
      <div v-if="failure" class="users-status" role="alert">
        {{ formatApiError(failure, t('management.common.operation_failed'), t) }}
        <button class="btn-secondary" type="button" @click="load">{{ $t('ops_users.retry') }}</button>
      </div>
      <div v-else-if="!accounts && loading" class="users-status" role="status">{{ $t('ops_users.loading') }}</div>
      <p v-else-if="!accounts?.items.length" class="users-status">{{ $t('ops_users.empty') }}</p>
      <PlatformUserTable v-else :users="accounts.items" :actor-id="auth.user?.id"
        :disabled="loading || Boolean(savingUser)" @admin="requestAdmin"
        @creator="(user, enabled) => save(user, { can_create_workspace: enabled })" />
      <footer v-if="accounts" class="user-pages">
        <button type="button" class="btn-secondary" :disabled="loading || page <= 1" @click="page--">
          {{ $t('ops_users.previous') }}
        </button>
        <span>{{ $t('ops_users.page', { page, pages: pageCount, total: accounts.total }) }}</span>
        <button type="button" class="btn-secondary" :disabled="loading || page >= pageCount" @click="page++">
          {{ $t('ops_users.next') }}
        </button>
      </footer>
    </div>
    <ConfirmActionModal
      :show="Boolean(pendingAdmin)" :title="$t('ops_users.confirm_admin_title')"
      :message="$t(pendingAdmin?.enabled ? 'ops_users.confirm_grant' : 'ops_users.confirm_revoke', { name: pendingAdmin?.user.display_name })"
      :cancel-text="$t('common.cancel')" :confirm-text="$t('common.confirm')"
      tone="warning" :loading="Boolean(savingUser)"
      @cancel="pendingAdmin = null" @confirm="confirmAdmin"
    />
  </section>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped>
.platform-users { display: grid; gap: 1.15rem; }
.platform-users h2 { margin: 0; font-size: 1.35rem; color: #0f172a; font-weight: 700; }
.user-metrics { display: grid; grid-template-columns: repeat(3, 1fr); gap: 0.8rem; margin: 0; }
.user-metrics div, .users-panel { border: 1px solid #e5edf5; border-radius: 12px; background: #fff; }
.user-metrics div { padding: 0.85rem 1rem; }
.user-metrics dt { color: #475569; font-size: 0.8rem; }
.user-metrics dd { margin: 0.2rem 0 0; font-size: 1.5rem; font-weight: 700; color: #0f172a; }
.user-filters { display: grid; grid-template-columns: minmax(9rem, 21rem) 11rem; gap: 0.75rem; padding: 0.9rem; }
.user-pages, .users-status { display: flex; flex-wrap: wrap; align-items: center; gap: 0.85rem; padding: 0.85rem; color: #475569; }
.user-pages { justify-content: flex-end; font-size: 0.8rem; }
@media (max-width: 550px) {
  .user-filters { grid-template-columns: 1fr; }
  .user-metrics { gap: 0.4rem; }
  .user-metrics div { padding-inline: 0.55rem; }
}
</style>
