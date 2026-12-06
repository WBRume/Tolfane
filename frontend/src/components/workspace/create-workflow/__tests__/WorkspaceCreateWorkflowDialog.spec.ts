import { beforeEach, describe, expect, it, vi } from 'vitest'
import { flushPromises, mount } from '@vue/test-utils'
import WorkspaceCreateWorkflowDialog from '../WorkspaceCreateWorkflowDialog.vue'

const mocks = vi.hoisted(() => ({
  post: vi.fn(),
  auth: { user: { is_admin: true } },
  config: { projectProductManagementEnabled: false, workspaceRootConfigured: true, loaded: true, load: vi.fn() },
  listRepositories: vi.fn(),
  getRepoGroupTree: vi.fn(),
}))

vi.mock('@/utils/api', () => ({ default: { post: mocks.post } }))
vi.mock('@/services/managementApi', () => ({
  listRepositories: mocks.listRepositories, getRepoGroupTree: mocks.getRepoGroupTree,
}))
vi.mock('@/stores/systemConfig', () => ({ useSystemConfigStore: () => mocks.config }))
vi.mock('@/stores/auth', () => ({ useAuthStore: () => mocks.auth }))
vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key }) }))
vi.mock('element-plus', () => ({ ElMessage: { error: vi.fn() } }))

const path = '/data/workspaces/Script workspace-20261206-2'

function mountDialog() {
  return mount(WorkspaceCreateWorkflowDialog, {
    props: { show: true },
    global: { mocks: { $t: (key: string) => key }, stubs: { RouterLink: true } },
  })
}

async function fillBasic(wrapper: ReturnType<typeof mountDialog>) {
  const inputs = wrapper.findAll('input')
  expect(inputs).toHaveLength(3)
  await inputs[0]!.setValue('Script workspace')
  await inputs[1]!.setValue('Automation')
  await inputs[2]!.setValue('Scripts')
}

describe('WorkspaceCreateWorkflowDialog', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    mocks.auth.user.is_admin = true
    mocks.config.workspaceRootConfigured = true
    mocks.post.mockImplementation((url: string) => Promise.resolve({ data: url.endsWith('/preflight')
      ? { workspace_root_configured: true, name_blocked: false, resolved_project_path: path, path_auto_suffixed: true }
      : { job_id: 'job-empty-workspace' } }))
    mocks.config.load.mockResolvedValue(undefined)
    mocks.listRepositories.mockResolvedValue({ items: [], total: 0 })
    mocks.getRepoGroupTree.mockResolvedValue({ items: [] })
  })

  it('previews an allocated path and queues a repository-free workspace without sending a path', async () => {
    const wrapper = mountDialog()
    await fillBasic(wrapper)
    await vi.waitFor(() => expect(wrapper.text()).toContain(path))
    expect(wrapper.text()).toContain('workspace_create.path_suffixed')

    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_repos')
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()

    expect(mocks.post).toHaveBeenCalledWith('/workspaces', {
      name: 'Script workspace', description: undefined, project_name: 'Automation', product_name: 'Scripts', repositories: [],
    })
    expect(wrapper.emitted('created')).toEqual([['job-empty-workspace']])
    wrapper.unmount()
  })

  it('blocks duplicate names without offering a continuation', async () => {
    mocks.post.mockResolvedValue({ data: { name_conflict: true, name_blocked: true, resolved_project_path: null } })
    const wrapper = mountDialog()
    await fillBasic(wrapper)
    await wrapper.get('button.btn-primary').trigger('click')
    await flushPromises()
    expect(wrapper.get('[role="alert"]').text()).toContain('workspace_create.name_blocked')
    expect(wrapper.get('button.btn-primary').attributes('disabled')).toBeDefined()
    expect(wrapper.find('.wf-step-item.active').text()).toContain('step_basic')
    expect(mocks.post).not.toHaveBeenCalledWith('/workspaces', expect.anything())
    wrapper.unmount()
  })

  it('never renders a path preview for a regular creator', async () => {
    mocks.auth.user.is_admin = false
    const wrapper = mountDialog()
    await fillBasic(wrapper)
    await vi.waitFor(() => expect(mocks.post).toHaveBeenCalledWith('/workspaces/preflight', { name: 'Script workspace' }, expect.anything()))
    await flushPromises()
    expect(wrapper.text()).not.toContain(path)
    expect(wrapper.find('.wf-path-preview').exists()).toBe(false)
    wrapper.unmount()
  })

  it.each([true, false])('requires the configured root, admin=%s', async (isAdmin) => {
    mocks.config.workspaceRootConfigured = false
    mocks.auth.user.is_admin = isAdmin
    const wrapper = mountDialog()
    await fillBasic(wrapper)
    expect(wrapper.get('[role="alert"]').text()).toContain(isAdmin ? 'root_required_admin' : 'root_required_user')
    expect(wrapper.find('router-link-stub[to="/config/system/root"]').exists()).toBe(isAdmin)
    expect(wrapper.get('button.btn-primary').attributes('disabled')).toBeDefined()
    expect(mocks.post).not.toHaveBeenCalled()
    wrapper.unmount()
  })
})
