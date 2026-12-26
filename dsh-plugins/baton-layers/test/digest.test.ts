import test from 'node:test'
import assert from 'node:assert/strict'
import { digestSafeText } from '../src/index.ts'

test('digest: strips attachment metadata, raw ls listing, local paths, URLs and flag-shaped values', () => {
  const raw = [
    '<system-reminder>secret system text</system-reminder>',
    '{"attachment":{"file_id":"f-123","file_name":"voip.zip","mime_type":"application/zip","expires_at":"2026-12-27T00:00:00Z"}}',
    'total 692',
    'drwxr-xr-x 2 sceace sceace 4096 Dec 26 23:00 /home/sceace/Tmp/D3CTF2025/voip',
    'https://example.invalid/access?token=abc',
    'found flag{demo_123456} and /proc/kallsyms',
  ].join('\n')
  const out = digestSafeText(raw, 1000)
  assert.equal(out.includes('file_id'), false)
  assert.equal(out.includes('expires_at'), false)
  assert.equal(out.includes('voip.zip'), false)
  assert.equal(out.includes('drwxr-xr-x'), false)
  assert.equal(out.includes('/home/sceace'), false)
  assert.equal(out.includes('https://example.invalid'), false)
  assert.equal(out.includes('flag{demo_123456}'), false)
  assert.equal(out.includes('secret system text'), false)
  // Technical evidence stays available for retrieval.
  assert.ok(out.includes('/proc/kallsyms'))
  assert.ok(out.includes('[listing]'))
  assert.ok(out.includes('[attachment-meta]'))
  assert.ok(out.length <= 1000)
})
