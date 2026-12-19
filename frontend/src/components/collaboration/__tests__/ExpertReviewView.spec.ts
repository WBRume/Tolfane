import { flushPromises, mount } from '@vue/test-utils'
import { beforeEach, expect, it, vi } from 'vitest'
import { resolveNotificationTarget } from '@/components/notification/registry'
import type { AppNotificationItem } from '@/stores/notification'
import ExpertReviewView from '@/views/ExpertReviewView.vue'

const { expertReviews, post, list, replace } = vi.hoisted(() => ({
  expertReviews: vi.fn(), post: vi.fn(), list: vi.fn(), replace: vi.fn(),
}))
vi.mock('@/services/collaborationApi', () => ({
  listExpertReviews: list, collaborationApi: () => ({ expertReviews, post }),
}))
vi.mock('vue-router', () => ({
  useRouter: () => ({ replace }), useRoute: () => ({ params: { wsId: 'w', version } }),
}))

const version = 'a'.repeat(64)
const entry = { version, anchor: 'a', phase: 'OPEN', tasks: { a: '起步价', b: '折扣' }, mine: true, path: 'Price.java', question: '新人首单能否享受折扣？' }
const review = {
  ...entry, line: 8, role: 'owner', can_review: true,
  options: [
    { task_id: 'a', preferred: true, name: '起步价', requirement: '新人按原价', impact: '所有人支付相同金额', source: 'return a;' },
    { task_id: 'b', isolated: true, name: '折扣', requirement: '新人九折', impact: '新人少付一成', source: 'return b;' },
  ],
}
const mountView = () => mount(ExpertReviewView, { global: { stubs: { RouterLink: true } } })
beforeEach(() => {
  list.mockResolvedValue([entry, { ...entry, version: 'b'.repeat(64), question: '何时发放运费券？' }])
  expertReviews.mockResolvedValue([review])
  post.mockReset()
})

it('links to one question, keeps code closed and submits only an explicit versioned choice', async () => {
  const item: AppNotificationItem = {
    id: 'review', workspace_id: 'w', title: '待验收', body: null, read_at: null, created_at: null,
    type: 'joint_expert_review', payload: { task_id: 'a', workspace_id: 'w', version },
  }
  expect(resolveNotificationTarget(item)).toBe('/workspaces/w/reviews/' + version)
  const wrapper = mountView()
  await flushPromises()
  expect(wrapper.get('h2').text()).toBe(entry.question)
  expect(wrapper.get('details').attributes('open')).toBeUndefined()
  expect(wrapper.text()).toContain('新人少付一成')
  expect(wrapper.get('footer button').attributes('disabled')).toBeDefined()
  await wrapper.findAll('input[type="radio"]')[1]!.setValue()
  await wrapper.get('textarea').setValue('新客活动')
  expect(post).not.toHaveBeenCalled()
  expertReviews.mockResolvedValue([{ ...review, can_review: false, selected: 'b', phase: 'RUNNING', progress: { a: { phase: 'EXECUTING' } } }])
  await wrapper.get('footer button').trigger('click')
  await flushPromises()
  expect(post).toHaveBeenCalledWith('review/expert', { task_id: 'b', version, note: '新客活动' })
  expect(wrapper.get('.decision').text()).toContain('折扣')
  expect(wrapper.get('.progress').text()).toContain('正在开发')
  expect(wrapper.find('footer').exists()).toBe(false)
  wrapper.unmount()
})

it('filters the queue, keeps detail read-only and links directly to the next issue', async () => {
  expertReviews.mockResolvedValue([{ ...review, can_review: false }])
  const wrapper = mountView()
  await flushPromises()
  await wrapper.get('input[type=search]').setValue('运费')
  expect(wrapper.findAll('.queue button')).toHaveLength(1)
  expect(wrapper.find('input[type=radio]').exists()).toBe(false)
  await wrapper.get('.next').trigger('click')
  expect(replace).toHaveBeenCalledWith({ name: 'workspaceReviews', params: { wsId: 'w', version: 'b'.repeat(64) } })
  wrapper.unmount()
})
