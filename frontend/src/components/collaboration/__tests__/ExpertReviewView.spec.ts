import { flushPromises, mount } from '@vue/test-utils'
import { computed, ref } from 'vue'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { resolveNotificationTarget } from '@/components/notification/registry'
import type { AppNotificationItem } from '@/stores/notification'
import CollaborationReviewTab from '@/components/collaboration/CollaborationReviewTab.vue'
import CollaborationJointCard from '@/components/collaboration/CollaborationJointCard.vue'
import CollaborationJointPopover from '@/components/collaboration/CollaborationJointPopover.vue'
import type { LocalCollaboration } from '@/composables/collaboration/useLocalCollaboration'
import type { CollaborationState, ExpertReview, ReviewEntry } from '@/types/collaboration'

const { expertReviews, post, list } = vi.hoisted(() => ({
  expertReviews: vi.fn(),
  post: vi.fn(),
  list: vi.fn(),
}))

vi.mock('@/services/collaborationApi', () => ({
  listExpertReviews: list,
  collaborationApi: () => ({ expertReviews, post }),
}))

const version = 'a'.repeat(64)
const otherVersion = 'b'.repeat(64)

const entry: ReviewEntry = {
  version,
  anchor: 'a',
  phase: 'OPEN',
  tasks: { a: '起步价', b: '折扣' },
  mine: true,
  path: 'src/Price.java',
  line: 8,
  question: '新人首单能否享受折扣？',
}

const otherEntry: ReviewEntry = {
  version: otherVersion,
  anchor: 'c',
  phase: 'OPEN',
  tasks: { c: '运费券', d: '风控' },
  mine: true,
  path: 'src/Coupon.ts',
  line: 24,
  question: '何时发放运费券？',
}

const review: ExpertReview = {
  ...entry,
  line: 8,
  role: 'owner',
  can_review: true,
  selected: null,
  waiting: false,
  stale: false,
  options: [
    { task_id: 'a', preferred: true, isolated: false, name: '起步价', requirement: '新人按原价', impact: '所有人支付相同金额', tradeoff: '无法叠加新人首单折扣', source: 'return a;' },
    { task_id: 'b', preferred: false, isolated: true, name: '折扣', requirement: '新人九折', impact: '新人少付一成', tradeoff: '突破起步价底线保护', source: 'return b;' },
  ],
}

const otherReview: ExpertReview = {
  ...review,
  ...otherEntry,
  options: review.options.map((option, index) => ({
    ...option,
    task_id: index ? 'd' : 'c',
    name: index ? '风控' : '运费券',
  })),
}

function mountQueue(scope: 'all' | 'task' = 'all') {
  const wrapper = mount(CollaborationReviewTab, {
    props: {
      scope, workspaceId: 'w', taskId: 'a', activeVersion: version,
      'onUpdate:activeVersion': (activeVersion: string) => { void wrapper.setProps({ activeVersion }) },
      'onUpdate:scope': (nextScope: 'all' | 'task') => { void wrapper.setProps({ scope: nextScope }) },
    },
  })
  return wrapper
}

beforeEach(() => {
  list.mockResolvedValue([entry, otherEntry])
  expertReviews.mockResolvedValue([review])
  post.mockReset()
})

describe('collaboration review notification deep link and drawer workflow', () => {
  it('requires an explicit editorial verdict without transferring ownership to another author', async () => {
    const editorial = { kind: 'sentence', leaders: ['a'], reads: { a: ['规则.md'], b: ['规则.md'] }, writes: { a: ['规则.md'], b: [] } }
    expertReviews.mockResolvedValue([{ ...review, path: '规则.md', editorial }])
    const wrapper = mountQueue('task')
    await flushPromises()
    const confirm = wrapper.get('.confirm-primary-btn')
    expect(confirm.attributes('disabled')).toBeDefined()
    expect(wrapper.find('.decision-matrix').exists()).toBe(false)
    // 点击「用这句修改」可一键填入候选表述并激活确认按钮
    await wrapper.get('.use-passage-btn').trigger('click')
    expect(wrapper.get('textarea').element.value).toBe(review.options[0]!.source)
    expect(confirm.attributes('disabled')).toBeUndefined()
    await wrapper.get('textarea').setValue('  同城五小时送达  ')
    await confirm.trigger('click')
    await flushPromises()
    expect(post).toHaveBeenCalledWith('review/expert', { task_id: 'a', version, note: '同城五小时送达' })
    wrapper.unmount()
  })

  it('only submits the chosen owner and explicit numeric boundary for a cross-file observation', async () => {
    const contract = {
      origin: 'observation', authors: ['b'], impact: '合计发生变化', failed_tests: [],
      probe: { actual: 41, name: 'amount', without: { b: 15 }, baseline: 20, args: [5] },
    }
    list.mockResolvedValue([{ ...entry, line: null }])
    expertReviews.mockResolvedValue([{ ...review, line: null, contract, references: [{ source: '业务规则', summary: '建议按整单确认' }] }])
    const wrapper = mountQueue()
    await flushPromises()
    expect(wrapper.text()).toContain('合计发生变化')
    expect(wrapper.text()).toContain('建议按整单确认')
    const buttons = wrapper.findAll('.semantic [aria-pressed]')
    expect(buttons).toHaveLength(1)
    await buttons[0]!.trigger('click')
    const confirm = wrapper.get('.confirm-primary-btn')
    expect(confirm.attributes('disabled')).toBeDefined()
    await wrapper.get('input[aria-label="验收数值"]').setValue('0')
    expect(confirm.attributes('disabled')).toBeUndefined()
    await confirm.trigger('click')
    await flushPromises()
    expect(post).toHaveBeenCalledWith('review/expert', { task_id: 'b', target: 0, comparison: 'lte', version, note: '' })
    wrapper.unmount()
  })

  it('keeps model-suggested reference values unselected and shows a verified receipt', async () => {
    const contract = {
      origin: 'reference', authors: ['a'], impact: '不同取整方式', failed_tests: [],
      probe: { name: 'amount', actual: 4, suggested: 3, reference: { path: 'item.ts' }, quote: 'return floor(value)', without: {}, baseline: null, args: [1] },
    }
    list.mockResolvedValue([{ ...entry, line: null }])
    expertReviews.mockResolvedValue([{ ...review, line: null, contract }])
    const wrapper = mountQueue()
    await flushPromises()
    expect((wrapper.get('input[aria-label="验收数值"]').element as HTMLInputElement).value).toBe('')
    expect(wrapper.text()).toContain('核对原实现')
    wrapper.unmount()
    list.mockResolvedValue([{ ...entry, line: null, phase: 'DONE' }])
    expertReviews.mockResolvedValue([{ ...review, selected: 'a', can_review: false, phase: 'DONE', line: null,
      contract: { ...contract, comparison: 'eq', target: 3 }, observations: [{ version, actual: 3 }] }])
    const done = mountQueue()
    await flushPromises()
    expect(done.text()).toContain('调整后复测')
    expect(done.find('.confirm-primary-btn').exists()).toBe(false)
    done.unmount()
  })

  it('resolves expert review notifications directly to task chat drawer deep links', () => {
    const withTask: AppNotificationItem = {
      id: 'n1',
      workspace_id: 'w',
      title: '待验收',
      body: null,
      read_at: null,
      created_at: null,
      type: 'joint_expert_review',
      payload: { task_id: 'a', workspace_id: 'w', version },
    }
    expect(resolveNotificationTarget(withTask)).toBe(`/workspaces/w/chat/a?review=${version}`)

    const withoutTask: AppNotificationItem = {
      ...withTask,
      id: 'n2',
      payload: { workspace_id: 'w', version },
    }
    expect(resolveNotificationTarget(withoutTask)).toBe(`/workspaces/w/chat?review=${version}&reviewTab=workspace-reviews`)

    const invalidVersion: AppNotificationItem = {
      ...withTask,
      id: 'n3',
      payload: { task_id: 'a', workspace_id: 'w', version: 'not-a-sha256' },
    }
    expect(resolveNotificationTarget(invalidVersion)).toBeNull()
  })

  it('highlights inline code differences directly, keeps long requirements collapsed, and submits an explicit versioned choice', async () => {
    const wrapper = mountQueue('task')
    await flushPromises()

    expect(wrapper.get('.question-title').text()).toBe(entry.question)
    expect(wrapper.findAll('.code-diff-hl').map(el => el.text())).toEqual(['a', 'b'])
    expect(wrapper.find('.req-drawer').exists()).toBe(false)
    expect(wrapper.text()).toContain('新人少付一成')
    expect(wrapper.get('.confirm-primary-btn').attributes('disabled')).toBeDefined()

    // 展开按需原始需求（不误触发选卡）
    await wrapper.findAll('.req-toggle-btn')[1]!.trigger('click')
    expect(wrapper.find('.req-drawer').text()).toContain('新人九折')
    expect(wrapper.get('.confirm-primary-btn').attributes('disabled')).toBeDefined()

    // 选择方案并填写单行备注后显式提交
    await wrapper.findAll('.option-card')[1]!.trigger('click')
    await wrapper.get('.note-input').setValue('新客活动')
    expect(post).not.toHaveBeenCalled()

    expertReviews.mockResolvedValue([
      { ...review, can_review: false, selected: 'b', phase: 'RUNNING', progress: { a: { phase: 'EXECUTING' } } },
    ])
    await wrapper.get('.confirm-primary-btn').trigger('click')
    await flushPromises()

    expect(post).toHaveBeenCalledWith('review/expert', { task_id: 'b', version, note: '新客活动' })
    expect(wrapper.get('.decision-card').text()).toContain('折扣')
    expect(wrapper.get('.track-list').text()).toContain('正在开发')
    expect(wrapper.find('.sticky-confirm-bar').exists()).toBe(false)
    expect(wrapper.emitted('decided')).toHaveLength(1)
    wrapper.unmount()
  })

  it('filters workspace queue, enforces read-only detail, and jumps to next pending item', async () => {
    expertReviews.mockResolvedValue([{ ...review, can_review: false }])
    const wrapper = mountQueue('all')
    await flushPromises()

    await wrapper.get('.sidebar-search-input').setValue('起步价')
    expect(wrapper.findAll('.queue-row')).toHaveLength(1)
    expect(wrapper.find('.sticky-confirm-bar').exists()).toBe(false)
    expect(wrapper.findAll('.option-card').every(card => card.attributes('aria-disabled') === 'true')).toBe(true)

    await wrapper.get('.next-link-btn').trigger('click')
    expect(wrapper.emitted('update:activeVersion')?.at(-1)).toEqual([otherVersion])
    wrapper.unmount()
  })

  it('clears the old decision while switching and ignores a late response', async () => {
    const wrapper = mountQueue()
    await flushPromises()
    await wrapper.findAll('.option-card')[1]!.trigger('click')
    await wrapper.get('.note-input').setValue('原事项草稿')
    let finish!: (rows: ExpertReview[]) => void
    expertReviews.mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
    await wrapper.findAll('.queue-row')[1]!.trigger('click')
    await flushPromises()
    expect(wrapper.find('.confirm-primary-btn').exists()).toBe(false)
    expect(wrapper.find('.option-card').exists()).toBe(false)
    await wrapper.findAll('.queue-row')[0]!.trigger('click')
    await flushPromises()
    finish([otherReview])
    await flushPromises()
    expect(wrapper.get('.question-title').text()).toBe(entry.question)
    expect(wrapper.get<HTMLInputElement>('.note-input').element.value).toBe('原事项草稿')
    expect(wrapper.findAll('.option-card')[1]!.attributes('aria-pressed')).toBe('true')
    expect(post).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('refuses mismatched response versions and never reuses the previous options after a failed request', async () => {
    const wrapper = mountQueue()
    await flushPromises()
    await wrapper.findAll('.queue-row')[1]!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('任务版本已变化')
    expect(wrapper.find('.confirm-primary-btn').exists()).toBe(false)
    expertReviews.mockRejectedValueOnce(new Error('offline'))
    await wrapper.findAll('.queue-row')[0]!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('暂时无法读取验收详情')
    expect(wrapper.find('.option-card').exists()).toBe(false)
    expect(post).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('never submits a frozen review and disables a valid selection while rechecking it', async () => {
    const wrapper = mountQueue()
    await flushPromises()
    await wrapper.findAll('.option-card')[0]!.trigger('click')
    expect(wrapper.get('.confirm-primary-btn').attributes('disabled')).toBeUndefined()
    let finish!: (rows: ExpertReview[]) => void
    expertReviews.mockReturnValueOnce(new Promise(resolve => { finish = resolve }))
    await wrapper.get('.refresh-icon-btn').trigger('click')
    await flushPromises()
    expect(wrapper.get('.confirm-primary-btn').attributes('disabled')).toBeDefined()
    finish([{ ...review, stale: true }])
    await flushPromises()
    expect(wrapper.get('.confirm-primary-btn').attributes('disabled')).toBeDefined()
    await wrapper.get('.confirm-primary-btn').trigger('click')
    expect(post).not.toHaveBeenCalled()
    wrapper.unmount()
  })

  it('clears the decision in empty groups and empty searches and restores the correct draft', async () => {
    const wrapper = mountQueue()
    await flushPromises()
    await wrapper.get('.note-input').setValue('待确认草稿')
    await wrapper.findAll('.group-tab-btn')[2]!.trigger('click')
    await flushPromises()
    expect(wrapper.text()).toContain('暂无记录')
    expect(wrapper.find('.sticky-confirm-bar').exists()).toBe(false)
    await wrapper.findAll('.group-tab-btn')[0]!.trigger('click')
    await flushPromises()
    expect(wrapper.get<HTMLInputElement>('.note-input').element.value).toBe('待确认草稿')
    await wrapper.get('.sidebar-search-input').setValue('无人匹配')
    await flushPromises()
    expect(wrapper.find('.sticky-confirm-bar').exists()).toBe(false)
    await wrapper.get('.sidebar-search-input').setValue('')
    await flushPromises()
    expect(wrapper.get('.question-title').text()).toBe(entry.question)
    wrapper.unmount()
  })

  it('switches scope to all when the next review belongs to another task', async () => {
    expertReviews.mockImplementation(async requested => [requested === otherVersion ? otherReview : review])
    const wrapper = mountQueue('task')
    await flushPromises()
    await wrapper.get('.next-link-btn').trigger('click')
    await flushPromises()
    expect(wrapper.find('.unified-review-layout').exists()).toBe(true)
    expect(wrapper.get('.scope-btn.is-active').text()).toContain('全部')
    expect(wrapper.get('.question-title').text()).toBe(otherEntry.question)
    expect(wrapper.get('.queue-row.is-active').text()).toContain(otherEntry.question)
    expect(wrapper.find('.joint-action-strip').exists()).toBe(false)
    expect(wrapper.emitted('update:activeVersion')).toEqual([[otherVersion]])
    await wrapper.findAll('.option-card')[0]!.trigger('click')
    await wrapper.get('.confirm-primary-btn').trigger('click')
    await flushPromises()
    expect(post).toHaveBeenCalledWith('review/expert', { task_id: 'c', version: otherVersion, note: '' })
    wrapper.unmount()
  })

  it('follows the selected review from pending to running to complete without changing the version', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] })
    const wrapper = mountQueue()
    try {
      await flushPromises()
      await wrapper.get('.option-card').trigger('click')
      list.mockResolvedValue([{ ...entry, phase: 'RUNNING' }, otherEntry])
      expertReviews.mockResolvedValue([{ ...review, can_review: false, selected: 'a', phase: 'RUNNING' }])
      await wrapper.get('.confirm-primary-btn').trigger('click')
      await flushPromises()
      expect(wrapper.get('.group-tab-btn.is-active').text()).toContain('跟进中')
      list.mockResolvedValue([{ ...entry, phase: 'DONE' }, otherEntry])
      expertReviews.mockResolvedValue([{ ...review, can_review: false, selected: 'a', phase: 'DONE' }])
      await vi.advanceTimersByTimeAsync(4500)
      await flushPromises()
      expect(wrapper.get('.group-tab-btn.is-active').text()).toContain('已结束')
      expect(wrapper.get('.question-title').text()).toBe(entry.question)
      expect(wrapper.find('.confirm-primary-btn').exists()).toBe(false)
      expect(post).toHaveBeenCalledTimes(1)
    } finally {
      wrapper.unmount()
      vi.useRealTimers()
    }
  })

  it('keeps a syntax-only result separate from business verification on both surfaces', async () => {
    const joint = {
      version: 'j1', snapshot_id: 's1', status: 'review', allow: false, accepted: false, participants: 3,
      paths: ['src/Coupon.ts'], checks: [{ label: 'owner', status: 'syntax_checked', count: 1 }],
    }
    const controller = { state: ref({ joint }) } as unknown as LocalCollaboration
    const card = mount(CollaborationJointCard, { props: { controller, workspaceId: 'w', taskId: 'a' } })
    const panel = mount(CollaborationReviewTab, { props: {
      scope: 'task', workspaceId: 'w', taskId: 'a', activeVersion: version, canReceiveReviewed: true, joint,
    } })
    await flushPromises()
    expect(card.text()).toContain('业务行为待确认')
    for (const wrapper of [card, panel]) {
      expect(wrapper.text()).toContain('仅检查了语法')
      expect(wrapper.text()).not.toContain('独立与联合校验均已通过')
      expect(wrapper.text()).not.toContain('联合验证通过')
      wrapper.unmount()
    }
  })

  it('renders an inline timeline joint card with task conflict entry and workspace overview link', async () => {
    const state = ref<CollaborationState>({
      snapshot_id: 's1',
      workspace_revision: 1,
      session_generation: 1,
      session_revision: 1,
      repository_set_digest: 'd',
      repositories: [],
      enabled: true,
      sync_phase: 'DELIVERY_PENDING',
      state_version: 1,
      lease_epoch: 1,
      binding_id: 'b1',
      input_snapshot_id: 's0',
      progress_snapshot_id: null,
      driver_connected: true,
      conflicts: [],
      joint: {
        version: 'j1',
        snapshot_id: 's1',
        status: 'expert_pending',
        allow: false,
        accepted: false,
        participants: 2,
        paths: ['src/Price.java'],
        checks: [],
        expert: { version, status: 'expert_pending' },
      },
    })
    const controller = {
      state,
      phase: computed(() => state.value.sync_phase),
      driver: ref(true),
      participating: ref(true),
      busy: ref(false),
      receiveReviewed: vi.fn(),
    } as unknown as LocalCollaboration

    const wrapper = mount(CollaborationJointCard, {
      props: { controller, workspaceId: 'w', taskId: 'a' },
    })
    await flushPromises()

    expect(wrapper.find('[data-testid="collaboration-joint-card"]').exists()).toBe(true)
    expect(wrapper.text()).toContain(entry.question)
    expect(wrapper.text()).toContain('工作区其他任务另有 1 项待你确认')

    await wrapper.get('.card-primary-btn').trigger('click')
    expect(wrapper.emitted('open-review')).toEqual([[version]])

    await wrapper.get('.ws-link-btn').trigger('click')
    expect(wrapper.emitted('open-workspace-reviews')).toHaveLength(1)

    // 校验通过后卡片静默隐藏
    state.value = {
      ...state.value,
      joint: {
        version: 'j2',
        snapshot_id: 's2',
        status: 'verified',
        allow: true,
        accepted: true,
        participants: 1,
        paths: [],
        checks: [],
      },
    }
    await flushPromises()
    expect(wrapper.find('[data-testid="collaboration-joint-card"]').exists()).toBe(false)
    wrapper.unmount()
  })

  it('renders merge delivery order flow across waiting, rebased ready, and isolated PR directory stages', async () => {
    const planBase = {
      version: 'd1',
      task: 't3',
      names: { t1: '承运 · 海岛加急费', t2: '会员 · 抵扣额度', t3: '保障 · 运输保费' },
      repositories: [
        {
          repository: 'repo-1',
          branch: 'pr-cold-1224',
          base: '11111111aaaa',
          target: '6f5d4434bbbb',
          tree: 'tree-abc',
          status: 'waiting',
          order: ['t1', 't2', 't3'],
          waiting: ['t1', 't2'],
          merged: [],
          files: ['settlement.py'],
          weights: { t1: 10, t2: 20, t3: 30 },
          edges: [['t1', 't3', 'freight'], ['t2', 't3', 'concession']] as [string, string, string][],
          trials: [
            { order: ['t1', 't2', 't3'], status: 'conflict' as const, at: 't2', tests: 'passed', files: ['settlement.py'] },
            { order: ['t1', 't3', 't2'], status: 'conflict' as const, at: 't3', tests: 'passed', files: ['settlement.py'] },
          ],
          tests: 'passed',
          limited: false,
        },
      ],
    }

    // 阶段 1：抽屉中完整呈现合入顺序、前置依赖，并可交互展开推演矩阵
    list.mockResolvedValue([])
    const drawer = mount(CollaborationReviewTab, {
      props: {
        scope: 'task',
        workspaceId: 'w',
        taskId: 't3',
        activeVersion: '',
        joint: {
          version: 'j-del-1',
          snapshot_id: 's1',
          status: 'order_conflict',
          allow: false,
          accepted: false,
          participants: 3,
          paths: ['settlement.py'],
          checks: [{ label: 'replay', status: 'passed', count: 1 }],
          delivery: { ...planBase, status: 'waiting' },
        },
      },
    })
    await flushPromises()
    expect(drawer.get('[data-testid="delivery-order"]').text()).toContain('建议第 3 / 3 顺位')
    expect(drawer.text()).toContain('freight')
    expect(drawer.find('.trials-list').exists()).toBe(false)
    await drawer.get('.trials-toggle-btn').trigger('click')
    expect(drawer.findAll('.trial-row')).toHaveLength(2)
    drawer.unmount()

    // 阶段 3：接收至本机后展示本地隔离目录条并支持一键打开目录
    const openDirectory = vi.fn()
    const card = mount(CollaborationJointCard, {
      props: {
        workspaceId: 'w',
        taskId: 't3',
        controller: {
          state: ref({
            sync_phase: 'READY',
            joint: {
              version: 'j-del-3',
              snapshot_id: 's3',
              status: 'review',
              allow: true,
              accepted: true,
              participants: 3,
              paths: ['settlement.py'],
              checks: [],
              delivery: {
                ...planBase,
                status: 'ready',
                repositories: [{
                  ...planBase.repositories[0]!,
                  status: 'ready',
                  waiting: [],
                  merged: ['t1', 't2'],
                  trials: [],
                }],
              },
            },
          }),
          local: ref({
            deliveries: {
              'repo-1': { target: 'f2d7d998', tree: 'tree-abc', path: '/tmp/pr', branch: 'pr/6c6d187c9f49cbae', snapshot: 's3' },
            },
          }),
          phase: computed(() => 'READY'),
          driver: ref(true),
          participating: ref(true),
          busy: ref(false),
          openDirectory,
        } as unknown as LocalCollaboration,
      },
    })
    await flushPromises()
    expect(card.text()).toContain('独立改动已接收至本机')
    expect(card.text()).toContain('本地隔离目录')
    expect(card.text()).toContain('pr/6c6d187c9f49cbae')
    expect(card.text()).not.toContain('提交 PR')
    await card.get('.pr-folder').trigger('click')
    expect(openDirectory).toHaveBeenCalledWith('repo-1')
    card.unmount()
  })

  it('peeks once per unresolved issue across turns, keeps hover, and respects the open drawer', async () => {
    vi.useFakeTimers()
    list.mockResolvedValue([])
    const anchor = document.createElement('button')
    document.body.appendChild(anchor)
    const state = ref<CollaborationState>({
      snapshot_id: 's1',
      workspace_revision: 1,
      session_generation: 1,
      session_revision: 1,
      repository_set_digest: 'd',
      repositories: [],
      enabled: true,
      sync_phase: 'DELIVERY_PENDING',
      state_version: 1,
      lease_epoch: 1,
      binding_id: 'b1',
      input_snapshot_id: 's0',
      progress_snapshot_id: null,
      driver_connected: true,
      conflicts: [],
      joint: {
        version: 'j-pop-1',
        snapshot_id: 's1',
        status: 'semantic_conflict',
        allow: false,
        accepted: false,
        participants: 2,
        paths: ['retry.ts'],
        checks: [{ label: 'joint_tests', status: 'failed', count: 1, failures: ['retry.test.ts failed'] }],
      },
    })
    const controller = {
      state,
      local: ref(null),
      phase: computed(() => state.value.sync_phase),
      driver: ref(true),
      participating: ref(true),
      busy: ref(false),
    } as unknown as LocalCollaboration

    const wrapper = mount(CollaborationJointPopover, {
      props: { controller, workspaceId: 'w-pop', taskId: 't-pop', anchorEl: anchor, drawerOpen: false },
    })
    try {
      await flushPromises()
      // 首次出现待处理状态自动轻吐 1 次，且有「知道了」按钮
      expect(document.querySelector('[data-testid="collaboration-anchor-popover"]')).not.toBeNull()
      const dismissBtn = document.querySelector('[data-testid="collaboration-popover-dismiss"]') as HTMLButtonElement
      expect(dismissBtn).not.toBeNull()

      // 点击「知道了」后收起
      dismissBtn.click()
      await flushPromises()
      expect(document.querySelector('[data-testid="collaboration-anchor-popover"]')).toBeNull()

      const peek = () => document.querySelector('[data-testid="collaboration-anchor-popover"]')
      const original = state.value.joint!
      state.value.joint = { ...original, version: 'recheck', status: 'pending' }
      await flushPromises()
      state.value.joint = { ...original, version: 'turn-2', snapshot_id: 's2' }
      await flushPromises()
      expect(peek()).toBeNull()

      // 悬停 180ms 后可速览，移出 220ms 后自动收起
      anchor.dispatchEvent(new MouseEvent('mouseenter'))
      vi.advanceTimersByTime(190)
      await flushPromises()
      expect(document.querySelector('[data-testid="collaboration-anchor-popover"]')).not.toBeNull()
      expect(document.querySelector('[data-testid="collaboration-popover-dismiss"]')).toBeNull()

      anchor.dispatchEvent(new MouseEvent('mouseleave'))
      vi.advanceTimersByTime(230)
      await flushPromises()
      expect(document.querySelector('[data-testid="collaboration-anchor-popover"]')).toBeNull()

      // 打开抽屉时悬停不弹出
      await wrapper.setProps({ drawerOpen: true })
      state.value.joint = { ...original, paths: ['another.ts'] }
      anchor.dispatchEvent(new MouseEvent('mouseenter'))
      vi.advanceTimersByTime(250)
      await flushPromises()
      expect(document.querySelector('[data-testid="collaboration-anchor-popover"]')).toBeNull()
      await wrapper.setProps({ drawerOpen: false })
      expect(peek()).toBeNull()
      state.value.joint = { ...original, status: 'review' }
      await flushPromises()
      expect(peek()).toBeNull()
      state.value.joint = { ...original, status: 'independent_failed' }
      await flushPromises()
      expect(peek()).not.toBeNull()
      vi.advanceTimersByTime(6600)
      await flushPromises()
      expect(peek()).toBeNull()
      state.value.sync_phase = 'READY'
      state.value.joint = { ...original, status: 'verified', allow: true }
      await flushPromises()
      state.value.joint = { ...original, status: 'independent_failed' }
      await flushPromises()
      expect(peek()).not.toBeNull()
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
      await flushPromises()
      expect(peek()).toBeNull()
    } finally {
      wrapper.unmount()
      anchor.remove()
      vi.useRealTimers()
    }
  })
})
