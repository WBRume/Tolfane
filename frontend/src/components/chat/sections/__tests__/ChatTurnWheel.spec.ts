import { flushPromises, mount } from '@vue/test-utils'
import { describe, expect, it, vi } from 'vitest'
import { BookmarkIcon } from '@/components/icons'
import type { ChatTurn } from '@/composables/chat/message/useChatTurnNavigation'
import ChatTurnPreview from '../ChatTurnPreview.vue'
import ChatTurnWheel from '../ChatTurnWheel.vue'

vi.mock('vue-i18n', () => ({ useI18n: () => ({ t: (key: string) => key, locale: { value: 'zh-CN' } }) }))

function turns(from: number, to: number): ChatTurn[] {
  return Array.from({ length: to - from + 1 }, (_, offset) => ({
    message_id: `turn-${from + offset}`,
    input_excerpt: `Input ${from + offset}`,
    created_at: '2026-12-10T00:00:00Z',
    reply_excerpt: '',
    author: { id: 'member', name: 'Member', avatar_url: null },
    participants: [],
    is_pre_input: false,
    is_steering: false,
    is_confirmation: false,
    has_image: false,
    has_attachment: false,
    has_decision: false,
  }))
}

function setup(reading: number, loadPage = vi.fn().mockResolvedValue(undefined), pending = false) {
  const wrapper = mount(ChatTurnWheel, {
    props: {
      turns: turns(21, 50), readingId: `turn-${reading}`, userId: 'member',
      pending, failed: false, before: true, after: true, canMarkDecision: () => false, loadPage,
      previewDetails: () => ({ reply: '', decision: false }),
    },
    global: { stubs: { ChatTurnPreview: true } },
  })
  return {
    wrapper,
    wheel: (deltaY: number) => wrapper.get('.turn-wheel-rail').trigger('wheel', { deltaY, deltaMode: 0 }),
    center: () => wrapper.get('[data-turn-id][tabindex="0"]').attributes('data-turn-id'),
  }
}

describe('chat turn wheel pagination', () => {
  it.each([
    { direction: 'before', delta: -100, reading: 37, selected: 36, continued: 35, expanded: turns(1, 50) },
    { direction: 'after', delta: 100, reading: 34, selected: 35, continued: 36, expanded: turns(21, 70) },
  ])('prefetches $direction and keeps the wheel moving while the page loads', async ({ direction, delta, reading, selected, continued, expanded }) => {
    const request = vi.fn().mockResolvedValue(undefined)
    const { wrapper, wheel, center } = setup(reading, request)
    try {
      await wheel(delta)
      expect(center()).toBe(`turn-${selected}`)
      expect(wrapper.findAll('[data-turn-id]')).toHaveLength(11)
      expect(request.mock.calls).toEqual([[direction]])

      await wrapper.setProps({ pending: true })
      await wheel(delta)
      expect(center()).toBe(`turn-${continued}`)
      expect(request).toHaveBeenCalledTimes(1)

      await wrapper.setProps({ pending: false, turns: expanded })
      expect(center()).toBe(`turn-${continued}`)
    } finally { wrapper.unmount() }
  })

  it.each([false, true])('resumes an edge step after prefetch unless the user reverses (%s)', async (reversed) => {
    let complete!: () => void
    const pending = new Promise<void>(resolve => { complete = resolve })
    const request = vi.fn().mockReturnValue(pending)
    const { wrapper, wheel, center } = setup(26, request, true)
    try {
      await wheel(-100)
      expect(request.mock.calls).toEqual([['before']])
      expect(center()).toBe('turn-26')
      expect(wrapper.findAll('[data-turn-id]')).toHaveLength(11)
      if (reversed) await wheel(100)
      await wrapper.setProps({ pending: false, turns: turns(1, 50) })
      complete()
      await flushPromises()
      expect(center()).toBe(reversed ? 'turn-27' : 'turn-25')
    } finally { wrapper.unmount() }
  })
})

it('offers a Decision action only for an eligible unmarked turn', async () => {
  const wrapper = mount(ChatTurnPreview, {
    props: { turn: turns(1, 1)[0]!, reply: '', hasDecision: false, canMarkDecision: true, own: true, busy: false },
    global: { stubs: { UserAvatar: true } },
  })
  const action = 'button[aria-label="chat.decision.mark"]'
  try {
    const decisionButton = wrapper.get(action)
    expect(decisionButton.element.contains(wrapper.getComponent(BookmarkIcon).element)).toBe(true)
    await decisionButton.trigger('click')
    expect(wrapper.emitted('markDecision')).toEqual([[]])

    await wrapper.setProps({ hasDecision: true })
    expect(wrapper.find(action).exists()).toBe(false)
    expect(wrapper.text()).toContain('chat.turns.decision')

    await wrapper.setProps({ hasDecision: false, canMarkDecision: false })
    expect(wrapper.find(action).exists()).toBe(false)
    expect(wrapper.text()).not.toContain('chat.turns.decision')
  } finally { wrapper.unmount() }
})
