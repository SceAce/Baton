import test from 'node:test'
import assert from 'node:assert/strict'
import { makeSharePolicy, sanitizeQuery, sanitizeText } from '../src/privacy.ts'

test('privacy: redacts secrets, private markers and candidate-like tokens', () => {
  const policy = makeSharePolicy(['PRIVATE_MARKER_X'])
  const raw =
    'use sk-test-1234567890abcdef and PRIVATE_MARKER_X; token=supersecret; flag{demo_candidate} and Bearer abcdefghij'
  const out = sanitizeText(policy, raw)
  assert.equal(out.includes('sk-test-1234567890abcdef'), false)
  assert.equal(out.includes('PRIVATE_MARKER_X'), false)
  assert.equal(out.includes('supersecret'), false)
  assert.equal(out.includes('flag{demo_candidate}'), false)
  assert.equal(out.includes('abcdefghij'), false)
  assert.ok(out.includes('[REDACTED_CANDIDATE]'))
  assert.ok(out.includes('[REDACTED_PRIVATE]'))
  assert.ok(out.includes('[REDACTED_SECRET]'))
})

test('privacy: marker matching is case-insensitive and placeholder candidates are redacted', () => {
  const policy = makeSharePolicy(['SecretMarker'])
  assert.equal(sanitizeText(policy, 'marker secretmarker here'), 'marker [REDACTED_PRIVATE] here')
  const out = sanitizeText(undefined, 'sample: flag{this_is_an_example}')
  assert.equal(out.includes('this_is_an_example'), false)
  assert.ok(out.includes('[REDACTED_CANDIDATE]'))
})

test('privacy: query sanitization collapses whitespace and truncates at 600 chars', () => {
  const long = `  hello\n\t world  ${'a'.repeat(700)}  `
  const out = sanitizeQuery(undefined, long)
  assert.equal(out.startsWith('hello world '), true)
  assert.ok(Array.from(out).length <= 602)
  assert.ok(out.endsWith(' …'))
})
