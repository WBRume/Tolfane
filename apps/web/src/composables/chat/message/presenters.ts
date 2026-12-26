import { useI18n } from 'vue-i18n'
import i18n from '@/i18n'

/** 消息展示辅助：作者名 / 身份判断 / 时间格式化。 */

const pad2 = (value: number): string => String(value).padStart(2, '0')

export const formatMessageTime = (
  isoStr: string,
  options: { now?: Date; todayLabel?: string } = {},
): string => {
  if (!isoStr) return ''
  const date = new Date(isoStr)
  if (Number.isNaN(date.getTime())) return ''
  const now = options.now ?? new Date()
  const isToday =
    date.getFullYear() === now.getFullYear()
    && date.getMonth() === now.getMonth()
    && date.getDate() === now.getDate()
  const timePart = `${pad2(date.getHours())}:${pad2(date.getMinutes())}:${pad2(date.getSeconds())}`
  if (isToday) {
    const todayLabel = options.todayLabel ?? String(i18n.global.t('chat.today_label'))
    return `${todayLabel} ${timePart}`
  }
  return `${date.getFullYear()}/${pad2(date.getMonth() + 1)}/${pad2(date.getDate())} ${timePart}`
}

export const createMessagePresenters = (options: { isCurrentUser: (msg: any) => boolean }) => {
  const { t } = useI18n()

  const isMessageWorkspaceExpert = (msg: any): boolean => (
    String(msg?.role || '').toLowerCase() === 'user' && Boolean(msg?.creator_is_workspace_expert)
  )

  const messageAuthorLabel = (msg: any): string => {
    const role = String(msg?.role || '').toLowerCase()
    if (role === 'assistant') return t('chat.ai_assistant_name')
    if (role === 'system') return 'System'
    if (options.isCurrentUser(msg)) return 'You'
    return String(msg?.creator_display_name || '').trim() || 'Member'
  }

  return {
    isMessageWorkspaceExpert,
    messageAuthorLabel,
    formatMessageTime: (isoStr: string) => formatMessageTime(isoStr, { todayLabel: t('chat.today_label') }),
  }
}
