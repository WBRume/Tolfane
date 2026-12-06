import { onScopeDispose, shallowRef, watch } from 'vue'
import api from '@/utils/api'

export interface PlatformUser {
  id: string
  display_name: string
  email: string
  avatar_svg?: string | null
  avatar_url?: string | null
  is_admin: boolean
  can_create_workspace: boolean
  bound_providers: string[]
  owned_workspace_count: number
  created_at: string
}

export type UserFilter = 'all' | 'admin' | 'workspace_creator' | 'member'
export type UserPermissions = Partial<Pick<PlatformUser, 'is_admin' | 'can_create_workspace'>>

interface UsersPage {
  items: PlatformUser[]
  total: number
  summary: { total_users: number; admin_count: number; workspace_creator_count: number }
}

export function usePlatformUsers() {
  const keyword = shallowRef('')
  const filter = shallowRef<UserFilter>('all')
  const page = shallowRef(1)
  const pageSize = 20
  const accounts = shallowRef<UsersPage | null>(null)
  const loading = shallowRef(false)
  const failure = shallowRef<unknown>(null)
  const savingUser = shallowRef<string | null>(null)
  let request: AbortController | null = null
  let searchTimer: ReturnType<typeof setTimeout> | undefined

  async function load() {
    clearTimeout(searchTimer)
    request?.abort()
    const current = new AbortController()
    request = current
    failure.value = null
    loading.value = true
    try {
      const { data } = await api.get<UsersPage>('/admin/users', {
        params: { keyword: keyword.value.trim(), filter: filter.value, page: page.value, page_size: pageSize },
        signal: current.signal,
      })
      if (request !== current) return
      if (page.value > 1 && data.items.length === 0) {
        page.value = Math.max(1, Math.ceil(data.total / pageSize))
        return
      }
      accounts.value = data
    } catch (error) {
      if (request === current) failure.value = error
    } finally {
      if (request === current) loading.value = false
    }
  }

  async function update(user: PlatformUser, permissions: UserPermissions) {
    if (savingUser.value) return
    savingUser.value = user.id
    try {
      await api.patch(`/admin/users/${encodeURIComponent(user.id)}/permissions`, permissions)
      await load()
    } finally {
      savingUser.value = null
    }
  }

  watch(page, () => { void load() })
  watch(filter, () => {
    if (page.value === 1) void load()
    else page.value = 1
  })
  watch(keyword, () => {
    request?.abort()
    request = null
    loading.value = true
    clearTimeout(searchTimer)
    searchTimer = setTimeout(() => {
      if (page.value === 1) void load()
      else page.value = 1
    }, 250)
  })
  onScopeDispose(() => {
    clearTimeout(searchTimer)
    request?.abort()
    request = null
  })

  return { keyword, filter, page, pageSize, accounts, loading, failure, savingUser, load, update }
}
