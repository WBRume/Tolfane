import { mount, flushPromises } from '@vue/test-utils'
import { describe, expect, it, vi } from 'vitest'
import { createI18n } from 'vue-i18n'
import MarkdownDelivery from '../MarkdownDelivery.vue'

const mocks = vi.hoisted(() => ({
  document: vi.fn(), downloadDocument: vi.fn(), leaveDocument: vi.fn(), download: vi.fn(), warn: vi.fn(),
}))
vi.mock('@/services/collaborationApi', () => ({ collaborationApi: () => mocks }))
vi.mock('@/composables/collaboration/useTaskFileExport', () => ({ downloadTaskExport: mocks.download }))
vi.mock('element-plus', () => ({ ElMessage: { warning: mocks.warn } }))
vi.mock('@/components/ConfirmActionModal.vue', () => ({ default: { template: '<div />' } }))

const clean = { authors: ['a', 'b'], text: '# 合稿', version: 'v1', status: 'clear', issues: [] }
const props = { workspaceId: 'ws', taskId: 'a', path: '规则.md', repository: 'workspace', enabled: true }
const render = (path = props.path) => mount(MarkdownDelivery, {
  global: { plugins: [createI18n({ legacy: false, locale: 'zh', missingWarn: false })] },
  props: { ...props, path }, slots: { default: '<span>原始独立稿</span>' },
})

describe('Markdown delivery', () => {
  it('keeps the existing independent preview and shows quoted conflict evidence without allowing export', async () => {
    mocks.document.mockResolvedValueOnce({ ...clean, text: '# 合稿\n\n![图](https://example.org/x)', status: 'conflict', issues: [
      { reason: '承诺相反', passages: [{ title: '服务', line: 3, quote: '支持14天退货' }] },
    ] })
    const wrapper = render()
    await flushPromises()
    expect(wrapper.text()).toContain('原始独立稿')
    await wrapper.findAll('button')[1].trigger('click')
    expect(wrapper.text()).not.toContain('原始独立稿')
    expect(wrapper.text()).toContain('支持14天退货')
    expect(wrapper.find('img').exists()).toBe(false)
    expect(wrapper.get('h1').text()).toBe('合稿')
    expect(wrapper.get('.btn-primary').attributes('disabled')).toBeDefined()
    wrapper.unmount()
  })

  it('only downloads a server-approved version and reloads on stale rejection', async () => {
    mocks.document.mockResolvedValueOnce(clean).mockResolvedValueOnce({ ...clean, version: 'v2' })
    mocks.downloadDocument.mockRejectedValueOnce(new Error('stale')).mockResolvedValueOnce(new ArrayBuffer(8))
    const wrapper = render()
    await flushPromises()
    await wrapper.findAll('button')[1].trigger('click')
    await wrapper.get('.btn-primary').trigger('click')
    await flushPromises()
    expect(mocks.download).not.toHaveBeenCalled()
    await wrapper.get('.btn-primary').trigger('click')
    await flushPromises()
    expect(mocks.downloadDocument).toHaveBeenLastCalledWith({ path: '规则.md', repository: 'workspace' }, 'v2')
    expect(mocks.download).toHaveBeenCalledOnce()
    wrapper.unmount()
  })

  it('ignores binary files and late responses after switching files', async () => {
    mocks.document.mockClear()
    const wrapper = render('说明.docx')
    expect(mocks.document).not.toHaveBeenCalled()
    let finish!: (value: unknown) => void
    mocks.document.mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
    await wrapper.setProps({ path: '说明.md' })
    await wrapper.setProps({ path: '说明.docx' })
    finish(clean)
    await flushPromises()
    expect(wrapper.text()).toBe('原始独立稿')
    wrapper.unmount()
  })
})
