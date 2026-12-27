import { afterEach, describe, expect, it, vi } from 'vitest'
import { ref } from 'vue'
import { flushPromises } from '@vue/test-utils'
import { consumeCollaborationIntent, rememberCollaborationIntent } from '../localCollaborationIntent'

const mocks = vi.hoisted(() => ({ execute: vi.fn(), get: vi.fn() }))
vi.mock('@/utils/api', () => ({ default: { get: mocks.get } }))
vi.mock('@/utils/runtime', () => ({ getDesktopApi: () => ({ collaboration: { execute: mocks.execute } }) }))
vi.mock('@/composables/localRepoPreferences', () => ({
  loadLocalRepoMapping: async () => ({ local_path: 'G:/mapped' }), readRepoPreferences: () => [],
}))
const row = {task_repository_id:'r', repository_id:'id', repo_url:'url', repo_slug:'api',
  rel_path:'api', branch_name:'main', base_commit_sha:'abc', local_path:'G:/mapped'}
function setup() {
  const job = ref({ workspaceId:'ws',taskId:'a',status:'RUNNING' as const,stage:'PREPARING_WORKTREE',progress:40,cancelRequested:false })
  const user = ref('me')
  mocks.get.mockResolvedValue({ data: { task_id:'a', execution_location:'SERVER', items:[{...row,id:'r',task_id:'a'}] } })
  mocks.execute.mockImplementation(async ({kind}) => kind === 'precheckout' ? {ticket:'once'} : {repositories:[row]})
  rememberCollaborationIntent('ws','a',()=>job.value,()=>user.value)
  return {job,user}
}
afterEach(() => {
  consumeCollaborationIntent('ws','a')?.dispose()
  vi.clearAllMocks()
})
describe('task creation collaboration intent', () => {
  it('starts only after registration, once, and cannot claim for another task or window', async () => {
    const {job} = setup()
    expect(mocks.get).not.toHaveBeenCalled()
    job.value={...job.value,progress:55}
    await flushPromises()
    job.value={...job.value,stage:'INITIALIZING_SNAPSHOT',progress:80}
    await flushPromises()
    expect(mocks.get).toHaveBeenCalledTimes(1)
    expect(mocks.execute.mock.calls[0][0].kind).toBe('precheckout')
    expect(consumeCollaborationIntent('ws','b')).toBeUndefined()
    expect(consumeCollaborationIntent('other','a')).toBeUndefined()
    const intent=consumeCollaborationIntent('ws','a')!
    expect(consumeCollaborationIntent('ws','a')).toBeUndefined()
    expect(await intent.claim([row],()=>{})).toEqual([row])
    intent.dispose()
    expect(mocks.execute.mock.calls.map(([r])=>r.kind)).toEqual(['precheckout','claim_precheckout'])
  })
  it.each(['cancel','logout'])('discards a late ticket after %s', async mode=>{
    const {job,user}=setup()
    let finish!: (value:unknown)=>void
    mocks.execute.mockImplementationOnce(()=>new Promise(resolve=>{finish=resolve}))
    job.value={...job.value,progress:55}
    await flushPromises()
    if(mode==='cancel') job.value={...job.value,cancelRequested:true}
    else user.value='another'
    await flushPromises()
    finish({ticket:'late'})
    await flushPromises()
    expect(consumeCollaborationIntent('ws','a')).toBeUndefined()
    expect(mocks.execute.mock.calls.map(([r])=>r.kind)).toEqual(['precheckout','discard_precheckout'])
  })
  it('uses ready bindings if intermediate progress was skipped',async()=>{
    setup()
    const intent=consumeCollaborationIntent('ws','a')!
    await intent.claim([row],()=>{})
    intent.dispose()
    expect(mocks.get).not.toHaveBeenCalled()
    expect(mocks.execute).toHaveBeenCalledTimes(2)
  })
})
