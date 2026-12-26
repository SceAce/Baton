import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

// Minimal React stand-in: components render to plain objects so the observer
// page and sidebar slots can be exercised without a browser bundle.
function createReactMock() {
  const Fragment = Symbol('Fragment')
  const createElement = (type: any, props: any, ...children: any[]) => {
    const normalized = children.length === 0 ? undefined : (children.length === 1 ? children[0] : children)
    return { type, props: Object.assign({}, props || {}, { children: normalized }) }
  }
  let hookValue: any
  return {
    Fragment,
    createElement,
    useState: (init: any) => [hookValue !== undefined ? hookValue : init, () => {}],
    useMemo: (fn: () => any) => fn(),
    useEffect: () => {},
    useCallback: (fn: any) => fn,
    useRef: (init: any) => ({ current: init }),
    __setHookValue: (value: any) => { hookValue = value },
  }
}

function loadClient() {
  const code = readFileSync(new URL('../lib/client.js', import.meta.url), 'utf8')
  const ReactMock = createReactMock()
  let registration: any
  const win: any = { __ModuleLoader__: { load(reg: any) { registration = reg } } }
  const fn = new Function('window', 'require', code) as (w: any, req: any) => void
  fn(win, (spec: string) => spec === 'react' ? ReactMock : {})
  assert.ok(registration)
  return { mod: registration.factory((spec: string) => spec === 'react' ? ReactMock : {}), ReactMock }
}

function expand(node: any): any {
  if (node == null || typeof node !== 'object') return node
  if (Array.isArray(node)) return node.map(expand)
  if (typeof node.type === 'function') return expand(node.type(node.props))
  return Object.assign({}, node, {
    props: Object.assign({}, node.props || {}, {
      children: node.props && node.props.children !== undefined ? expand(node.props.children) : node.props && node.props.children,
    }),
  })
}

function elements(node: any, out: any[] = []): any[] {
  if (node == null || typeof node !== 'object') return out
  if (Array.isArray(node)) { for (const item of node) elements(item, out); return out }
  out.push(node)
  const children = node.props && node.props.children
  if (children !== undefined) elements(children, out)
  return out
}

function textOf(node: any): string {
  if (node == null) return ''
  if (typeof node === 'string' || typeof node === 'number') return String(node)
  if (Array.isArray(node)) return node.map(textOf).join('')
  if (typeof node === 'object') return textOf(node.props && node.props.children)
  return ''
}

function makeCatalog(T: any) {
  return T.buildSessionCatalog({}, {
    ids: ['session-new', 'session-old', 'session-mid', 'session-empty'],
    byId: {
      'session-new': { id: 'session-new', displayTitle: 'CTF Web 靶机取 flag 复盘', updatedAt: 500 },
      'session-old': { id: 'session-old', displayTitle: '用 ctf2 工具参加 DASCTF', updatedAt: 100 },
      'session-mid': { id: 'session-mid', displayTitle: '安卓备份镜像恢复密钥', updatedAt: 300 },
      'session-empty': { id: 'session-empty', displayTitle: '空会话', updatedAt: 50 },
    },
  })
}

test('client observer UI: buckets sort by creation time, show titles, and hide empty sessions by default', () => {
  const { mod } = loadClient()
  const T = mod.__test
  T.setSessionListState({
    ids: ['session-new', 'session-old', 'session-mid', 'session-empty'],
    byId: {
      'session-new': { id: 'session-new', displayTitle: 'CTF Web 靶机取 flag 复盘', updatedAt: 500 },
      'session-old': { id: 'session-old', displayTitle: '用 ctf2 工具参加 DASCTF', updatedAt: 100 },
      'session-mid': { id: 'session-mid', displayTitle: '安卓备份镜像恢复密钥', updatedAt: 300 },
      'session-empty': { id: 'session-empty', displayTitle: '空会话', updatedAt: 50 },
    },
  })
  const data = {
    observer: {
      session_id: 'session-mid',
      counts: { total: 3, pending: 3, confirmed: 0, excluded: 0 },
      candidates: [
        { id: 'c1', value: 'flag{from_mid}', status: 'pending', sources: [{ session_id: 'session-mid', kind: 'bash', call_id: 'call-1', line: 3, excerpt: 'flag{from_mid}' }], first_seen_at: '2026-12-26T07:00:00Z', updated_at: '2026-12-26T07:00:00Z' },
      ],
      buckets: [
        { session_id: 'session-empty', counts: { total: 0, pending: 0, confirmed: 0, excluded: 0 } },
        { session_id: 'session-old', counts: { total: 1, pending: 1, confirmed: 0, excluded: 0 } },
        { session_id: 'session-mid', counts: { total: 1, pending: 1, confirmed: 0, excluded: 0 } },
        { session_id: 'session-new', counts: { total: 1, pending: 0, confirmed: 1, excluded: 0 } },
      ],
      session_meta: {
        'session-empty': { created_at: 50 }, 'session-old': { created_at: 100 }, 'session-mid': { created_at: 300 }, 'session-new': { created_at: 500 },
      },
    },
  }
  const tree = expand(T.ObserverTab({
    data, filter: 'all', onFilter: () => {}, onDecide: () => {}, onClear: () => {},
    onIngest: () => {}, ingestText: '', onIngestText: () => {}, busy: false,
    sessionView: 'current', onSessionView: () => {},
  }))
  const all = elements(tree)
  const chips = all.filter(el => typeof el.props?.className === 'string' && el.props.className.includes('bl-session-chip'))
  // Current session first, then newest created; empty session hidden by default.
  assert.deepEqual(chips.map(chip => textOf(chip).replace(/\s+/g, ' ').trim()), [
    '安卓备份镜像恢复密钥#mid待 1',
    'CTF Web 靶机取 flag 复盘#new共 1',
    '用 ctf2 工具参加 DASCTF#old待 1',
  ])
  // Tooltip carries the full title and the creation time.
  assert.match(chips[0].props.title, /安卓备份镜像恢复密钥/)
  assert.match(chips[0].props.title, /创建时间/)
  assert.match(chips[0].props.title, /session-mid/)
  // Candidate card carries a small session-id badge whose tooltip names the task.
  const flagBadges = all.filter(el => typeof el.props?.className === 'string' && el.props.className.includes('bl-session-id'))
  assert.ok(flagBadges.length >= 1)
  assert.match(flagBadges[0].props.title, /安卓备份镜像恢复密钥/)
  assert.equal(textOf(flagBadges[0]), '#mid')
})

test('client sidebar: hover window lists pending flags with session id/title, badge shows counts', () => {
  const { mod } = loadClient()
  const T = mod.__test
  T.setSessionListState({
    ids: ['session-abc'],
    byId: { 'session-abc': { id: 'session-abc', displayTitle: 'CTF Web 题 flag 求解与阶段复盘', updatedAt: 900 } },
  })
  T.setFlagSummary({
    sessions: {
      abc: {
        session_id: 'session-abc',
        counts: { total: 5, pending: 4, confirmed: 1, excluded: 0 },
        pending_candidates: [
          { id: 'a', value: 'flag{first}', first_seen_at: '', updated_at: '', source_count: 1 },
          { id: 'b', value: 'flag{second}', first_seen_at: '', updated_at: '', source_count: 1 },
          { id: 'c', value: 'flag{third}', first_seen_at: '', updated_at: '', source_count: 1 },
          { id: 'd', value: 'flag{fourth}', first_seen_at: '', updated_at: '', source_count: 1 },
        ],
      },
    },
    counts: { total: 5, pending: 4, confirmed: 1, excluded: 0 },
    session_meta: { 'session-abc': { created_at: 900 } },
  })
  const badge = expand(T.SessionFlagBadge({ sessionId: 'session-abc' }))
  assert.equal(textOf(badge), '⚑ 4')
  assert.match(badge.props.title, /CTF Web 题 flag 求解与阶段复盘/)
  const hover = expand(T.SessionFlagHover({ sessionId: 'session-abc' }))
  const text = textOf(hover)
  assert.match(text, /Baton 候选 Flag/)
  assert.match(text, /#abc/)
  assert.match(text, /flag\{first\}/)
  assert.match(text, /flag\{second\}/)
  assert.doesNotMatch(text, /flag\{fourth\}/) // capped at three rows; a "还有" line mentions the rest
  assert.match(text, /还有 1 条待确认/)
  assert.match(text, /在观察层查看/)
})
