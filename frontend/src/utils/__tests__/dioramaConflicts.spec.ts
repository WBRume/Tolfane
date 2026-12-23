import { describe, expect, it } from 'vitest'
import { mapReviewsToDioramaConflicts } from '../dioramaConflicts'
import type { ReviewEntry } from '@/types/collaboration'
import type { DashboardDioramaPayload } from '@/types/dashboardDiorama'

function makePayload(): DashboardDioramaPayload {
  return {
    workspace_id: 'ws-1',
    workspace_name: 'TraceForge',
    days: 30,
    date_range: ['2026-12-20', '2026-12-23'],
    has_repositories: true,
    total_loc: 4200,
    total_files: 30,
    total_modules: 3,
    total_commits: 18,
    repos: [
      {
        id: 'repo-billing',
        name: 'billing-api',
        slug: 'billing-api',
        branch: 'main',
        state: 'READY',
        color: '#0284c7',
        loc: 2800,
        file_count: 20,
        module_count: 2,
        available: true,
        modules: [
          {
            id: 'repo-billing::src/pricing',
            repo_id: 'repo-billing',
            name: 'src/pricing',
            loc: 1600,
            file_count: 10,
            commits: 9,
            added: 200,
            deleted: 40,
            recent_commits: [],
            files: [
              {
                path: 'src/pricing/engine.ts',
                name: 'engine.ts',
                loc: 420,
                lang: 'ts',
                commits: 5,
                added: 120,
                deleted: 20,
                last_date: '2026-12-23',
                is_aggregate: false,
                file_count: 1,
              },
            ],
          },
          {
            id: 'repo-billing::src/coupons',
            repo_id: 'repo-billing',
            name: 'src/coupons',
            loc: 1200,
            file_count: 10,
            commits: 6,
            added: 110,
            deleted: 15,
            recent_commits: [],
            files: [],
          },
        ],
      },
    ],
    members: [
      { id: 'u1', display_name: '林晨', role: 'OWNER', color: '#0284c7' },
    ],
    tasks: [
      {
        id: 'task-a',
        name: '首单九折叠加策略',
        status: 'AWAITING_INPUT',
        task_type: 'DEVELOPMENT',
        creator_id: 'u1',
        creator_name: '林晨',
        requirement_ids: [],
        requirement_titles: [],
        repos: ['repo-billing'],
        modules: ['repo-billing::src/pricing'],
        primary_modules: ['repo-billing::src/pricing'],
        files: [],
        added: 80,
        deleted: 12,
        updated_at: '2026-12-23T08:00:00Z',
      },
      {
        id: 'task-b',
        name: '新人免运费券延期',
        status: 'RUNNING',
        task_type: 'DEVELOPMENT',
        creator_id: 'u1',
        creator_name: '林晨',
        requirement_ids: [],
        requirement_titles: [],
        repos: ['repo-billing'],
        modules: ['repo-billing::src/coupons'],
        primary_modules: ['repo-billing::src/coupons'],
        files: [],
        added: 60,
        deleted: 8,
        updated_at: '2026-12-23T09:00:00Z',
      },
    ],
    timeline: [],
    generated_at: '2026-12-23T10:00:00Z',
  }
}

describe('mapReviewsToDioramaConflicts', () => {
  it('精确匹配文件路径、带仓库前缀路径与目录前缀，并聚合跨模块任务落点', () => {
    const entries: ReviewEntry[] = [
      {
        version: 'v-exact',
        anchor: 'task-a',
        question: '首单能否叠加九折与满减？',
        path: 'src/pricing/engine.ts',
        line: 42,
        phase: 'OPEN',
        mine: true,
        category: 'line',
        tasks: { 'task-a': '首单九折叠加策略', 'task-b': '新人免运费券延期' },
      },
      {
        version: 'v-prefix',
        anchor: 'task-b',
        question: '取消首单后免运费券是否自动退回？',
        path: 'billing-api/src/coupons/rules/refund.ts',
        line: 88,
        phase: 'BLOCKED',
        mine: false,
        tasks: { 'task-b': '新人免运费券延期' },
      },
      {
        version: 'v-md',
        anchor: 'task-a',
        question: '「送达承诺」有多种写法，最终应如何表述？',
        path: 'docs/履约说明.md',
        line: 3,
        phase: 'OPEN',
        mine: true,
        tasks: { 'task-a': '首单九折叠加策略' },
      },
    ]

    const mapped = mapReviewsToDioramaConflicts(entries, makePayload())
    expect(mapped).toHaveLength(3)

    expect(mapped[0]).toMatchObject({
      version: 'v-exact',
      shortFile: 'engine.ts',
      primaryModuleId: 'repo-billing::src/pricing',
      moduleIds: ['repo-billing::src/pricing', 'repo-billing::src/coupons'],
      repoName: 'billing-api',
      moduleName: 'src/pricing ↔ src/coupons',
      categoryLabel: '行级互斥',
    })

    expect(mapped[1]).toMatchObject({
      version: 'v-prefix',
      shortFile: 'refund.ts',
      primaryModuleId: 'repo-billing::src/coupons',
      moduleIds: ['repo-billing::src/coupons'],
      categoryLabel: '行级互斥',
    })

    // MD 文件路径无匹配模块，自动回落到关联任务的 primary_modules
    expect(mapped[2]).toMatchObject({
      version: 'v-md',
      shortFile: '履约说明.md',
      category: 'sentence',
      categoryLabel: '文档口径',
      primaryModuleId: 'repo-billing::src/pricing',
    })
  })

  it('无仓库场景下安全降级，不丢失任务映射与文件展示', () => {
    const repoless: DashboardDioramaPayload = {
      ...makePayload(),
      has_repositories: false,
      repos: [],
    }
    const entries: ReviewEntry[] = [
      {
        version: 'v-doc',
        anchor: 'task-a',
        question: '生鲜履约时限统一为几小时？',
        path: '履约规范.md',
        line: 3,
        phase: 'OPEN',
        mine: true,
        category: 'sentence',
        tasks: { 'task-a': '客服口径同步', 'task-b': '仓配口径同步' },
      },
    ]
    const mapped = mapReviewsToDioramaConflicts(entries, repoless)
    expect(mapped[0]).toMatchObject({
      version: 'v-doc',
      shortFile: '履约规范.md',
      primaryModuleId: null,
      moduleIds: [],
      taskIds: ['task-a', 'task-b'],
      categoryLabel: '文档口径',
    })
  })
})
