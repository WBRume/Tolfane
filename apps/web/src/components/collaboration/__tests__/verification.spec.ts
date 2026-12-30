import { describe, it, expect, vi } from 'vitest'
import { ref, effectScope } from 'vue'
import { mount } from '@vue/test-utils'
import ShadowEvidence from '../ShadowEvidence.vue'
import RepositoryVerification from '../RepositoryVerification.vue'
import { repositoryVerification } from '@/services/collaborationApi'
import { useToolProgress } from '@/composables/chat/message/useToolProgress'

vi.mock('@/services/collaborationApi', () => ({ repositoryVerification: vi.fn() }))
describe('verification evidence', () => {
  it('does not promote unconfigured checks or failed evidence', async () => {
    const base = { version: 'a', elapsed_ms: 800, summary: '未配置构建验证', provider: 'platform' }
    const wrapper = mount(ShadowEvidence, { props: { report: { ...base, status: 'skipped' } } })
    expect(wrapper.text()).not.toContain('通过')
    await wrapper.setProps({ checked: true })
    expect(wrapper.text()).toContain('仅通过 Git 试合与语法检查')
    await wrapper.setProps({ report: { ...base, status: 'failed', provider: 'lab', summary: '失败',
      diagnosis: '核对边界', commands: ['make'], cases: ['重试次数'] } })
    expect(wrapper.text()).toContain('核对边界')
    expect(wrapper.text()).toContain('重试次数')
    expect(wrapper.text()).not.toContain('仅通过')
    expect(wrapper.find('code').text()).toBe('make')
  })
  it('loads settings only on demand and requires a command to enable', async () => {
    vi.mocked(repositoryVerification).mockResolvedValue({ profile: null, editable: true })
    const wrapper = mount(RepositoryVerification, { props: { workspaceId: 'w', repositoryId: 'repo', name: 'sdk' } })
    expect(repositoryVerification).not.toHaveBeenCalled()
    wrapper.element.setAttribute('open', '')
    await wrapper.trigger('toggle')
    await wrapper.vm.$nextTick()
    expect(repositoryVerification).toHaveBeenCalledWith('w', 'repo', undefined)
    await wrapper.get('input').setValue(true)
    expect(wrapper.get('button').attributes('disabled')).toBeDefined()
    await wrapper.get('input[type="text"]').setValue('check {files}')
    await wrapper.get('form').trigger('submit')
    expect(repositoryVerification).toHaveBeenCalledWith('w', 'repo', expect.objectContaining({ compile: 'check {files}' }))
    wrapper.unmount()
  })
  it('reports concurrent tools before prose, ignores duplicates and clears at each boundary', () => {
    const task = ref('task')
    const running = ref(true)
    const scope = effectScope()
    const tools = scope.run(() => useToolProgress(running, () => task.value))!
    const event = { tool_name: 'Bash', tool_input: { command: 'secret' }, tool_use_id: 'a' }
    tools.update(event)
    expect(tools.label.value).toBe('正在执行命令')
    tools.update({ tool_name: 'read', tool_use_id: 'b', tool_input: { filePath: '/private/price.py' } })
    expect(tools.label.value).toContain('price.py（并行 2 项）')
    tools.update(event, true)
    tools.update(event)
    expect(tools.label.value).toBe('正在读取文件 · price.py')
    tools.update({ tool_use_id: 'b' }, true)
    expect(tools.label.value).toContain('已执行 2 项')
    task.value = 'new'
    expect(tools.label.value).toBe('')
    tools.update(event)
    running.value = false
    expect(tools.label.value).toBe('')
    scope.stop()
  })
})
