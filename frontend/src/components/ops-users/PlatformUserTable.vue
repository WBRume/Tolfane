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
              <UserAvatar :display-name="user.display_name" :avatar-svg="user.avatar_svg"
                :avatar-url="user.avatar_url" :user-id="user.id" size="sm" />
              <div class="user-label">
                <strong>{{ user.display_name }}</strong>
                <span>{{ user.email }}</span>
              </div>
            </div>
          </td>
          <td>{{ [$t('ops_users.email'), ...user.bound_providers].join(' · ') }}</td>
          <td>{{ user.owned_workspace_count }}</td>
          <td>{{ registeredDate(user.created_at) }}</td>
          <td>
            <ToggleSwitch
              :model-value="user.is_admin" :disabled="disabled || actorId === user.id"
              :aria-label="$t('ops_users.admin_for', { name: user.display_name })"
              @update:model-value="emit('admin', user, $event)"
            />
          </td>
          <td>
            <div class="user-permission">
              <ToggleSwitch
                :model-value="user.is_admin || user.can_create_workspace" :disabled="disabled || user.is_admin"
                :aria-label="$t('ops_users.creator_for', { name: user.display_name })"
                @update:model-value="emit('creator', user, $event)"
              />
              <span v-if="user.is_admin">{{ $t('ops_users.admin_inherits') }}</span>
            </div>
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>

<style scoped>
.user-table-wrap { overflow-x: auto; }
.user-table { width: 100%; border-collapse: collapse; text-align: start; font-size: 0.875rem; }
.user-table th, .user-table td { padding: 0.75rem 0.8rem; white-space: nowrap; text-align: start; }
.user-table th { color: #475569; background: #f3f6fa; font-weight: 600; }
.user-table td { color: #334155; border-bottom: 1px solid #ebf0f5; }
.user-identity, .user-permission { display: flex; align-items: center; gap: 0.65rem; }
.user-label { display: grid; gap: 0.18rem; }
.user-label span, .user-permission span { color: #64748b; font-size: 0.76rem; }
</style>
