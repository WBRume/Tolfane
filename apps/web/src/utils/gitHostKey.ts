export function gitHostKeyReason(detail: string) {
  if (/remote host identification has changed|host key for .+ has changed|SSH 主机密钥已变化/i.test(detail)) {
    return 'git_ssh_host_key_changed'
  }
  if (/host key verification failed|no [\w-]+ host key is known for|revoked host key detected|SSH 主机密钥校验失败/i.test(detail)) {
    return 'git_ssh_host_key'
  }
  return null
}
