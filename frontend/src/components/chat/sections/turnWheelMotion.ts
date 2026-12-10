import { onScopeDispose, readonly, shallowRef } from 'vue'

export const TICK_RADIUS = 5
export const DRUM_HEIGHT = 152

const DRUM_ARC_RADIUS = 68
const DRUM_MAX_SLOTS = 6.35
const MAX_VISUAL_OFFSET = 3.2

// D1 · 精密表盘：机械表冠棘轮阻尼参数（干脆利落、带极细腻落位回弹感）
const SPRING_STIFFNESS = 350
const SPRING_DAMPING = 25
const VELOCITY_KICK = 1.9
const EDGE_KICK = 4.8
const SETTLE_THRESHOLD = 0.0025

// 协作者色板按最大色相区分度排序：在常见 2–5 人协作中优先落入绿/玫红/紫/琥珀，
// 与个人专属天空蓝高度拉开距离，避免相邻暖色或哈希碰撞导致难以区分。
export const COLLABORATOR_PALETTE = [
  '#10b981', // Emerald 翡翠绿
  '#f43f5e', // Rose 玫瑰红
  '#8b5cf6', // Violet 紫罗兰
  '#f59e0b', // Amber 琥珀橙
  '#14b8a6', // Teal 青碧
  '#ec4899', // Pink 洋红粉
  '#6366f1', // Indigo 靛青
  '#84cc16', // Lime 亮草绿
] as const

export const SELF_TURN_COLOR = 'var(--color-primary-500, var(--el-color-primary))'

export interface TickProjection {
  x: number
  y: number
  rotate: number
  width: number
  opacity: number
  scaleY: number
  depth: number
}

function hashAuthorId(authorId: string): number {
  let hash = 0
  for (const char of authorId) {
    hash = (hash * 31 + char.charCodeAt(0)) >>> 0
  }
  return hash
}

/**
 * 创建会话级去重色槽分配器：
 * - 自己固定使用品牌主色（天空蓝）；
 * - 协作者数量 ≤ 色板容量时保证 100% 互不撞色，并优先使用高对比主色相；
 * - 已分配过的协作者在后续翻页加载中保持颜色稳定不跳变；
 * - 超出色板容量时按最少占用优先 + 哈希均匀分配。
 */
export function createTurnColorAssigner() {
  const assigned = new Map<string, number>()
  const counts = new Array<number>(COLLABORATOR_PALETTE.length).fill(0)
  let boundUserId = ''

  function sync(authorIds: Iterable<string>, userId: string) {
    if (userId !== boundUserId) {
      assigned.clear()
      counts.fill(0)
      boundUserId = userId
    }

    const unseen = new Set<string>()
    for (const id of authorIds) {
      if (!id || id === userId || assigned.has(id)) continue
      unseen.add(id)
    }
    if (!unseen.size) return

    // 同一批新出现的协作者按字典序稳定分配，确保刷新结果确定一致
    const sorted = Array.from(unseen).sort()
    for (const id of sorted) {
      const minCount = Math.min(...counts)
      let chosen = -1
      if (minCount === 0) {
        // 尚有未使用色槽：按最大区分度顺序依次领取，确保人少时色差最大
        chosen = counts.indexOf(0)
      } else {
        // 全部色槽已被占用：从最少使用集合中按哈希稳定挑选
        const candidates: number[] = []
        for (let i = 0; i < counts.length; i++) {
          if (counts[i] === minCount) candidates.push(i)
        }
        chosen = candidates[hashAuthorId(id) % candidates.length]!
      }
      assigned.set(id, chosen)
      counts[chosen]! += 1
    }
  }

  function resolve(authorId: string, userId: string): string {
    if (authorId === userId) return SELF_TURN_COLOR
    if (userId !== boundUserId || !assigned.has(authorId)) {
      sync([authorId], userId)
    }
    const slot = assigned.get(authorId)
    if (slot === undefined) {
      return COLLABORATOR_PALETTE[hashAuthorId(authorId) % COLLABORATOR_PALETTE.length]!
    }
    return COLLABORATOR_PALETTE[slot]!
  }

  function reset() {
    assigned.clear()
    counts.fill(0)
    boundUserId = ''
  }

  return { sync, resolve, reset }
}

export function resolveTurnColor(authorId: string, userId: string): string {
  if (authorId === userId) return SELF_TURN_COLOR
  return COLLABORATOR_PALETTE[hashAuthorId(authorId) % COLLABORATOR_PALETTE.length]!
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value))
}

/**
 * 计算 D1 精密表盘单条刻度的左凸微弧坐标、切线倾角、纺锤长度与悬停法线轻探。
 */
export function computeDialProjection(
  slotOffset: number,
  visualOffset: number,
  hoveredOffset: number | null,
): TickProjection {
  const f = slotOffset + visualOffset
  const absF = Math.abs(f)
  const normalized = clamp(f / DRUM_MAX_SLOTS, -1, 1)
  const theta = normalized * (Math.PI / 2)
  const depth = Math.max(0, Math.cos(theta))
  const y = Math.sin(theta) * DRUM_ARC_RADIUS

  // 左凸微弧排布：中心略探向左，上下两极沿圆弧优雅向右收回并带自然切线倾角
  const arcCurve = 1 - Math.cos(normalized * 1.25)
  let x = arcCurve * 11 - 3.5
  const rotate = -normalized * 10.5

  const taper = Math.pow(Math.max(0, 1 - absF / 6.0), 1.18)
  let width = 6 + 13 * taper

  // 指针悬停时沿弧面法线向左轻探并带动邻近刻度鱼眼微伸长
  if (hoveredOffset !== null) {
    const dist = Math.abs(f - hoveredOffset)
    if (dist < 1.85) {
      const wave = Math.exp(-dist * dist * 1.15)
      width += 3.6 * wave
      x -= 2.6 * wave
    }
  }

  const opacity = absF >= 6.2 ? 0 : Math.pow(depth, 1.12)
  const scaleY = 0.75 + 0.25 * depth

  return {
    x: Number(x.toFixed(2)),
    y: Number(y.toFixed(2)),
    rotate: Number(rotate.toFixed(2)),
    width: Number(Math.min(22.5, width).toFixed(2)),
    opacity: Number(opacity.toFixed(3)),
    scaleY: Number(scaleY.toFixed(3)),
    depth: Number(depth.toFixed(3)),
  }
}

function prefersReducedMotion(): boolean {
  return typeof window !== 'undefined'
    && typeof window.matchMedia === 'function'
    && Boolean(window.matchMedia('(prefers-reduced-motion: reduce)')?.matches)
}

/**
 * 机械表冠棘轮物理控制器：
 * - 逻辑 pivot 同步切换，保证键盘/分页/单测零延迟；
 * - 视觉相位 visualOffset 通过弹簧阻尼 60fps 收敛，静止时零帧回调开销。
 */
export function useTurnWheelMotion() {
  const _visualOffset = shallowRef(0)
  const _isAnimating = shallowRef(false)
  let velocity = 0
  let frameId = 0
  let lastTime = 0

  function stopFrame() {
    if (frameId && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(frameId)
    }
    frameId = 0
    lastTime = 0
  }

  function stepFrame(now: number) {
    frameId = 0
    const dt = lastTime ? Math.min((now - lastTime) / 1000, 0.04) : 1 / 60
    lastTime = now

    const x = _visualOffset.value
    const acceleration = -SPRING_STIFFNESS * x - SPRING_DAMPING * velocity
    velocity += acceleration * dt
    const next = x + velocity * dt

    if (Math.abs(next) < SETTLE_THRESHOLD && Math.abs(velocity) < SETTLE_THRESHOLD) {
      _visualOffset.value = 0
      velocity = 0
      _isAnimating.value = false
      lastTime = 0
      return
    }

    _visualOffset.value = next
    frameId = requestAnimationFrame(stepFrame)
  }

  function ensureRunning() {
    if (frameId || typeof requestAnimationFrame !== 'function') return
    _isAnimating.value = true
    lastTime = 0
    frameId = requestAnimationFrame(stepFrame)
  }

  function spin(deltaSlots: number) {
    if (!deltaSlots || prefersReducedMotion()) return
    _visualOffset.value = clamp(_visualOffset.value + deltaSlots, -MAX_VISUAL_OFFSET, MAX_VISUAL_OFFSET)
    velocity = clamp(velocity - deltaSlots * VELOCITY_KICK, -18, 18)
    ensureRunning()
  }

  function bumpEdge(direction: -1 | 1) {
    if (prefersReducedMotion()) return
    velocity = clamp(velocity - direction * EDGE_KICK, -8, 8)
    ensureRunning()
  }

  function reset() {
    stopFrame()
    _visualOffset.value = 0
    velocity = 0
    _isAnimating.value = false
  }

  onScopeDispose(reset)

  return {
    visualOffset: readonly(_visualOffset),
    isAnimating: readonly(_isAnimating),
    spin,
    bumpEdge,
    reset,
  }
}
