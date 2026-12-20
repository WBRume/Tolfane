<script setup lang="ts">
import { computed, onUnmounted, ref, type Component } from 'vue'
import { useI18n } from 'vue-i18n'
import {
  AlertCircle,
  Bell,
  CheckCheck,
  CheckCircle2,
  Inbox,
  MessageSquareText,
  Scale,
  Send,
  X,
} from '@/components/icons'
import type { AppNotificationItem } from '@/stores/notification'

const props = defineProps<{
  items: AppNotificationItem[]
  loading: boolean
  failed: boolean
}>()

const emit = defineEmits<{
  (e: 'consume', item: AppNotificationItem): void
  (e: 'remove', id: string): void
  (e: 'mark-all-read'): void
  (e: 'clear-all'): void
  (e: 'retry'): void
}>()

const { t } = useI18n()

type NoticeTone = 'review-pending' | 'review-done' | 'collab' | 'default'

const unreadCount = computed(() => props.items.filter((item) => !item.read_at).length)
const hasUnread = computed(() => unreadCount.value > 0)
const now = ref(Date.now())
const timer = window.setInterval(() => { now.value = Date.now() }, 60_000)
onUnmounted(() => window.clearInterval(timer))

const resolveVisual = (item: AppNotificationItem): { icon: Component; tone: NoticeTone } => {
  if (item.type === 'joint_expert_review') {
    const confirmed = item.title.startsWith('专家已确认')
    return confirmed
      ? { icon: CheckCircle2, tone: 'review-done' }
      : { icon: Scale, tone: 'review-pending' }
  }
  if (item.type === 'pre_input_submitted') {
    return { icon: Send, tone: 'collab' }
  }
  if (item.type === 'pre_input_mention' || item.type === 'task_message') {
    return { icon: MessageSquareText, tone: 'collab' }
  }
  return { icon: Bell, tone: 'default' }
}

const formatTime = (iso: string | null): string => {
  if (!iso) return ''
  // Notification timestamps without an offset are stored in UTC.
  const date = new Date(/(?:Z|[+-]\d{2}:?\d{2})$/i.test(iso) ? iso : `${iso}Z`)
  if (!Number.isFinite(date.getTime())) return ''
  const diffMin = Math.floor((now.value - date.getTime()) / 60000)
  if (diffMin < 1) return t('notification.just_now')
  if (diffMin < 60) return t('notification.minutes_ago', { n: diffMin })
  const diffHour = Math.floor(diffMin / 60)
  if (diffHour < 24) return t('notification.hours_ago', { n: diffHour })
  return date.toLocaleDateString()
}

const decoratedItems = computed(() => props.items.map((item) => ({
  item,
  unread: !item.read_at,
  visual: resolveVisual(item),
  timeText: formatTime(item.created_at),
})))
</script>

<template>
  <div class="notification-popover">
    <div class="popover-header">
      <div class="popover-title-group">
        <span class="popover-title">{{ $t('notification.title') }}</span>
        <span v-if="hasUnread" class="popover-unread-badge">{{ unreadCount > 99 ? '99+' : unreadCount }}</span>
      </div>
      <span class="header-actions">
        <button
          v-if="hasUnread"
          type="button"
          class="header-btn"
          @click="emit('mark-all-read')"
        >
          <CheckCheck class="w-3.5 h-3.5" />
          <span>{{ $t('notification.mark_all_read') }}</span>
        </button>
        <button
          v-if="items.length > 0"
          type="button"
          class="header-btn is-danger"
          @click="emit('clear-all')"
        >
          <span>{{ $t('notification.clear_all') }}</span>
        </button>
      </span>
    </div>

    <div class="popover-body">
      <div v-if="failed" class="empty-hint load-failure">
        <span class="state-icon is-error"><AlertCircle class="w-4 h-4" /></span>
        <span role="alert">{{ $t('notification.load_failed') }}</span>
        <button type="button" class="header-btn" @click="emit('retry')">{{ $t('notification.retry') }}</button>
      </div>
      <div v-if="loading && items.length === 0" class="empty-hint">
        {{ $t('common.loading') }}
      </div>
      <div v-else-if="items.length === 0 && !failed" class="empty-hint is-empty">
        <span class="state-icon"><Inbox class="w-4 h-4" /></span>
        <span>{{ $t('notification.empty') }}</span>
      </div>
      <template v-else>
        <div
          v-for="{ item, unread, visual, timeText } in decoratedItems"
          :key="item.id"
          class="notification-item"
          :class="{ 'is-unread': unread }"
        >
          <button type="button" class="item-open" @click="emit('consume', item)">
            <span class="item-icon" :class="`tone-${visual.tone}`" aria-hidden="true">
              <component :is="visual.icon" class="w-3.5 h-3.5" />
            </span>
            <span class="item-main">
              <span class="item-title">{{ item.title }}</span>
              <span v-if="item.body" class="item-body">{{ item.body }}</span>
              <span class="item-time">{{ timeText }}</span>
            </span>
          </button>
          <span v-if="unread" class="item-dot is-unread" aria-hidden="true"></span>
          <button
            type="button"
            class="item-remove"
            :title="$t('notification.delete')"
            @click="emit('remove', item.id)"
          >
            <X class="w-3.5 h-3.5" />
          </button>
        </div>
      </template>
    </div>
  </div>
</template>

<style scoped>
.notification-popover {
  display: flex;
  flex-direction: column;
  max-height: inherit;
  border-radius: 14px;
  background: var(--color-surface-white);
  border: 1px solid #E2E8F0;
  box-shadow: 0 14px 34px -6px rgba(15, 23, 42, 0.12), 0 4px 12px -2px rgba(15, 23, 42, 0.05);
  overflow: hidden;
}

.popover-header {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  padding: 12px 14px;
  background: var(--color-surface-white);
  border-bottom: 1px solid #EEF2F6;
  flex: 0 0 auto;
}

.popover-title-group {
  display: inline-flex;
  align-items: center;
  gap: 7px;
}

.popover-title {
  font-weight: 600;
  color: var(--color-text-title);
  font-size: 0.875rem;
  letter-spacing: -0.01em;
}

.popover-unread-badge {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 19px;
  height: 19px;
  padding: 0 6px;
  border-radius: var(--radius-full);
  background: var(--color-primary-100);
  color: var(--color-primary-700);
  font-size: 0.6875rem;
  font-weight: 600;
  line-height: 1;
}

.header-actions {
  display: inline-flex;
  align-items: center;
  gap: 2px;
}

.header-btn {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  border: none;
  background: transparent;
  color: var(--color-primary-600);
  font-size: 0.75rem;
  font-weight: 500;
  cursor: pointer;
  padding: 4px 8px;
  border-radius: 6px;
  transition: background-color var(--transition-fast), color var(--transition-fast);
  white-space: nowrap;
}

.header-btn:hover {
  background: var(--color-primary-50);
}

.header-btn.is-danger {
  color: var(--color-text-muted);
}

.header-btn.is-danger:hover {
  background: #FEF2F2;
  color: #DC2626;
}

.popover-body {
  flex: 1 1 auto;
  min-height: 0;
  max-height: 416px;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 8px;
  padding: 10px;
  background: var(--color-bg-base);
}

.empty-hint {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 8px;
  padding: 32px 16px;
  text-align: center;
  color: #94A3B8;
  font-size: 0.8125rem;
}

.state-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 34px;
  height: 34px;
  border-radius: 10px;
  background: var(--color-surface-white);
  border: 1px solid #E2E8F0;
  color: #94A3B8;
}

.state-icon.is-error {
  background: #FEF2F2;
  border-color: #FECACA;
  color: #DC2626;
}

.load-failure {
  flex-direction: row;
  flex-wrap: wrap;
  padding: 14px 12px;
  border-radius: 10px;
  background: var(--color-surface-white);
  border: 1px solid #FECACA;
  color: var(--color-text-body);
}

.notification-item {
  position: relative;
  display: flex;
  align-items: stretch;
  width: 100%;
  border-radius: 10px;
  border: 1px solid #E8EEF5;
  background: rgba(255, 255, 255, 0.68);
  transition: background-color var(--transition-fast), border-color var(--transition-fast), box-shadow var(--transition-fast);
}

.notification-item:hover {
  background: var(--color-surface-white);
  border-color: #CBD5E1;
}

.notification-item.is-unread {
  background: var(--color-surface-white);
  border-color: #DCE7F5;
  box-shadow: 0 1px 2px rgba(15, 23, 42, 0.04);
}

.notification-item.is-unread:hover {
  background: #FAFDFF;
  border-color: #BAE6FD;
  box-shadow: 0 3px 10px rgba(14, 165, 233, 0.09);
}

.item-open {
  display: flex;
  align-items: flex-start;
  flex: 1;
  gap: 10px;
  min-width: 0;
  padding: 11px 32px 11px 11px;
  border: 0;
  background: transparent;
  font: inherit;
  text-align: left;
  cursor: pointer;
}

.item-icon {
  flex: 0 0 28px;
  width: 28px;
  height: 28px;
  margin-top: 1px;
  border-radius: 8px;
  border: 1px solid transparent;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  transition: opacity var(--transition-fast);
}

.notification-item:not(.is-unread) .item-icon {
  opacity: 0.68;
}

.item-icon.tone-review-pending {
  background: #FEF7EC;
  border-color: #FDECC8;
  color: #C27803;
}

.item-icon.tone-review-done {
  background: #EDFDF5;
  border-color: #D1FAE5;
  color: #059669;
}

.item-icon.tone-collab {
  background: var(--color-primary-50);
  border-color: #E0F2FE;
  color: var(--color-primary-600);
}

.item-icon.tone-default {
  background: #F1F5F9;
  border-color: #E2E8F0;
  color: var(--color-text-muted);
}

.item-main {
  display: flex;
  flex-direction: column;
  gap: 4px;
  min-width: 0;
  flex: 1 1 auto;
}

.item-title {
  font-size: 0.8125rem;
  font-weight: 500;
  color: #475569;
  line-height: 1.45;
  overflow-wrap: anywhere;
}

.notification-item.is-unread .item-title {
  font-weight: 600;
  color: var(--color-text-title);
}

.item-body {
  font-size: 0.75rem;
  color: var(--color-text-muted);
  line-height: 1.5;
  display: -webkit-box;
  -webkit-line-clamp: 2;
  -webkit-box-orient: vertical;
  overflow: hidden;
}

.item-time {
  margin-top: 2px;
  font-size: 0.6875rem;
  color: #94A3B8;
  font-variant-numeric: tabular-nums;
}

.item-time:empty {
  display: none;
}

.item-dot {
  position: absolute;
  top: 15px;
  right: 14px;
  width: 7px;
  height: 7px;
  border-radius: var(--radius-full);
  background: var(--color-primary-500);
  box-shadow: 0 0 0 3px rgba(14, 165, 233, 0.14);
  pointer-events: none;
  transition: opacity var(--transition-fast);
}

.notification-item:hover .item-dot,
.notification-item:focus-within .item-dot {
  opacity: 0;
}

.item-remove {
  position: absolute;
  top: 8px;
  right: 8px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: #94A3B8;
  cursor: pointer;
  opacity: 0;
  transition: opacity var(--transition-fast), background-color var(--transition-fast), color var(--transition-fast);
}

.notification-item:hover .item-remove,
.notification-item:focus-within .item-remove {
  opacity: 1;
}

.item-remove:hover {
  background: #FEE2E2;
  color: #DC2626;
}
</style>
