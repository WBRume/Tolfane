import { computed, shallowRef, watch, type Ref } from 'vue'
import type { TerminalLogEntry } from './useTerminalLogs'

type Event = Partial<TerminalLogEntry>
const verbs: Record<string, string> = {
  read: '读取文件', edit: '编辑文件', write: '写入文件', multiedit: '编辑文件', apply_patch: '应用补丁',
  bash: '执行命令', shell: '执行命令', grep: '搜索内容', glob: '查找文件', list: '查看目录',
}
export function useToolProgress(running: Ref<boolean>, task: () => string | undefined) {
  const active = new Map<string, string>()
  const done = new Set<string>()
  const latest = shallowRef('')
  let turn = ''
  function reset() {
    active.clear()
    done.clear()
    turn = ''
    latest.value = ''
  }
  watch([task, running], ([id, live], [prior]) => {
    if (prior !== id || !live) reset()
  }, { flush: 'sync' })

  function update(payload: Event, complete = false) {
    if (!running.value) return
    const current = payload.activity?.session_turn_id
    if (current && turn && turn !== current) reset()
    if (current) turn = current
    const id = payload.tool_use_id || payload.id
    if (!id || done.has(id)) return
    if (complete) {
      if (!active.delete(id)) return
      done.add(id)
    } else {
      const tool = String(payload.tool_name ?? '').toLowerCase()
      const input = payload.tool_input as Record<string, unknown> | undefined
      const file = input?.file_path ?? input?.filePath ?? input?.path
      const name = typeof file === 'string' && !/[:?]\/\//.test(file) && ['read','edit','write','multiedit'].includes(tool)
        ? file.split(/[\\/]/).pop()?.slice(-54) : ''
      active.set(id, (verbs[tool] || '调用工具') + (name ? ' · ' + name : ''))
    }
    const operation = [...active.values()].at(-1)
    latest.value = operation
      ? '正在' + operation + (active.size > 1 ? '（并行 ' + active.size + ' 项）' : '')
      : '已执行 ' + done.size + ' 项工具操作，正在整理结果'
  }
  return { update, label: computed(() => running.value ? latest.value : '') }
}
