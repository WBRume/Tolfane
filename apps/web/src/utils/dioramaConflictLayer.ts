import type {
  DioramaConflictOverlayItem,
  DioramaMemberItem,
  DioramaTaskItem,
} from '@/types/dashboardDiorama'
import { clamp, roundRectPath, type Point2D, type ProjectedPoint, type RectBox } from './dioramaGeometry'

export interface ConflictRoofPoint {
  x: number
  y: number
}

export interface ConflictPinHit {
  version: string
  moduleId: string
  x1: number
  y1: number
  x2: number
  y2: number
}

export interface ConflictRoofFrameTarget {
  id: string
  x: number
  y: number
  w: number
  h: number
  topZ: number
  dimmed: boolean
}

const CANVAS_MONO_CJK = '"JetBrains Mono Variable", "JetBrains Mono", Consolas, "HarmonyOS Sans SC", "PingFang SC", "Microsoft YaHei", monospace'

function conflictAccent(phase: DioramaConflictOverlayItem['phase']): {
  accent: string
  soft: string
  glow: string
  tint: string
} {
  if (phase === 'BLOCKED') {
    return {
      accent: '#e11d48',
      soft: '#fff1f2',
      glow: 'rgba(225, 29, 72, 0.16)',
      tint: 'rgba(225, 29, 72, 0.11)',
    }
  }
  if (phase === 'DONE') {
    return {
      accent: '#059669',
      soft: '#ecfdf5',
      glow: 'rgba(16, 185, 129, 0.16)',
      tint: 'rgba(16, 185, 129, 0.10)',
    }
  }
  if (phase === 'RUNNING' || phase === 'QUEUED') {
    return {
      accent: '#0284c7',
      soft: '#f0f9ff',
      glow: 'rgba(2, 132, 199, 0.16)',
      tint: 'rgba(2, 132, 199, 0.10)',
    }
  }
  return {
    accent: '#d97706',
    soft: '#fffbeb',
    glow: 'rgba(217, 119, 6, 0.18)',
    tint: 'rgba(217, 119, 6, 0.11)',
  }
}

export function groupActiveConflictsByModule(
  conflicts: DioramaConflictOverlayItem[],
): Map<string, DioramaConflictOverlayItem[]> {
  const byModule = new Map<string, DioramaConflictOverlayItem[]>()
  for (const item of conflicts) {
    if (!item.primaryModuleId) continue
    if (item.phase === 'DONE' || item.phase === 'EXPIRED') continue
    const list = byModule.get(item.primaryModuleId) ?? []
    list.push(item)
    byModule.set(item.primaryModuleId, list)
  }
  return byModule
}

function pickPriorityConflict(group: DioramaConflictOverlayItem[]): DioramaConflictOverlayItem {
  return group.find(c => c.phase === 'BLOCKED')
    ?? group.find(c => c.phase === 'OPEN' && c.mine)
    ?? group[0]
}

/**
 * 方案 B · 地空分层（地层：建筑屋面测绘线框 + 屋顶前角贴面微标）：
 * - 在屋顶表面内缩绘制精密等轴测测绘线框，不增加任何空中细杆；
 * - 前角微标自动跟随 Q/E 视角旋转贴于屏幕最靠前的屋顶尖角，彻底与空中成员叠层物理隔离；
 * - 零动画空转，在深度排序阶段紧随对应建筑绘制，天然服从前景楼体遮挡关系。
 */
export function drawConflictRoofFrame(
  ctx: CanvasRenderingContext2D,
  project: (wx: number, wy: number, wz: number) => ProjectedPoint,
  target: ConflictRoofFrameTarget,
  group: DioramaConflictOverlayItem[],
): ConflictPinHit | null {
  if (!group.length) return null
  const priorityItem = pickPriorityConflict(group)
  const palette = conflictAccent(priorityItem.phase)

  const inset = Math.min(4.8, target.w * 0.16, target.h * 0.16)
  const z = target.topZ + 0.35
  const c0 = project(target.x + inset, target.y + inset, z)
  const c1 = project(target.x + target.w - inset, target.y + inset, z)
  const c2 = project(target.x + target.w - inset, target.y + target.h - inset, z)
  const c3 = project(target.x + inset, target.y + target.h - inset, z)
  const corners: Point2D[] = [c0, c1, c2, c3]

  // 选取屏幕最靠前（y 最大）的内缩屋顶角点落放贴面徽标，旋转视角后始终朝前清晰可读
  let frontCorner = corners[0]
  for (let i = 1; i < corners.length; i++) {
    if (corners[i].y > frontCorner.y) frontCorner = corners[i]
  }

  ctx.save()
  if (target.dimmed) ctx.globalAlpha = 0.28

  // 屋面轻语义底色 + 精密内缩测绘边线
  ctx.beginPath()
  ctx.moveTo(c0.x, c0.y)
  ctx.lineTo(c1.x, c1.y)
  ctx.lineTo(c2.x, c2.y)
  ctx.lineTo(c3.x, c3.y)
  ctx.closePath()
  ctx.fillStyle = palette.tint
  ctx.fill()
  ctx.strokeStyle = palette.accent
  ctx.lineWidth = 1.45
  ctx.stroke()

  // 前檐尖角贴面微点 / 多冲突计数圆标（无竖杆）
  const fx = frontCorner.x
  const fy = frontCorner.y - 1
  const hasMulti = group.length > 1
  const r = hasMulti ? 6.8 : 4.6

  ctx.beginPath()
  ctx.arc(fx, fy, r, 0, Math.PI * 2)
  ctx.fillStyle = palette.accent
  ctx.shadowColor = 'rgba(15, 23, 42, 0.18)'
  ctx.shadowBlur = 5
  ctx.shadowOffsetY = 1.5
  ctx.fill()
  ctx.shadowColor = 'transparent'
  ctx.lineWidth = 1.6
  ctx.strokeStyle = '#ffffff'
  ctx.stroke()

  if (hasMulti) {
    ctx.font = `700 8px ${CANVAS_MONO_CJK}`
    ctx.fillStyle = '#ffffff'
    ctx.textAlign = 'center'
    ctx.textBaseline = 'middle'
    ctx.fillText(group.length > 9 ? '9+' : String(group.length), fx, fy + 0.5)
  }
  ctx.restore()

  return {
    version: priorityItem.version,
    moduleId: target.id,
    x1: fx - 12,
    y1: fy - 12,
    x2: fx + 12,
    y2: fy + 12,
  }
}

/**
 * 仅在聚焦/悬停跨模块冲突时绘制的弧形天桥（复刻主引擎 drawSkyBridges 视觉语言）。
 */
export function drawConflictSkyBridge(
  ctx: CanvasRenderingContext2D,
  conflict: DioramaConflictOverlayItem,
  roofCoords: Map<string, ConflictRoofPoint>,
  arcPhase: number,
): void {
  const pts = conflict.moduleIds
    .map(id => roofCoords.get(id))
    .filter((pt): pt is ConflictRoofPoint => Boolean(pt))
  if (pts.length < 2) return

  const palette = conflictAccent(conflict.phase)
  ctx.save()
  const anchor = pts[0]
  for (let i = 1; i < pts.length; i++) {
    const target = pts[i]
    const mx = (anchor.x + target.x) / 2
    const my = Math.min(anchor.y, target.y) - Math.max(48, Math.hypot(target.x - anchor.x, target.y - anchor.y) * 0.26)

    ctx.beginPath()
    ctx.moveTo(anchor.x, anchor.y)
    ctx.quadraticCurveTo(mx, my, target.x, target.y)
    ctx.strokeStyle = palette.glow
    ctx.lineWidth = 5
    ctx.stroke()

    ctx.beginPath()
    ctx.moveTo(anchor.x, anchor.y)
    ctx.quadraticCurveTo(mx, my, target.x, target.y)
    ctx.strokeStyle = palette.accent
    ctx.lineWidth = 1.8
    ctx.setLineDash([6, 4])
    ctx.lineDashOffset = -arcPhase
    ctx.stroke()
    ctx.setLineDash([])

    for (const pt of [anchor, target]) {
      ctx.beginPath()
      ctx.arc(pt.x, pt.y, 4, 0, Math.PI * 2)
      ctx.fillStyle = '#ffffff'
      ctx.fill()
      ctx.lineWidth = 2
      ctx.strokeStyle = palette.accent
      ctx.stroke()
    }
  }
  ctx.restore()
}

/**
 * 单条冲突聚焦/悬停态下的防遮挡屋顶定位胶囊。
 */
export function drawConflictFocusCallout(
  ctx: CanvasRenderingContext2D,
  activeConflict: DioramaConflictOverlayItem,
  roofCoords: Map<string, ConflictRoofPoint>,
  stageWidth: number,
  stageHeight: number,
  plaqueBoxes: RectBox[],
): ConflictPinHit[] {
  if (!activeConflict.primaryModuleId) return []
  const rc = roofCoords.get(activeConflict.primaryModuleId)
  if (!rc) return []

  const placed = plaqueBoxes.slice()
  const collidesAny = (x: number, y: number, w: number, h: number) =>
    placed.some(pb => !(x + w + 4 < pb.x1 || x - 4 > pb.x2 || y + h + 3 < pb.y1 || y - 3 > pb.y2))

  const palette = conflictAccent(activeConflict.phase)
  const label = `${activeConflict.shortFile}${activeConflict.line == null ? '' : ':' + activeConflict.line} · ${activeConflict.categoryLabel}`
  ctx.save()
  ctx.font = `600 11px ${CANVAS_MONO_CJK}`
  const tw = ctx.measureText(label).width + 22
  const th = 23
  const baseLx = clamp(rc.x - tw / 2, 10, Math.max(10, stageWidth - tw - 10))
  const baseLy = clamp(rc.y - th - 18, 46, Math.max(46, stageHeight - th - 36))

  let lx = baseLx
  let ly = baseLy
  const offsets: Array<[number, number]> = [[0, 0], [0, -28], [44, -22], [-44, -22], [0, 20]]
  for (const [ox, oy] of offsets) {
    const cx = clamp(baseLx + ox, 10, Math.max(10, stageWidth - tw - 10))
    const cy = clamp(baseLy + oy, 46, Math.max(46, stageHeight - th - 36))
    if (!collidesAny(cx, cy, tw, th)) {
      lx = cx
      ly = cy
      break
    }
  }

  const stemX = clamp(rc.x, lx + 12, lx + tw - 12)
  ctx.beginPath()
  ctx.moveTo(rc.x, rc.y - 2)
  ctx.lineTo(stemX, ly + th)
  ctx.strokeStyle = palette.accent
  ctx.lineWidth = 1.25
  ctx.stroke()

  roundRectPath(ctx, lx, ly, tw, th, th / 2)
  ctx.fillStyle = palette.accent
  ctx.shadowColor = 'rgba(15, 23, 42, 0.18)'
  ctx.shadowBlur = 10
  ctx.shadowOffsetY = 2
  ctx.fill()
  ctx.shadowColor = 'transparent'

  ctx.beginPath()
  ctx.arc(lx + 9, ly + th / 2, 3, 0, Math.PI * 2)
  ctx.fillStyle = '#ffffff'
  ctx.fill()

  ctx.fillStyle = '#ffffff'
  ctx.textAlign = 'left'
  ctx.textBaseline = 'middle'
  ctx.fillText(label, lx + 16, ly + th / 2 + 0.5)
  ctx.restore()

  return [{
    version: activeConflict.version,
    moduleId: activeConflict.primaryModuleId,
    x1: lx - 2,
    y1: ly - 2,
    x2: lx + tw + 2,
    y2: ly + th + 2,
  }]
}

/**
 * 方案 B · 空中层（单杆紧凑叠层成员锚点）：
 * 无论同楼有 1 位还是多位成员并行，每栋楼永远仅立 1 根居中严格 90° 垂直细杆，
 * 彻底杜绝窄楼溢出与多杆杂乱，超出 2 位时在右侧附轻量 +N 圆形计数尾标。
 */
export function drawStackedMemberPins(
  ctx: CanvasRenderingContext2D,
  roofCoords: Map<string, ConflictRoofPoint>,
  pinsByMod: Map<string, Array<{ member: DioramaMemberItem; task: DioramaTaskItem }>>,
): void {
  ctx.save()
  for (const [mid, list] of pinsByMod.entries()) {
    const rc = roofCoords.get(mid)
    if (!rc || !list.length) continue
    const visible = list.slice(0, 2)
    const overflow = list.length - visible.length
    const hasOverflow = overflow > 0
    const itemCount = visible.length + (hasOverflow ? 1 : 0)
    const isSingle = itemCount === 1
    const outerR = isSingle ? 11.5 : 10
    const innerR = isSingle ? 9.5 : 8.4
    const step = isSingle ? 0 : 14.5
    const span = (itemCount - 1) * step
    const py = rc.y - 24

    // 单根居中严格垂直细杆
    ctx.beginPath()
    ctx.moveTo(rc.x, rc.y - 2)
    ctx.lineTo(rc.x, py + outerR - 1.5)
    ctx.strokeStyle = 'rgba(15, 23, 42, 0.25)'
    ctx.lineWidth = 1
    ctx.stroke()

    // 整体柔和投影底座
    ctx.save()
    ctx.shadowColor = 'rgba(15, 23, 42, 0.16)'
    ctx.shadowBlur = 8
    ctx.shadowOffsetY = 2
    for (let idx = 0; idx < itemCount; idx++) {
      const px = rc.x - span / 2 + idx * step
      ctx.beginPath()
      ctx.arc(px, py, outerR, 0, Math.PI * 2)
      ctx.fillStyle = '#ffffff'
      ctx.fill()
    }
    ctx.restore()

    // 叠层绘制前 2 位成员头像
    visible.forEach((entry, idx) => {
      const px = rc.x - span / 2 + idx * step

      ctx.beginPath()
      ctx.arc(px, py, outerR, 0, Math.PI * 2)
      ctx.fillStyle = '#ffffff'
      ctx.fill()

      ctx.beginPath()
      ctx.arc(px, py, innerR, 0, Math.PI * 2)
      ctx.fillStyle = '#f0f9ff'
      ctx.fill()
      ctx.lineWidth = 1.35
      ctx.strokeStyle = entry.member.color
      ctx.stroke()

      const initial = (entry.member.display_name || '?').trim().slice(0, 1).toLocaleUpperCase()
      ctx.font = `700 ${isSingle ? 9.5 : 8.8}px "HarmonyOS Sans SC", -apple-system, BlinkMacSystemFont, "PingFang SC", sans-serif`
      ctx.fillStyle = entry.member.color
      ctx.textAlign = 'center'
      ctx.textBaseline = 'middle'
      ctx.fillText(initial, px, py + 0.5)

      if (entry.task.status === 'RUNNING') {
        const dotOffset = isSingle ? 8 : 6.6
        ctx.beginPath()
        ctx.arc(px + dotOffset, py - dotOffset, isSingle ? 3 : 2.5, 0, Math.PI * 2)
        ctx.fillStyle = '#10b981'
        ctx.fill()
        ctx.lineWidth = 1.15
        ctx.strokeStyle = '#ffffff'
        ctx.stroke()
      }
    })

    // 3 位及以上成员：右侧附紧凑 +N 圆形计数尾标
    if (hasOverflow) {
      const px = rc.x - span / 2 + visible.length * step
      ctx.beginPath()
      ctx.arc(px, py, outerR, 0, Math.PI * 2)
      ctx.fillStyle = '#ffffff'
      ctx.fill()

      ctx.beginPath()
      ctx.arc(px, py, innerR, 0, Math.PI * 2)
      ctx.fillStyle = '#f1f5f9'
      ctx.fill()
      ctx.lineWidth = 1.2
      ctx.strokeStyle = '#94a3b8'
      ctx.stroke()

      ctx.font = `700 8px ${CANVAS_MONO_CJK}`
      ctx.fillStyle = '#475569'
      ctx.textAlign = 'center'
      ctx.textBaseline = 'middle'
      ctx.fillText(overflow > 9 ? '9+' : `+${overflow}`, px, py + 0.5)
    }
  }
  ctx.restore()
}
