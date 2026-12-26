<script setup lang="ts">
import UserAvatar from '@/components/user/UserAvatar.vue'
import ToggleSwitch from '@/components/ToggleSwitch.vue'
import { useI18n } from 'vue-i18n'
import type { PlatformUser } from './usePlatformUsers'

defineProps<{
  users: PlatformUser[]
  actorId?: string
  disabled?: boolean
}>()

const emit = defineEmits<{
  admin: [user: PlatformUser, enabled: boolean]
  creator: [user: PlatformUser, enabled: boolean]
}>()
const { locale } = useI18n()

function registeredDate(value: string) {
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? value : date.toLocaleDateString(locale.value)
}
</script>

<template>
  <div class="user-table-wrap">
    <table class="user-table">
      <thead>
        <tr>
          <th scope="col">{{ $t('ops_users.user') }}</th>
          <th scope="col">{{ $t('ops_users.sign_in') }}</th>
          <th scope="col">{{ $t('ops_users.owned_workspaces') }}</th>
          <th scope="col">{{ $t('ops_users.registered') }}</th>
          <th scope="col">{{ $t('ops_users.admin') }}</th>
          <th scope="col">{{ $t('ops_users.create_permission') }}</th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="user in users" :key="user.id">
          <td>
            <div class="user-identity">
              <UserAvatar
                :display-name="user.display_name"
                :avatar-svg="user.avatar_svg"
                :avatar-url="user.avatar_url"
                :user-id="user.id"
                size="sm"
              />
              <div class="user-label">
                <strong class="user-name">{{ user.display_name }}</strong>
                <span class="user-email">{{ user.email }}</span>
              </div>
            </div>
          </td>
          <td>
            <div class="provider-list">
              <span class="provider-pill is-email">{{ $t('ops_users.email') }}</span>
              <span v-for="provider in user.bound_providers" :key="provider" class="provider-pill is-oauth">
                {{ provider }}
              </span>
            </div>
          </td>
          <td>
            <span class="workspace-count-pill">{{ user.owned_workspace_count }}</span>
          </td>
          <td class="user-date">{{ registeredDate(user.created_at) }}</td>
          <td>
            <ToggleSwitch
              :model-value="user.is_admin"
              :disabled="disabled || actorId === user.id"
              :aria-label="$t('ops_users.admin_for', { name: user.display_name })"
              @update:model-value="emit('admin', user, $event)"
            />
          </td>
          <td>
            <div class="user-permission">
              <ToggleSwitch
                :model-value="user.is_admin || user.can_create_workspace"
                :disabled="disabled || user.is_admin"
                :aria-label="$t('ops_users.creator_for', { name: user.display_name })"
                @update:model-value="emit('creator', user, $event)"
              />
              <span v-if="user.is_admin" class="inherit-pill">{{ $t('ops_users.admin_inherits') }}</span>
            </div>
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.user-table-wrap {
  overflow-x: auto;
}

.user-table {
  width: 100%;
  border-collapse: collapse;
  text-align: start;
  font-size: 0.84rem;
  color: var(--color-text-body, #334155);
}

.user-table th,
.user-table td {
  padding: 0.8rem 0.9rem;
  white-space: nowrap;
  text-align: start;
  vertical-align: middle;
}

.user-table tr > :first-child {
  padding-left: 1.25rem;
}

.user-table tr > :last-child {
  padding-right: 1.25rem;
}

.user-table th {
  background: #f8fafc;
  color: #475569;
  font-size: 0.75rem;
  font-weight: 600;
  letter-spacing: 0.03em;
  border-bottom: 1px solid #e2e8f0;
}

.user-table tbody tr {
  transition: background-color var(--transition-fast, 150ms ease);
}

.user-table tbody tr + tr td {
  border-top: 1px solid #f1f5f9;
}

.user-table tbody tr:hover {
  background: rgba(14, 165, 233, 0.035);
}

.user-identity,
.user-permission {
  display: flex;
  align-items: center;
  gap: 0.65rem;
}

.user-label {
  display: flex;
  flex-direction: column;
  gap: 0.14rem;
  min-width: 0;
}

.user-name {
  font-weight: 600;
  color: var(--color-text-title, #0f172a);
}

.user-email {
  color: var(--color-text-muted, #64748b);
  font-size: 0.76rem;
}

.provider-list {
  display: inline-flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 0.35rem;
}

.provider-pill {
  display: inline-flex;
  align-items: center;
  padding: 0.12rem 0.55rem;
  border-radius: var(--radius-full, 9999px);
  font-size: 0.72rem;
  font-weight: 600;
}

.provider-pill.is-email {
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  color: #475569;
}

.provider-pill.is-oauth {
  background: var(--color-primary-50, #f0f9ff);
  border: 1px solid var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-700, #0369a1);
  font-family: var(--font-mono);
}

.workspace-count-pill {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 1.75rem;
  padding: 0.12rem 0.5rem;
  border-radius: var(--radius-full, 9999px);
  background: #f8fafc;
  border: 1px solid #e2e8f0;
  color: var(--color-primary-900, #0c4a6e);
  font-size: 0.76rem;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
}

.user-date {
  color: var(--color-text-muted, #64748b);
  font-variant-numeric: tabular-nums;
}

.inherit-pill {
  display: inline-flex;
  align-items: center;
  padding: 0.12rem 0.55rem;
  border-radius: var(--radius-full, 9999px);
  background: var(--color-primary-50, #f0f9ff);
  border: 1px solid var(--color-primary-100, #e0f2fe);
  color: var(--color-primary-700, #0369a1);
  font-size: 0.72rem;
  font-weight: 600;
}
</style>
