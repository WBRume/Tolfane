import { afterEach, expect, it } from 'vitest'
import { migrateStorage } from '../storageMigration'

afterEach(() => {
  localStorage.clear()
  sessionStorage.clear()
})

it('moves existing settings and session-only credentials once without restoring a logged-out user', () => {
  localStorage.setItem('sdd_server_url', 'https://workspace.example')
  localStorage.setItem('sdd_token', 'first')
  localStorage.setItem('sdd_ws_id', 'workspace')
  localStorage.setItem('sdd_lang', 'en')
  sessionStorage.setItem('sdd.share.access_token', 'session')
  migrateStorage()
  expect(localStorage.getItem('api.serverUrl')).toBe('https://workspace.example')
  expect(localStorage.getItem('auth.token')).toBe('first')
  expect(localStorage.getItem('workspace.currentId')).toBe('workspace')
  expect(localStorage.getItem('ui.language')).toBe('en')
  expect(sessionStorage.getItem('share.access_token')).toBe('session')
  expect(localStorage.getItem('share.access_token')).toBeNull()
  localStorage.removeItem('auth.token')
  migrateStorage()
  expect(localStorage.getItem('auth.token')).toBeNull()
  expect(localStorage.getItem('sdd_token')).toBeNull()
})

it('keeps newer preferences and does not mix credentials across servers', () => {
  localStorage.setItem('api.serverUrl', 'https://new.example')
  localStorage.setItem('sdd_server_url', 'https://previous.example')
  localStorage.setItem('sdd_token', 'previous')
  localStorage.setItem('sdd_lang', 'en')
  localStorage.setItem('ui.language', 'zh')
  sessionStorage.setItem('sdd.share.token', 'previous')
  migrateStorage()
  migrateStorage()
  expect(localStorage.getItem('api.serverUrl')).toBe('https://new.example')
  expect(localStorage.getItem('ui.language')).toBe('zh')
  expect(localStorage.getItem('auth.token')).toBeNull()
  expect(sessionStorage.getItem('share.token')).toBeNull()
})
