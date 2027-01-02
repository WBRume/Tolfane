import { existsSync, readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { describe, expect, it } from 'vitest'

const componentNames = [
  'AgentExecutionCenter.vue',
  'ExecutionNodeFormModal.vue',
  'ExecutionNodeTable.vue',
  'ExecutionNodeDiagnostics.vue',
]

function componentPath(name: string): string {
  const candidates = [
    resolve(process.cwd(), 'src/components/ops-nodes', name),
    resolve(process.cwd(), 'apps/web/src/components/ops-nodes', name),
  ]
  const match = candidates.find(candidate => existsSync(candidate))
  if (!match) throw new Error(`Could not locate ${name}`)
  return match
}

const forbidden = [
  'NODE_HOSTED_ENGINES',
  'opencode_enabled',
  'dsh_enabled',
  'clear_opencode_password',
  'clear_dsh_browser_token',
  "name === 'opencode'",
  "name === 'dsh'",
]

describe('ops-nodes schema-driven architecture guard', () => {
  for (const name of componentNames) {
    it(`${name} contains no hardcoded concrete Agent branches or legacy field names`, () => {
      const source = readFileSync(componentPath(name), 'utf8')
      for (const token of forbidden) {
        expect(source, `${name} must not contain ${token}`).not.toContain(token)
      }
    })
  }
})
