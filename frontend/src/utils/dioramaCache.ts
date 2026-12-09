import type { DashboardDioramaPayload, DioramaDays } from '@/types/dashboardDiorama'

const MAX_WORKSPACES = 8
const MAX_DISK_PERIODS = MAX_WORKSPACES * 3
const MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000
const STORE = 'periods'
const RECENT_WINDOWS = 'dashboard-diorama:recent-windows'

export interface DioramaCacheEntry {
  data: DashboardDioramaPayload
  validatedAt: number
}

type StoredPeriod = DioramaCacheEntry & { scope: string; days: DioramaDays }
const memory = new Map<string, Map<DioramaDays, DioramaCacheEntry>>()
let database: Promise<IDBDatabase | null> | undefined

export function dioramaScope(server: string, account: string | undefined, workspace: string): string {
  return account && workspace ? JSON.stringify([server, account, workspace]) : ''
}

function recentWindows(): [string, DioramaDays][] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem(RECENT_WINDOWS) ?? '[]')
    if (Array.isArray(saved)) {
      return saved.filter(entry => Array.isArray(entry) && typeof entry[0] === 'string' && [14, 30, 60].includes(entry[1]))
    }
  } catch {
    // The cache works with the default window when local storage is unavailable.
  }
  return []
}

export function lastDioramaWindow(scope: string): DioramaDays {
  return recentWindows().find(([key]) => key === scope)?.[1] ?? 30
}

export function rememberDioramaWindow(scope: string, days: DioramaDays) {
  const others = recentWindows().filter(([key]) => key !== scope)
  writeRecentWindows([[scope, days], ...others.slice(0, MAX_WORKSPACES - 1)])
}

function writeRecentWindows(windows: [string, DioramaDays][]) {
  try {
    localStorage.setItem(RECENT_WINDOWS, JSON.stringify(windows))
  } catch {
    // Window selection remains available for the current view.
  }
}

function openCache() {
  if (!database) {
    database = new Promise(resolve => {
      try {
        const request = indexedDB.open('dashboard-diorama', 1)
        request.onupgradeneeded = () => {
          request.result.createObjectStore(STORE, { keyPath: ['scope', 'days'] }).createIndex('validatedAt', 'validatedAt')
        }
        request.onerror = request.onblocked = () => resolve(null)
        request.onsuccess = () => {
          const db = request.result
          db.onversionchange = () => { db.close(); database = undefined }
          resolve(db)
        }
      } catch {
        resolve(null)
      }
    })
  }
  return database
}

export function findDiorama(scope: string, days: DioramaDays) {
  return memory.get(scope)?.get(days)
}

function remember(scope: string, days: DioramaDays, entry: DioramaCacheEntry) {
  const periods = memory.get(scope) ?? new Map<DioramaDays, DioramaCacheEntry>()
  periods.set(days, entry)
  memory.delete(scope)
  memory.set(scope, periods)
  if (memory.size > MAX_WORKSPACES) {
    const oldest = memory.keys().next().value
    if (oldest !== undefined) memory.delete(oldest)
  }
}

export function dioramaVersion(value: unknown): value is string {
  return typeof value === 'string' && /^[0-9a-f]{64}$/.test(value)
}

export async function restoreDiorama(scope: string, workspaceId: string, days: DioramaDays): Promise<DioramaCacheEntry | undefined> {
  const db = await openCache()
  if (!db) return undefined
  return new Promise(resolve => {
    try {
      const request = db.transaction(STORE).objectStore(STORE).get([scope, days])
      request.onerror = () => resolve(undefined)
      request.onsuccess = () => {
        const saved = request.result as StoredPeriod | undefined
        const data = saved?.data
        if (!saved || !data || saved.scope !== scope || data.workspace_id !== workspaceId || data.days !== days
          || !dioramaVersion(data.version) || !Number.isFinite(saved.validatedAt) || Date.now() - saved.validatedAt >= MAX_AGE_MS
          || !Array.isArray(data.repos) || !Array.isArray(data.tasks) || !Array.isArray(data.members) || !Array.isArray(data.timeline)) {
          resolve(undefined)
          return
        }
        resolve({ data, validatedAt: saved.validatedAt })
      }
    } catch {
      resolve(undefined)
    }
  })
}

export function cacheDiorama(scope: string, days: DioramaDays, entry: DioramaCacheEntry, persist: boolean) {
  remember(scope, days, entry)
  if (!persist || !dioramaVersion(entry.data.version)) return
  void updateStore(store => {
    store.put({ scope, days, ...entry } satisfies StoredPeriod)
    const request = store.index('validatedAt').openKeyCursor(null, 'prev')
    let kept = 0
    request.onsuccess = () => {
      const cursor = request.result
      if (!cursor) return
      if (++kept > MAX_DISK_PERIODS || Number(cursor.key) < Date.now() - MAX_AGE_MS) store.delete(cursor.primaryKey)
      cursor.continue()
    }
  })
}

export function discardDiorama(scope: string) {
  memory.delete(scope)
  writeRecentWindows(recentWindows().filter(([key]) => key !== scope))
  void updateStore(store => store.delete(IDBKeyRange.bound([scope], [scope, Number.POSITIVE_INFINITY])))
}

async function updateStore(write: (store: IDBObjectStore) => void) {
  try {
    const db = await openCache()
    if (db) write(db.transaction(STORE, 'readwrite').objectStore(STORE))
  } catch {
    // The in-memory cache and the online request are still available.
  }
}
