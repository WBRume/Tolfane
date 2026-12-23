import type { DioramaConflictOverlayItem } from '@/types/dashboardDiorama'
import { clamp, roundRectPath, type RectBox } from './dioramaGeometry'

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

const CANVAS_MONO_CJK = '"JetBrains Mono Variable", "JetBrains Mono", Consolas, "HarmonyOS Sans SC", "PingFang SC", "Microsoft YaHei", monospace'

function conflictAccent(phase: DioramaConflictOverlayItem['phase']): {
  accent: string
  soft: string
  glow: string
} {
  if (phase === 'BLOCKED') {
    return { accent: '#e11d48', soft: '#fff1f2', glow: 'rgba(225, 29, 72, 0.16)' }
  }
  if (phase === 'DONE') {
    return { accent: '#059669', soft: '#ecfdf5', glow: 'rgba(16, 185, 129, 0.16)' }
  }
  if (phase === 'RUNNING' || phase === 'QUEUED') {
    return { accent: '#0284c7', soft: '#f0f9ff', glow: 'rgba(2, 132, 199, 0.16)' }
  }
  return { accent: '#d97706', soft: '#fffbeb', glow: 'rgba(217, 119, 6, 0.18)' }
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
 * 4D 专属屋顶建筑测绘晶标杆（静止 0% 动画空转）：
 * - 平时态：仅在存在待处理/受阻冲突的楼顶立起极纤细测绘针 + 小菱形晶标；
 * - 聚焦/悬停态：在目标建筑上方呈现防遮挡的精简文件名定位胶囊。
 */
export function drawConflictSurveyPins(
  ctx: CanvasRenderingContext2D,
  conflicts: DioramaConflictOverlayItem[],
  roofCoords: Map<string, ConflictRoofPoint>,
  activeConflict: DioramaConflictOverlayItem | null,
  stageWidth: number,
  stageHeight: number,
  plaqueBoxes: RectBox[],
  avatarPinCounts?: Map<string, number>,
): ConflictPinHit[] {
  const hits: ConflictPinHit[] = []
  if (!conflicts.length) return hits

  const placed = plaqueBoxes.slice()
  const collidesAny = (x: number, y: number, w: number, h: number) =>
    placed.some(pb => !(x + w + 4 < pb.x1 || x - 4 > pb.x2 || y + h + 3 < pb.y1 || y - 3 > pb.y2))

  // 若处于聚焦/悬停某条冲突态，只凸显该条冲突的目标胶囊，不杂乱堆叠其它标杆
  if (activeConflict && activeConflict.primaryModuleId) {
    const rc = roofCoords.get(activeConflict.primaryModuleId)
    if (rc) {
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

      hits.push({
        version: activeConflict.version,
        moduleId: activeConflict.primaryModuleId,
        x1: lx - 2,
        y1: ly - 2,
        x2: lx + tw + 2,
        y2: ly + th + 2,
      })
    }
    return hits
  }

  // 平时静态态：按建筑主模块聚合，仅展示待确认/受阻/跟进中的纤细菱形测绘晶标杆
  const byModule = new Map<string, DioramaConflictOverlayItem[]>()
  for (const item of conflicts) {
    if (!item.primaryModuleId) continue
    if (item.phase === 'DONE' || item.phase === 'EXPIRED') continue
    const list = byModule.get(item.primaryModuleId) ?? []
    list.push(item)
    byModule.set(item.primaryModuleId, list)
  }

  ctx.save()
  for (const [moduleId, group] of byModule.entries()) {
    const rc = roofCoords.get(moduleId)
    if (!rc) continue
    const priorityItem = group.find(c => c.phase === 'BLOCKED')
      ?? group.find(c => c.phase === 'OPEN' && c.mine)
      ?? group[0]
    const palette = conflictAccent(priorityItem.phase)

    const avatarCount = avatarPinCounts?.get(moduleId) ?? 0
    const totalSlots = avatarCount + 1
    const bx = rc.x + (avatarCount - (totalSlots - 1) / 2) * 26
    const by = rc.y - 24

    // 严格 90° 垂直测绘细针（与成员锚点共轴对称排布，绝不歪斜）
    ctx.beginPath()
    ctx.moveTo(bx, rc.y - 2)
    ctx.lineTo(bx, by + 10.5)
    ctx.strokeStyle = palette.accent
    ctx.lineWidth = 1.2
    ctx.stroke()

    // 屋顶基座微锚点
    ctx.beginPath()
    ctx.arc(bx, rc.y - 2, 1.8, 0, Math.PI * 2)
    ctx.fillStyle = palette.accent
    ctx.fill()

    // 白色外光环菱形底座（与成员圆形锚点同级双层工艺、同高度对齐）
    ctx.beginPath()
    ctx.moveTo(bx, by - 10.5)
    ctx.lineTo(bx + 10.5, by)
    ctx.lineTo(bx, by + 10.5)
    ctx.lineTo(bx - 10.5, by)
    ctx.closePath()
    ctx.fillStyle = '#ffffff'
    ctx.shadowColor = 'rgba(15, 23, 42, 0.16)'
    ctx.shadowBlur = 8
    ctx.shadowOffsetY = 2
    ctx.fill()
    ctx.shadowColor = 'transparent'

    // 内层语义菱形晶标
    ctx.beginPath()
    ctx.moveTo(bx, by - 8)
    ctx.lineTo(bx + 8, by)
    ctx.lineTo(bx, by + 8)
    ctx.lineTo(bx - 8, by)
    ctx.closePath()
    ctx.fillStyle = palette.soft
    ctx.fill()
    ctx.lineWidth = 1.4
    ctx.strokeStyle = palette.accent
    ctx.stroke()

    // 晶标核心小菱形点
    ctx.beginPath()
    ctx.moveTo(bx, by - 2.8)
    ctx.lineTo(bx + 2.8, by)
    ctx.lineTo(bx, by + 2.8)
    ctx.lineTo(bx - 2.8, by)
    ctx.closePath()
    ctx.fillStyle = palette.accent
    ctx.fill()

    // 同楼存在 2 条及以上冲突时，在菱形右上角附 1 枚极轻计数小圆点
    if (group.length > 1) {
      const cx = bx + 9
      const cy = by - 7.5
      ctx.beginPath()
      ctx.arc(cx, cy, 6.2, 0, Math.PI * 2)
      ctx.fillStyle = palette.accent
      ctx.fill()
      ctx.lineWidth = 1.2
      ctx.strokeStyle = '#ffffff'
      ctx.stroke()
      ctx.font = `700 8.5px ${CANVAS_MONO_CJK}`
      ctx.fillStyle = '#ffffff'
      ctx.textAlign = 'center'
      ctx.textBaseline = 'middle'
      ctx.fillText(group.length > 9 ? '9+' : String(group.length), cx, cy + 0.5)
    }

    hits.push({
      version: priorityItem.version,
      moduleId,
      x1: bx - 12,
      y1: by - 12,
      x2: bx + (group.length > 1 ? 16 : 12),
      y2: rc.y,
    })
  }
  ctx.restore()

  return hits
}
