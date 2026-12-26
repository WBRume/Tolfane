import { afterEach, describe, expect, it } from 'vitest'
import { mount } from '@vue/test-utils'
import { nextTick } from 'vue'
import AppSideDrawer from '../AppSideDrawer.vue'
import ConfirmActionModal from '../ConfirmActionModal.vue'

const mounted: ReturnType<typeof mount>[] = []
afterEach(() => { mounted.splice(0).forEach(wrapper => wrapper.unmount()); document.body.innerHTML = '' })

describe('AppSideDrawer keyboard access', () => {
  it('names its dialog, contains tab focus, closes on Escape and restores the entry focus', async () => {
    const entry = document.createElement('button'); entry.textContent = 'Code'; document.body.append(entry); entry.focus()
    const wrapper = mount(AppSideDrawer, { attachTo: document.body, props: { show: false, title: '代码协同', hideClose: true }, slots: { default: '<button id="first">Compare</button><button id="last">Restore</button>' }, global: { mocks: { $t: (key: string) => key } } })
    mounted.push(wrapper)
    await wrapper.setProps({ show: true }); await nextTick()
    const panel = wrapper.get('[role="dialog"]')
    expect(panel.attributes('aria-modal')).toBe('true')
    expect(document.getElementById(panel.attributes('aria-labelledby')!)?.textContent).toBe('代码协同')
    expect(document.activeElement?.id).toBe('first')
    document.getElementById('last')!.focus()
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', cancelable: true }))
    expect(document.activeElement?.id).toBe('first')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, cancelable: true }))
    expect(document.activeElement?.id).toBe('last')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }))
    expect(wrapper.emitted('close')).toHaveLength(1)
    await wrapper.setProps({ show: false })
    expect(document.activeElement).toBe(entry)
  })
  it('does not close the underlying drawer when a nested modal has focus', async () => {
    const wrapper = mount(AppSideDrawer, { attachTo: document.body, props: { show: true, title: 'Code' }, global: { mocks: { $t: (key: string) => key } } }); mounted.push(wrapper)
    await nextTick()
    const confirmation = document.createElement('button'); document.body.append(confirmation); confirmation.focus()
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }))
    expect(wrapper.emitted('close')).toBeUndefined()
  })
  it('moves focus into a restoration confirmation and cancels only the top dialog', async () => {
    const drawer = mount(AppSideDrawer, { attachTo: document.body, props: { show: true, title: 'Code', hideClose: true }, slots: { default: '<button id="restore">Restore</button>' }, global: { mocks: { $t: (key: string) => key } } }); mounted.push(drawer)
    await nextTick()
    const dialog = mount(ConfirmActionModal, { attachTo: document.body, props: { show: true, title: 'Restore selected files', message: 'Back up first', cancelText: 'Cancel', confirmText: 'Restore' } }); mounted.push(dialog)
    await nextTick()
    expect(document.activeElement?.textContent).toBe('Cancel')
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', cancelable: true }))
    expect(dialog.emitted('cancel')).toHaveLength(1)
    expect(drawer.emitted('close')).toBeUndefined()
    await dialog.setProps({ show: false })
    expect(document.activeElement?.id).toBe('restore')
  })

  it('supports embedded three-stage mode without overlay while preserving body DOM', async () => {
    const drawer = mount(AppSideDrawer, {
      attachTo: document.body,
      props: { show: false, embedded: true, hideHeader: true, resizable: true, level: 0 },
      slots: { default: '<div class="embedded-probe">Doc</div>' },
      global: { mocks: { $t: (key: string) => key } },
    })
    mounted.push(drawer)
    expect(drawer.find('.side-drawer-overlay').exists()).toBe(false)
    expect(drawer.find('.side-drawer-header').exists()).toBe(false)
    expect(drawer.find('.embedded-probe').exists()).toBe(true)
    expect(drawer.find('.embedded-probe').isVisible()).toBe(false)

    await drawer.setProps({ show: true, level: 1 })
    expect(drawer.find('.side-drawer-panel').classes()).toContain('is-embedded')
    expect(drawer.find('.side-drawer-panel').classes()).toContain('level-1')
    expect(drawer.find('.embedded-probe').isVisible()).toBe(true)

    await drawer.find('.expand-btn').trigger('click')
    expect(drawer.emitted('update:level')?.[0]).toEqual([2])
    await drawer.find('.collapse-btn').trigger('click')
    expect(drawer.emitted('close')).toHaveLength(1)
  })

  it('supports keepAlive overlay mode with backdrop close while preserving content DOM', async () => {
    const drawer = mount(AppSideDrawer, {
      attachTo: document.body,
      props: { show: false, keepAlive: true, hideHeader: true, resizable: true, level: 0 },
      slots: { default: '<div class="keep-alive-probe">Spec</div>' },
      global: { mocks: { $t: (key: string) => key } },
    })
    mounted.push(drawer)
    expect(drawer.find('.side-drawer-overlay').exists()).toBe(true)
    expect(drawer.find('.side-drawer-overlay').isVisible()).toBe(false)
    expect(drawer.find('.keep-alive-probe').exists()).toBe(true)

    await drawer.setProps({ show: true, level: 1 })
    expect(drawer.find('.side-drawer-overlay').isVisible()).toBe(true)
    expect(drawer.find('.keep-alive-probe').isVisible()).toBe(true)
    await drawer.find('.side-drawer-overlay').trigger('click')
    expect(drawer.emitted('close')).toHaveLength(1)

    await drawer.setProps({ show: false, level: 0 })
    expect(drawer.find('.side-drawer-overlay').isVisible()).toBe(false)
    expect(drawer.find('.keep-alive-probe').isVisible()).toBe(false)
  })
})
