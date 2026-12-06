import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import { createI18n } from 'vue-i18n'
import zh from '@/locales/zh.json'
import ConfirmActionModal from '@/components/ConfirmActionModal.vue'
import OpsUsersView from '../OpsUsersView.vue'

const mocks = vi.hoisted(() => ({
  get: vi.fn(),
  patch: vi.fn(),
  auth: { user: { id: 'admin', is_admin: true } },
}))
vi.mock('@/utils/api', () => ({ default: { get: mocks.get, patch: mocks.patch }, getApiServerUrl: () => '' }))
vi.mock('@/stores/auth', () => ({ useAuthStore: () => mocks.auth }))

function mountPage() {
  return mount(OpsUsersView, {
    global: {
      plugins: [createI18n({ legacy: false, locale: 'zh', messages: { zh } })],
      stubs: { teleport: true },
    },
  })
}

describe('OpsUsersView', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.auth.user.is_admin = true
    const registered = { created_at: '2026-12-06T12:00:00Z', bound_providers: ['github'] }
    mocks.get.mockResolvedValue({ data: {
      items: [
        { ...registered, id: 'admin', display_name: '管理员甲', email: 'admin@example.test', is_admin: true,
          can_create_workspace: false, owned_workspace_count: 3 },
        { ...registered, id: 'member', display_name: '成员乙', email: 'member@example.test', is_admin: false,
          can_create_workspace: false, owned_workspace_count: 1 },
      ],
      total: 2,
      summary: { total_users: 2, admin_count: 1, workspace_creator_count: 0 },
    } })
    mocks.patch.mockResolvedValue({ data: {} })
  })

  it('blocks entry and requests for ordinary members', async () => {
    mocks.auth.user.is_admin = false
    const view = mountPage()
    await flushPromises()
    expect(view.find('.mgmt-readonly-banner').exists()).toBe(true)
    expect(mocks.get).not.toHaveBeenCalled()
    view.unmount()
  })

  it('disables the current administrator switch and confirms granting admin before saving', async () => {
    const view = mountPage()
    await flushPromises()
    expect(view.text()).toContain('member@example.test')
    expect(view.get('[aria-label="管理员甲 的平台管理员权限"]').attributes('disabled')).toBeDefined()
    expect(view.get('[aria-label="管理员甲 的工作区创建权限"]').attributes('disabled')).toBeDefined()
    await view.get('[aria-label="成员乙 的平台管理员权限"]').setValue(true)
    expect(mocks.patch).not.toHaveBeenCalled()
    const confirmation = view.getComponent(ConfirmActionModal)
    expect(confirmation.props('show')).toBe(true)
    confirmation.vm.$emit('confirm')
    await flushPromises()
    expect(mocks.patch).toHaveBeenCalledWith('/admin/users/member/permissions', { is_admin: true })
    view.unmount()
  })
})
