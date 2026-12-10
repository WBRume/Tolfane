import { computed, onScopeDispose, ref, shallowRef, watch } from 'vue'
import api from '@/utils/api'

export interface ChatTurn {
  message_id: string
  created_at: string
  input_excerpt: string
  reply_excerpt: string
  author: { id: string; name: string | null; avatar_url: string | null }
  participants: { id: string; name: string | null }[]
  is_pre_input: boolean
  is_steering: boolean
  is_confirmation: boolean
  has_image: boolean
  has_attachment: boolean
  bookmarked: boolean
  has_decision: boolean
}

type Direction = 'before' | 'after'
type TurnPage = { items: ChatTurn[]; before_cursor: string | null; after_cursor: string | null }
type ConversationMessage = {
  id: string
  role: string
  content?: string
  message_type?: string
  streaming?: boolean
  decision_id?: string
  metadata?: Record<string, any> | null
}

function isInput(message: ConversationMessage) {
  const meta = message.metadata
  return message.role === 'user'
    && message.message_type !== 'init_reason'
    && !/^(local-|submission-)/.test(message.id)
    && (!meta?.steering || meta.steering.status === 'delivered')
    && !!(message.content?.trim() || meta?.chat_images?.length || meta?.interaction_id || message.message_type === 'file_upload')
}

export function liveTurnPreview(messages: ConversationMessage[], messageId: string) {
  const start = messages.findIndex(message => message.id === messageId && isInput(message))
  if (start < 0) return { reply: '', decision: false }
  let reply = ''
  let decision = Boolean(messages[start]?.decision_id)
  for (let index = start + 1; index < messages.length; index++) {
    const message = messages[index]!
    if (isInput(message) || message.message_type === 'init_reason') break
    if (message.role !== 'assistant') continue
    decision ||= Boolean(message.decision_id)
    if (!['text', 'diagnosis_result'].includes(message.message_type || 'text') || message.metadata?.confirmation_resolution) continue
    if (message.content?.trim()) reply = message.streaming ? message.content.trim().replace(/\s+/g, ' ').slice(0, 220) : ''
  }
  return { reply, decision }
}

const MAX_PAGES = 3

export function useChatTurnNavigation(options: {
  path: () => string
  session: () => string
  changes: () => number
  anchored: () => boolean
  highlighted: () => string | null | undefined
  messages: () => ConversationMessage[]
  container: () => HTMLElement | null
  jump: (messageId: string) => Promise<boolean>
}) {
  const pages = shallowRef<TurnPage[]>([])
  const readingId = ref('')
  const pending = ref(false)
  const pagingFailed = ref(false)
  const busyBookmark = ref('')
  const jumping = ref(false)
  const entries = computed(() => pages.value.flatMap(page => page.items))
  const older = computed(() => pages.value[0]?.before_cursor)
  const newer = computed(() => pages.value.at(-1)?.after_cursor)
  const visible = computed(() => entries.value.length >= 2 || Boolean(entries.value.length && (older.value || newer.value)))
  const inputIds = computed<string[]>((previous) => {
    const ids = options.messages().filter(isInput).map(message => message.id)
    return previous?.length === ids.length && ids.every((id, i) => previous[i] === id) ? previous : ids
  })
  let request: AbortController | undefined
  let pageFlight: { direction: Direction; promise: Promise<void> } | undefined
  let refreshTimer = 0
  let scrollFrame = 0
  let bookmarkRequest: AbortController | undefined
  let generation = 0
  let focusId = ''
  let readHoldUntil = 0
  let requestedReadingId = ''

  type Params = { anchor_message_id?: string; direction?: Direction; cursor?: string }
  async function load(params: Params = {}) {
    const path = options.path()
    if (!path) return
    request?.abort()
    const controller = new AbortController()
    request = controller
    pending.value = true
    pagingFailed.value = false
    try {
      const { data } = await api.get<TurnPage>(path, { params, signal: controller.signal })
      if (controller.signal.aborted || path !== options.path()) return
      if (!params.cursor) {
        pages.value = [data]
      } else if (!data.items.length && params.direction === 'before' && pages.value[0]) {
        pages.value = [{ ...pages.value[0], before_cursor: null }, ...pages.value.slice(1)]
      } else if (!data.items.length && params.direction === 'after' && pages.value.at(-1)) {
        const last = pages.value.at(-1)!
        pages.value = [...pages.value.slice(0, -1), { ...last, after_cursor: null }]
      } else if (params.direction === 'before') {
        pages.value = [data, ...pages.value].slice(0, MAX_PAGES)
      } else {
        pages.value = [...pages.value, data].slice(-MAX_PAGES)
      }
    } catch (error: any) {
      if (controller.signal.aborted) return
      if (params.anchor_message_id && error.response?.status === 404) {
        await load()
      } else if (params.cursor && error.response?.status === 410) {
        const anchor = focusId || readingId.value
        await load(anchor ? { anchor_message_id: anchor } : {})
      } else {
        pagingFailed.value = true
      }
    } finally {
      if (request === controller) {
        request = undefined
        pending.value = false
        if (!params.cursor) syncReading()
      }
    }
  }

  const loadDirection = async (direction: Direction) => {
    if (pageFlight?.direction === direction) return pageFlight.promise
    const cursor = direction === 'before' ? older.value : newer.value
    if (pending.value || !cursor) return
    const promise = load({ direction, cursor })
    pageFlight = { direction, promise }
    try {
      await promise
    } finally {
      if (pageFlight?.promise === promise) pageFlight = undefined
    }
  }

  function syncReading() {
    const container = options.container()
    if (scrollFrame || !container) return
    scrollFrame = requestAnimationFrame(() => {
      scrollFrame = 0
      if (container !== options.container() || jumping.value || performance.now() < readHoldUntil || !inputIds.value.length) return
      const ids = inputIds.value
      const atBottom = container.scrollHeight - container.scrollTop - container.clientHeight <= 4
      const line = container.getBoundingClientRect().top + container.clientHeight * .5
      let low = 0
      let high = ids.length - 1
      // Message rows are in DOM order. A binary search avoids measuring the
      // entire rendered conversation on each scroll frame.
      while (!atBottom && low < high) {
        const middle = Math.ceil((low + high) / 2)
        const element = container.querySelector(`[data-message-id="${CSS.escape(ids[middle]!)}"]`)
        if (element && element.getBoundingClientRect().top <= line) low = middle
        else high = middle - 1
      }
      const id = atBottom ? ids.at(-1)! : ids[low]!
      if (id !== readingId.value) requestedReadingId = ''
      readingId.value = id
      if (!focusId && !pending.value && id !== requestedReadingId && !entries.value.some(turn => turn.message_id === id)) {
        requestedReadingId = id
        void load({ anchor_message_id: id })
      }
    })
  }

  function refresh() {
    window.clearTimeout(refreshTimer)
    refreshTimer = window.setTimeout(() => {
      const anchor = focusId || readingId.value
      // Keep a historical viewport in place and refresh the latest edge
      // directly when the conversation is following new turns.
      const keepAnchor = anchor && (focusId || anchor !== inputIds.value.at(-1) || options.anchored())
      void load(keepAnchor ? { anchor_message_id: anchor } : {})
    }, 120)
  }

  async function jump(messageId: string) {
    if (jumping.value) return
    const atGeneration = generation
    jumping.value = true
    try {
      const found = await options.jump(messageId)
      if (atGeneration !== generation) return
      if (found) {
        readHoldUntil = performance.now() + 650
        readingId.value = messageId
      } else refresh()
    } finally {
      if (atGeneration === generation) jumping.value = false
    }
  }

  const setFocus = (id: string) => {
    focusId = id
    if (!id && readingId.value && !entries.value.some(turn => turn.message_id === readingId.value)) refresh()
  }

  async function toggleBookmark(turn: ChatTurn) {
    if (busyBookmark.value || !options.path()) return false
    const controller = new AbortController()
    bookmarkRequest = controller
    busyBookmark.value = turn.message_id
    const next = !turn.bookmarked
    try {
      await api.put(`${options.path()}/${turn.message_id}/bookmark`, { bookmarked: next }, { signal: controller.signal })
      if (controller.signal.aborted) return true
      pages.value = pages.value.map(page => ({
        ...page,
        items: page.items.map(item => item.message_id === turn.message_id ? { ...item, bookmarked: next } : item),
      }))
      refresh()
      return true
    } catch {
      return controller.signal.aborted
    } finally {
      if (bookmarkRequest === controller) busyBookmark.value = ''
    }
  }

  function reset() {
    generation++
    window.clearTimeout(refreshTimer)
    cancelAnimationFrame(scrollFrame)
    scrollFrame = 0
    request?.abort()
    request = undefined
    pageFlight = undefined
    bookmarkRequest?.abort()
    bookmarkRequest = undefined
    pages.value = []
    readingId.value = ''
    busyBookmark.value = ''
    pending.value = false
    pagingFailed.value = false
    jumping.value = false
    readHoldUntil = 0
    requestedReadingId = ''
    focusId = ''
  }

  watch([options.path, options.session], () => { reset(); void load(); syncReading() }, { immediate: true, flush: 'post' })
  watch(options.changes, refresh)
  watch([inputIds, options.container], syncReading, { flush: 'post' })
  watch(options.anchored, (anchored) => {
    if (anchored) return
    focusId = ''
    readingId.value = ''
    readHoldUntil = performance.now() + 650
    void load()
  }, { flush: 'post' })
  watch(options.highlighted, (id) => {
    if (!id || !inputIds.value.includes(id)) return
    readingId.value = id
    readHoldUntil = performance.now() + 650
    if (!entries.value.some(turn => turn.message_id === id)) void load({ anchor_message_id: id })
  }, { flush: 'post' })
  onScopeDispose(reset)

  return {
    entries, readingId, visible, older, newer, pending, pagingFailed, busyBookmark,
    syncReading, loadDirection, setFocus, jump, toggleBookmark,
    resumeReading: () => { readHoldUntil = 0 },
  }
}
