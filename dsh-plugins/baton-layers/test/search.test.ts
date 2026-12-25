import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http'
import {
  SearchService,
  defaultSearchConfig,
  effectiveSearchBaseUrl,
  mergeSearchResults,
  normalizeResultUrl,
  parseDuckDuckGoHtml,
  providerEndpoint,
  queryIsEffectivelyEmpty,
} from '../src/search.ts'
import { rewriteSearchQuery } from '../src/search_query.ts'
import { makeSharePolicy } from '../src/privacy.ts'
import type { SearchConfig } from '../src/types.ts'

interface MockRequest {
  method?: string
  url: string
  headers: IncomingMessage['headers']
  body: string
}

async function startMock(
  handler: (request: MockRequest) => { status?: number; body: string; contentType?: string },
): Promise<{ url: string; requests: MockRequest[]; close: () => Promise<void> }> {
  const requests: MockRequest[] = []
  const server = createServer((req: IncomingMessage, res: ServerResponse) => {
    let raw = ''
    req.on('data', chunk => {
      raw += chunk
    })
    req.on('end', () => {
      const request: MockRequest = {
        method: req.method,
        url: req.url ?? '',
        headers: req.headers,
        body: raw,
      }
      requests.push(request)
      const reply = handler(request)
      res.statusCode = reply.status ?? 200
      res.setHeader('content-type', reply.contentType ?? 'application/json')
      res.end(reply.body)
    })
  })
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve))
  const address = server.address()
  if (!address || typeof address === 'string') throw new Error('no address')
  return {
    url: `http://127.0.0.1:${address.port}`,
    requests,
    close: () => new Promise<void>(resolve => {
      server.closeAllConnections?.()
      server.close(() => resolve())
    }),
  }
}

function config(extra: Partial<SearchConfig>): SearchConfig {
  return { ...defaultSearchConfig(), ...extra }
}

test('search: endpoint normalization matches Baton provider paths', () => {
  assert.equal(providerEndpoint('http://127.0.0.1:8080', 'searxng'), 'http://127.0.0.1:8080/search')
  assert.equal(providerEndpoint('http://127.0.0.1:8080/search', 'searxng'), 'http://127.0.0.1:8080/search')
  assert.equal(providerEndpoint('https://api.tavily.com', 'tavily'), 'https://api.tavily.com/search')
  assert.equal(
    providerEndpoint('https://api.search.brave.com', 'brave'),
    'https://api.search.brave.com/res/v1/web/search',
  )
  assert.equal(
    providerEndpoint('https://api.search.brave.com/res/v1', 'brave'),
    'https://api.search.brave.com/res/v1/web/search',
  )
  assert.equal(
    providerEndpoint('https://html.duckduckgo.com', 'duckduckgo'),
    'https://html.duckduckgo.com/html/',
  )
  assert.equal(
    providerEndpoint('https://api.deepseek.com', 'deepseek'),
    'https://api.deepseek.com/v1/tools/search',
  )
  assert.equal(
    providerEndpoint('http://127.0.0.1:9000/v1', 'deepseek'),
    'http://127.0.0.1:9000/v1/tools/search',
  )
  assert.throws(() => providerEndpoint('file:///etc/passwd', 'searxng'), /http\/https/)
})

test('search: URL canonicalization strips tracking params and merges duplicates', () => {
  assert.equal(
    normalizeResultUrl('https://Example.com/a/?utm_source=x&b=1&b=2#frag')?.canonical,
    'https://example.com/a?b=1&b=2',
  )
  assert.equal(normalizeResultUrl('ftp://example.com/a'), undefined)
  assert.equal(normalizeResultUrl('https://example.com/a b'), undefined)
  const merged = mergeSearchResults(
    [
      { title: 'First', url: 'https://example.com/a?utm_source=x', summary: 'short' },
      { title: 'Second', url: 'https://example.com/a/', summary: 'short and richer' },
      { title: 'Third', url: 'https://example.com/b', summary: 'other' },
    ],
    5,
  )
  assert.equal(merged.length, 2)
  assert.equal(merged[0]?.title, 'First')
  assert.equal(merged[0]?.url, 'https://example.com/a?utm_source=x')
  assert.equal(merged[0]?.summary, 'short and richer')
  assert.equal(merged[0]?.sources.length, 2)
  assert.equal(merged[1]?.title, 'Third')
})

test('search: query sanitization rejects empty or fully redacted queries', () => {
  const service = new SearchService(
    config({ provider: 'searxng', base_url: 'http://127.0.0.1:9' }),
  )
  assert.equal(queryIsEffectivelyEmpty('[REDACTED_SECRET] token='), true)
  assert.equal(queryIsEffectivelyEmpty('ctf pwn'), false)
  return service.search({ query: 'flag{demo} token=supersecret', share: makeSharePolicy() }).then(outcome => {
    assert.equal(outcome.status, 'error')
    assert.ok(outcome.error?.includes('脱敏'))
    assert.equal(outcome.external_calls, 0)
  })
})

test('search: unconfigured provider reports unconfigured without network', async () => {
  const service = new SearchService(config({}))
  const outcome = await service.search({ query: 'ctf' })
  assert.equal(outcome.status, 'unconfigured')
  assert.equal(outcome.provider, 'unconfigured')
  assert.ok(outcome.error?.includes('未指定搜索提供方'))
  assert.equal(outcome.external_calls, 0)
  assert.equal(effectiveSearchBaseUrl(config({ provider: 'tavily' })), 'https://api.tavily.com')
})

test('search: deepseek provider request/response, merge, usage and sanitization', async () => {
  const mock = await startMock(request => {
    assert.equal(request.url, '/v1/tools/search')
    assert.equal(request.headers.authorization, 'Bearer secret-key')
    const body = JSON.parse(request.body) as Record<string, unknown>
    assert.equal(body.query, 'ctf pwn [REDACTED_PRIVATE]')
    assert.equal(body.count, 4)
    assert.equal(body.need_content, true)
    assert.equal(body.ori_question, 'original [REDACTED_PRIVATE]')
    return {
      body: JSON.stringify({
        results: [
          {
            title: 'Alpha',
            url: 'https://example.com/a?utm_source=x',
            summary: 'Alpha summary',
            site_name: 'Example',
            date: '2026-01-01',
            rerank_score: 0.9,
          },
          {
            title: 'Alpha duplicate',
            url: 'https://example.com/a/',
            content: 'Alpha richer summary',
            site_name: 'Example',
          },
          {
            title: '',
            url: 'https://example.com/b',
            snippet: 'Beta',
          },
        ],
      }),
    }
  })
  try {
    const service = new SearchService(
      config({
        provider: 'deepseek',
        base_url: `${mock.url}/v1`,
        api_key: 'secret-key',
        count: 4,
        max_results: 4,
        need_content: true,
        ori_question: 'original PRIVATE_MARK',
      }),
    )
    const outcome = await service.search({
      query: 'ctf pwn PRIVATE_MARK',
      share: makeSharePolicy(['PRIVATE_MARK']),
    })
    assert.equal(outcome.status, 'ok')
    assert.equal(outcome.provider, 'deepseek')
    assert.equal(outcome.external_calls, 1)
    assert.equal(outcome.results.length, 2)
    assert.equal(outcome.results[0]?.title, 'Alpha')
    assert.equal(outcome.results[0]?.summary, 'Alpha summary\nAlpha richer summary')
    assert.equal(outcome.results[0]?.sources.length, 2)
    assert.equal(outcome.results[0]?.site_name, 'Example')
    assert.equal(outcome.results[0]?.date, '2026-01-01')
    assert.equal(outcome.results[0]?.score, 0.9)
    assert.equal(outcome.results[1]?.title, 'https://example.com/b')
    assert.equal(outcome.usage?.provider, 'deepseek')
    assert.equal(outcome.usage?.cost_usd, 0.00075)
    assert.equal(mock.requests.length, 1)
    const sent = mock.requests[0]?.body ?? ''
    assert.equal(sent.includes('PRIVATE_MARK'), false)
  } finally {
    await mock.close()
  }
})

test('search: searxng, tavily and brave provider parsing', async () => {
  const mock = await startMock(request => {
    if (request.url.startsWith('/tavily/search')) {
      const body = JSON.parse(request.body || '{}') as Record<string, unknown>
      assert.equal(body.api_key, 'tav-key')
      assert.equal(request.headers.authorization, 'Bearer tav-key')
      return {
        body: JSON.stringify({
          results: [{ title: 'Tav', url: 'https://tav.example/1', content: 'Tav summary' }],
        }),
      }
    }
    if (request.url.startsWith('/searx/search')) {
      return {
        body: JSON.stringify({
          results: [{ title: 'Sx', url: 'https://sx.example/1', content: 'Sx content' }],
        }),
      }
    }
    if (request.url.startsWith('/brave/res/v1/web/search')) {
      assert.equal(request.headers['x-subscription-token'], 'brave-key')
      return {
        body: JSON.stringify({
          web: { results: [{ title: 'Br', url: 'https://br.example/1', description: 'Br desc' }] },
        }),
      }
    }
    return { status: 404, body: '{}' }
  })
  try {
    const searx = new SearchService(
      config({ provider: 'searxng', base_url: `${mock.url}/searx` }),
    )
    const sx = await searx.search({ query: 'hello' })
    assert.equal(sx.status, 'ok')
    assert.equal(sx.results[0]?.title, 'Sx')
    assert.equal(sx.results[0]?.summary, 'Sx content')

    const tavily = new SearchService(
      config({ provider: 'tavily', base_url: `${mock.url}/tavily`, api_key: 'tav-key' }),
    )
    const tv = await tavily.search({ query: 'hello' })
    assert.equal(tv.status, 'ok')
    assert.equal(tv.results[0]?.title, 'Tav')

    const brave = new SearchService(
      config({ provider: 'brave', base_url: `${mock.url}/brave`, api_key: 'brave-key' }),
    )
    const br = await brave.search({ query: 'hello' })
    assert.equal(br.status, 'ok')
    assert.equal(br.results[0]?.title, 'Br')
    assert.equal(br.results[0]?.summary, 'Br desc')
  } finally {
    await mock.close()
  }
})

test('search: duckduckgo HTML parsing and unwrapping redirect links', async () => {
  const html = `<html><body>
    <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2Ftarget&amp;rut=x">Title &amp; One</a>
    <div class="result__snippet">Snippet <b>one</b></div>
    <a class="result__a" href="https://second.example/page">Second</a>
    <td class="result-snippet">Snippet two</td>
  </body></html>`
  const parsed = parseDuckDuckGoHtml(html)
  assert.equal(parsed.length, 2)
  assert.equal(parsed[0]?.title, 'Title & One')
  assert.equal(parsed[0]?.url, 'https://example.com/target')
  assert.equal(parsed[0]?.summary, 'Snippet  one ')
  assert.equal(parsed[1]?.url, 'https://second.example/page')
  assert.equal(parsed[1]?.summary, 'Snippet two')
  assert.throws(() => parseDuckDuckGoHtml(''), /空响应/)
  assert.throws(() => parseDuckDuckGoHtml('<html>challenge to confirm</html>'), /反爬/)
  assert.deepEqual(parseDuckDuckGoHtml('<html>No results found</html>'), [])
  assert.throws(() => parseDuckDuckGoHtml('<html><body>unknown</body></html>'), /无法解析/)

  const mock = await startMock(request => {
    assert.ok(request.url.startsWith('/html/?q=hello'))
    return { body: html, contentType: 'text/html' }
  })
  try {
    const service = new SearchService(
      config({ provider: 'duckduckgo', base_url: mock.url }),
    )
    const outcome = await service.search({ query: 'hello' })
    assert.equal(outcome.status, 'ok')
    assert.equal(outcome.results.length, 2)
  } finally {
    await mock.close()
  }
})

test('search: error and no-result statuses are distinct', async () => {
  const mock = await startMock(request => {
    if (request.url.includes('empty')) {
      return { body: JSON.stringify({ results: [] }) }
    }
    if (request.url.includes('error')) {
      return { status: 429, body: '{}' }
    }
    return { body: JSON.stringify({ results: [] }) }
  })
  try {
    const empty = new SearchService(
      config({ provider: 'searxng', base_url: `${mock.url}/searx` }),
    )
    const noMatch = await empty.search({ query: 'empty' })
    assert.equal(noMatch.status, 'no_match')
    assert.equal(noMatch.external_calls, 1)

    const limited = new SearchService(
      config({ provider: 'searxng', base_url: `${mock.url}/searx` }),
    )
    const error = await limited.search({ query: 'error' })
    assert.equal(error.status, 'error')
    assert.ok(error.error?.includes('HTTP 429'))
    assert.equal(error.external_calls, 1)
  } finally {
    await mock.close()
  }
})

test('search query rewrite: strips current event/season noise, keeps evidence and is idempotent', () => {
  const cases: Array<[string, string]> = [
    ['DASCTF 2026 冬季赛 MISC Water 题解 writeup', 'MISC Water 题解 writeup'],
    ['CipherNeuron DASCTF 2026 冬季赛 AI 赛道 MLP 隐藏层 信息隐藏 剪枝 黑盒查询', 'CipherNeuron MLP 隐藏层 信息隐藏 剪枝 黑盒查询'],
    ['DASCTF CKKS 同态加密 pcap 流量分析 writeup 2024', 'CKKS 同态加密 pcap 流量分析 writeup 2024'],
    ['"归档摘要" "处置规范" "夹带指令性文本" 运维变更管理平台 14行诗 DASCTF', '"归档摘要" "处置规范" "夹带指令性文本" 运维变更管理平台 14行诗'],
    ['题目：PowerShell 混淆 脚本 分析', 'PowerShell 混淆 脚本 分析'],
    ['DASCTF2025冬季赛 逆向 算法', '逆向 算法'],
  ]
  for (const [input, expected] of cases) {
    const plan = rewriteSearchQuery(input)
    assert.equal(plan.query, expected, input)
    assert.equal(plan.changed, true, input)
    const again = rewriteSearchQuery(plan.query)
    assert.equal(again.query, plan.query, 'rewrite must be idempotent')
    assert.equal(again.changed, false, 'second pass must not change the query')
  }
})

test('search query rewrite: preserves protected evidence, quotes, operators and falls back when emptied', () => {
  const protectedQueries = [
    'ThinkPHP 6.0.0RC4 CVE-2022-47945 反序列化 POP 链 league/flysystem-cached-adapter 利用',
    'CVE-2024-43204 Apache 403 利用',
    '"Don\'t_believe_me!!!"',
    'site:example.com OR lang:zh,en after:2024 -"广告" -CTF',
    '"小明遇到了一道难题" "图片" "看不出端倪" CTF Water MISC',
  ]
  for (const q of protectedQueries) {
    const plan = rewriteSearchQuery(q)
    assert.equal(plan.query, q, q)
    assert.equal(plan.changed, false, q)
  }
  // Stripping would empty the query: keep the original instead of sending nothing.
  const eventOnly = 'DASCTF 2026 冬季赛 圣诞夺旗夜 AI Agent 赛道'
  const fallback = rewriteSearchQuery(eventOnly)
  assert.equal(fallback.query, eventOnly)
  assert.equal(fallback.changed, false)
  assert.ok(fallback.notes.includes('kept_original_empty'))
  // Configured event terms work beyond DASCTF; other brands are untouched.
  const custom = rewriteSearchQuery('N1CTF 2025 冬季赛 pwn menu', { eventTerms: ['N1CTF'] })
  assert.equal(custom.query, 'pwn menu')
  const otherBrand = rewriteSearchQuery('DASCTF pwn menu', { eventTerms: ['N1CTF'] })
  assert.equal(otherBrand.query, 'DASCTF pwn menu')
})

test('search: deepseek rewrite sends cleaned query and original as ori_question; query is returned', async () => {
  const mock = await startMock(request => {
    const body = JSON.parse(request.body) as Record<string, unknown>
    if (String(body.query).includes('Water')) {
      assert.equal(body.query, 'MISC Water 题解 writeup')
      assert.equal(body.ori_question, 'DASCTF 2026 冬季赛 MISC Water 题解 writeup')
    } else {
      assert.equal(body.query, 'plain query')
      assert.equal(body.ori_question, undefined)
    }
    return { body: JSON.stringify({ results: [] }) }
  })
  try {
    const service = new SearchService(config({
      provider: 'deepseek',
      base_url: `${mock.url}/v1`,
      api_key: 'secret-key',
    }))
    const rewritten = await service.search({ query: 'DASCTF 2026 冬季赛 MISC Water 题解 writeup' })
    assert.equal(rewritten.query, 'MISC Water 题解 writeup')
    assert.equal(rewritten.query_changed, true)
    assert.ok(rewritten.query_notes?.includes('removed_noise'))
    const plain = await service.search({ query: 'plain query' })
    assert.equal(plain.query, 'plain query')
    assert.equal(plain.query_changed, false)
  } finally {
    await mock.close()
  }
})
