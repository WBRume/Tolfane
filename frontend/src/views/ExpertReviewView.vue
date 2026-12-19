<script setup lang="ts">
import { computed, onUnmounted, ref, watch } from 'vue'
import { useRoute, useRouter } from 'vue-router'
import { ArrowRightIcon, CheckCircleIcon, RefreshCw, Search } from '@/components/icons'
import { collaborationApi, listExpertReviews } from '@/services/collaborationApi'
import type { ExpertReview, ReviewEntry, ReviewPhase } from '@/types/collaboration'

const route = useRoute()
const router = useRouter()
const workspace = computed(() => String(route.params.wsId))
const tabs = ['待确认', '跟进中', '已结束']
const phases: Record<ReviewPhase, string> = {
  OPEN: '待确认', QUEUED: '等待接续', RUNNING: '正在对齐', BLOCKED: '需要核查', DONE: '已对齐', EXPIRED: '版本已变更',
}
const steps: Record<string, string> = {
  QUEUED: '等待接续', PREPARING: '准备继续', EXECUTING: '正在开发', SUCCEEDED: '核对独立改动',
  REPAIR: '补修检查问题', COVERED: '由获选任务覆盖', FAILED: '执行中断', BLOCKED: '待核查', DONE: '已对齐',
}
const entries = ref<ReviewEntry[]>([])
const item = ref<ExpertReview>()
const tab = ref(0)
const query = ref('')
const choice = ref('')
const note = ref('')
const error = ref('')
const sending = ref(false)
const loading = ref(true)
const active = computed(() => String(route.params.version || ''))
const group = (phase: ReviewPhase) => phase === 'OPEN' ? 0 : ['DONE', 'EXPIRED'].includes(phase) ? 2 : 1
const filtered = computed(() => entries.value.filter(row => group(row.phase) === tab.value &&
  [row.question, row.path, ...Object.values(row.tasks)].join(' ').toLowerCase().includes(query.value.trim().toLowerCase())))
const next = computed(() => entries.value.find(row => row.mine && row.phase === 'OPEN' && row.version !== active.value))
const related = computed(() => entries.value.find(row => row.phase === 'OPEN' && row.version !== active.value &&
  item.value?.options.some(option => option.task_id in row.tasks)))
const winner = computed(() => item.value?.options.find(row => row.task_id === (item.value?.selected || choice.value)))
const progress = computed(() => item.value?.progress || {})
let epoch = 0
let timer: ReturnType<typeof setTimeout> | undefined
const drafts = new Map<string, { choice: string; note: string }>()

function open(row?: ReviewEntry) {
  if (sending.value) return
  void router.replace({ name: 'workspaceReviews', params: { wsId: workspace.value, version: row?.version || '' } })
}
function selectTab(index: number) {
  if (sending.value) return
  tab.value = index
  query.value = ''
  open(filtered.value[0])
}
async function refresh() {
  const seq = ++epoch
  clearTimeout(timer)
  try {
    const list = await listExpertReviews(workspace.value)
    if (seq !== epoch) return
    entries.value = list.sort((a,b) => Number(b.mine) - Number(a.mine))
    const row = list.find(entry => entry.version === active.value)
    if (!row) {
      item.value = undefined
      if (active.value) error.value = '当前版本已失效'
      else if (filtered.value.length) open(filtered.value[0])
      return
    }
    tab.value = group(row.phase)
    const [detail] = await collaborationApi(workspace.value, row.anchor).expertReviews(row.version)
    if (seq !== epoch) return
    item.value = detail
    if (!detail) error.value = '任务版本已变化，请查看最新待确认项'
    if (detail?.selected) drafts.delete(row.version)
  } catch {
    if (seq === epoch) error.value = '暂时无法读取验收记录'
  } finally {
    if (seq === epoch) {
      loading.value = false
      if (item.value && ['QUEUED', 'RUNNING'].includes(item.value.phase)) timer = setTimeout(refresh, 4500)
    }
  }
}

async function confirm() {
  const current = item.value
  if (!current?.can_review || !winner.value || sending.value) return
  const token = epoch
  sending.value = true
  error.value = ''
  try {
    await collaborationApi(workspace.value, current.anchor).post('review/expert', {
      task_id: winner.value.task_id, version: current.version, note: note.value.trim(),
    })
  } catch {
    if (token === epoch) error.value = '未能确认，请核对当前版本和审核权限'
  } finally {
    sending.value = false
    if (token === epoch) await refresh()
  }
}
watch([workspace, active], ([ws, id], previous) => {
  if (previous?.[0] !== ws) {
    entries.value = []
    drafts.clear()
    query.value = ''
    tab.value = 0
  } else if (item.value?.can_review) drafts.set(item.value.version, { choice: choice.value, note: note.value })
  item.value = undefined
  choice.value = drafts.get(id)?.choice || ''
  note.value = drafts.get(id)?.note || ''
  error.value = ''
  loading.value = true
  void refresh()
}, { immediate: true })
onUnmounted(() => { ++epoch; clearTimeout(timer) })
</script>

<template>
  <div class="reviews">
    <aside>
      <header>
        <h1>协同验收</h1>
        <button aria-label="刷新列表" :disabled="sending" @click="error = ''; refresh()"><RefreshCw :size="16" /></button>
      </header>
      <nav aria-label="验收状态">
        <button v-for="(title, i) in tabs" :key="title" :aria-pressed="i === tab" @click="selectTab(i)">
          {{ title }} <span>{{ entries.filter(row => group(row.phase) === i).length }}</span>
        </button>
      </nav>
      <label class="search"><Search :size="16" /><input v-model="query" type="search" placeholder="搜索问题或任务" aria-label="搜索问题或任务"></label>
      <div class="queue">
        <button v-for="row in filtered" :key="row.version" :aria-current="active === row.version" @click="open(row)">
          <span>{{ row.question }}</span>
          <small>{{ Object.keys(row.tasks).length }} 个任务 <b v-if="row.mine && row.phase === 'OPEN'">待我确认</b><b v-else>{{ phases[row.phase] }}</b></small>
        </button>
        <p v-if="!loading && !filtered.length" class="empty">{{ query ? '没有匹配的问题' : '暂无记录' }}</p>
      </div>
    </aside>
    <section>
      <p v-if="error" role="alert">{{ error }}</p>
      <p v-if="!item && !error" class="empty">{{ loading ? '加载中…' : '暂无验收事项' }}</p>
      <article v-if="item" :key="item.version">
        <div class="meta">
          <span :class="['state', item.phase]">{{ phases[item.phase] }}</span>
          <span>{{ item.options.length }} 个任务</span>
          <button v-if="next" class="next" @click="open(next)">下一项 <ArrowRightIcon :size="15" /></button>
        </div>
        <h2>{{ item.question }}</h2>
        <template v-if="item.selected">
          <div class="decision">
            <strong><CheckCircleIcon :size="19" />采用「{{ winner?.name }}」</strong>
            <p>{{ winner?.impact?.split('；')[0] || winner?.requirement.split('\n')[0] }}</p>
            <p v-if="item.note" class="note">{{ item.note }}</p>
          </div>
          <p v-if="item.phase === 'QUEUED' && related" class="waiting">
            同一任务还有待确认的问题，确认后一起继续。
            <button class="next" @click="open(related)">查看关联问题 <ArrowRightIcon :size="15" /></button>
          </p>
          <h3>任务进展</h3>
          <div class="progress" v-for="option in item.options" :key="option.task_id">
            <div>
              <RouterLink :to="{ name: 'taskChat', params: { wsId: workspace, taskId: option.task_id } }">{{ option.name }}</RouterLink>
              <small>{{ item.selected === option.task_id ? '负责确认的实现' : '保留本任务独立改动' }}</small>
            </div>
            <span>{{ steps[progress[option.task_id]?.phase] || '等待接续' }}</span>
          </div>
          <p v-if="item.phase === 'BLOCKED'" role="alert">{{ Object.values(progress).find(p => p.reason)?.reason }}</p>
          <p v-if="item.phase === 'DONE'" class="complete">可返回各任务审阅独立改动。</p>
        </template>
        <template v-else>
          <fieldset :disabled="!item.can_review || sending">
            <legend>选择验收标准</legend>
            <label v-for="option in item.options" :key="option.task_id" :class="{ chosen: choice === option.task_id }">
              <input v-if="item.can_review" v-model="choice" type="radio" name="decision" :value="option.task_id">
              <span>
                <strong>{{ option.name }}<em v-if="option.preferred">{{ item.role === 'owner' ? '专家负责' : '专家参与' }}</em></strong>
                <span class="impact">{{ option.impact?.split('；')[0] || option.requirement.split('\n')[0] }}</span>
                <small v-if="option.tradeoff && !option.impact.includes(option.tradeoff)">需权衡 · {{ option.tradeoff }}</small>
              </span>
            </label>
          </fieldset>
          <p v-if="!item.can_review" class="waiting">{{ item.waiting ? '等待相关任务完成' : '等待工作区专家确认' }}</p>
        </template>
        <details>
          <summary>查看原始需求与代码 <span v-if="item.options.some(o => o.impact)">影响由 AI 归纳</span></summary>
          <p>{{ item.path }} · 第 {{ item.line }} 行</p>
          <div v-for="option in item.options" :key="option.task_id">
            <strong>{{ option.name }}</strong>
            <p>{{ option.requirement }}</p><pre>{{ option.source }}</pre>
          </div>
        </details>
        <template v-if="item.can_review">
          <textarea v-model="note" rows="2" maxlength="600" aria-label="决定理由" placeholder="补充决定理由（选填）" />
          <footer>
            <span v-if="winner">由「{{ winner.name }}」交付此项，其余任务自动对齐。</span>
            <button :disabled="!winner || sending" @click="confirm">{{ sending ? '正在确认…' : '确认并继续开发' }}</button>
          </footer>
        </template>
      </article>
    </section>
  </div>
</template>

<style scoped>
.reviews { --blue: var(--color-primary-700); display:grid; grid-template-columns:clamp(268px,26%,330px) minmax(0,1fr); height:100%; min-height:0; background:white; border:1px solid #e2e8f0; border-radius:14px; overflow:hidden; color:var(--color-text-body); font:14px/1.6 var(--font-sans); }
.reviews * { box-sizing:border-box }
button,input,textarea { color:inherit; font:inherit }
button { border:none; background:none; cursor:pointer; padding:0; display:flex; gap:6px; align-items:center }
button:disabled { cursor:default; opacity:.48 }
h1,h2,h3,p,fieldset { padding:0; margin:0 }
h1,h2,h3,strong,legend { color:var(--color-text-title); font-weight:600 }
h1 { font-size:18px }
h2 { font-size:23px; line-height:1.5; margin:12px 0 23px }
h3,legend { font-size:15px; margin-bottom:12px }
aside { display:flex; flex-direction:column; background:#fbfcfe; border-right:1px solid #e2e8f0; padding:22px 14px; min-height:0 }
header,.meta,.progress,footer,small,nav,.search,.decision strong { display:flex; align-items:center; gap:10px }
header,nav,small,.progress { justify-content:space-between }
header { padding:0 7px 16px }
nav { border-bottom:1px solid #e2e8f0; margin:0 5px; gap:4px }
nav button { font-size:13px; padding:7px 1px; color:#64748b; border-bottom:2px solid transparent; margin-bottom:-1px }
nav button[aria-pressed=true] { border-color:#0284c7; color:var(--blue); font-weight:600 }
.search,textarea { background:white; border:1px solid #dce4ed; border-radius:8px; padding:7px 11px; width:100% }
.search { margin:18px 0 12px; color:#64748b }
.search input { width:100%; background:none; border:none; outline:none; font-size:13px }
.search:focus-within,textarea:focus { outline:2px solid #7dd3fc }
.queue,section { min-height:0; overflow:auto }
.queue button { display:block; text-align:left; width:100%; padding:14px; border-radius:9px; border:1px solid transparent; margin-bottom:6px }
.queue button:hover { background:#f1f5f9 }
.queue button[aria-current=true] { background:#eff8ff; border-color:#bce5fa; color:#0c4a6e }
.queue small { margin-top:9px }
small,.meta,footer,details,.empty,.waiting { color:#64748b; font-size:13px }
small b,.next,summary,.progress a:hover { color:var(--blue); font-weight:500 }
article { margin:0 auto; max-width:885px; padding:clamp(20px,3.5vw,48px); overflow-wrap:anywhere }
.meta .next,footer button { margin-left:auto; flex:none }
.state,em { background:#eaf6ff; color:var(--blue); font-size:12px; border-radius:5px; padding:2px 8px; font-style:normal }
.OPEN,.BLOCKED { background:#fff4e1; color:#975211 }
.DONE { background:#dcfce7; color:#166534 }
fieldset { border:0; min-width:0 }
fieldset label { display:flex; gap:13px; align-items:flex-start; border:1px solid #dce4ed; border-radius:10px; padding:15px 18px; margin-bottom:10px }
fieldset:enabled label { cursor:pointer }
fieldset:enabled label:hover { border-color:#7dd3fc }
fieldset label.chosen { background:#f3faff; border-color:#0284c7; box-shadow:inset 0 0 0 .5px #0284c7 }
fieldset input { margin:4px 0; width:16px; height:16px; flex:none; accent-color:#0284c7 }
strong { font-size:15px }
em { margin-left:9px; display:inline-block }
.impact { display:block; margin:4px 0 }
details { padding:7px 0 18px }
summary { cursor:pointer }
summary span { margin-left:8px; color:#64748b; font-size:12px }
details p,.note { margin:9px 0; white-space:pre-wrap }
pre { white-space:pre-wrap; background:#f1f5f9; padding:10px; color:#334155; border-radius:6px }
textarea { resize:vertical; display:block }
footer { margin-top:16px }
footer button { background:#0369a1; color:white; padding:9px 19px; border-radius:8px; font-size:14px }
footer button:hover:enabled { background:#075985 }
.decision { background:#f0f9ff; padding:18px; border-radius:10px; margin-bottom:26px }
.decision strong { color:var(--blue); margin-bottom:8px }
.note { border-top:1px solid #cce9fc; padding-top:12px; margin-bottom:0 }
.progress { border-bottom:1px solid #e2e8f0; padding:15px 0 }
.progress a { color:#0f172a; text-decoration:none; font-weight:500 }
.progress span,.complete { color:var(--blue); font-size:13px; flex:none }
.complete,article details { margin-top:14px }
.waiting { margin:0 0 20px; display:flex; gap:10px; flex-wrap:wrap }
.empty { text-align:center; padding:34px 10px }
[role=alert] { color:#b45309; padding:14px }
@media(max-width:820px) {
  .reviews { display:flex; flex-direction:column; overflow:auto }
  aside { flex:none; padding:12px; border-bottom:1px solid #e2e8f0 }
  .queue { max-height:130px }
  section { overflow:visible }
  article { padding:18px }
  h2 { font-size:19px }
  footer { flex-wrap:wrap }
}
</style>
