import { describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import BasicInfoStep from '../BasicInfoStep.vue'

describe('BasicInfoStep', () => {
  it('renders the resolved directory as a read-only preview', async () => {
    const wrapper = mount(BasicInfoStep, {
      props: { modelValue: { name: 'Remote workspace', description: '' } },
      global: { mocks: { $t: (key: string) => key } },
    })
    expect(wrapper.findAll('input')).toHaveLength(1)
    await wrapper.setProps({ previewPath: '/opt/app/workspaces/Remote workspace-20261206-2', pathSuffixed: true })
    expect(wrapper.get('code').text()).toBe('/opt/app/workspaces/Remote workspace-20261206-2')
    expect(wrapper.text()).toContain('workspace_create.path_suffixed')
    expect(wrapper.findAll('input')).toHaveLength(1)
    wrapper.unmount()
  })
})
