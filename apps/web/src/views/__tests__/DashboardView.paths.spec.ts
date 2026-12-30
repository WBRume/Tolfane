import { createPinia } from 'pinia'
import { describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import DashboardView from '../DashboardView.vue'

const mocks = vi.hoisted(() => ({ get: vi.fn(), auth: { token: 'test-token', user: { id: 'user', is_admin: false } } }))
vi.mock('@/utils/api', () => ({ default: { get: mocks.get }, getApiServerUrl: () => 'http://localhost:8000' }))
vi.mock('@/stores/auth', () => ({ useAuthStore: () => mocks.auth }))
vi.mock('vue-router', () => ({ useRoute: () => ({ params: { wsId: 'workspace' } }), useRouter: () => ({ push: vi.fn() }) }))

describe('Dashboard server path display', () => {
  it.each([true, false])('shows server paths only to platform administrators (%s)', async (isAdmin) => {
    mocks.auth.user.is_admin = isAdmin
    mocks.get.mockImplementation(async (url: string) => ({
      data: url.endsWith('/workspace') ? { project_path: '/srv/managed/workspace', git_repo_url: 'https://example.test/repo.git' } : {},
    }))
    const view = mount(DashboardView, {
      global: { plugins: [createPinia()], mocks: { $t: (key: string) => key }, stubs: { DioramaWorkbench: true } },
    })
    await flushPromises()
    expect(view.text().includes('/srv/managed/workspace')).toBe(isAdmin)
    expect(view.text()).toContain('https://example.test/repo.git')
    view.unmount()
  })
})
