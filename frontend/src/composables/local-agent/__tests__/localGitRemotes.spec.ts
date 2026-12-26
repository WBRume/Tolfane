import { expect, it } from 'vitest'
import { isNetworkGitRemote } from '../localGitRemotes'

it('separates clone sources on disk from network remotes', () => {
  for (const path of ['G:/repo', 'C:\\repo', 'file:///tmp/repo', '../repo', '/repo', 'https://host/']) {
    expect(isNetworkGitRemote(path)).toBe(false)
  }
  for (const url of ['git@host:org/project.git', 'https://host/org/repo', 'ssh://user@host:22/org/repo']) {
    expect(isNetworkGitRemote(url)).toBe(true)
  }
})
