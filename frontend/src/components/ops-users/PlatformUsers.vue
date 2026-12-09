<script setup lang="ts">
import { computed, onMounted, shallowRef } from 'vue'
import { useI18n } from 'vue-i18n'
import { ElMessage } from 'element-plus'
import BaseSelect from '@/components/BaseSelect.vue'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import { FolderPlus, RefreshCw, Search, ShieldCheck, Users, X } from '@/components/icons'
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
  { key: 'total', icon: Users, title: t('ops_users.total_users'), value: accounts.value?.summary.total_users },
  { key: 'admin', icon: ShieldCheck, title: t('ops_users.admin'), value: accounts.value?.summary.admin_count },
  { key: 'creator', icon: FolderPlus, title: t('ops_users.authorized_creators'), value: accounts.value?.summary.workspace_creator_count },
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
    <header class="users-heading mgmt-page-header">
      <h2>{{ $t('ops_users.title') }}</h2>
      <button type="button" class="users-refresh-btn" :disabled="loading" @click="load">
        <RefreshCw class="w-4 h-4" :class="{ spin: loading }" />
        <span>{{ $t('common.refresh') }}</span>
      </button>
    </header>

    <dl class="user-metrics">
      <div v-for="metric in metrics" :key="metric.key" class="user-kpi-card" :data-tone="metric.key">
        <div class="user-kpi-head">
          <span class="user-kpi-icon" :data-tone="metric.key">
            <component :is="metric.icon" class="w-4 h-4" />
          </span>
          <dt class="user-kpi-label">{{ metric.title }}</dt>
        </div>
        <dd class="user-kpi-value">{{ metric.value ?? '–' }}</dd>
      </div>
    </dl>

    <div class="users-panel">
      <div class="user-filters">
        <div class="user-search-field">
          <Search class="user-search-icon" aria-hidden="true" />
          <input
            v-model="keyword"
            type="search"
            class="user-search-input"
            :aria-label="$t('ops_users.search')"
            :placeholder="$t('ops_users.search')"
          />
          <button
            v-if="keyword"
            type="button"
            class="user-search-clear"
            :aria-label="$t('common.cancel')"
            @click="keyword = ''"
          >
            <X class="w-3.5 h-3.5" />
          </button>
        </div>
        <div class="user-role-select">
          <BaseSelect v-model="filter" :options="roleOptions" :aria-label="$t('ops_users.role_filter')" />
        </div>
      </div>

      <div v-if="failure" class="users-error" role="alert">
        <span>{{ formatApiError(failure, t('management.common.operation_failed'), t) }}</span>
        <button class="users-pager-btn" type="button" @click="load">{{ $t('ops_users.retry') }}</button>
      </div>
      <div v-else-if="!accounts && loading" class="users-loading" role="status">{{ $t('ops_users.loading') }}</div>
      <p v-else-if="!accounts?.items.length" class="users-empty">{{ $t('ops_users.empty') }}</p>
      <PlatformUserTable
        v-else
        :users="accounts.items"
        :actor-id="auth.user?.id"
        :disabled="loading || Boolean(savingUser)"
        @admin="requestAdmin"
        @creator="(user, enabled) => save(user, { can_create_workspace: enabled })"
      />

      <footer v-if="accounts" class="user-pages">
        <button type="button" class="users-pager-btn" :disabled="loading || page <= 1" @click="page--">
          {{ $t('ops_users.previous') }}
        </button>
        <span class="user-page-pill">{{ $t('ops_users.page', { page, pages: pageCount, total: accounts.total }) }}</span>
        <button type="button" class="users-pager-btn" :disabled="loading || page >= pageCount" @click="page++">
          {{ $t('ops_users.next') }}
        </button>
      </footer>
    </div>

    <ConfirmActionModal
      :show="Boolean(pendingAdmin)"
      :title="$t('ops_users.confirm_admin_title')"
      :message="$t(pendingAdmin?.enabled ? 'ops_users.confirm_grant' : 'ops_users.confirm_revoke', { name: pendingAdmin?.user.display_name })"
      :cancel-text="$t('common.cancel')"
      :confirm-text="$t('common.confirm')"
      tone="warning"
      :loading="Boolean(savingUser)"
      @cancel="pendingAdmin = null"
      @confirm="confirmAdmin"
    />
  </section>
</template>

<style scoped src="@/styles/management/management-shared.css"></style>
<style scoped>
.platform-users {
  display: flex;
  flex-direction: column;
  gap: 1.25rem;
  min-width: 0;
  padding-bottom: 1.5rem;
}

.users-heading {
  align-items: center;
  margin-bottom: 0;
  flex-wrap: wrap;
}

.users-refresh-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  gap: 0.42rem;
  height: 36px;
  padding: 0 0.9rem;
  border-radius: 10px;
  background: var(--color-surface-white, #ffffff);
  color: var(--color-text-body, #334155);
  border: 1px solid #e2e8f0;
  font-size: 0.8125rem;
  font-weight: 600;
  box-shadow: var(--shadow-sm);
  transition: all var(--transition-fast, 150ms ease);
}

.users-refresh-btn:hover:not(:disabled) {
  background: var(--color-primary-50, #f0f9ff);
  border-color: #bae6fd;
  color: var(--color-primary-600, #0284c7);
  transform: translateY(-1px);
}

.users-refresh-btn:disabled {
  opacity: 0.55;
  cursor: not-allowed;
  transform: none;
  box-shadow: none;
}

.user-metrics {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 1rem;
  margin: 0;
}

.user-kpi-card {
  display: flex;
  flex-direction: column;
  gap: 0.55rem;
  padding: 1rem 1.2rem;
  border-radius: var(--radius-xl, 16px);
  background: var(--color-surface-white, #ffffff);
  border: 1px solid #e2e8f0;
  box-shadow: var(--shadow-sm);
  transition:
    transform var(--transition-fast, 150ms ease),
    border-color var(--transition-fast, 150ms ease),
    box-shadow var(--transition-fast, 150ms ease);
}

.user-kpi-card:hover {
  transform: translateY(-1px);
  border-color: #bae6fd;
  box-shadow: 0 8px 20px -12px rgba(14, 165, 233, 0.22), 0 2px 6px -2px rgba(15, 23, 42, 0.04);
}

.user-kpi-head {
  display: flex;
  align-items: center;
  gap: 0.6rem;
}

.user-kpi-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 32px;
  height: 32px;
  border-radius: 9px;
  background: var(--color-primary-50, #f0f9ff);
  border: 1px solid var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-600, #0284c7);
  flex-shrink: 0;
}

.user-kpi-icon[data-tone='total'] {
  background: #eff6ff;
  border-color: #dbeafe;
  color: #1d4ed8;
}

.user-kpi-icon[data-tone='creator'] {
  background: #ecfdf5;
  border-color: #d1fae5;
  color: #059669;
}

.user-kpi-label {
  color: var(--color-text-muted, #64748b);
  font-size: 0.8125rem;
  font-weight: 500;
}

.user-kpi-value {
  margin: 0;
  font-size: 1.6rem;
  line-height: 1.9rem;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  color: var(--color-primary-900, #0c4a6e);
}

.user-kpi-card[data-tone='admin'] .user-kpi-value {
  color: var(--color-primary-600, #0284c7);
}

.user-kpi-card[data-tone='creator'] .user-kpi-value {
  color: #059669;
}

.users-panel {
  border: 1px solid #e2e8f0;
  border-radius: var(--radius-xl, 16px);
  background: var(--color-surface-white, #ffffff);
  box-shadow: var(--shadow-sm);
  overflow: hidden;
}

.user-filters {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.75rem;
  padding: 1rem 1.25rem;
  border-bottom: 1px solid #f1f5f9;
}

.user-search-field {
  display: flex;
  align-items: center;
  gap: 0.5rem;
  height: 38px;
  flex: 1 1 15rem;
  max-width: 24rem;
  padding: 0 0.5rem 0 0.75rem;
  border: 1px solid #e2e8f0;
  border-radius: 10px;
  background: var(--color-surface-white, #ffffff);
  transition: border-color var(--transition-fast, 150ms ease), box-shadow var(--transition-fast, 150ms ease);
}

.user-search-field:focus-within {
  border-color: var(--color-primary-600, #0284c7);
  box-shadow: 0 0 0 3px rgba(14, 165, 233, 0.12);
}

.user-search-icon {
  width: 15px;
  height: 15px;
  color: #94a3b8;
  flex-shrink: 0;
}

.user-search-input {
  flex: 1;
  min-width: 0;
  height: 100%;
  padding: 0;
  border: 0;
  outline: none;
  background: transparent;
  color: var(--color-text-title, #0f172a);
  font-size: 0.84rem;
}

.user-search-input::placeholder {
  color: #94a3b8;
}

.user-search-input::-webkit-search-cancel-button {
  display: none;
}

.user-search-clear {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  padding: 0;
  border: 0;
  border-radius: 6px;
  background: transparent;
  color: #94a3b8;
  transition: background-color var(--transition-fast, 150ms ease), color var(--transition-fast, 150ms ease);
}

.user-search-clear:hover {
  background: #f1f5f9;
  color: #475569;
}

.user-role-select {
  width: 11.5rem;
  flex-shrink: 0;
}

.users-error {
  display: flex;
  align-items: center;
  justify-content: space-between;
  flex-wrap: wrap;
  gap: 0.75rem;
  margin: 1rem 1.25rem;
  padding: 0.75rem 1rem;
  border-radius: var(--radius-lg, 12px);
  background: #fef2f2;
  border: 1px solid #fecaca;
  color: #b91c1c;
  font-size: 0.84rem;
}

.users-loading {
  padding: 2rem 1.25rem;
  text-align: center;
  color: var(--color-text-muted, #64748b);
  font-size: 0.85rem;
}

.users-empty {
  margin: 1rem 1.25rem;
  padding: 2rem 1rem;
  border-radius: var(--radius-lg, 12px);
  border: 1px dashed #cbd5e1;
  background: #f8fafc;
  color: var(--color-text-muted, #64748b);
  font-size: 0.85rem;
  text-align: center;
}

.user-pages {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: flex-end;
  gap: 0.75rem;
  padding: 0.9rem 1.25rem;
  border-top: 1px solid #f1f5f9;
}

.user-page-pill {
  padding: 0.34rem 0.9rem;
  border-radius: var(--radius-full, 9999px);
  background: rgba(241, 245, 249, 0.85);
  border: 1px solid #e2e8f0;
  color: var(--color-text-muted, #64748b);
  font-size: 0.78rem;
  font-weight: 500;
  font-variant-numeric: tabular-nums;
}

.users-pager-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  height: 32px;
  padding: 0 0.8rem;
  border-radius: 8px;
  background: var(--color-surface-white, #ffffff);
  color: var(--color-text-body, #334155);
  border: 1px solid #e2e8f0;
  font-size: 0.8rem;
  font-weight: 600;
  box-shadow: var(--shadow-sm);
  transition: all var(--transition-fast, 150ms ease);
}

.users-pager-btn:hover:not(:disabled) {
  background: var(--color-primary-50, #f0f9ff);
  border-color: #bae6fd;
  color: var(--color-primary-600, #0284c7);
}

.users-pager-btn:disabled {
  opacity: 0.5;
  cursor: not-allowed;
  box-shadow: none;
}

@media (max-width: 720px) {
  .user-metrics {
    grid-template-columns: 1fr;
  }

  .user-search-field {
    max-width: none;
  }

  .user-role-select {
    width: 100%;
  }
}
</style>
