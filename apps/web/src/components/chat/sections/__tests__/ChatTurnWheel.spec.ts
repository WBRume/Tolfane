import { flushPromises, mount } from '@vue/test-utils'
import { describe, expect, it, vi } from 'vitest'
import { BookmarkIcon } from '@/components/icons'
import type { ChatTurn } from '@/composables/chat/message/useChatTurnNavigation'
import ChatTurnPreview from '../ChatTurnPreview.vue'
import ChatTurnWheel from '../ChatTurnWheel.vue'
import { COLLABORATOR_PALETTE, SELF_TURN_COLOR, computeDialProjection, createTurnColorAssigner } from '../turnWheelMotion'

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

describe('chat turn wheel D1 curved dial projection & interaction', () => {
  it('projects ticks along a symmetric left-convex arc with tangent tilt and hover normal nudge', () => {
    const center = computeDialProjection(0, 0, null)
    const upper = computeDialProjection(-4, 0, null)
    const lower = computeDialProjection(4, 0, null)

    expect(center.y).toBe(0)
    expect(center.rotate).toBe(0)
    // 左凸微弧：中心最靠左（x 最小），上下两极对称向右收回且倾角对称
    expect(center.x).toBeLessThan(upper.x)
    expect(upper.x).toBe(lower.x)
    expect(upper.y).toBe(-lower.y)
    expect(upper.rotate).toBe(-lower.rotate)
    expect(center.width).toBeGreaterThan(upper.width)

    // 悬停时沿法线向左探出并触发邻近刻度鱼眼增益
    const hovered = computeDialProjection(2, 0, 2)
    const baseline = computeDialProjection(2, 0, null)
    const neighborHovered = computeDialProjection(1, 0, 2)
    const neighborBaseline = computeDialProjection(1, 0, null)
    expect(hovered.x).toBeLessThan(baseline.x)
    expect(hovered.width).toBeGreaterThan(baseline.width)
    expect(neighborHovered.width).toBeGreaterThan(neighborBaseline.width)
  })

  it('reveals the arc pointer on hover while preserving the current reading dot', async () => {
    const { wrapper } = setup(35)
    try {
      const pointer = wrapper.get('.turn-wheel-lens')
      expect(pointer.classes()).not.toContain('is-visible')
      expect(wrapper.findAll('.turn-wheel-current-dot')).toHaveLength(1)

      const targetTick = wrapper.get('[data-turn-id="turn-33"]')
      await targetTick.trigger('pointerenter')

      expect(pointer.classes()).toContain('is-visible')
      expect(targetTick.classes()).toContain('is-previewed')
      expect(wrapper.get('[data-turn-id="turn-35"]').classes()).toContain('is-current')
      expect(wrapper.get('.turn-wheel-rail').classes()).toContain('is-engaged')
    } finally { wrapper.unmount() }
  })

  it('assigns distinct high-contrast colors to collaborators without hash collisions and keeps them stable across pages', () => {
    const assigner = createTurnColorAssigner()
    // 故意构造多位协作者，确保不超过色板容量时 100% 互不撞色且与自己主色隔离
    const initialIds = ['user-b', 'user-a', 'self', 'user-c', 'user-d']
    assigner.sync(initialIds, 'self')

    const cSelf = assigner.resolve('self', 'self')
    const cA = assigner.resolve('user-a', 'self')
    const cB = assigner.resolve('user-b', 'self')
    const cC = assigner.resolve('user-c', 'self')
    const cD = assigner.resolve('user-d', 'self')

    expect(cSelf).toBe(SELF_TURN_COLOR)
    expect(new Set([cSelf, cA, cB, cC, cD]).size).toBe(5)
    // 前 4 位协作者按最大色相区分度顺序分配
    expect([cA, cB, cC, cD]).toEqual(COLLABORATOR_PALETTE.slice(0, 4))

    // 翻页新出现排在字典序更靠前的协作者时，已分配人员颜色必须保持稳定不跳变
    assigner.sync(['user-0', ...initialIds, 'user-e', 'user-f', 'user-g'], 'self')
    expect(assigner.resolve('user-a', 'self')).toBe(cA)
    expect(assigner.resolve('user-b', 'self')).toBe(cB)
    expect(assigner.resolve('user-c', 'self')).toBe(cC)
    expect(assigner.resolve('user-d', 'self')).toBe(cD)

    const allCollaborators = ['user-0', 'user-a', 'user-b', 'user-c', 'user-d', 'user-e', 'user-f', 'user-g']
    const colors = allCollaborators.map(id => assigner.resolve(id, 'self'))
    expect(new Set(colors).size).toBe(COLLABORATOR_PALETTE.length)
  })
})
