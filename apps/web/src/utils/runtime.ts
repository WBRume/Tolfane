import type { DesktopApi } from '@/types/desktop'

export const isDesktop = (): boolean =>
  typeof window !== 'undefined' && Boolean(window.desktopApi)

export const isTauri = (): boolean => isDesktop() && window.desktopApi?.runtime === 'tauri'

export const getDesktopApi = (): DesktopApi | null => {
  if (!isDesktop()) return null
  return window.desktopApi ?? null
}
