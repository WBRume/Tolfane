import type { ReviewCategory, ReviewEntry } from '@/types/collaboration'
import type { DashboardDioramaPayload, DioramaConflictOverlayItem, DioramaModuleItem, DioramaRepoItem } from '@/types/dashboardDiorama'

export function normalizeReviewPath(raw: string): string {
  return raw.replace(/\\/g, '/').replace(/^\/+/, '').trim()
}

export function shortReviewFileName(path: string): string {
  const normalized = normalizeReviewPath(path)
  return normalized.split('/').pop() || normalized
}

export function resolveReviewCategory(entry: ReviewEntry): ReviewCategory {
  if (entry.category) return entry.category
  if (/\.(md|markdown)$/i.test(entry.path)) return 'sentence'
  if (entry.line == null) return 'behavior'
  return 'line'
}

export function reviewCategoryLabel(category: ReviewCategory): string {
  switch (category) {
    case 'behavior':
      return '跨模块观测'
    case 'sentence':
      return '文档口径'
    case 'chapters':
      return '跨章节冲突'
    case 'mixed':
      return '代码与文档'
    default:
      return '行级互斥'
  }
}

export function isConflictOpenOrBlocked(phase: DioramaConflictOverlayItem['phase']): boolean {
  return phase === 'OPEN' || phase === 'BLOCKED' || phase === 'QUEUED' || phase === 'RUNNING'
}

/**
 * O(N) 纯内存映射：把工作区专家验收队列精准落点到白模仓库与模块建筑上，
 * 零 N+1 请求、零后端改动，兼顾有仓库 2.5D 白模与无仓库文档共写场景。
 */
export function mapReviewsToDioramaConflicts(
  entries: ReviewEntry[],
  payload: DashboardDioramaPayload | null,
): DioramaConflictOverlayItem[] {
  if (!entries.length) return []

  const moduleMeta = new Map<string, { repo: DioramaRepoItem; mod: DioramaModuleItem }>()
  const exactFileMap = new Map<string, string>()
  const repoModules: Array<{ repo: DioramaRepoItem; mod: DioramaModuleItem; slugPrefix: string; modPrefix: string }> = []
  const taskModuleMap = new Map<string, { primary: string[]; all: string[]; repos: string[] }>()

  if (payload) {
    for (const repo of payload.repos) {
      const slug = normalizeReviewPath(repo.slug || repo.name)
      for (const mod of repo.modules) {
        moduleMeta.set(mod.id, { repo, mod })
        const modPrefix = normalizeReviewPath(mod.name)
        repoModules.push({ repo, mod, slugPrefix: slug, modPrefix })
        for (const file of mod.files) {
          if (file.is_aggregate) continue
          const filePath = normalizeReviewPath(file.path)
          if (!filePath) continue
          if (!exactFileMap.has(filePath)) exactFileMap.set(filePath, mod.id)
          if (slug) {
            const withSlug = `${slug}/${filePath}`
            if (!exactFileMap.has(withSlug)) exactFileMap.set(withSlug, mod.id)
          }
        }
      }
    }

    for (const task of payload.tasks) {
      taskModuleMap.set(task.id, {
        primary: task.primary_modules ?? [],
        all: task.modules ?? [],
        repos: task.repos ?? [],
      })
    }
  }

  const findModuleByPath = (rawPath: string): string | null => {
    const clean = normalizeReviewPath(rawPath)
    if (!clean) return null
    const exact = exactFileMap.get(clean)
    if (exact) return exact

    let best: { id: string; score: number } | null = null
    for (const item of repoModules) {
      const stripped = item.slugPrefix && clean.startsWith(`${item.slugPrefix}/`)
        ? clean.slice(item.slugPrefix.length + 1)
        : clean
      if (!item.modPrefix || item.modPrefix === '.' || item.modPrefix === '(root)') continue
      if (stripped === item.modPrefix || stripped.startsWith(`${item.modPrefix}/`)) {
        const score = item.modPrefix.length + (stripped !== clean ? 200 : 0)
        if (!best || score > best.score) best = { id: item.mod.id, score }
      }
    }
    if (best) return best.id

    // 兜底：若路径首段命中某个仓库名/slug，选该仓库最活跃模块
    const firstSeg = clean.split('/')[0]
    const repoMatch = repoModules.find(item => item.slugPrefix === firstSeg || item.repo.name === firstSeg)
    return repoMatch?.mod.id ?? null
  }

  return entries.map((entry) => {
    const taskIds = Array.from(new Set([entry.anchor, ...Object.keys(entry.tasks || {})].filter(Boolean)))
    const category = resolveReviewCategory(entry)
    const modSet = new Set<string>()
    const repoSet = new Set<string>()

    const pathMod = findModuleByPath(entry.path)
    if (pathMod) modSet.add(pathMod)

    const anchorInfo = taskModuleMap.get(entry.anchor)
    for (const mid of anchorInfo?.primary ?? []) {
      if (moduleMeta.has(mid)) modSet.add(mid)
    }
    for (const tid of taskIds) {
      const info = taskModuleMap.get(tid)
      if (!info) continue
      const picks = info.primary.length ? info.primary : info.all.slice(0, 2)
      for (const mid of picks) {
        if (moduleMeta.has(mid)) modSet.add(mid)
      }
      for (const rid of info.repos) repoSet.add(rid)
    }

    const moduleIds = Array.from(modSet)
    const primaryModuleId = pathMod ?? moduleIds[0] ?? null
    for (const mid of moduleIds) {
      const meta = moduleMeta.get(mid)
      if (meta) repoSet.add(meta.repo.id)
    }

    const primaryMeta = primaryModuleId ? moduleMeta.get(primaryModuleId) : undefined
    const secondaryMeta = moduleIds.length > 1 ? moduleMeta.get(moduleIds[1]) : undefined
    const repoName = primaryMeta?.repo.name ?? ''
    const moduleName = primaryMeta
      ? (secondaryMeta && secondaryMeta.mod.id !== primaryMeta.mod.id
          ? `${primaryMeta.mod.name} ↔ ${secondaryMeta.mod.name}`
          : primaryMeta.mod.name)
      : ''

    return {
      version: entry.version,
      anchor: entry.anchor,
      question: entry.question,
      path: entry.path,
      shortFile: shortReviewFileName(entry.path),
      line: entry.line,
      phase: entry.phase,
      mine: entry.mine,
      category,
      categoryLabel: reviewCategoryLabel(category),
      tasks: entry.tasks || {},
      taskIds,
      primaryModuleId,
      moduleIds,
      repoIds: Array.from(repoSet),
      repoName,
      moduleName,
    }
  })
}
