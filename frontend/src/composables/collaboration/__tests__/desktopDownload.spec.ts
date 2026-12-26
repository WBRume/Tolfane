import { Blob as NodeBlob } from 'node:buffer'
import { expect, it, vi } from 'vitest'
import { downloadTaskExport } from '../useTaskFileExport'

const save = vi.hoisted(() => vi.fn())
vi.mock('@/utils/runtime', () => ({ getSddDesktop: () => ({ download: { save } }) }))
vi.mock('@/services/collaborationApi', () => ({ collaborationApi: vi.fn() }))

it('uses the native binary dialog and never falls back after cancel or failure', async () => {
  const bytes = new Uint8Array([0, 255, 7])
  const data = new NodeBlob([bytes], { type: 'application/octet-stream' }) as unknown as Blob
  save.mockResolvedValueOnce({ saved: true })
    .mockResolvedValueOnce({ canceled: true })
    .mockResolvedValueOnce({ saved: false, canceled: false, error: 'disk full' })
  await downloadTaskExport(data, '备份.bin')
  expect(save).toHaveBeenCalledWith({
    suggestedName: '备份.bin', data: bytes.buffer, mimeType: 'application/octet-stream',
  })
  await downloadTaskExport(data, '取消.bin')
  await expect(downloadTaskExport(data, '失败.bin')).rejects.toThrow('disk full')
  expect(save).toHaveBeenCalledTimes(3)
})
