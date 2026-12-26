import { migrateStorage } from './utils/storageMigration'
import { createApp } from 'vue'
import { createI18n } from 'vue-i18n'
import ElementPlus from 'element-plus'
import 'element-plus/dist/index.css'
import './assets/main.css'
import { diagramMessages } from './locales/diagram'
import { common as commonZh, desktop_tabs as desktopTabsZh } from './locales/zh.json'
import { common as commonEn, desktop_tabs as desktopTabsEn } from './locales/en.json'
import type { DiagramWindowApi } from './types/diagramDesktop'

async function diagramRuntime(): Promise<DiagramWindowApi | undefined> {
  if (!('__TAURI_INTERNALS__' in window)) return
  const [{ invoke }, { getCurrentWindow }] = await Promise.all([import('@tauri-apps/api/core'), import('@tauri-apps/api/window')])
  const { saveBinary } = await import('./desktop/initialize')
  const nativeWindow = getCurrentWindow()
  if (nativeWindow.label !== 'diagram') return
  const platform = await invoke<string>('desktop_platform')
  return {
    chrome: platform === 'win32' ? {
      control: action => {
        if (action === 'minimize') return nativeWindow.minimize()
        if (action === 'maximize') return nativeWindow.toggleMaximize()
        return nativeWindow.close()
      },
    } : undefined,
    save: request => saveBinary(invoke, request),
  }
}

async function mount() {
  migrateStorage()
  const locale = localStorage.getItem('ui.language') === 'en' ? 'en' : 'zh'
  document.documentElement.lang = locale
  document.title = 'Tolfane · ' + diagramMessages[locale].title
  const root = document.getElementById('app')
  if (!root) return
  const native = await diagramRuntime()
  if (!native) {
    root.textContent = diagramMessages[locale].desktopOnly
    return
  }
  const { default: DiagramWorkbench } = await import('./components/diagram/DiagramWorkbench.vue')
  const i18n = createI18n({
    legacy: false, locale, fallbackLocale: 'en',
    messages: {
      zh: { diagram: diagramMessages.zh, desktop_tabs: desktopTabsZh, common: { restore: commonZh.restore } },
      en: { diagram: diagramMessages.en, desktop_tabs: desktopTabsEn, common: { restore: commonEn.restore } },
    },
  })
  createApp(DiagramWorkbench, { native }).use(i18n).use(ElementPlus).mount(root)
}

void mount().catch(error => {
  console.error('The drawing board could not be started', error)
  const root = document.getElementById('app')
  if (root) root.textContent = 'Tolfane · ' + diagramMessages.zh.shortcuts.launchError
})
