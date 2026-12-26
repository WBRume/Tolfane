import { flushPromises, shallowMount } from '@vue/test-utils'
import { expect, it, vi } from 'vitest'
import WorkspaceView from '../WorkspaceView.vue'

const mocks = vi.hoisted(() => ({
  remove: vi.fn(),
  showError: vi.fn(),
  showSuccess: vi.fn(),
  fetchWorkspaces: vi.fn(async () => []),
  workspaces: [{ id: 'workspace', name: 'Workspace', can_delete_workspace: true, created_at: '2026-12-07' }],
}))

vi.mock('@/utils/api', () => ({ default: { delete: mocks.remove } }))
vi.mock('element-plus', async (importOriginal) => ({
  ...await importOriginal<typeof import('element-plus')>(),
  ElMessage: { error: mocks.showError, success: mocks.showSuccess },
}))
vi.mock('@/stores/workspace', () => ({ useWorkspaceStore: () => mocks }))
vi.mock('@/stores/auth', () => ({
  useAuthStore: () => ({ user: null, canCreateWorkspace: false, fetchCurrentUser: vi.fn() }),
}))
vi.mock('vue-router', () => ({ useRouter: () => ({ push: vi.fn() }) }))
vi.mock('vue-i18n', () => ({
  useI18n: () => ({ t: (key: string, values?: { name: string }) => (values?.name ? `${key} ${values.name}` : key), locale: 'zh' }),
}))

it('closes confirmation when deletion starts and shows the result as a page notification', async () => {
  const detail = '任务「验收任务」的执行尚未确认停止，请稍后重试删除'
  let rejectDeletion!: (reason: unknown) => void
  mocks.remove.mockImplementationOnce(() => new Promise((_resolve, reject) => {
    rejectDeletion = reject
  })).mockResolvedValueOnce({})
  const wrapper = shallowMount(WorkspaceView, {
    global: {
      mocks: { $t: (key: string) => key },
      stubs: { ConfirmActionModal: false, DeleteActionButton: false, RouterLink: true, Teleport: true },
    },
  })
  try {
    await flushPromises()
    const deleteButton = () => wrapper.get('button[title="workspaces.delete_ws"]')
    const confirm = () => wrapper.get('[role="dialog"]').get('button.confirm-btn').trigger('click')
    await deleteButton().trigger('click')
    await confirm()

    expect(wrapper.find('[role="dialog"]').exists()).toBe(false)
    expect(deleteButton().attributes('disabled')).toBeDefined()
    expect(mocks.showError).not.toHaveBeenCalled()
    expect(mocks.showSuccess).not.toHaveBeenCalled()

    rejectDeletion({ response: { status: 409, data: { detail } } })
    await flushPromises()

    expect(mocks.showError.mock.calls).toEqual([[detail]])
    expect(mocks.showSuccess).not.toHaveBeenCalled()
    expect(wrapper.find('[role="dialog"]').exists()).toBe(false)
    expect(deleteButton().attributes('disabled')).toBeUndefined()
    expect(mocks.fetchWorkspaces).toHaveBeenCalledTimes(1)

    await deleteButton().trigger('click')
    await confirm()
    await flushPromises()
    expect(mocks.remove).toHaveBeenCalledTimes(2)
    expect(wrapper.find('[role="dialog"]').exists()).toBe(false)
    expect(mocks.showSuccess.mock.calls).toEqual([['workspaces.delete_success Workspace']])
    expect(mocks.fetchWorkspaces).toHaveBeenCalledTimes(2)
  } finally {
    wrapper.unmount()
  }
})
