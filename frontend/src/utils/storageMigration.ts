// Runs before dynamically importing stores, i18n and the HTTP client. Only
// copy missing values. A failed write must leave the source key intact.
function transfer(store: Storage, previous: string, current: string, copy = true) {
  const value = store.getItem(previous)
  if (value === null) return
  if (copy && store.getItem(current) === null) store.setItem(current, value)
  store.removeItem(previous)
}

export function migrateStorage() {
  const server = localStorage.getItem('api.serverUrl')
  const previousServer = localStorage.getItem('sdd_server_url')
  // Never attach a token from a previous endpoint to another server.
  const sameServer = server === null || server === previousServer
  transfer(localStorage, 'sdd_token', 'auth.token', sameServer)
  transfer(localStorage, 'sdd_ws_id', 'workspace.currentId', sameServer)
  transfer(localStorage, 'sdd_server_url', 'api.serverUrl')
  transfer(localStorage, 'sdd_last_login_email', 'auth.lastEmail')
  transfer(localStorage, 'sdd_lang', 'ui.language')
  transfer(localStorage, 'sdd_sop_tasklist_expanded', 'chat.taskList.expanded')
  transfer(localStorage, 'sdd.chat.workbench.mode', 'chat.workbench.mode')
  transfer(localStorage, 'tf_pinned_search_floats', 'search.pinnedFloats')
  for (const key of ['access_token', 'share_id', 'token']) {
    transfer(sessionStorage, `sdd.share.${key}`, `share.${key}`, sameServer)
  }
}
