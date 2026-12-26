import { getSddDesktop } from '@/utils/runtime'
import { remoteUrlsMatch } from './localAgentUtils'

export type GitFetchRemote = { name: string; fetchUrl: string }

// The local resource protocol identifies a repository by a network
// remote. Git also accepts filesystem paths, which have no host identity.
export function isNetworkGitRemote(input: string): boolean {
  const raw = input.trim()
  if (/^[^@/\\\s]+@[^:/\\\s]+:[^/\\\s].*$/.test(raw)) return true
  if (!/^(?:https?|ssh|git):\/\//i.test(raw)) return false
  try {
    const url = new URL(raw)
    return !!url.hostname && url.pathname.length > 1
  } catch { return false }
}

export async function getLocalGitRemotes(repoPath: string): Promise<GitFetchRemote[]> {
  const git = getSddDesktop()?.git
  if (!repoPath || !git) return []
  try {
    const remotes = git.getFetchRemotes
      ? await git.getFetchRemotes(repoPath)
      : [{ name: 'origin', fetchUrl: (await git.getRemoteUrl(repoPath)).remoteUrl }]
    return remotes.filter(remote => remote.name && isNetworkGitRemote(remote.fetchUrl))
  } catch {
    return []
  }
}

export function chooseGitRemote(
  remotes: GitFetchRemote[],
  options: { currentUrl?: string; preferredUrl?: string } = {},
): GitFetchRemote | undefined {
  const current = remotes.find(remote => remoteUrlsMatch(remote.fetchUrl, options.currentUrl))
  if (current) return current
  return remotes.find(remote => remote.name.toLowerCase() === 'origin')
    || remotes.find(remote => remoteUrlsMatch(remote.fetchUrl, options.preferredUrl))
    || remotes[0]
}
