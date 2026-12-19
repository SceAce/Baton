'use strict';

/* ==========================================================================
 * Baton V1 · CTF 协作控制台 — 前端应用
 *
 * 结构：
 *   1. 常量、标签映射与安全工具
 *   2. API 层（同源 /api）
 *   3. 应用状态、请求编号与幂等
 *   4. Toast 与模态框
 *   5. 渲染层（侧栏、顶栏、题目详情各区域）
 *   6. SSE、事件去重、补取与状态恢复
 *   7. 用户操作（控制、追问、目标、材料、候选、任务、快照、结束、新建）
 *   8. 启动与全局事件绑定
 *
 * 安全约定：任何来自服务端/模型/附件/日志的文字都只能作为 textContent 或
 * DOM 文本节点插入；本文件不使用 innerHTML / outerHTML / insertAdjacentHTML /
 * document.write / eval / new Function。外部链接只允许 http(s) 且带
 * rel="noopener noreferrer"。
 * ========================================================================== */

/* --------------------------------------------------------------------------
 * 1. 常量、标签映射与安全工具
 * -------------------------------------------------------------------------- */

const SVG_NS = 'http://www.w3.org/2000/svg';
const API_BASE = '/api';
const STATE_REFRESH_DEBOUNCE_MS = 100;
const CANDIDATE_CLICK_DEBOUNCE_MS = 450;
const MAX_EVENTS = 240;
const MAX_EVENT_PAYLOAD_CHARS = 5000;
const MAX_JSON_CHARS = 8000;
const MAX_HISTORY_EVENTS = 40;

const PROBLEM_STATUS_META = {
  running: { label: '运行中', tone: 'green', live: true },
  paused: { label: '已暂停', tone: 'amber', live: false },
  stopping: { label: '停止中', tone: 'amber', live: true },
  stopped: { label: '已停止', tone: 'gray', live: false },
  waiting_user: { label: '等待补充', tone: 'cyan', live: false },
  completed: { label: '已确认解决', tone: 'green', live: false },
  ended: { label: '未解决结束', tone: 'gray', live: false },
};

const WAITING_META = {
  missing_material: { label: '缺少材料', tone: 'amber' },
  awaiting_user: { label: '等待用户补充', tone: 'blue' },
  need_clarification: { label: '需要澄清', tone: 'blue' },
  model_invalid: { label: '模型答复无效', tone: 'red' },
  model_error: { label: '模型调用失败', tone: 'red' },
  unconfigured: { label: '模型服务未配置', tone: 'red' },
  budget_limit: { label: '达到费用上限', tone: 'amber' },
  time_limit: { label: '达到时间上限', tone: 'amber' },
  blocked: { label: '任务受阻', tone: 'amber' },
  no_progress: { label: '暂无进展', tone: 'amber' },
};

const TASK_STATUS_META = {
  queued: { label: '排队中', tone: 'blue' },
  running: { label: '运行中', tone: 'cyan', live: true },
  completed: { label: '已完成', tone: 'green' },
  failed: { label: '失败', tone: 'red' },
  waiting_material: { label: '等待材料', tone: 'amber' },
  cancelled: { label: '已取消', tone: 'gray' },
  interrupted: { label: '已中断', tone: 'violet' },
};

const ATTEMPT_STATUS_META = {
  ...TASK_STATUS_META,
  superseded: { label: '已被取代', tone: 'gray' },
};

const REPORT_STATUS_META = {
  completed: { label: '已完成', tone: 'green' },
  failed: { label: '失败', tone: 'red' },
  waiting_material: { label: '等待材料', tone: 'amber' },
  cancelled: { label: '已取消', tone: 'gray' },
  interrupted: { label: '已中断', tone: 'violet' },
};

const CANDIDATE_STATUS_META = {
  pending: { label: '待确认', tone: 'amber', live: true },
  confirmed: { label: '已确认', tone: 'green' },
  excluded: { label: '已排除', tone: 'gray' },
};

const TASK_KIND_META = {
  text_analysis: { label: '文本分析', tone: 'cyan' },
  inspect: { label: '检查分析', tone: 'blue' },
  shell: { label: '命令执行', tone: 'violet' },
  search: { label: '公开搜索', tone: 'teal' },
  fingerprint: { label: '指纹匹配', tone: 'amber' },
  dialogue: { label: '对话建议', tone: 'blue' },
};

const MATERIAL_KIND_META = {
  text: { label: '文本', tone: 'cyan' },
  elf: { label: 'ELF', tone: 'violet' },
  archive: { label: '归档', tone: 'amber' },
  image: { label: '图像', tone: 'blue' },
  pdf: { label: 'PDF', tone: 'red' },
  binary: { label: '二进制', tone: 'violet' },
  document: { label: '文档', tone: 'blue' },
  other: { label: '其他', tone: 'gray' },
};

const MODULE_STATUS_META = {
  ok: { label: '匹配成功', tone: 'green' },
  no_match: { label: '无匹配', tone: 'gray' },
  unconfigured: { label: '未配置', tone: 'amber' },
  timeout: { label: '超时', tone: 'red' },
  error: { label: '调用失败', tone: 'red' },
};

const RUN_STATUS_META = {
  running: { label: '运行中', tone: 'cyan', live: true },
  committed: { label: '已提交', tone: 'green' },
  completed: { label: '已完成', tone: 'green' },
  succeeded: { label: '成功', tone: 'green' },
  failed: { label: '失败', tone: 'red' },
  invalid: { label: '无效答复', tone: 'red' },
  error: { label: '错误', tone: 'red' },
  stale: { label: '已过期', tone: 'amber' },
  aborted: { label: '已中止', tone: 'amber' },
  interrupted: { label: '已中断', tone: 'violet' },
  skipped: { label: '已跳过', tone: 'gray' },
  cancelled: { label: '已取消', tone: 'gray' },
  pending: { label: '等待中', tone: 'blue' },
  unconfigured: { label: '未配置', tone: 'amber' },
};

const RUN_MODE_META = {
  mock: { label: '模拟', tone: 'amber' },
  real: { label: '真实', tone: 'green' },
  unconfigured: { label: '未配置', tone: 'red' },
};

const FINGERPRINT_KIND_META = {
  initial: { label: '初始指纹', tone: 'cyan' },
  task: { label: '任务指纹', tone: 'blue' },
};

const SOURCE_KIND_META = {
  event: '事件',
  report: '报告',
  log: '日志',
  replay: '回放',
  worker: '执行日志',
  observer: '观察器',
  candidate: '候选事件',
  task: '任务',
  attempt: '执行尝试',
  report_candidate: '报告候选',
  ready: '就绪',
  line: '日志行',
};

const OUTCOME_META = {
  solved: { label: '已确认解决', tone: 'green' },
  ended: { label: '未解决结束', tone: 'gray' },
};

const CAPABILITY_DEFS = [
  { key: 'workflow', label: '工作流', icon: 'cpu' },
  { key: 'fingerprint', label: '指纹', icon: 'fingerprint' },
  { key: 'search', label: '搜索', icon: 'search' },
  { key: 'dialogue', label: '对话', icon: 'chat' },
];

const FOLLOWUP_LOCKED = new Set(['stopped', 'stopping', 'completed', 'ended']);
const TERMINAL_STATUSES = new Set(['completed', 'ended']);
const ACTIVE_STATUSES = new Set(['running', 'paused', 'waiting_user']);

const EVENT_SOURCE_URL = (pid, after) =>
  `${API_BASE}/problems/${encodeURIComponent(pid)}/stream?after=${encodeURIComponent(String(after))}`;

/* ------------------------------ DOM 工具 ------------------------------ */

function byId(id) {
  return document.getElementById(id);
}

function $(selector, root) {
  return (root || document).querySelector(selector);
}

function $$(selector, root) {
  return Array.from((root || document).querySelectorAll(selector));
}

const FORBIDDEN_PROP = new Set(['innerHTML', 'outerHTML', 'insertAdjacentHTML', 'html']);

/**
 * 创建 DOM 元素。字符串子节点始终作为文本节点插入；不接受 innerHTML。
 */
function h(tag, props, ...children) {
  const el = document.createElement(tag);
  if (props) {
    for (const [key, value] of Object.entries(props)) {
      if (value === null || value === undefined || value === false) continue;
      if (FORBIDDEN_PROP.has(key)) throw new Error('Refusing to set ' + key);
      if (key === 'class') {
        el.className = String(value);
      } else if (key === 'text') {
        el.textContent = String(value);
      } else if (key === 'dataset') {
        for (const [dk, dv] of Object.entries(value)) {
          if (dv !== null && dv !== undefined && dv !== false) el.dataset[dk] = String(dv);
        }
      } else if (key === 'on') {
        for (const [evt, handler] of Object.entries(value)) {
          if (typeof handler === 'function') el.addEventListener(evt, handler);
        }
      } else if (key === 'attrs') {
        for (const [ak, av] of Object.entries(value)) {
          if (av === null || av === undefined || av === false) continue;
          el.setAttribute(ak, av === true ? '' : String(av));
        }
      } else if (key === 'value') {
        el.value = value === null || value === undefined ? '' : String(value);
      } else if (key === 'checked' || key === 'disabled' || key === 'hidden' || key === 'open' || key === 'selected') {
        el[key] = Boolean(value);
      } else if (key === 'style' && value && typeof value === 'object') {
        for (const [sk, sv] of Object.entries(value)) {
          if (sv !== null && sv !== undefined) el.style.setProperty(sk, String(sv));
        }
      } else if (value === true) {
        el.setAttribute(key, '');
      } else {
        el.setAttribute(key, String(value));
      }
    }
  }
  appendChildren(el, children);
  return el;
}

function appendChildren(parent, children) {
  for (const child of children) {
    if (child === null || child === undefined || child === false || child === true) continue;
    if (Array.isArray(child)) {
      appendChildren(parent, child);
    } else if (child instanceof Node) {
      parent.appendChild(child);
    } else if (child instanceof DocumentFragment) {
      parent.appendChild(child);
    } else {
      parent.appendChild(document.createTextNode(String(child)));
    }
  }
}

function svgIcon(name, className) {
  const svg = document.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('class', className || 'icon');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  const use = document.createElementNS(SVG_NS, 'use');
  use.setAttribute('href', '#i-' + name);
  svg.appendChild(use);
  return svg;
}

function clearNode(el) {
  if (el) el.replaceChildren();
}

function setText(el, text) {
  if (el) el.textContent = text === null || text === undefined ? '' : String(text);
}

function fragment(...children) {
  const frag = document.createDocumentFragment();
  appendChildren(frag, children);
  return frag;
}

function clampNumber(value, min, max) {
  const n = Number(value);
  if (!Number.isFinite(n)) return min;
  return Math.min(max, Math.max(min, n));
}

function safeSelection(el, prop) {
  try {
    const value = el[prop];
    return typeof value === 'number' ? value : null;
  } catch {
    return null;
  }
}

/* ------------------------------ 标签与语气 ------------------------------ */

function metaFor(map, key, fallbackLabel) {
  if (key && Object.prototype.hasOwnProperty.call(map, key)) return map[key];
  return { label: key ? String(key) : fallbackLabel || '未知', tone: 'gray' };
}

function problemStatusMeta(status) {
  return metaFor(PROBLEM_STATUS_META, status, '未知状态');
}

function normalizeType(type) {
  return String(type === null || type === undefined ? '' : type)
    .trim()
    .toLowerCase()
    .replace(/[\s.\-:]+/g, '_');
}

function badgeNode(label, tone, opts) {
  const options = opts || {};
  const children = [];
  if (options.dot) {
    children.push(h('span', { class: 'dot', attrs: { 'aria-hidden': 'true' } }));
  }
  if (options.icon) children.push(svgIcon(options.icon));
  children.push(h('span', { text: label }));
  return h('span', {
    class: `badge tone-${tone || 'gray'}${options.pulse ? ' badge-pulse' : ''}${options.className ? ' ' + options.className : ''}`,
    attrs: options.title ? { title: options.title } : null,
  }, children);
}

function statusBadge(map, key, opts) {
  const meta = metaFor(map, key);
  return badgeNode(meta.label, meta.tone, { dot: true, pulse: !!(opts && opts.pulse !== false && meta.live), title: opts && opts.title });
}

function copyButton(text, label) {
  const btn = h('button', {
    type: 'button',
    class: 'copy-btn',
    attrs: { title: `复制${label || ''}`, 'aria-label': `复制${label || ''}` },
  }, svgIcon('copy'));
  btn.addEventListener('click', (event) => {
    event.stopPropagation();
    void copyToClipboard(text, label);
  });
  return btn;
}

async function copyToClipboard(text, label) {
  const value = text === null || text === undefined ? '' : String(text);
  if (!value) {
    toast('warn', '没有可复制的内容');
    return false;
  }
  let ok = false;
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(value);
      ok = true;
    }
  } catch {
    ok = false;
  }
  if (!ok) {
    try {
      const ta = document.createElement('textarea');
      ta.value = value;
      ta.setAttribute('readonly', '');
      ta.style.position = 'fixed';
      ta.style.top = '0';
      ta.style.left = '0';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      ok = document.execCommand('copy');
      ta.remove();
    } catch {
      ok = false;
    }
  }
  if (ok) {
    toast('success', '已复制', label ? `${label}已复制到剪贴板。` : '已复制到剪贴板。');
  } else {
    toast('error', '复制失败', '浏览器未允许访问剪贴板，请手动选择文本复制。');
  }
  return ok;
}

function safeHttpUrl(raw) {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const url = new URL(trimmed, window.location.origin);
    if (url.protocol === 'http:' || url.protocol === 'https:') return url.href;
  } catch {
    return null;
  }
  return null;
}

function externalLink(url, label) {
  const safe = safeHttpUrl(url);
  const text = label || url;
  if (!safe) return h('span', { class: 'fp-source-link wrap-anywhere', text: String(text) });
  return h('a', {
    class: 'fp-source-link',
    href: safe,
    target: '_blank',
    rel: 'noopener noreferrer',
    attrs: { title: safe },
  }, svgIcon('external'), h('span', { class: 'wrap-anywhere', text: String(text) }));
}

/* ------------------------------ 格式化 ------------------------------ */

function parseDate(value) {
  if (!value) return null;
  const date = value instanceof Date ? value : new Date(value);
  return Number.isNaN(date.getTime()) ? null : date;
}

function pad2(n) {
  return String(n).padStart(2, '0');
}

function fmtDateTime(value) {
  const d = parseDate(value);
  if (!d) return value ? String(value) : '—';
  return `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

function fmtShortTime(value) {
  const d = parseDate(value);
  if (!d) return value ? String(value) : '—';
  return `${pad2(d.getMonth() + 1)}-${pad2(d.getDate())} ${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}

function relativeTime(value) {
  const d = parseDate(value);
  if (!d) return value ? String(value) : '—';
  const diff = Date.now() - d.getTime();
  if (diff < 0) return fmtShortTime(value);
  const sec = Math.floor(diff / 1000);
  if (sec < 45) return '刚刚';
  const min = Math.floor(sec / 60);
  if (min < 60) return `${min} 分钟前`;
  const hour = Math.floor(min / 60);
  if (hour < 24) return `${hour} 小时前`;
  const day = Math.floor(hour / 24);
  if (day < 30) return `${day} 天前`;
  return fmtShortTime(value);
}

function timeNode(value, opts) {
  const options = opts || {};
  const d = parseDate(value);
  const text = options.relative ? relativeTime(value) : options.short ? fmtShortTime(value) : fmtDateTime(value);
  const attrs = d ? { datetime: d.toISOString(), title: fmtDateTime(value) } : { title: value ? String(value) : '' };
  return h('time', { class: options.className || '', attrs }, text);
}

function fmtBytes(bytes) {
  const n = Number(bytes);
  if (!Number.isFinite(n) || n < 0) return '—';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(n < 10240 ? 1 : 0)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / (1024 * 1024)).toFixed(1)} MB`;
  return `${(n / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

function fmtNum(value) {
  const n = Number(value);
  if (!Number.isFinite(n)) return '—';
  try {
    return n.toLocaleString('en-US');
  } catch {
    return String(n);
  }
}

function fmtCost(value) {
  const n = Number(value);
  if (!Number.isFinite(n)) return '—';
  if (n > 0 && n < 0.0001) return '<$0.0001';
  return `$${n.toFixed(4)}`;
}

function fmtDuration(seconds) {
  const n = Number(seconds);
  if (!Number.isFinite(n) || n < 0) return '—';
  const total = Math.floor(n);
  if (total < 60) return `${total} 秒`;
  if (total < 3600) return `${Math.floor(total / 60)} 分 ${total % 60} 秒`;
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  return `${h} 小时 ${m} 分`;
}

function fmtScore(value) {
  const n = Number(value);
  if (!Number.isFinite(n)) return '—';
  return n.toFixed(3);
}

function shortHash(hash, length) {
  const s = String(hash || '');
  if (!s) return '—';
  const n = length || 12;
  return s.length > n ? s.slice(0, n) : s;
}

function shortId(id, length) {
  const s = String(id || '');
  if (!s) return '—';
  const n = length || 8;
  return s.length > n ? s.slice(0, n) : s;
}

function clipText(value, max) {
  const s = value === null || value === undefined ? '' : String(value);
  const n = max || 160;
  return s.length > n ? s.slice(0, n) + '…' : s;
}

function prettyJson(value, maxChars) {
  let out;
  if (typeof value === 'string') {
    out = value;
  } else {
    try {
      out = JSON.stringify(value, null, 2);
    } catch {
      out = String(value);
    }
  }
  if (out === undefined) out = 'null';
  const limit = maxChars || MAX_JSON_CHARS;
  if (out.length > limit) out = out.slice(0, limit) + `\n…（已截断，共 ${out.length} 字符）`;
  return out;
}

function displayScalar(value) {
  if (value === null || value === undefined) return '—';
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return prettyJson(value, 2000);
}

function firstString(...values) {
  for (const value of values) {
    if (typeof value === 'string' && value.trim()) return value.trim();
    if (typeof value === 'number' && Number.isFinite(value)) return String(value);
  }
  return '';
}

function summarizeInput(input) {
  if (input === null || input === undefined) return '（无输入）';
  if (typeof input === 'string') {
    const clean = input.replace(/\s+/g, ' ').trim();
    return clipText(clean || '（空字符串）', 180);
  }
  if (typeof input === 'number' || typeof input === 'boolean') return String(input);
  if (Array.isArray(input)) {
    if (!input.length) return '（空数组）';
    return `数组，共 ${input.length} 项：` + clipText(JSON.stringify(input), 140);
  }
  if (typeof input === 'object') {
    const keys = Object.keys(input);
    if (!keys.length) return '（无输入）';
    const parts = keys.slice(0, 6).map((key) => {
      const value = input[key];
      let shown;
      if (value === null || value === undefined) shown = '—';
      else if (typeof value === 'string') shown = clipText(value.replace(/\s+/g, ' '), 42);
      else if (typeof value === 'number' || typeof value === 'boolean') shown = String(value);
      else if (Array.isArray(value)) shown = `[${value.length} 项]`;
      else shown = '{…}';
      return `${key}=${shown}`;
    });
    if (keys.length > 6) parts.push(`…另 ${keys.length - 6} 个字段`);
    return parts.join(' · ');
  }
  return String(input);
}

function parsePrivateMarkers(raw) {
  const text = String(raw || '');
  const seen = new Set();
  const out = [];
  for (const piece of text.split(/\r?\n|[,，;；]+/)) {
    const item = piece.trim();
    if (!item || seen.has(item)) continue;
    seen.add(item);
    out.push(item);
  }
  return out;
}

function formatErrorCode(code) {
  return code ? String(code) : '';
}

/* --------------------------------------------------------------------------
 * 2. API 层
 * -------------------------------------------------------------------------- */

class ApiError extends Error {
  constructor(status, code, message, details, extra) {
    super(message || '请求失败');
    this.name = 'ApiError';
    this.status = status;
    this.code = code || 'unknown_error';
    this.details = details === undefined ? null : details;
    this.lastSeq = extra && extra.lastSeq !== undefined ? extra.lastSeq : null;
    this.minSeq = extra && extra.minSeq !== undefined ? extra.minSeq : null;
  }
}

function isApiError(err) {
  return err instanceof ApiError;
}

function isHistoryExpired(err) {
  return isApiError(err) && (err.status === 410 || err.code === 'history_expired');
}

function isNetworkError(err) {
  return isApiError(err) && (err.status === 0 || err.code === 'network_error' || err.code === 'timeout');
}

async function apiRequest(path, opts) {
  const options = opts || {};
  const method = options.method || 'GET';
  const headers = Object.assign({ Accept: 'application/json' }, options.headers || {});
  const init = { method, headers };
  if (options.formData) {
    init.body = options.formData;
  } else if (options.body !== undefined) {
    headers['Content-Type'] = 'application/json';
    init.body = JSON.stringify(options.body);
  }
  const timeoutMs = options.timeoutMs || 20000;
  if (typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function') {
    try {
      init.signal = AbortSignal.timeout(timeoutMs);
    } catch {
      /* ignore */
    }
  }
  let res;
  try {
    res = await fetch(API_BASE + path, init);
  } catch (err) {
    if (err && (err.name === 'TimeoutError' || err.name === 'AbortError')) {
      throw new ApiError(0, 'timeout', '请求超时，请确认本地 Baton 服务仍在运行。');
    }
    throw new ApiError(0, 'network_error', '无法连接本地 Baton 服务，请确认服务仍在运行。');
  }
  let text = '';
  try {
    text = await res.text();
  } catch {
    text = '';
  }
  let data = null;
  if (text) {
    try {
      data = JSON.parse(text);
    } catch {
      data = null;
    }
  }
  if (!res.ok) {
    const errObj = data && typeof data === 'object' && data.error && typeof data.error === 'object' ? data.error : {};
    const code = typeof errObj.code === 'string' && errObj.code ? errObj.code : `http_${res.status}`;
    const message = typeof errObj.message === 'string' && errObj.message
      ? errObj.message
      : `请求失败（HTTP ${res.status}）`;
    const details = errObj.details === undefined ? null : errObj.details;
    let lastSeq = data && typeof data === 'object' ? data.last_seq : null;
    let minSeq = data && typeof data === 'object' ? data.min_seq : null;
    if (details && typeof details === 'object') {
      if (lastSeq === null || lastSeq === undefined) lastSeq = details.last_seq;
      if (minSeq === null || minSeq === undefined) minSeq = details.min_seq;
    }
    throw new ApiError(res.status, code, message, details, { lastSeq, minSeq });
  }
  if (text && data === null) {
    throw new ApiError(res.status, 'invalid_response', '服务返回了无法解析的响应内容。');
  }
  return data;
}

const api = {
  health: () => apiRequest('/health', { timeoutMs: 8000 }),
  capabilities: () => apiRequest('/capabilities', { timeoutMs: 10000 }),
  problems: () => apiRequest('/problems', { timeoutMs: 12000 }),
  createProblem: (formData) => apiRequest('/problems', { method: 'POST', formData, timeoutMs: 60000 }),
  getProblem: (id) => apiRequest(`/problems/${encodeURIComponent(id)}`, { timeoutMs: 15000 }),
  sendMessage: (id, body) => apiRequest(`/problems/${encodeURIComponent(id)}/messages`, { method: 'POST', body, timeoutMs: 30000 }),
  updateTarget: (id, body) => apiRequest(`/problems/${encodeURIComponent(id)}/target`, { method: 'PATCH', body, timeoutMs: 30000 }),
  addMaterials: (id, formData) => apiRequest(`/problems/${encodeURIComponent(id)}/materials`, { method: 'POST', formData, timeoutMs: 60000 }),
  control: (id, body) => apiRequest(`/problems/${encodeURIComponent(id)}/control`, { method: 'POST', body, timeoutMs: 30000 }),
  retryTask: (id, taskId, body) => apiRequest(`/problems/${encodeURIComponent(id)}/tasks/${encodeURIComponent(taskId)}/retry`, { method: 'POST', body, timeoutMs: 30000 }),
  restoreSnapshot: (id, snapshotId, body) => apiRequest(`/problems/${encodeURIComponent(id)}/snapshots/${encodeURIComponent(snapshotId)}/restore`, { method: 'POST', body, timeoutMs: 30000 }),
  decideCandidate: (id, candidateId, body) => apiRequest(`/problems/${encodeURIComponent(id)}/candidates/${encodeURIComponent(candidateId)}/decision`, { method: 'POST', body, timeoutMs: 30000 }),
  getEvents: (id, after) => apiRequest(`/problems/${encodeURIComponent(id)}/events?after=${encodeURIComponent(String(after))}`, { timeoutMs: 15000 }),
  getSnapshot: (id, snapshotId) => apiRequest(`/problems/${encodeURIComponent(id)}/snapshots/${encodeURIComponent(snapshotId)}`, { timeoutMs: 15000 }),
};

/* --------------------------------------------------------------------------
 * 3. 应用状态、请求编号与幂等
 * -------------------------------------------------------------------------- */

const app = {
  booted: false,
  booting: false,
  generation: 0,
  problemId: null,
  problem: null,
  loading: false,
  loadError: null,
  problems: [],
  problemsState: 'idle', // idle | loading | ready | error
  problemsError: null,
  health: { state: 'checking', data: null, error: null },
  capabilities: null,
  capabilitiesState: 'idle', // idle | loading | ready | error
  lastSeq: 0,
  minSeq: 0,
  seenEventSeqs: new Set(),
  notifiedCandidateIds: new Set(),
  events: [],
  eventSource: null,
  sseState: 'idle', // idle | connecting | open | reconnecting | error
  streamErrorCount: 0,
  streamHadError: false,
  streamErrorToastShown: false,
  reconnectTimer: null,
  eventChain: Promise.resolve(),
  refreshTimer: null,
  refreshSeq: 0,
  catchUpSeq: 0,
  busy: new Set(),
  regionSigs: new Map(),
  requestIds: new Map(),
  modal: { id: null, opener: null, token: 0 },
  toasts: [],
  toastDedupe: new Map(),
  ui: {
    open: new Set(),
    budgetDraft: { cost: '', time: '' },
    followupAutoGrant: false,
    newProblemFiles: [],
    materialFiles: [],
    candidateClickAt: new Map(),
    sidebarOpen: false,
    pendingCandidateValues: [],
    pendingCandidateUnknown: false,
    snapshot: { taskId: null, snapshotId: null, snapshot: null, token: 0 },
    resumeGuardAt: 0,
  },
};

function newRequestId() {
  try {
    if (globalThis.crypto && typeof globalThis.crypto.randomUUID === 'function') {
      return globalThis.crypto.randomUUID();
    }
  } catch {
    /* fall through */
  }
  try {
    if (globalThis.crypto && typeof globalThis.crypto.getRandomValues === 'function') {
      const bytes = new Uint8Array(16);
      globalThis.crypto.getRandomValues(bytes);
      bytes[6] = (bytes[6] & 0x0f) | 0x40;
      bytes[8] = (bytes[8] & 0x3f) | 0x80;
      const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, '0')).join('');
      return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
    }
  } catch {
    /* fall through */
  }
  return `req-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}${Math.random().toString(36).slice(2, 10)}`;
}

/** 同一逻辑操作在重试时复用 request_id；内容变化或成功完成后换新。 */
function stableRequestId(scope, signature) {
  const existing = app.requestIds.get(scope);
  if (existing && existing.signature === signature) return existing.id;
  const id = newRequestId();
  app.requestIds.set(scope, { id, signature });
  return id;
}

function clearRequestId(scope) {
  app.requestIds.delete(scope);
}

function errorCodeLabel(code) {
  const map = {
    stale_control_version: '页面状态已过期',
    budget_limit_reached: '达到预算上限',
    time_limit_reached: '达到时间上限',
    invalid_state: '当前状态不允许此操作',
    request_id_conflict: '请求编号冲突',
    problem_finished: '题目已结束',
    problem_stopping: '题目正在停止',
    problem_stopped: '题目已停止',
    task_active: '任务仍在运行或排队',
    evidence_required: '缺少确认依据',
    snapshot_invalid: '快照无效',
    candidate_not_found: '候选不存在',
    no_files: '未选择文件',
    payload_too_large: '上传内容超过限制',
    network_error: '网络连接失败',
    timeout: '请求超时',
  };
  return map[code] || formatErrorCode(code) || '请求失败';
}

/* --------------------------------------------------------------------------
 * 4. Toast 与模态框
 * -------------------------------------------------------------------------- */

const TOAST_META = {
  success: { icon: 'check-circle', timeout: 4200 },
  error: { icon: 'alert-circle', timeout: 8000 },
  info: { icon: 'info', timeout: 5600 },
  warn: { icon: 'alert-triangle', timeout: 6800 },
  candidate: { icon: 'flag', timeout: 10000 },
};

function toast(type, title, message, opts) {
  const options = opts || {};
  const meta = TOAST_META[type] || TOAST_META.info;
  const cleanTitle = String(title === null || title === undefined ? '' : title);
  const cleanMessage = String(message === null || message === undefined ? '' : message);
  const dedupeKey = `${type}|${cleanTitle}|${cleanMessage}`;
  const now = Date.now();
  if (!options.force && app.toastDedupe.has(dedupeKey) && now - app.toastDedupe.get(dedupeKey) < 1600) {
    return null;
  }
  app.toastDedupe.set(dedupeKey, now);
  if (app.toastDedupe.size > 80) {
    for (const [key, at] of app.toastDedupe) {
      if (now - at > 30000) app.toastDedupe.delete(key);
    }
  }
  const container = byId('toasts');
  if (!container) return null;

  const body = h('div', { class: 'toast-body' },
    h('div', { class: 'toast-title', text: cleanTitle || '通知' }),
    cleanMessage ? h('div', { class: 'toast-message', text: cleanMessage }) : null,
    options.action && options.action.label
      ? h('button', {
          type: 'button',
          class: 'toast-action',
          text: options.action.label,
          on: {
            click: () => {
              try {
                if (typeof options.action.onClick === 'function') options.action.onClick();
              } finally {
                removeToast(node);
              }
            },
          },
        })
      : null,
  );
  const closeBtn = h('button', {
    type: 'button',
    class: 'toast-close',
    attrs: { 'aria-label': '关闭通知', title: '关闭通知' },
  }, svgIcon('x'));
  const node = h('div', { class: `toast toast-${type}` },
    h('span', { class: 'toast-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon(meta.icon)),
    body,
    closeBtn,
  );

  let timer = null;
  let remaining = options.timeout || meta.timeout;
  let startedAt = 0;
  const started = () => {
    startedAt = Date.now();
    timer = setTimeout(() => removeToast(node), remaining);
  };
  const paused = () => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
      remaining = Math.max(1200, remaining - (Date.now() - startedAt));
    }
  };
  const resumed = () => {
    if (!timer && node.isConnected) started();
  };
  const removeToast = (el) => {
    if (!el || !el.isConnected || el.classList.contains('is-leaving')) return;
    if (timer) clearTimeout(timer);
    app.toasts = app.toasts.filter((t) => t !== el);
    el.classList.add('is-leaving');
    setTimeout(() => el.remove(), 200);
  };
  closeBtn.addEventListener('click', () => removeToast(node));
  node.addEventListener('mouseenter', paused);
  node.addEventListener('mouseleave', resumed);
  node.addEventListener('focusin', paused);
  node.addEventListener('focusout', (event) => {
    if (!node.contains(event.relatedTarget)) resumed();
  });

  while (container.children.length >= 5) {
    const oldest = container.firstElementChild;
    if (oldest) oldest.remove();
  }
  container.appendChild(node);
  app.toasts.push(node);
  started();
  return node;
}

function toastSuccess(title, message, opts) { return toast('success', title, message, opts); }
function toastError(title, message, opts) { return toast('error', title, message, opts); }
function toastInfo(title, message, opts) { return toast('info', title, message, opts); }
function toastWarn(title, message, opts) { return toast('warn', title, message, opts); }
function toastCandidate(title, message, opts) { return toast('candidate', title, message, opts); }

/* ------------------------------ 模态框 ------------------------------ */

function getModalEls() {
  return $$('.modal', byId('modal-root'));
}

function isModalBusy() {
  if (!app.modal.id) return false;
  const modal = byId(app.modal.id);
  if (!modal) return false;
  return $$('[data-action-key]', modal).some((el) => app.busy.has(el.dataset.actionKey));
}

function openModal(id, opts) {
  const options = opts || {};
  const modal = byId(id);
  const root = byId('modal-root');
  if (!modal || !root) return;
  if (app.modal.id && app.modal.id !== id) {
    closeModal({ force: true, silent: true });
  }
  for (const el of getModalEls()) el.hidden = el !== modal;
  root.hidden = false;
  modal.hidden = false;
  app.modal.id = id;
  app.modal.opener = options.opener || document.activeElement;
  app.modal.token += 1;
  document.body.classList.add('modal-open');
  const shell = byId('app-shell');
  if (shell && 'inert' in shell) shell.inert = true;
  let target = null;
  if (options.focusSelector) target = modal.querySelector(options.focusSelector);
  if (!target) target = modal.querySelector('[data-autofocus]');
  if (!target) {
    target = modal.querySelector('input:not([type="hidden"]):not([disabled]), textarea:not([disabled]), select:not([disabled]), button:not([disabled])');
  }
  if (target) {
    requestAnimationFrame(() => {
      try {
        target.focus({ preventScroll: true });
      } catch {
        try { target.focus(); } catch { /* ignore */ }
      }
    });
  }
}

function closeModal(opts) {
  const options = opts || {};
  if (!app.modal.id) return true;
  if (!options.force && isModalBusy()) return false;
  const modal = byId(app.modal.id);
  if (modal) modal.hidden = true;
  const root = byId('modal-root');
  if (root) root.hidden = true;
  const opener = app.modal.opener;
  app.modal.id = null;
  app.modal.opener = null;
  app.modal.token += 1;
  app.ui.snapshot.token += 1;
  document.body.classList.remove('modal-open');
  const shell = byId('app-shell');
  if (shell && 'inert' in shell) shell.inert = false;
  const active = document.activeElement;
  if (options.silent !== true && opener && opener.isConnected && typeof opener.focus === 'function' && !opener.disabled) {
    requestAnimationFrame(() => {
      try { opener.focus({ preventScroll: true }); } catch { /* ignore */ }
    });
  } else if (options.silent !== true && active && active.isConnected && active !== document.body && !(shell && shell.contains(active) === false && false)) {
    try { active.blur(); } catch { /* ignore */ }
  }
  return true;
}

function requestCloseModal() {
  if (isModalBusy()) return;
  closeModal();
}

function trapFocus(event) {
  if (!app.modal.id) return;
  const modal = byId(app.modal.id);
  if (!modal) return;
  const focusables = $$('a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]):not([type="hidden"]), select:not([disabled]), summary, [tabindex]:not([tabindex="-1"])', modal)
    .filter((el) => el.getClientRects().length > 0 && el.getAttribute('aria-hidden') !== 'true');
  if (!focusables.length) {
    event.preventDefault();
    return;
  }
  const first = focusables[0];
  const last = focusables[focusables.length - 1];
  const active = document.activeElement;
  if (!modal.contains(active)) {
    event.preventDefault();
    first.focus();
    return;
  }
  if (event.shiftKey && active === first) {
    event.preventDefault();
    last.focus();
  } else if (!event.shiftKey && active === last) {
    event.preventDefault();
    first.focus();
  }
}

function setModalError(id, message) {
  const el = byId(id);
  if (!el) return;
  const text = message === null || message === undefined ? '' : String(message);
  el.textContent = text;
  el.hidden = !text;
}

/* ------------------------------ 文件选择器 ------------------------------ */

function filesSignature(files) {
  return (files || []).map((f) => `${f.name}:${f.size}:${f.lastModified || 0}`).join('|');
}

function validateSelectedFiles(files, options) {
  const opts = options || {};
  const list = files || [];
  if (!list.length && opts.required !== false) return '请先选择至少一个文件。';
  const caps = app.capabilities;
  if (caps) {
    const maxCount = Number(caps.max_files_per_upload);
    if (Number.isFinite(maxCount) && maxCount > 0 && list.length > maxCount) {
      return `一次最多上传 ${maxCount} 个文件，当前选择了 ${list.length} 个。`;
    }
    const maxBytes = Number(caps.max_upload_bytes);
    if (Number.isFinite(maxBytes) && maxBytes > 0) {
      const total = list.reduce((sum, f) => sum + (Number(f.size) || 0), 0);
      if (total > maxBytes) {
        return `选中的文件总大小为 ${fmtBytes(total)}，超过单次上传上限 ${fmtBytes(maxBytes)}。`;
      }
    }
  }
  return null;
}

function setupFilePicker(config) {
  const dropzone = byId(config.dropzoneId);
  const input = byId(config.inputId);
  if (!dropzone || !input) return;
  const update = () => updateFilePickerUI(config);
  input.addEventListener('change', () => {
    app.ui[config.filesKey] = Array.from(input.files || []);
    if (config.onChange) config.onChange();
    update();
  });
  dropzone.addEventListener('dragover', (event) => {
    event.preventDefault();
    dropzone.classList.add('is-dragover');
  });
  dropzone.addEventListener('dragleave', (event) => {
    if (!dropzone.contains(event.relatedTarget)) dropzone.classList.remove('is-dragover');
  });
  dropzone.addEventListener('drop', (event) => {
    event.preventDefault();
    dropzone.classList.remove('is-dragover');
    const dropped = Array.from((event.dataTransfer && event.dataTransfer.files) || []);
    if (!dropped.length) return;
    const existing = app.ui[config.filesKey] || [];
    const known = new Set(existing.map((f) => `${f.name}:${f.size}:${f.lastModified || 0}`));
    const merged = existing.slice();
    for (const file of dropped) {
      const key = `${file.name}:${file.size}:${file.lastModified || 0}`;
      if (!known.has(key)) {
        known.add(key);
        merged.push(file);
      }
    }
    app.ui[config.filesKey] = merged;
    if (config.onChange) config.onChange();
    update();
  });
}

function updateFilePickerUI(config) {
  const files = app.ui[config.filesKey] || [];
  const listEl = byId(config.listId);
  const summaryEl = byId(config.summaryId);
  const limitsEl = config.limitsId ? byId(config.limitsId) : null;
  const caps = app.capabilities;
  if (limitsEl) {
    const count = caps && Number.isFinite(Number(caps.max_files_per_upload)) ? Number(caps.max_files_per_upload) : null;
    const bytes = caps && Number.isFinite(Number(caps.max_upload_bytes)) ? Number(caps.max_upload_bytes) : null;
    let hint;
    if (config.filesKey === 'newProblemFiles') {
      hint = '支持多文件；原始附件只读保存，每次运行使用独立副本。';
      if (bytes || count) hint += `单次最多 ${count || '—'} 个文件、共 ${fmtBytes(bytes || 0)}。`;
    } else {
      hint = '重新上传同名但内容不同的文件不会覆盖旧版本，而会生成新的材料版本。';
      if (bytes || count) hint += `单次最多 ${count || '—'} 个文件、共 ${fmtBytes(bytes || 0)}。`;
    }
    limitsEl.textContent = hint;
  }
  if (listEl) {
    clearNode(listEl);
    files.forEach((file, index) => {
      const removeBtn = h('button', {
        type: 'button',
        class: 'icon-btn remove-file',
        attrs: { 'aria-label': `移除文件 ${file.name}`, title: `移除 ${file.name}` },
      }, svgIcon('x'));
      removeBtn.addEventListener('click', (event) => {
        event.preventDefault();
        event.stopPropagation();
        const next = (app.ui[config.filesKey] || []).slice();
        next.splice(index, 1);
        app.ui[config.filesKey] = next;
        if (config.onChange) config.onChange();
        updateFilePickerUI(config);
      });
      listEl.appendChild(h('div', { class: 'file-row' },
        h('span', { class: 'file-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('file')),
        h('div', { class: 'file-row-main' },
          h('span', { class: 'file-name', text: file.name || '未命名文件' }),
          h('span', { class: 'file-size', text: fmtBytes(file.size) }),
        ),
        removeBtn,
      ));
    });
  }
  if (summaryEl) {
    const total = files.reduce((sum, f) => sum + (Number(f.size) || 0), 0);
    const problem = validateSelectedFiles(files, { required: false });
    if (!files.length) {
      summaryEl.textContent = config.filesKey === 'newProblemFiles'
        ? '尚未选择文件。也可以只提交文字目标（无附件）。'
        : '尚未选择文件。';
      summaryEl.classList.remove('file-summary-warn');
    } else {
      summaryEl.textContent = `已选择 ${files.length} 个文件，共 ${fmtBytes(total)}。` + (problem ? ` ${problem}` : '');
      summaryEl.classList.toggle('file-summary-warn', Boolean(problem));
    }
  }
}

/* --------------------------------------------------------------------------
 * 通用：按钮、忙碌状态与可访问性辅助
 * -------------------------------------------------------------------------- */

function buttonNode(opts) {
  const o = opts || {};
  const btn = h('button', {
    type: o.type || 'button',
    class: `${o.cls || 'btn'}${o.icon ? '' : ''}`,
    dataset: {
      actionKey: o.key || undefined,
      baseDisabled: o.disabled ? '1' : undefined,
      focusKey: o.focusKey || undefined,
    },
    attrs: {
      title: o.title || (o.disabled ? o.reason || '当前不可用' : undefined),
      'aria-label': o.ariaLabel || undefined,
    },
  });
  if (o.icon) btn.appendChild(svgIcon(o.icon));
  if (o.label) btn.appendChild(h('span', { text: o.label }));
  if (o.disabled) {
    btn.disabled = true;
    btn.setAttribute('aria-disabled', 'true');
  }
  if (typeof o.onClick === 'function') btn.addEventListener('click', o.onClick);
  return btn;
}

function syncBusyState() {
  $$('[data-action-key]').forEach((el) => {
    const key = el.dataset.actionKey;
    if (!key) return;
    const busy = app.busy.has(key);
    const base = el.dataset.baseDisabled === '1';
    if (el.tagName === 'BUTTON') el.disabled = base || busy;
    el.classList.toggle('is-busy', busy);
    if (el.tagName === 'BUTTON') el.setAttribute('aria-busy', busy ? 'true' : 'false');
  });
  if (app.modal.id) {
    const modal = byId(app.modal.id);
    if (modal) {
      const busy = $$('[data-action-key]', modal).some((el) => app.busy.has(el.dataset.actionKey));
      modal.setAttribute('aria-busy', busy ? 'true' : 'false');
      $$('[data-modal-close]', modal).forEach((el) => {
        if (el.tagName === 'BUTTON') el.disabled = busy;
      });
    }
  }
}

function setBaseDisabled(el, disabled) {
  if (!el) return;
  el.dataset.baseDisabled = disabled ? '1' : '0';
  if (disabled) {
    el.disabled = true;
    el.setAttribute('aria-disabled', 'true');
  } else {
    el.removeAttribute('aria-disabled');
    el.disabled = app.busy.has(el.dataset.actionKey || '');
  }
}

function setButtonBusyState(btn, busy) {
  if (!btn) return;
  if (busy) {
    btn.classList.add('is-busy');
    btn.disabled = true;
    btn.setAttribute('aria-busy', 'true');
  } else {
    btn.classList.remove('is-busy');
    btn.disabled = btn.dataset.baseDisabled === '1';
    btn.setAttribute('aria-busy', 'false');
  }
}

/* ==========================================================================
 * 5. 渲染层
 * ========================================================================== */

function findByFocusKey(root, key) {
  if (!root || !key) return null;
  const nodes = root.querySelectorAll('[data-focus-key]');
  for (const node of nodes) {
    if (node.getAttribute('data-focus-key') === key) return node;
  }
  return null;
}

/**
 * 仅在签名变化时重建一个区域，并在可能时保留键盘焦点与滚动位置。
 * build() 必须返回 DocumentFragment 或 Node；绝不允许 HTML 字符串。
 */
function renderRegion(container, key, signature, build, opts) {
  if (!container) return false;
  const options = opts || {};
  if (!options.force && app.regionSigs.get(key) === signature) return false;
  let focusInfo = null;
  const active = document.activeElement;
  if (active && container.contains(active)) {
    const fk = active.getAttribute('data-focus-key');
    if (fk) {
      focusInfo = {
        key: fk,
        start: safeSelection(active, 'selectionStart'),
        end: safeSelection(active, 'selectionEnd'),
        scrollTop: typeof active.scrollTop === 'number' ? active.scrollTop : null,
      };
    }
  }
  const scrollTop = container.scrollTop;
  let node;
  try {
    node = build();
  } catch (err) {
    console.error(`Baton: 渲染区域 ${key} 失败`, err);
    return false;
  }
  if (node instanceof DocumentFragment || node instanceof Node) {
    container.replaceChildren(node);
  } else {
    container.replaceChildren();
  }
  app.regionSigs.set(key, signature);
  if (scrollTop) container.scrollTop = scrollTop;
  if (focusInfo) {
    const target = findByFocusKey(container, focusInfo.key);
    if (target && target.isConnected && typeof target.focus === 'function' && !target.disabled) {
      try {
        target.focus({ preventScroll: true });
        if (focusInfo.start !== null && focusInfo.end !== null && typeof target.setSelectionRange === 'function') {
          target.setSelectionRange(focusInfo.start, focusInfo.end);
        }
        if (focusInfo.scrollTop !== null && typeof target.scrollTop === 'number') {
          target.scrollTop = focusInfo.scrollTop;
        }
      } catch {
        /* 恢复焦点失败不影响渲染 */
      }
    }
  }
  return true;
}

/* ------------------------------ 状态规范化与派生数据 ------------------------------ */

function asArray(value) {
  return Array.isArray(value) ? value : [];
}

function normalizeState(raw) {
  if (!raw || typeof raw !== 'object' || !raw.problem || typeof raw.problem !== 'object') return null;
  const problem = raw.problem;
  const factState = raw.state && typeof raw.state === 'object' ? raw.state : {};
  const caps = raw.capabilities && typeof raw.capabilities === 'object' ? raw.capabilities : null;
  return {
    ...raw,
    problem: {
      ...problem,
      private_markers: asArray(problem.private_markers),
    },
    materials: asArray(raw.materials),
    fingerprints: asArray(raw.fingerprints),
    tasks: asArray(raw.tasks),
    reports: asArray(raw.reports),
    candidates: asArray(raw.candidates),
    conclusions: asArray(raw.conclusions),
    messages: asArray(raw.messages),
    runs: asArray(raw.runs),
    snapshots: asArray(raw.snapshots),
    missing_materials: asArray(raw.missing_materials),
    state: {
      facts: asArray(factState.facts),
      assumptions: asArray(factState.assumptions),
      excluded: asArray(factState.excluded),
    },
    usage: raw.usage && typeof raw.usage === 'object' ? raw.usage : {},
    budget: raw.budget && typeof raw.budget === 'object' ? raw.budget : {},
    progress: raw.progress && typeof raw.progress === 'object' ? raw.progress : {},
    capabilities: caps,
    last_event_seq: Number.isFinite(Number(raw.last_event_seq)) ? Number(raw.last_event_seq) : 0,
    min_event_seq: Number.isFinite(Number(raw.min_event_seq)) ? Number(raw.min_event_seq) : 0,
  };
}

function normalizeEvent(raw) {
  const ev = raw && typeof raw === 'object' ? raw : {};
  const seq = Number(ev.seq);
  let type = ev.type !== undefined ? ev.type : ev.event_type !== undefined ? ev.event_type : ev.kind;
  if (type === undefined || type === null || type === '') type = 'message';
  let payload = ev.payload;
  if (payload === undefined) payload = ev.data;
  if (payload === undefined) payload = null;
  return {
    seq: Number.isFinite(seq) ? seq : 0,
    event_id: firstString(ev.event_id, ev.eventId, ev.id),
    type: String(type),
    payload,
    created_at: ev.created_at || ev.createdAt || new Date().toISOString(),
  };
}

function applyCapabilities(raw) {
  if (!raw || typeof raw !== 'object') return;
  app.capabilities = raw;
  app.capabilitiesState = 'ready';
  updateVersionLabels();
}

function updateVersionLabels() {
  const label = byId('sidebar-version');
  if (!label) return;
  let version = '';
  if (app.capabilities && app.capabilities.version) version = String(app.capabilities.version);
  else if (app.health && app.health.data && app.health.data.version) version = String(app.health.data.version);
  label.textContent = version ? `Baton ${version.startsWith('Baton') ? version.slice(6) : version}` : 'Baton V1';
}

function patchProblemSummary(state) {
  const p = state.problem;
  const pending = state.candidates.filter((c) => c.status === 'pending').length;
  const targetPreview = clipText(String(p.target || '').replace(/\s+/g, ' ').trim(), 140) || '（没有目标描述）';
  const summary = {
    id: p.id,
    title: p.title || '未命名题目',
    target_preview: targetPreview,
    status: p.status,
    control_version: p.control_version,
    waiting_reason: p.waiting_reason || null,
    outcome: p.outcome || null,
    task_count: state.tasks.length,
    pending_candidates: pending,
    created_at: p.created_at,
    updated_at: p.updated_at,
  };
  const index = app.problems.findIndex((item) => item && item.id === p.id);
  if (index >= 0) app.problems[index] = { ...app.problems[index], ...summary };
  else app.problems.unshift(summary);
}

function taskCounts(tasks) {
  const counts = { total: 0, running: 0, queued: 0, completed: 0, failed: 0, waiting: 0, cancelled: 0, interrupted: 0 };
  for (const task of tasks || []) {
    counts.total += 1;
    switch (task.status) {
      case 'running': counts.running += 1; break;
      case 'queued': counts.queued += 1; break;
      case 'completed': counts.completed += 1; break;
      case 'failed': counts.failed += 1; break;
      case 'waiting_material': counts.waiting += 1; break;
      case 'cancelled': counts.cancelled += 1; break;
      case 'interrupted': counts.interrupted += 1; break;
      default: break;
    }
  }
  return counts;
}

function latestReportForTask(task, state) {
  if (task && task.latest_report) return task.latest_report;
  if (!task) return null;
  const reports = asArray(state && state.reports)
    .filter((r) => r && r.task_id === task.id)
    .slice()
    .sort(compareReportsDesc);
  return reports[0] || null;
}

function compareReportsDesc(a, b) {
  const ta = parseDate(a && a.created_at);
  const tb = parseDate(b && b.created_at);
  const va = ta ? ta.getTime() : 0;
  const vb = tb ? tb.getTime() : 0;
  if (va !== vb) return vb - va;
  return String((b && b.id) || '').localeCompare(String((a && a.id) || ''));
}

function isMissingBlocker(blocker) {
  if (!blocker || typeof blocker !== 'object') return false;
  const code = String(blocker.code || '').toLowerCase();
  if (code.includes('missing')) return true;
  return Boolean(blocker.name) && Boolean(blocker.expected_version || blocker.sha256);
}

function missingBlockersOfReport(report) {
  if (!report) return [];
  return asArray(report.blockers).filter(isMissingBlocker);
}

function materialById(state, id) {
  return asArray(state && state.materials).find((m) => m && m.id === id) || null;
}

function materialRefLabel(state, materialId, versionNo) {
  const material = materialById(state, materialId);
  if (material) {
    const v = versionNo !== undefined && versionNo !== null ? versionNo : material.version_no;
    return `${material.filename || '未命名材料'} v${v}`;
  }
  return materialId ? `${shortId(materialId, 12)}${versionNo !== undefined && versionNo !== null ? ` v${versionNo}` : ''}` : '未知材料版本';
}

function latestSnapshotForTask(state, taskId) {
  const snapshots = asArray(state && state.snapshots)
    .filter((s) => s && s.task_id === taskId && s.recoverable === true)
    .slice()
    .sort(compareSnapshotsDesc);
  return snapshots[0] || null;
}

function compareSnapshotsDesc(a, b) {
  const ta = parseDate(a && a.created_at);
  const tb = parseDate(b && b.created_at);
  const va = ta ? ta.getTime() : 0;
  const vb = tb ? tb.getTime() : 0;
  if (va !== vb) return vb - va;
  const na = Number((a && a.attempt_no) || 0);
  const nb = Number((b && b.attempt_no) || 0);
  if (na !== nb) return nb - na;
  return String((b && b.id) || '').localeCompare(String((a && a.id) || ''));
}

function fallbackMissingGroups(state) {
  const groups = new Map();
  for (const task of asArray(state && state.tasks)) {
    const report = latestReportForTask(task, state);
    for (const blocker of missingBlockersOfReport(report)) {
      const name = blocker.name || '未知附件';
      const sha = blocker.sha256 || blocker.expected_version || null;
      const key = `${name}|${sha || ''}`;
      let group = groups.get(key);
      if (!group) {
        group = {
          key,
          name,
          expected_sha256: sha,
          message: blocker.message || `缺少附件 ${name}`,
          task_ids: [],
          task_titles: [],
          report_ids: [],
          current_versions: asArray(state.materials)
            .filter((m) => m && m.filename === name)
            .map((m) => ({ material_id: m.id, version_no: m.version_no, sha256: m.sha256 })),
        };
        groups.set(key, group);
      }
      if (!group.task_ids.includes(task.id)) {
        group.task_ids.push(task.id);
        group.task_titles.push(task.title || task.id);
      }
      if (report && report.id && !group.report_ids.includes(report.id)) group.report_ids.push(report.id);
    }
  }
  return Array.from(groups.values());
}

function missingGroupsFor(state) {
  const provided = asArray(state && state.missing_materials).filter((g) => g && typeof g === 'object');
  if (provided.length) return provided;
  return fallbackMissingGroups(state);
}

function budgetLimitReached(state) {
  if (!state || !state.problem) return false;
  const b = state.budget || {};
  const code = state.problem.waiting_reason && state.problem.waiting_reason.code;
  return b.cost_limit_reached === true || b.time_limit_reached === true || code === 'budget_limit' || code === 'time_limit';
}

function budgetLimitParts(state) {
  if (!state || !state.problem) return { cost: false, time: false };
  const b = state.budget || {};
  const code = state.problem.waiting_reason && state.problem.waiting_reason.code;
  return {
    cost: b.cost_limit_reached === true || code === 'budget_limit',
    time: b.time_limit_reached === true || code === 'time_limit',
  };
}

function controlAvailability(state) {
  const p = state && state.problem ? state.problem : null;
  if (!p) {
    return {
      canPause: false, canResume: false, canRetry: false, canStop: false, canRestart: false,
      canFinish: false, canTarget: false, canMaterials: false, canFollowup: false, limitReached: false,
    };
  }
  const s = p.status;
  const limitReached = budgetLimitReached(state);
  return {
    canPause: s === 'running' || s === 'waiting_user',
    canResume: s === 'paused' && !limitReached,
    canRetry: s === 'waiting_user' && !limitReached,
    canStop: s === 'running' || s === 'paused' || s === 'waiting_user',
    canRestart: s === 'stopped' && !limitReached,
    canFinish: s !== 'completed' && s !== 'ended',
    canTarget: s !== 'stopping' && s !== 'completed' && s !== 'ended',
    canMaterials: s !== 'completed' && s !== 'ended',
    canFollowup: !FOLLOWUP_LOCKED.has(s),
    limitReached,
  };
}

function controlReason(action, state) {
  const p = state && state.problem ? state.problem : null;
  if (!p) return '当前没有选中的题目';
  const s = p.status;
  const avail = controlAvailability(state);
  switch (action) {
    case 'pause':
      if (avail.canPause) return '暂停决策与调度：不启动新任务，在途任务仍可交回报告。';
      if (s === 'paused') return '已处于暂停状态。';
      if (s === 'waiting_user') return '当前正在等待补充；暂停后可回放候选事件，继续后重新评估。';
      return '当前状态不能暂停。';
    case 'resume':
      if (avail.canResume) return '继续运行：恢复任务调度与决策。';
      if (s === 'paused' && avail.limitReached) return '已达到预算或时间上限，请先在提示中调整额度后继续。';
      if (s === 'waiting_user') return '等待补充时请使用「明确重试」，或在提示中调整额度后重试。';
      if (s === 'running') return '题目正在运行中。';
      return '仅暂停状态可继续。';
    case 'retry':
      if (avail.canRetry) return '明确重试：保留旧记录，从上次有效状态重新规划。';
      if (avail.limitReached) return '已达到预算或时间上限，请先在提示中调整额度。';
      if (s === 'waiting_user') return '当前不可明确重试。';
      return '仅在「等待补充」时可明确重试。';
    case 'stop':
      if (avail.canStop) return '停止本题：取消排队任务并请求终止运行中的任务。';
      if (s === 'stopping') return '正在停止中。';
      if (s === 'stopped') return '题目已停止。';
      if (TERMINAL_STATUSES.has(s)) return '本题已结束。';
      return '当前状态不能停止。';
    case 'restart':
      if (avail.canRestart) return '重新启动：从已停止状态恢复运行。';
      if (s === 'stopped' && avail.limitReached) return '已达到预算或时间上限，请先在上方调整额度后再重新启动。';
      if (s === 'stopping') return '正在停止中，请等待停止完成。';
      if (TERMINAL_STATUSES.has(s)) return '本题已结束，不能重新启动。';
      if (s === 'paused') return '暂停中请使用「继续」。';
      return '仅已停止状态可重新启动。';
    case 'finish':
      if (avail.canFinish) return '结束本题：需选择“已确认解决”或“未解决结束”。';
      return '本题已结束。';
    case 'target':
      if (avail.canTarget) return '更正目标：创建新的目标修订并触发新一轮决策。';
      if (s === 'stopping') return '正在停止中，请稍候。';
      return '本题已结束，不能更正目标。';
    default:
      return '';
  }
}

function followupLockedMessage(status) {
  switch (status) {
    case 'stopped': return '当前已停止，无法发送追问。请先「重新启动」本题。';
    case 'stopping': return '正在停止本题，请稍候；停止完成后可重新启动再追问。';
    case 'completed': return '本题已确认解决，无法再发送追问；原有记录仍可查看。';
    case 'ended': return '本题已结束，无法再发送追问；原有记录仍可查看。';
    default: return '';
  }
}

/* ------------------------------ 侧栏与顶栏 ------------------------------ */

function renderSidebar() {
  const countEl = byId('problem-count');
  if (countEl) {
    countEl.textContent = app.problemsState === 'loading' && !app.problems.length ? '…' : String(app.problems.length);
  }
  updateVersionLabels();
  const container = byId('problem-list');
  if (!container) return;
  const signature = JSON.stringify([
    app.problemsState,
    app.problemsError ? (app.problemsError.message || 'error') : null,
    app.problemId,
    app.problems,
  ]);
  renderRegion(container, 'problem-list', signature, () => buildSidebarFragment());
}

function buildSidebarFragment() {
  const frag = document.createDocumentFragment();
  if (app.problemsState === 'loading' && !app.problems.length) {
    frag.appendChild(h('div', { class: 'sidebar-empty' },
      h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }),
      h('span', { text: '正在载入题目列表…' }),
    ));
    return frag;
  }
  if (app.problemsState === 'error' && !app.problems.length) {
    const retry = buttonNode({
      label: '重试',
      icon: 'refresh',
      cls: 'btn btn-sm btn-ghost',
      onClick: () => { void refreshProblems(true); },
    });
    frag.appendChild(h('div', { class: 'sidebar-error', attrs: { role: 'alert' } },
      h('span', { text: app.problemsError ? `题目列表载入失败：${app.problemsError.message || '无法连接服务'}` : '题目列表载入失败' }),
      retry,
    ));
    return frag;
  }
  if (!app.problems.length) {
    frag.appendChild(h('div', { class: 'sidebar-empty' },
      h('span', { class: 'empty-mini-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('inbox')),
      h('span', { text: '还没有题目。点击「新建题目」提交目标与材料。' }),
    ));
    return frag;
  }
  if (app.problemsError) {
    frag.appendChild(h('div', { class: 'sidebar-warn' },
      svgIcon('alert-triangle'),
      h('span', { text: '刷新题目列表失败，当前显示的是上次结果。' }),
    ));
  }
  for (const item of app.problems) {
    if (!item || !item.id) continue;
    const meta = problemStatusMeta(item.status);
    const pending = Number(item.pending_candidates) || 0;
    const active = item.id === app.problemId;
    const top = h('span', { class: 'problem-item-top' },
      h('span', {
        class: `status-dot tone-${meta.tone}${meta.live ? ' is-live' : ''}`,
        attrs: { 'aria-hidden': 'true' },
      }),
      h('span', { class: 'problem-item-title', text: item.title || '未命名题目' }),
      pending > 0
        ? h('span', { class: 'count-pill tone-amber', attrs: { title: `${pending} 个候选待确认` } }, String(pending))
        : null,
    );
    const preview = h('span', { class: 'problem-item-preview', text: item.target_preview || '（没有目标描述）' });
    const metaRow = h('span', { class: 'problem-item-meta' },
      h('span', { class: `status-label tone-${meta.tone}`, text: meta.label }),
      h('span', { class: 'sep', text: '·' }),
      h('span', { text: `${Number(item.task_count) || 0} 个任务` }),
      h('span', { class: 'sep', text: '·' }),
      h('span', { text: relativeTime(item.updated_at || item.created_at) }),
    );
    const btn = h('button', {
      type: 'button',
      class: `problem-item${active ? ' active' : ''}`,
      dataset: { problemId: item.id, focusKey: `problem:${item.id}` },
      attrs: {
        'aria-current': active ? 'true' : undefined,
        title: item.title || '未命名题目',
      },
    }, top, preview, metaRow);
    btn.addEventListener('click', () => {
      closeSidebar();
      onProblemClick(item.id);
    });
    frag.appendChild(btn);
  }
  return frag;
}

function capabilityBadgeNode(def) {
  const caps = app.capabilities;
  const mod = caps && caps[def.key] && typeof caps[def.key] === 'object' ? caps[def.key] : null;
  const mode = mod && mod.mode ? String(mod.mode) : 'unconfigured';
  const configured = mod ? mod.configured === true || (mod.configured === undefined && mode !== 'unconfigured') : false;
  let tone = 'cyan';
  let cls = '';
  if (!configured || mode === 'unconfigured') {
    tone = 'red';
    cls = ' cap-unconfigured';
  } else if (mode === 'mock') {
    tone = 'amber';
    cls = ' cap-mock';
  } else if (mode === 'real') {
    tone = 'green';
    cls = ' cap-real';
  } else {
    tone = 'cyan';
  }
  const detail = mod && mod.detail ? String(mod.detail) : '';
  const title = `${def.label}：${mode}${configured ? '（已配置）' : '（未配置）'}${detail ? ` · ${detail}` : ''}`;
  return h('span', {
    class: `cap-badge tone-${tone}${cls}`,
    attrs: { title, 'aria-label': title },
  },
    h('span', { class: 'dot', attrs: { 'aria-hidden': 'true' } }),
    h('span', { class: 'cap-label', text: def.label }),
    h('span', { class: 'cap-mode', text: clipText(mode, 20) }),
  );
}

function renderCapBadges() {
  const container = byId('cap-badges');
  if (!container) return;
  const signature = JSON.stringify([app.capabilities, app.capabilitiesState]);
  renderRegion(container, 'cap-badges', signature, () => {
    const frag = document.createDocumentFragment();
    if (!app.capabilities) {
      const loading = app.capabilitiesState === 'loading' || app.capabilitiesState === 'idle';
      frag.appendChild(h('span', {
        class: `cap-badge${loading ? ' cap-loading' : ''}`,
        attrs: { title: loading ? '正在读取能力信息' : '能力信息不可用，请检查服务端配置' },
      },
        loading ? h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }) : svgIcon('alert-triangle'),
        h('span', { class: 'cap-label', text: loading ? '能力检测中…' : '能力信息不可用' }),
      ));
      return frag;
    }
    for (const def of CAPABILITY_DEFS) frag.appendChild(capabilityBadgeNode(def));
    return frag;
  });
}

function updateConnectionUi() {
  const healthPill = byId('health-pill');
  const healthLabel = byId('health-label');
  if (healthPill && healthLabel) {
    let tone = 'gray';
    let text = '服务检测中…';
    let title = '正在检测本地服务';
    if (app.health.state === 'ok') {
      tone = 'green';
      text = '服务在线';
      const version = app.health.data && app.health.data.version ? ` · API ${app.health.data.version}` : '';
      title = `本地服务运行正常${version}`;
    } else if (app.health.state === 'offline') {
      tone = 'red';
      text = '服务离线';
      title = app.health.error && app.health.error.message ? app.health.error.message : '无法连接本地服务';
    }
    healthPill.className = `pill conn-pill tone-${tone}`;
    healthPill.setAttribute('title', title);
    healthLabel.textContent = text;
  }
  const streamPill = byId('stream-pill');
  const streamLabel = byId('stream-label');
  if (streamPill && streamLabel) {
    const show = Boolean(app.problemId && app.problem);
    streamPill.hidden = !show;
    if (show) {
      let tone = 'gray';
      let text = '实时未连接';
      let title = '实时事件连接状态';
      switch (app.sseState) {
        case 'open':
          tone = 'green';
          text = '实时已连接';
          title = `当前事件游标 seq #${app.lastSeq}，断线会自动重连并补取`;
          break;
        case 'connecting':
          tone = 'amber';
          text = '实时连接中…';
          title = '正在建立 SSE 实时连接';
          break;
        case 'reconnecting':
          tone = 'amber';
          text = '连接中断，重连中…';
          title = '实时连接中断，EventSource 正在自动重连';
          break;
        case 'error':
          tone = 'red';
          text = '实时连接异常';
          title = '实时连接异常，可尝试刷新页面';
          break;
        default:
          tone = 'gray';
          text = '实时未连接';
      }
      streamPill.className = `pill conn-pill tone-${tone}`;
      streamPill.setAttribute('title', title);
      streamLabel.textContent = text;
    }
  }
}

/* ------------------------------ 屏幕状态 ------------------------------ */

function renderScreenState() {
  const problemView = byId('problem-view');
  const loading = byId('loading-state');
  const error = byId('error-state');
  const empty = byId('empty-state');
  if (!problemView || !loading || !error || !empty) return;
  const hasProblem = Boolean(app.problemId && app.problem);
  const showLoading = !hasProblem && (app.loading || !app.booted);
  const showError = !hasProblem && !showLoading && Boolean(app.loadError);
  const showEmpty = !hasProblem && !showLoading && !showError;
  problemView.hidden = !hasProblem;
  loading.hidden = !showLoading;
  error.hidden = !showError;
  empty.hidden = !showEmpty;
  if (showLoading) {
    setText(byId('loading-title'), app.booted ? '正在载入题目状态…' : '正在连接本地服务…');
    setText(byId('loading-sub'), app.booted
      ? '先读取当前状态与事件序号，再建立实时订阅。'
      : '读取服务健康状态、能力与题目列表。');
  }
  if (showError) {
    setText(byId('error-message'), app.loadError || '无法载入题目状态，请稍后重试。');
  }
  if (showEmpty) updateEmptyState();
}

function updateEmptyState() {
  const titleEl = byId('empty-title');
  const copyEl = byId('empty-copy');
  const retryBtn = byId('empty-retry-btn');
  if (!titleEl || !copyEl) return;
  const offline = app.health.state === 'offline' || app.problemsState === 'error';
  if (offline) {
    titleEl.textContent = '无法连接本地服务';
    copyEl.textContent = (app.problemsError && app.problemsError.message)
      || (app.health.error && app.health.error.message)
      || '请确认 Baton 已启动并监听当前地址，然后重试连接。';
    if (retryBtn) retryBtn.hidden = false;
    return;
  }
  if (app.problems.length > 0) {
    titleEl.textContent = '从左侧选择一道题';
    copyEl.textContent = '已有题目保存在本机。选择题目即可恢复当前状态与实时事件；也可以新建一道题开始新的分析。';
    if (retryBtn) retryBtn.hidden = true;
    return;
  }
  titleEl.textContent = '开始一道 CTF 题目';
  copyEl.textContent = '提交题目目标、附件与私有标记。Baton 会规划任务、在隔离副本中执行、汇总候选 Flag，并把最终判断留给你。';
  if (retryBtn) retryBtn.hidden = true;
}

/* ------------------------------ 题目头部 ------------------------------ */

function headerSignature(state) {
  const p = state.problem;
  const counts = taskCounts(state.tasks);
  const pending = state.candidates.filter((c) => c.status === 'pending').length;
  const confirmed = state.candidates.filter((c) => c.status === 'confirmed').length;
  const excluded = state.candidates.filter((c) => c.status === 'excluded').length;
  const runs = state.runs || [];
  const latestRound = runs.reduce((max, r) => Math.max(max, Number(r.round_no) || 0), 0);
  return JSON.stringify([
    p.id, p.title, p.target, p.target_revision, p.status, p.control_version, p.control_epoch,
    p.outcome || null, p.completion || null, p.created_at, p.updated_at, p.waiting_reason || null,
    counts, pending, confirmed, excluded, runs.length, latestRound,
    state.usage ? state.usage.cost_spent_usd : 0,
    state.budget ? [state.budget.max_cost_usd ?? null, state.budget.max_wall_seconds ?? null, state.budget.elapsed_wall_seconds ?? 0, state.budget.cost_limit_reached ?? null, state.budget.time_limit_reached ?? null] : null,
  ]);
}

function renderHeader() {
  const container = byId('problem-header');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'header', headerSignature(state), () => buildHeaderFragment(state));
}

function heroActionButton(action, label, icon, cls, state, onClick) {
  const avail = controlAvailability(state);
  const enabledMap = {
    pause: avail.canPause,
    resume: avail.canResume,
    retry: avail.canRetry,
    stop: avail.canStop,
    restart: avail.canRestart,
    finish: avail.canFinish,
    target: avail.canTarget,
  };
  const enabled = enabledMap[action];
  const reason = controlReason(action, state);
  return buttonNode({
    label,
    icon,
    cls,
    key: `control:${action}`,
    disabled: !enabled,
    title: enabled ? reason : reason,
    onClick,
  });
}

function buildHeaderFragment(state) {
  const p = state.problem;
  const statusMeta = problemStatusMeta(p.status);
  const counts = taskCounts(state.tasks);
  const pending = state.candidates.filter((c) => c.status === 'pending').length;
  const confirmed = state.candidates.filter((c) => c.status === 'confirmed').length;
  const excluded = state.candidates.filter((c) => c.status === 'excluded').length;
  const runs = state.runs || [];
  const usage = state.usage || {};
  const budget = state.budget || {};
  const latestRound = runs.reduce((max, r) => Math.max(max, Number(r.round_no) || 0), 0);
  const frag = document.createDocumentFragment();
  const card = h('section', { class: 'hero-card', attrs: { 'aria-label': '题目概览' } });

  const titleRow = h('div', { class: 'hero-title-row' },
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true, pulse: statusMeta.live }),
    p.outcome ? badgeNode(metaFor(OUTCOME_META, p.outcome).label, metaFor(OUTCOME_META, p.outcome).tone) : null,
    h('h1', { class: 'hero-title', text: p.title || '未命名题目' }),
  );
  const sub = h('div', { class: 'hero-sub' },
    h('span', { text: '控制版本' }),
    h('span', { class: 'mono', text: `v${p.control_version}` }),
    h('span', { class: 'sep', text: '·' }),
    h('span', { text: '目标修订' }),
    h('span', { class: 'mono', text: `r${p.target_revision}` }),
    h('span', { class: 'sep', text: '·' }),
    h('span', { text: '题目 ID' }),
    h('span', { class: 'mono', text: shortId(p.id, 12) }),
    copyButton(p.id, '题目 ID'),
    h('span', { class: 'sep', text: '·' }),
    h('span', { text: '创建' }),
    timeNode(p.created_at, { short: true }),
    h('span', { class: 'sep', text: '·' }),
    h('span', { text: '更新' }),
    timeNode(p.updated_at, { relative: true }),
  );
  const titleWrap = h('div', { class: 'hero-title-wrap' }, titleRow, sub);

  const actions = h('div', { class: 'hero-actions', attrs: { role: 'group', 'aria-label': '题目控制' } },
    heroActionButton('pause', '暂停', 'pause', 'btn-ghost', state, () => { void runControl('pause'); }),
    heroActionButton('resume', '继续', 'play', 'btn-primary', state, () => { void runControl('resume'); }),
    heroActionButton('retry', '明确重试', 'rotate-ccw', 'btn-ghost', state, () => { void runControl('retry'); }),
    heroActionButton('stop', '停止', 'stop', 'btn-danger', state, openStopConfirm),
    heroActionButton('restart', '重新启动', 'rotate-cw', 'btn-primary', state, () => { void runControl('restart'); }),
    heroActionButton('finish', '结束本题', 'flag', 'btn-ghost', state, openFinishModal),
    h('span', { class: 'action-divider', attrs: { 'aria-hidden': 'true' } }),
    heroActionButton('target', '更正目标', 'edit', 'btn-ghost', state, openTargetModal),
  );

  card.appendChild(h('div', { class: 'hero-top' }, titleWrap, actions));

  const targetText = h('pre', {
    class: `target-text${p.target ? '' : ' is-empty'}`,
    text: p.target || '（未填写目标）',
  });
  const targetPanel = h('div', { class: 'target-panel' },
    h('div', { class: 'target-panel-head' },
      svgIcon('target'),
      h('span', { text: '题目目标' }),
      h('span', { class: 'target-rev', text: `目标修订 r${p.target_revision}` }),
    ),
    targetText,
  );
  card.appendChild(targetPanel);

  const totalTasks = counts.total;
  const taskSubParts = [];
  if (counts.running) taskSubParts.push(`运行 ${counts.running}`);
  if (counts.queued) taskSubParts.push(`排队 ${counts.queued}`);
  if (counts.waiting) taskSubParts.push(`等待材料 ${counts.waiting}`);
  if (counts.failed) taskSubParts.push(`失败 ${counts.failed}`);
  if (counts.interrupted) taskSubParts.push(`中断 ${counts.interrupted}`);
  if (counts.cancelled) taskSubParts.push(`取消 ${counts.cancelled}`);
  const taskSub = taskSubParts.length ? taskSubParts.join(' · ') : (totalTasks ? '没有进行中的任务' : '尚未创建任务');

  const costLimit = budget.max_cost_usd !== null && budget.max_cost_usd !== undefined;
  const timeLimit = budget.max_wall_seconds !== null && budget.max_wall_seconds !== undefined;
  const costTone = budgetLimitParts(state).cost ? 'amber' : '';
  const timeTone = budgetLimitParts(state).time ? 'amber' : '';

  const stats = h('div', { class: 'hero-stats' },
    h('div', { class: 'stat' },
      h('div', { class: 'stat-label' }, svgIcon('list'), h('span', { text: '任务进度' })),
      h('div', { class: 'stat-value' }, `${counts.completed}`, h('small', { text: `/ ${totalTasks} 完成` })),
      h('div', { class: 'stat-sub', text: taskSub, attrs: { title: taskSub } }),
    ),
    h('div', { class: `stat${pending > 0 ? ' tone-amber' : ''}` },
      h('div', { class: 'stat-label' }, svgIcon('flag'), h('span', { text: '待确认候选' })),
      h('div', { class: 'stat-value' }, String(pending)),
      h('div', { class: 'stat-sub', text: `已确认 ${confirmed} · 已排除 ${excluded}` }),
    ),
    h('div', { class: 'stat' },
      h('div', { class: 'stat-label' }, svgIcon('activity'), h('span', { text: '决策轮次' })),
      h('div', { class: 'stat-value' }, String(runs.length)),
      h('div', { class: 'stat-sub', text: latestRound ? `最新第 ${latestRound} 轮` : '尚无决策运行' }),
    ),
    h('div', { class: `stat${costTone ? ' tone-amber' : ''}` },
      h('div', { class: 'stat-label' }, svgIcon('dollar'), h('span', { text: '已花费' })),
      h('div', { class: 'stat-value', text: fmtCost(usage.cost_spent_usd || 0) }),
      h('div', { class: 'stat-sub', text: costLimit ? `费用上限 ${fmtCost(budget.max_cost_usd)}` : '未设置费用上限' }),
    ),
    h('div', { class: `stat${timeTone ? ' tone-amber' : ''}` },
      h('div', { class: 'stat-label' }, svgIcon('clock'), h('span', { text: '运行用时' })),
      h('div', { class: 'stat-value', text: fmtDuration(budget.elapsed_wall_seconds || 0) }),
      h('div', { class: 'stat-sub', text: timeLimit ? `时间上限 ${fmtDuration(budget.max_wall_seconds)}` : '未设置时间上限' }),
    ),
  );
  card.appendChild(stats);
  frag.appendChild(card);
  return frag;
}

/* ------------------------------ 等待 / 异常横幅 ------------------------------ */

function bannerSignature(state) {
  const p = state.problem;
  const b = state.budget || {};
  const terminal = TERMINAL_STATUSES.has(p.status);
  const missingRelevant = (state.missing_materials || []).length > 0
    || (p.waiting_reason && p.waiting_reason.code === 'missing_material')
    || state.tasks.some((t) => missingBlockersOfReport(latestReportForTask(t, state)).length > 0);
  return JSON.stringify([
    p.status, p.control_version, p.outcome || null, p.completion || null, p.waiting_reason || null,
    [b.max_cost_usd ?? null, b.max_wall_seconds ?? null, b.cost_spent_usd ?? 0, b.elapsed_wall_seconds ?? 0, b.cost_limit_reached ?? null, b.time_limit_reached ?? null],
    terminal ? state.candidates.map((c) => [c.id, c.value, c.status]) : null,
    terminal ? state.materials.map((m) => [m.id, m.filename, m.version_no]) : null,
    missingRelevant ? [
      state.missing_materials,
      state.tasks.map((t) => [t.id, t.title, t.status, missingBlockersOfReport(latestReportForTask(t, state))]),
      state.materials.map((m) => [m.id, m.filename, m.version_no, m.sha256]),
    ] : null,
  ]);
}

function renderBanners() {
  const container = byId('banner-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'banners', bannerSignature(state), () => buildBannerFragment(state));
}

function bannerDetailsNode(title, value) {
  if (value === null || value === undefined) return null;
  return h('details', { class: 'banner-details', dataset: { uiKey: 'banner-details', focusKey: 'banner-details' } },
    h('summary', null, svgIcon('chevron-right', 'icon chev'), h('span', { text: title || '查看详情' })),
    h('pre', { class: 'code-block', text: prettyJson(value, MAX_JSON_BYTES_LIMIT()) }),
  );
}

function MAX_JSON_BYTES_LIMIT() {
  return 4000;
}

function buildBannerFragment(state) {
  const p = state.problem;
  const s = p.status;
  const frag = document.createDocumentFragment();
  const wr = p.waiting_reason || null;
  const wrCode = wr && wr.code ? wr.code : null;
  const budget = state.budget || {};
  const avail = controlAvailability(state);
  const limits = budgetLimitParts(state);
  const groups = missingGroupsFor(state);
  const hasMissing = groups.length > 0 || wrCode === 'missing_material';
  const terminal = TERMINAL_STATUSES.has(s);

  if (terminal) {
    frag.appendChild(buildCompletionBanner(state));
    return frag;
  }
  if (s === 'stopping') {
    frag.appendChild(buildStoppingBanner(state));
    return frag;
  }

  const limitRelevant = (limits.cost || limits.time) && (s === 'paused' || s === 'waiting_user' || s === 'stopped');
  if (limitRelevant) {
    frag.appendChild(buildLimitBanner(state));
  }

  if (hasMissing && !['stopping', 'completed', 'ended'].includes(s)) {
    frag.appendChild(buildMissingBanner(state, groups, avail));
  }

  const isErrorCode = wrCode === 'model_invalid' || wrCode === 'model_error' || wrCode === 'unconfigured';
  if (s === 'waiting_user' && isErrorCode) {
    frag.appendChild(buildErrorBanner(state, wr, avail));
  } else if (s === 'paused' && !limitRelevant) {
    frag.appendChild(buildPausedBanner(state, wr, avail));
  } else if (s === 'stopped') {
    frag.appendChild(buildStoppedBanner(state, wr, avail));
  } else if (s === 'waiting_user' && !limitRelevant && !(wrCode === 'missing_material' && hasMissing)) {
    frag.appendChild(buildWaitingBanner(state, wr, wrCode, avail));
  }

  return frag;
}

function buildCompletionBanner(state) {
  const p = state.problem;
  const completion = p.completion || {};
  const outcome = p.outcome || completion.outcome || (p.status === 'completed' ? 'solved' : 'ended');
  const solved = outcome === 'solved';
  const meta = metaFor(OUTCOME_META, outcome);
  const title = solved ? '已确认解决' : '本题已结束（未解决）';
  const text = solved
    ? '你已明确确认目标达成，完成记录与依据已保留。本题不再运行任务，也不能继续追问。'
    : '本题已结束，不声明已解决；所有任务、报告、候选与结论均保留可查。本题不再运行任务。';
  const banner = h('section', {
    class: `banner ${solved ? 'banner-success' : 'banner-neutral'}`,
    attrs: { role: 'status', 'aria-label': '结束状态' },
  });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } },
    svgIcon(solved ? 'check-circle' : 'ban')));
  const content = h('div', { class: 'banner-content' });
  content.appendChild(h('div', { class: 'banner-title-row' },
    h('h2', { class: 'banner-title', text: title }),
    badgeNode(meta.label, meta.tone),
    completion.finished_at ? h('span', { class: 'banner-sub' }, h('span', { text: '结束时间 ' }), timeNode(completion.finished_at)) : null,
  ));
  content.appendChild(h('p', { class: 'banner-text', text }));
  if (completion.note) {
    content.appendChild(h('p', { class: 'banner-sub', text: `备注：${completion.note}` }));
  }
  const evidence = asArray(completion.evidence);
  const candidateIds = asArray(completion.candidate_ids);
  if (evidence.length || candidateIds.length) {
    const cols = h('div', { class: 'conclusion-sections' });
    const evidenceItems = evidence.map((item) => String(item));
    if (evidenceItems.length) {
      const evCol = h('div', { class: 'conclusion-section tone-green' },
        h('div', { class: 'conclusion-section-label' }, svgIcon('check-circle'), h('span', { text: '保留的依据' })),
        h('ul', null, evidenceItems.map((item) => h('li', { text: item }))),
      );
      cols.appendChild(evCol);
    }
    if (candidateIds.length) {
      const candCol = h('div', { class: 'conclusion-section tone-amber' },
        h('div', { class: 'conclusion-section-label' }, svgIcon('flag'), h('span', { text: '确认的候选' })),
        h('ul', null, candidateIds.map((cid) => {
          const cand = state.candidates.find((c) => c && c.id === cid);
          const label = cand ? cand.value : `候选 ${cid}`;
          return h('li', { text: label });
        })),
      );
      cols.appendChild(candCol);
    }
    content.appendChild(cols);
  }
  if (completion.finished_at && !completion.note) {
    content.appendChild(h('div', { class: 'banner-sub' }, h('span', { text: '结束时间 ' }), timeNode(completion.finished_at)));
  }
  banner.appendChild(content);
  return banner;
}

function buildStoppingBanner(state) {
  const p = state.problem;
  const wr = p.waiting_reason || null;
  const banner = h('section', { class: 'banner banner-warn', attrs: { role: 'status', 'aria-label': '正在停止' } });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } }, h('span', { class: 'spinner' })));
  const content = h('div', { class: 'banner-content' });
  content.appendChild(h('div', { class: 'banner-title-row' },
    h('h2', { class: 'banner-title', text: '正在停止' }),
    badgeNode('停止中', 'amber', { dot: true, pulse: true }),
  ));
  content.appendChild(h('p', { class: 'banner-text', text: '正在取消排队任务，并向运行中的任务发送终止请求。停止生效后不会启动新工作；请稍候刷新。' }));
  if (wr && wr.message) content.appendChild(h('p', { class: 'banner-sub', text: wr.message }));
  content.appendChild(h('div', { class: 'banner-actions' },
    buttonNode({
      label: '结束本题',
      icon: 'flag',
      cls: 'btn btn-sm btn-ghost',
      key: 'control:finish',
      onClick: openFinishModal,
    }),
    h('span', { class: 'banner-sub', text: '也可以直接结束本题；正在运行的尝试会被取消并保留已有记录。' }),
  ));
  banner.appendChild(content);
  return banner;
}

function buildPausedBanner(state, wr, avail) {
  const banner = h('section', { class: 'banner banner-info', attrs: { role: 'status', 'aria-label': '已暂停' } });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('pause')));
  const content = h('div', { class: 'banner-content' });
  content.appendChild(h('div', { class: 'banner-title-row' },
    h('h2', { class: 'banner-title', text: '已暂停' }),
    badgeNode('已暂停', 'amber', { dot: true }),
  ));
  content.appendChild(h('p', { class: 'banner-text', text: '决策与调度已暂停：不会启动新任务，但在途任务仍可完成并交回报告。' }));
  if (wr && wr.message) {
    const wrMeta = metaFor(WAITING_META, wr.code);
    content.appendChild(h('p', { class: 'banner-sub', text: `${wrMeta.label}：${wr.message}` }));
  }
  content.appendChild(h('div', { class: 'banner-actions' },
    buttonNode({
      label: '继续运行',
      icon: 'play',
      cls: 'btn btn-sm btn-primary',
      key: 'control:resume',
      disabled: !avail.canResume,
      title: controlReason('resume', state),
      onClick: () => { void runControl('resume'); },
    }),
    h('span', { class: 'banner-sub', text: '继续前不会丢弃已收到的报告；排队任务会恢复调度。' }),
  ));
  if (wr && wr.details !== null && wr.details !== undefined) {
    content.appendChild(bannerDetailsNode('查看等待详情', wr.details));
  }
  banner.appendChild(content);
  return banner;
}

function buildStoppedBanner(state, wr, avail) {
  const banner = h('section', { class: 'banner banner-neutral', attrs: { role: 'status', 'aria-label': '已停止' } });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('stop')));
  const content = h('div', { class: 'banner-content' });
  content.appendChild(h('div', { class: 'banner-title-row' },
    h('h2', { class: 'banner-title', text: '已停止' }),
    badgeNode('已停止', 'gray', { dot: true }),
  ));
  content.appendChild(h('p', {
    class: 'banner-text',
    text: avail.limitReached
      ? '当前不会启动任何新工作。已达到预算或时间上限：请先在上方调整额度，再重新启动；也可以直接结束本题。'
      : '当前不会启动任何新工作。你可以重新启动继续、结束本题，或补充材料后重新启动；追问与任务重试需要先重新启动。',
  }));
  if (wr && wr.message) content.appendChild(h('p', { class: 'banner-sub', text: wr.message }));
  content.appendChild(h('div', { class: 'banner-actions' },
    buttonNode({
      label: '重新启动',
      icon: 'rotate-cw',
      cls: 'btn btn-sm btn-primary',
      key: 'control:restart',
      disabled: !avail.canRestart,
      title: controlReason('restart', state),
      onClick: () => { void runControl('restart'); },
    }),
    buttonNode({
      label: '结束本题',
      icon: 'flag',
      cls: 'btn btn-sm btn-ghost',
      key: 'control:finish',
      disabled: !avail.canFinish,
      title: controlReason('finish', state),
      onClick: openFinishModal,
    }),
    h('span', { class: 'banner-sub', text: '补交材料会被保存，并在重新启动后生效。' }),
  ));
  banner.appendChild(content);
  return banner;
}

function buildErrorBanner(state, wr, avail) {
  const code = wr && wr.code ? wr.code : 'model_error';
  const meta = metaFor(WAITING_META, code);
  const titles = {
    model_invalid: '模型答复无效',
    model_error: '模型调用失败',
    unconfigured: '主模型未配置',
  };
  const hints = {
    model_invalid: '主模型返回的答复未通过严格校验，本次未提交新状态、也未派发新任务。重试会从上次有效状态重新规划。',
    model_error: '主模型调用失败或超时。已有报告、候选与结论不会丢失；可稍后明确重试。',
    unconfigured: '主模型尚未配置。请检查服务端配置；配置完成后点击「明确重试」。',
  };
  const banner = h('section', { class: 'banner banner-danger', attrs: { role: 'alert', 'aria-label': titles[code] || meta.label } });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('alert-triangle')));
  const content = h('div', { class: 'banner-content' });
  content.appendChild(h('div', { class: 'banner-title-row' },
    h('h2', { class: 'banner-title', text: titles[code] || meta.label }),
    badgeNode(meta.label, meta.tone),
  ));
  content.appendChild(h('p', { class: 'banner-text', text: (wr && wr.message) || hints[code] || '模型调用出现异常。' }));
  const hint = hints[code];
  if (hint) content.appendChild(h('p', { class: 'banner-sub', text: hint }));
  content.appendChild(h('div', { class: 'banner-actions' },
    buttonNode({
      label: '明确重试',
      icon: 'rotate-ccw',
      cls: 'btn btn-sm btn-primary',
      key: 'control:retry',
      disabled: !avail.canRetry,
      title: controlReason('retry', state),
      onClick: () => { void runControl('retry'); },
    }),
    h('span', { class: 'banner-sub', text: '重试会保留旧记录，并允许此前失败或等待的任务重新尝试。' }),
  ));
  if (wr && wr.details !== null && wr.details !== undefined) {
    content.appendChild(bannerDetailsNode('查看错误详情', wr.details));
  }
  banner.appendChild(content);
  return banner;
}

function buildWaitingBanner(state, wr, wrCode, avail) {
  const meta = metaFor(WAITING_META, wrCode, '等待补充');
  const generic = !wr || !wrCode;
  const title = generic ? '等待补充' : '等待补充';
  const hints = {
    awaiting_user: '请在下方「追问与补充」中回复；协作代理收到新消息后会继续决策。等待期间不会发起新的模型调用。',
    need_clarification: '请在下方「追问与补充」中说明目标或约束；收到新消息后会继续决策。',
    blocked: '可补充材料、发送追问、明确重试，或结束本题。',
    no_progress: '当前没有新的可执行事项。可补充信息、明确重试，或结束本题。',
  };
  const hint = hints[wrCode] || '可发送追问、明确重试，或在提示出现时补充材料；结束本题由你决定。';
  const banner = h('section', {
    class: `banner ${wrCode === 'blocked' || wrCode === 'no_progress' ? 'banner-violet' : 'banner-info'}`,
    attrs: { role: 'status', 'aria-label': '等待补充' },
  });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('chat')));
  const content = h('div', { class: 'banner-content' });
  content.appendChild(h('div', { class: 'banner-title-row' },
    h('h2', { class: 'banner-title', text: title }),
    wrCode ? badgeNode(meta.label, meta.tone) : null,
  ));
  content.appendChild(h('p', {
    class: 'banner-text',
    text: (wr && wr.message) || '当前没有可继续的任务，等待你的进一步输入。',
  }));
  content.appendChild(h('p', { class: 'banner-sub', text: hint }));
  const actions = [];
  if (avail.canRetry) {
    actions.push(buttonNode({
      label: '明确重试',
      icon: 'rotate-ccw',
      cls: 'btn btn-sm btn-ghost',
      key: 'control:retry',
      onClick: () => { void runControl('retry'); },
      title: controlReason('retry', state),
    }));
  }
  if (actions.length) content.appendChild(h('div', { class: 'banner-actions' }, actions));
  if (wr && wr.details !== null && wr.details !== undefined) {
    content.appendChild(bannerDetailsNode('查看等待详情', wr.details));
  }
  banner.appendChild(content);
  return banner;
}

function buildLimitBanner(state) {
  const p = state.problem;
  const wr = p.waiting_reason || null;
  const budget = state.budget || {};
  const limits = budgetLimitParts(state);
  const action = p.status === 'paused' ? 'resume' : p.status === 'stopped' ? 'restart' : 'retry';
  const title = limits.cost && limits.time
    ? '已达到费用与时间上限'
    : limits.cost ? '已达到费用上限' : '已达到时间上限';
  const banner = h('section', { class: 'banner banner-warn', attrs: { role: 'alert', 'aria-label': title } });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('alert-triangle')));
  const content = h('div', { class: 'banner-content' });
  content.appendChild(h('div', { class: 'banner-title-row' },
    h('h2', { class: 'banner-title', text: title }),
    limits.cost ? badgeNode('费用上限', 'amber') : null,
    limits.time ? badgeNode('时间上限', 'amber') : null,
    p.status === 'paused' ? badgeNode('已暂停', 'amber', { dot: true }) : null,
    p.status === 'stopped' ? badgeNode('已停止', 'gray', { dot: true }) : null,
  ));
  const message = (wr && wr.message)
    || '已达到配置的预算上限，已停止发起新调用；已有记录与候选均保留。是否继续、调整额度或结束本题由你决定。';
  content.appendChild(h('p', { class: 'banner-text', text: message }));
  if (p.status === 'stopped') {
    content.appendChild(h('p', { class: 'banner-sub', text: '本题当前已停止；调整额度并确认后会重新启动运行。也可以改为结束本题。' }));
  }

  const panel = h('div', { class: 'budget-panel' });
  const usageBits = [];
  if (limits.cost || budget.max_cost_usd !== null && budget.max_cost_usd !== undefined) {
    const spent = Number(budget.cost_spent_usd) || 0;
    usageBits.push(h('span', null,
      h('span', { text: '已花费 ' }),
      h('strong', { text: fmtCost(spent) }),
      h('span', { text: budget.max_cost_usd !== null && budget.max_cost_usd !== undefined ? ` / 上限 ${fmtCost(budget.max_cost_usd)}` : ' / 未设上限' }),
    ));
  }
  if (limits.time || budget.max_wall_seconds !== null && budget.max_wall_seconds !== undefined) {
    const elapsed = Number(budget.elapsed_wall_seconds) || 0;
    usageBits.push(h('span', null,
      h('span', { text: '已用时 ' }),
      h('strong', { text: fmtDuration(elapsed) }),
      h('span', { text: budget.max_wall_seconds !== null && budget.max_wall_seconds !== undefined ? ` / 上限 ${fmtDuration(budget.max_wall_seconds)}` : ' / 未设上限' }),
    ));
  }
  if (usageBits.length) panel.appendChild(h('div', { class: 'budget-usage' }, usageBits));
  if (wr && wr.details !== null && wr.details !== undefined) {
    panel.appendChild(bannerDetailsNode('查看限制详情', wr.details));
  }

  const form = h('form', { class: 'budget-form', attrs: { novalidate: true } });
  const costInput = h('input', {
    id: 'budget-cost',
    class: 'input',
    type: 'number',
    min: '0',
    step: '0.01',
    inputmode: 'decimal',
    autocomplete: 'off',
    value: app.ui.budgetDraft.cost || '',
    placeholder: budget.max_cost_usd !== null && budget.max_cost_usd !== undefined ? String(budget.max_cost_usd) : '不限',
    dataset: { focusKey: 'budget-cost' },
    attrs: { 'aria-label': '新的费用上限（USD）' },
  });
  const timeInput = h('input', {
    id: 'budget-time',
    class: 'input',
    type: 'number',
    min: '1',
    step: '1',
    inputmode: 'numeric',
    autocomplete: 'off',
    value: app.ui.budgetDraft.time || '',
    placeholder: budget.max_wall_seconds !== null && budget.max_wall_seconds !== undefined ? String(budget.max_wall_seconds) : '不限',
    dataset: { focusKey: 'budget-time' },
    attrs: { 'aria-label': '新的时间上限（秒）' },
  });
  costInput.addEventListener('input', () => { app.ui.budgetDraft.cost = costInput.value; });
  timeInput.addEventListener('input', () => { app.ui.budgetDraft.time = timeInput.value; });
  const errorEl = h('div', { class: 'inline-error', id: 'budget-error', attrs: { role: 'alert' } });
  const submitLabel = action === 'resume' ? '调整并继续' : action === 'restart' ? '调整并重新启动' : '调整并重试';
  const submitBtn = buttonNode({
    label: submitLabel,
    icon: action === 'resume' ? 'play' : 'rotate-ccw',
    cls: 'btn btn-sm btn-primary',
    key: `control:${action}`,
    type: 'submit',
    onClick: null,
  });
  submitBtn.id = 'budget-submit';
  const grid = h('div', { class: 'budget-grid' },
    h('div', { class: 'field-inline' },
      h('label', { class: 'field-sublabel', for: 'budget-cost', text: '新的费用上限（USD）' }),
      h('div', { class: 'input-affix' }, h('span', { class: 'affix', text: '$' }), costInput),
    ),
    h('div', { class: 'field-inline' },
      h('label', { class: 'field-sublabel', for: 'budget-time', text: '新的时间上限（秒）' }),
      h('div', { class: 'input-affix' }, h('span', { class: 'affix', attrs: { 'aria-hidden': 'true' } }, svgIcon('clock')), timeInput),
    ),
  );
  const hints = [];
  if (limits.cost) {
    const spent = Number(budget.cost_spent_usd) || 0;
    hints.push(`费用上限已触发：新上限必须高于当前已花费 ${fmtCost(spent)}。`);
  }
  if (limits.time) hints.push('时间上限已触发：填写新的时间上限后会从当前时刻重新计时。');
  hints.push(`至少填写触发限制的一项；留空的项保持不变。${action === 'restart' ? '确认后会重新启动本题。' : ''}`);
  form.appendChild(grid);
  form.appendChild(h('p', { class: 'budget-hint', text: hints.join(' ') }));
  form.appendChild(errorEl);
  form.appendChild(h('div', { class: 'budget-form-foot' }, submitBtn,
    h('span', { class: 'field-hint', text: '调整后由你确认继续；不会自动开始新的调用。' })));
  form.addEventListener('submit', (event) => {
    event.preventDefault();
    void submitBudgetAdjustment(action);
  });
  panel.appendChild(form);
  content.appendChild(panel);
  banner.appendChild(content);
  return banner;
}

function buildMissingBanner(state, groups, avail) {
  const p = state.problem;
  const wr = p.waiting_reason || null;
  const banner = h('section', { class: 'banner banner-warn', attrs: { role: 'alert', 'aria-label': '缺少材料' } });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('layers')));
  const content = h('div', { class: 'banner-content' });
  content.appendChild(h('div', { class: 'banner-title-row' },
    h('h2', { class: 'banner-title', text: groups.length ? `缺少材料（${groups.length} 组）` : '缺少材料' }),
    badgeNode('等待补充', 'amber'),
  ));
  content.appendChild(h('p', {
    class: 'banner-text',
    text: (wr && wr.code === 'missing_material' && wr.message)
      ? wr.message
      : '以下材料缺失导致相关任务无法继续。相同缺件已按题目、文件名与期望哈希合并展示；补交后只重新评估受影响的任务。',
  }));
  if (groups.length) {
    const groupWrap = h('div', { class: 'missing-groups' });
    for (const group of groups) {
      const taskEntries = [];
      const ids = asArray(group.task_ids);
      const titles = asArray(group.task_titles);
      for (let i = 0; i < Math.max(ids.length, titles.length); i += 1) {
        taskEntries.push({ id: ids[i] || '', title: titles[i] || ids[i] || '未知任务' });
      }
      const currentVersions = asArray(group.current_versions);
      const head = h('div', { class: 'missing-group-head' },
        svgIcon('file'),
        h('span', { class: 'missing-name', text: group.name || '未知附件' }),
        group.expected_sha256
          ? h('span', { class: 'chip tone-amber', attrs: { title: group.expected_sha256 } },
              h('span', { text: `期望哈希 ${shortHash(group.expected_sha256, 12)}` }),
              copyButton(group.expected_sha256, '期望哈希'))
          : badgeNode('未固定哈希', 'gray'),
      );
      const taskChips = taskEntries.length
        ? h('div', { class: 'missing-chips' }, taskEntries.map((entry) =>
            h('span', { class: 'chip', attrs: { title: entry.id ? `任务 ID：${entry.id}` : entry.title } }, entry.title)))
        : h('span', { class: 'banner-sub', text: '未提供受影响任务列表' });
      const versionChips = currentVersions.length
        ? h('div', { class: 'missing-chips' }, currentVersions.map((v) => {
            const material = materialById(state, v.material_id);
            const label = `${material ? material.filename : shortId(v.material_id, 10)} v${v.version_no} · ${shortHash(v.sha256, 10)}`;
            return h('span', { class: 'chip', attrs: { title: v.sha256 || '' } },
              h('span', { text: label }), v.sha256 ? copyButton(v.sha256, '现有版本哈希') : null);
          }))
        : h('span', { class: 'banner-sub', text: '当前没有同名材料版本' });
      const groupNode = h('div', { class: 'missing-group' },
        head,
        group.message ? h('p', { class: 'missing-msg', text: group.message }) : null,
        h('div', { class: 'missing-grid' },
          h('div', { class: 'missing-cell' },
            h('div', { class: 'missing-cell-label', text: '受影响任务' }),
            taskChips,
          ),
          h('div', { class: 'missing-cell' },
            h('div', { class: 'missing-cell-label', text: '现有同名版本（不满足要求）' }),
            versionChips,
          ),
        ),
      );
      const actions = h('div', { class: 'missing-actions' },
        buttonNode({
          label: '补交材料',
          icon: 'upload',
          cls: 'btn btn-sm btn-primary',
          disabled: !avail.canMaterials,
          title: avail.canMaterials ? '上传缺失的材料；同名旧版本不会被覆盖' : '本题已结束，不能再补充材料',
          onClick: () => openMaterialModal({ missingGroup: group }),
        }),
        avail.canRetry ? buttonNode({
          label: '明确重试',
          icon: 'rotate-ccw',
          cls: 'btn btn-sm btn-ghost',
          key: 'control:retry',
          title: '不补交材料，明确重试当前等待',
          onClick: () => { void runControl('retry'); },
        }) : null,
      );
      groupNode.appendChild(actions);
      groupWrap.appendChild(groupNode);
    }
    content.appendChild(groupWrap);
  } else {
    content.appendChild(h('div', { class: 'banner-actions' },
      buttonNode({
        label: '补交材料',
        icon: 'upload',
        cls: 'btn btn-sm btn-primary',
        disabled: !avail.canMaterials,
        title: avail.canMaterials ? '上传缺失的材料' : '本题已结束，不能再补充材料',
        onClick: () => openMaterialModal({ missingGroup: null }),
      }),
      avail.canRetry ? buttonNode({
        label: '明确重试',
        icon: 'rotate-ccw',
        cls: 'btn btn-sm btn-ghost',
        key: 'control:retry',
        onClick: () => { void runControl('retry'); },
      }) : null,
    ));
  }
  content.appendChild(h('p', { class: 'banner-sub', text: '补交后只重新评估受影响的任务；旧报告与快照会保留。原件不会被同名新版本覆盖。' }));
  banner.appendChild(content);
  return banner;
}

/* ------------------------------ 当前结论与追问 ------------------------------ */

function sortedConclusions(state) {
  return asArray(state && state.conclusions)
    .map((item, index) => ({ item, index }))
    .sort((a, b) => {
      const ta = parseDate(a.item && a.item.created_at);
      const tb = parseDate(b.item && b.item.created_at);
      const va = ta ? ta.getTime() : 0;
      const vb = tb ? tb.getTime() : 0;
      if (va !== vb) return va - vb;
      return a.index - b.index;
    })
    .map((entry) => entry.item);
}

function sortedMessages(state) {
  return asArray(state && state.messages)
    .map((item, index) => ({ item, index }))
    .sort((a, b) => {
      const ta = parseDate(a.item && a.item.created_at);
      const tb = parseDate(b.item && b.item.created_at);
      const va = ta ? ta.getTime() : 0;
      const vb = tb ? tb.getTime() : 0;
      if (va !== vb) return va - vb;
      return a.index - b.index;
    })
    .map((entry) => entry.item);
}

function renderConclusions() {
  if (!app.problem) return;
  const state = app.problem;
  const conclusions = sortedConclusions(state);
  const conclusionSig = JSON.stringify(conclusions);
  const countEl = byId('conclusions-count');
  if (countEl) countEl.textContent = String(conclusions.length);
  renderRegion(byId('conclusions-list'), 'conclusions', conclusionSig, () => buildConclusionsFragment(state, conclusions));

  const messages = sortedMessages(state);
  const messagesSig = JSON.stringify(messages);
  const msgCountEl = byId('messages-count');
  if (msgCountEl) msgCountEl.textContent = String(messages.length);
  renderRegion(byId('messages-list'), 'messages', messagesSig, () => buildMessagesFragment(state, messages));
}

function buildConclusionsFragment(state, conclusions) {
  const frag = document.createDocumentFragment();
  if (!conclusions.length) {
    frag.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('sparkle'),
      h('span', { text: '还没有结论。发送追问或等待协作代理完成一轮决策；结论会附带事实与依据，并保留历史版本。' }),
    ));
    return frag;
  }
  conclusions.forEach((conclusion, index) => {
    const isLatest = index === conclusions.length - 1;
    const reused = Boolean(conclusion.reused_from);
    let reusedLabel = '';
    if (reused) {
      const sourceIndex = conclusions.findIndex((c) => c && c.id === conclusion.reused_from);
      reusedLabel = sourceIndex >= 0
        ? `沿用自「结论 ${sourceIndex + 1}」，本轮未重新生成`
        : '沿用上次有效结论，本轮未重新生成';
    }
    const head = h('div', { class: 'conclusion-head' },
      h('span', { class: 'conclusion-label', text: conclusion.round_no !== null && conclusion.round_no !== undefined ? `第 ${conclusion.round_no} 轮结论` : `结论 ${index + 1}` }),
      isLatest ? badgeNode('最新结论', 'teal', { dot: true }) : null,
      reused ? badgeNode('沿用上次结论', 'violet', { icon: 'rotate-ccw' }) : null,
      h('span', { class: 'conclusion-time' }, timeNode(conclusion.created_at)),
    );
    const node = h('article', {
      class: `conclusion${isLatest ? ' conclusion-latest' : ''}`,
      attrs: { 'aria-label': isLatest ? '最新结论' : `结论 ${index + 1}` },
    }, head);
    node.appendChild(h('div', {
      class: `conclusion-content${conclusion.content ? '' : ' muted'}`,
      text: conclusion.content || '（结论内容为空）',
    }));
    if (reused) {
      node.appendChild(h('div', { class: 'conclusion-reused-note' },
        svgIcon('rotate-ccw'),
        h('span', { text: `${reusedLabel}${conclusion.reused_from ? `（来源：${conclusion.reused_from}）` : ''}。旧结论仍保留可追溯。` }),
      ));
    }
    const evidence = asArray(conclusion.evidence);
    const facts = asArray(conclusion.facts);
    if (evidence.length || facts.length) {
      const sections = h('div', { class: 'conclusion-sections' });
      if (facts.length) {
        sections.appendChild(h('div', { class: 'conclusion-section tone-green' },
          h('div', { class: 'conclusion-section-label' }, svgIcon('check-circle'), h('span', { text: '事实' })),
          h('ul', null, facts.map((item) => h('li', { text: String(item) }))),
        ));
      }
      if (evidence.length) {
        sections.appendChild(h('div', { class: 'conclusion-section tone-cyan' },
          h('div', { class: 'conclusion-section-label' }, svgIcon('link'), h('span', { text: '证据' })),
          h('ul', null, evidence.map((item) => h('li', { text: String(item) }))),
        ));
      }
      node.appendChild(sections);
    }
    if (conclusion.request_text) {
      node.appendChild(h('div', { class: 'conclusion-request' },
        h('strong', { text: '对应追问：' }),
        h('span', { text: conclusion.request_text }),
      ));
    }
    const meta = [];
    if (conclusion.run_id) meta.push(h('span', null, h('span', { text: '运行 ' }), h('span', { class: 'mono', text: shortId(conclusion.run_id) })));
    if (conclusion.id) meta.push(h('span', null, h('span', { text: '结论 ID ' }), h('span', { class: 'mono', text: shortId(conclusion.id) }), copyButton(conclusion.id, '结论 ID')));
    if (meta.length) node.appendChild(h('div', { class: 'conclusion-meta' }, meta));
    frag.appendChild(node);
  });
  return frag;
}

function messageRoleLabel(role) {
  const key = String(role || '').toLowerCase();
  if (key === 'user') return '你';
  if (key === 'assistant' || key === 'agent' || key === 'workflow') return '协作代理';
  if (key === 'system') return '系统';
  return role || '消息';
}

function messageKindLabel(kind) {
  const map = { followup: '追问', target_update: '目标更正', note: '备注', system: '系统' };
  return map[kind] || kind || '';
}

function buildMessagesFragment(state, messages) {
  const frag = document.createDocumentFragment();
  if (!messages.length) {
    frag.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('chat'),
      h('span', { text: '还没有追问记录。你的补充、澄清与“明确重做”请求会显示在这里。' }),
    ));
    return frag;
  }
  for (const message of messages) {
    if (!message) continue;
    const head = h('div', { class: 'message-head' },
      h('span', { class: 'tag', text: messageRoleLabel(message.role) }),
      message.kind ? h('span', { class: 'tag', text: messageKindLabel(message.kind) }) : null,
      message.force_redo ? badgeNode('明确重做', 'amber') : null,
      message.grant_retry ? badgeNode('允许重试', 'blue') : null,
      message.reused_conclusion_id ? badgeNode('沿用上次结论', 'violet') : null,
      message.processed_round !== null && message.processed_round !== undefined
        ? badgeNode(`已处理 · 第 ${message.processed_round} 轮`, 'green')
        : null,
      h('span', { class: 'conclusion-time' }, timeNode(message.created_at)),
    );
    frag.appendChild(h('div', { class: 'message' }, head,
      h('div', { class: 'message-content', text: message.content || '（空消息）' }),
    ));
  }
  return frag;
}

function updateFollowupControls() {
  const form = byId('followup-form');
  const input = byId('followup-input');
  const forceRedo = byId('followup-force-redo');
  const grantRetry = byId('followup-grant-retry');
  const submit = byId('followup-submit');
  const lock = byId('followup-lock');
  const hint = byId('followup-hint');
  if (!form || !input || !forceRedo || !grantRetry || !submit || !lock) return;
  const state = app.problem;
  const status = state && state.problem ? state.problem.status : null;
  const locked = !state || !status || FOLLOWUP_LOCKED.has(status);
  input.disabled = locked;
  forceRedo.disabled = locked;
  grantRetry.disabled = locked || forceRedo.checked;
  setBaseDisabled(submit, locked);
  const submitLabel = submit.querySelector('span');
  if (submitLabel) submitLabel.textContent = forceRedo.checked ? '发送并明确重做' : '发送追问';

  if (locked) {
    lock.hidden = false;
    clearNode(lock);
    lock.appendChild(svgIcon('info'));
    lock.appendChild(h('span', { text: followupLockedMessage(status) }));
    if (status === 'stopped') {
      lock.appendChild(buttonNode({
        label: '重新启动',
        icon: 'rotate-cw',
        cls: 'btn btn-sm btn-primary',
        key: 'control:restart',
        onClick: () => { void runControl('restart'); },
      }));
    }
  } else {
    lock.hidden = true;
    clearNode(lock);
  }
  if (hint) {
    hint.hidden = locked;
    if (forceRedo.checked) hint.textContent = '明确重做将保留旧结论、创建新运行，并允许重试此前任务。';
    else if (grantRetry.checked) hint.textContent = '已允许重试此前失败、中断或等待的任务。';
    else hint.textContent = 'Ctrl + Enter 发送';
  }
  const waitingCode = state && state.problem && state.problem.waiting_reason ? state.problem.waiting_reason.code : null;
  const needsAttention = !locked && (waitingCode === 'awaiting_user' || waitingCode === 'need_clarification' || waitingCode === 'missing_material');
  form.classList.toggle('needs-attention', needsAttention);
  syncBusyState();
}

/* ------------------------------ 候选 Flag ------------------------------ */

function candidateSignature(state) {
  return JSON.stringify([
    state.candidates,
    state.tasks.map((t) => [t.id, t.title]),
    state.materials.map((m) => [m.id, m.filename, m.version_no, m.sha256]),
  ]);
}

function renderCandidates() {
  const container = byId('candidates-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'candidates', candidateSignature(state), () => buildCandidatesFragment(state));
}

function candidateMaterialChips(candidate, state) {
  const ids = asArray(candidate.material_versions);
  const nos = asArray(candidate.material_version_nos);
  const chips = [];
  const count = Math.max(ids.length, nos.length);
  if (!count) return chips;
  for (let i = 0; i < count; i += 1) {
    const id = ids[i] || null;
    const versionNo = nos[i] !== undefined && nos[i] !== null ? nos[i] : null;
    const label = materialRefLabel(state, id, versionNo);
    chips.push(h('span', { class: 'chip', attrs: { title: id ? `材料 ID：${id}` : label } }, label));
  }
  return chips;
}

function collectCandidateSources(candidate) {
  const sources = asArray(candidate.sources)
    .filter((s) => s && typeof s === 'object')
    .map((s) => ({ ...s }));
  const hasTop = candidate.log_path || candidate.log_line || candidate.excerpt;
  const coveredTop = sources.some((s) =>
    (s.log_path || '') === (candidate.log_path || '')
    && (s.line ?? null) === (candidate.log_line ?? null)
    && (s.excerpt || '') === (candidate.excerpt || ''));
  if (hasTop && !coveredTop) {
    sources.push({
      task_id: asArray(candidate.task_ids)[0] || null,
      report_id: asArray(candidate.report_ids)[0] || null,
      log_path: candidate.log_path || null,
      line: candidate.log_line ?? null,
      excerpt: candidate.excerpt || null,
      source_kind: 'log',
    });
  }
  if (!sources.length) {
    sources.push({
      task_id: asArray(candidate.task_ids)[0] || null,
      report_id: asArray(candidate.report_ids)[0] || null,
      source_kind: 'event',
    });
  }
  return sources;
}

function taskTitleFor(state, taskId) {
  if (!taskId) return '';
  const task = asArray(state && state.tasks).find((t) => t && t.id === taskId);
  return task && task.title ? task.title : '';
}

function sourceKindLabel(kind) {
  return SOURCE_KIND_META[kind] || kind || '来源';
}

function candidateSourceNode(source, state) {
  const head = h('div', { class: 'source-head' });
  head.appendChild(h('span', { class: 'source-kind', text: sourceKindLabel(source.source_kind) }));
  if (source.task_id) {
    const title = taskTitleFor(state, source.task_id);
    head.appendChild(h('span', { text: '任务' }));
    head.appendChild(h('span', {
      class: 'wrap-anywhere',
      text: title || shortId(source.task_id, 12),
      attrs: { title: source.task_id },
    }));
    if (title) head.appendChild(copyButton(source.task_id, '任务 ID'));
  }
  if (source.attempt_id) {
    head.appendChild(h('span', { text: '尝试' }));
    head.appendChild(h('span', { class: 'mono', text: shortId(source.attempt_id, 12), attrs: { title: source.attempt_id } }));
    head.appendChild(copyButton(source.attempt_id, '尝试 ID'));
  }
  if (source.report_id) {
    head.appendChild(h('span', { text: '报告' }));
    head.appendChild(h('span', { class: 'mono', text: shortId(source.report_id, 12), attrs: { title: source.report_id } }));
    head.appendChild(copyButton(source.report_id, '报告 ID'));
  }
  const node = h('div', { class: 'candidate-source' }, head);
  if (source.log_path) {
    const locText = `${source.log_path}${source.line !== null && source.line !== undefined ? `:${source.line}` : ''}`;
    node.appendChild(h('div', { class: 'source-loc' },
      svgIcon('terminal'),
      h('span', { class: 'wrap-anywhere', text: locText }),
      copyButton(locText, '日志位置'),
    ));
  } else if (source.line !== null && source.line !== undefined) {
    node.appendChild(h('div', { class: 'source-loc' }, svgIcon('terminal'), h('span', { text: `日志行 ${source.line}` })));
  }
  if (source.excerpt) {
    node.appendChild(h('pre', { class: 'source-excerpt', text: String(source.excerpt) }));
  }
  return node;
}

function buildCandidateNode(candidate, state) {
  const status = candidate.status || 'pending';
  const statusMeta = metaFor(CANDIDATE_STATUS_META, status);
  const stale = candidate.stale_material === true;
  const node = h('article', {
    class: `candidate candidate-${status}${stale ? ' candidate-stale' : ''}`,
    dataset: { candidateId: candidate.id },
    attrs: { 'aria-label': `候选 ${candidate.value || ''}（${statusMeta.label}）` },
  });
  const top = h('div', { class: 'candidate-top' });
  const valueWrap = h('div', { class: 'candidate-value-wrap' },
    h('code', { class: 'candidate-value', text: candidate.value || '（空候选值）' }),
    copyButton(candidate.value || '', '候选值'),
  );
  const badges = h('div', { class: 'candidate-badges' },
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true, pulse: status === 'pending' }),
    stale ? badgeNode('旧材料候选', 'red', { icon: 'alert-triangle' }) : null,
  );
  top.appendChild(valueWrap);
  top.appendChild(badges);
  node.appendChild(top);

  if (stale) {
    node.appendChild(h('div', { class: 'candidate-stale-note', attrs: { role: 'note' } },
      svgIcon('alert-triangle'),
      h('div', null,
        h('strong', { text: '旧材料候选：' }),
        h('span', { text: '该候选来源于旧材料版本，不能视为当前材料的结论。请结合最新材料重新验证后再决定是否确认。' }),
      ),
    ));
  }

  const metaParts = [];
  const matChips = candidateMaterialChips(candidate, state);
  if (matChips.length) {
    metaParts.push(h('span', { class: 'meta-label', text: '材料版本' }));
    metaParts.push(...matChips);
  } else {
    metaParts.push(h('span', { class: 'meta-label', text: '材料版本' }));
    metaParts.push(h('span', { text: '未知' }));
  }
  metaParts.push(h('span', { class: 'sep', text: '·' }));
  metaParts.push(h('span', null, h('span', { text: '首次发现 ' }), timeNode(candidate.first_seen_at, { relative: true })));
  metaParts.push(h('span', { class: 'sep', text: '·' }));
  metaParts.push(h('span', null, h('span', { text: '更新 ' }), timeNode(candidate.updated_at, { relative: true })));
  if (candidate.decided_at) {
    metaParts.push(h('span', { class: 'sep', text: '·' }));
    metaParts.push(h('span', null, h('span', { text: '人工决定 ' }), timeNode(candidate.decided_at)));
  }
  metaParts.push(h('span', { class: 'sep', text: '·' }));
  metaParts.push(h('span', null, h('span', { text: 'ID ' }), h('span', { class: 'mono', text: shortId(candidate.id, 12) }), copyButton(candidate.id, '候选 ID')));
  node.appendChild(h('div', { class: 'candidate-meta' }, metaParts));

  const sources = collectCandidateSources(candidate);
  const sourceWrap = h('div', { class: 'candidate-sources' },
    h('div', { class: 'candidate-sources-label', text: `全部来源（${sources.length}）` }),
  );
  for (const source of sources) sourceWrap.appendChild(candidateSourceNode(source, state));
  node.appendChild(sourceWrap);

  const coveredTaskIds = new Set(sources.map((s) => s.task_id).filter(Boolean));
  const coveredReportIds = new Set(sources.map((s) => s.report_id).filter(Boolean));
  const extraTaskIds = asArray(candidate.task_ids).filter((id) => id && !coveredTaskIds.has(id));
  const extraReportIds = asArray(candidate.report_ids).filter((id) => id && !coveredReportIds.has(id));
  if (extraTaskIds.length || extraReportIds.length) {
    const extra = h('div', { class: 'candidate-meta' });
    if (extraTaskIds.length) {
      extra.appendChild(h('span', { class: 'meta-label', text: '关联任务' }));
      for (const id of extraTaskIds) {
        const title = taskTitleFor(state, id);
        extra.appendChild(h('span', { class: 'chip', attrs: { title: id } }, title || shortId(id, 12)));
      }
    }
    if (extraReportIds.length) {
      if (extraTaskIds.length) extra.appendChild(h('span', { class: 'sep', text: '·' }));
      extra.appendChild(h('span', { class: 'meta-label', text: '关联报告' }));
      for (const id of extraReportIds) {
        extra.appendChild(h('span', { class: 'chip', attrs: { title: id } }, shortId(id, 12)));
      }
    }
    node.appendChild(extra);
  }

  if (candidate.decision_note) {
    node.appendChild(h('div', { class: 'candidate-decision-note', text: `人工备注：${candidate.decision_note}` }));
  }

  const actions = h('div', { class: 'candidate-actions' });
  const actionKey = `candidate:${candidate.id}`;
  if (status === 'pending') {
    actions.appendChild(buttonNode({
      label: '确认',
      icon: 'check',
      cls: 'btn btn-sm btn-success',
      key: actionKey,
      title: '确认该候选为有效结果；不会自动提交 Flag，也不会结束本题',
      onClick: () => { void decideCandidate(candidate.id, 'confirm'); },
    }));
    actions.appendChild(buttonNode({
      label: '排除',
      icon: 'ban',
      cls: 'btn btn-sm btn-ghost',
      key: actionKey,
      title: '排除只影响该候选；同一候选的重复事件不会再次提醒',
      onClick: () => { void decideCandidate(candidate.id, 'exclude'); },
    }));
    actions.appendChild(h('span', { class: 'hint', text: '请人工核验来源与原文后再决定' }));
  } else if (status === 'confirmed') {
    actions.appendChild(buttonNode({
      label: '改为排除',
      icon: 'ban',
      cls: 'btn btn-sm btn-ghost',
      key: actionKey,
      title: '将人工决定改为排除；只影响该候选',
      onClick: () => { void decideCandidate(candidate.id, 'exclude'); },
    }));
    actions.appendChild(h('span', { class: 'hint', text: '已确认：结束本题时会将已确认候选一并保留为依据' }));
  } else {
    actions.appendChild(buttonNode({
      label: '改为确认',
      icon: 'check',
      cls: 'btn btn-sm btn-ghost',
      key: actionKey,
      title: '将人工决定改为确认；只影响该候选',
      onClick: () => { void decideCandidate(candidate.id, 'confirm'); },
    }));
    actions.appendChild(h('span', { class: 'hint', text: '已排除：旧事件与新来源不会再次提醒；不影响其他候选' }));
  }
  node.appendChild(actions);
  return node;
}

function buildCandidatesFragment(state) {
  const frag = document.createDocumentFragment();
  const candidates = state.candidates || [];
  const pending = candidates.filter((c) => c.status === 'pending');
  const confirmed = candidates.filter((c) => c.status === 'confirmed');
  const excluded = candidates.filter((c) => c.status === 'excluded');
  const card = h('section', { class: 'card candidates-card', attrs: { 'aria-labelledby': 'candidates-heading' } });
  card.appendChild(h('div', { class: 'card-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('flag')),
      h('h2', { class: 'card-title', id: 'candidates-heading', text: '候选 Flag' }),
      h('span', {
        class: `count-pill${pending.length ? ' tone-amber' : ''}`,
        attrs: { title: '待确认候选数量', 'aria-label': `待确认候选 ${pending.length} 个` },
      }, String(pending.length)),
      badgeNode(`已确认 ${confirmed.length}`, confirmed.length ? 'green' : 'gray'),
      badgeNode(`已排除 ${excluded.length}`, 'gray'),
    ),
    h('span', { class: 'card-hint', text: '确认/排除仅影响该候选；不会自动提交，也不会结束本题' }),
  ));
  if (!candidates.length) {
    card.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('flag'),
      h('span', { text: '还没有候选 Flag。Observer 会独立读取事件，发现疑似 Flag 时在此提醒；所有候选都必须由你人工确认或排除。' }),
    ));
    card.appendChild(h('p', { class: 'card-foot-note', text: '新候选提醒仅在页面内按 candidate_id 提示一次；刷新页面后直接列出全部待确认候选，不重复弹旧提醒。' }));
    frag.appendChild(card);
    return frag;
  }
  const groups = h('div', { class: 'candidate-groups' });
  const groupDefs = [
    { key: 'pending', label: '待确认', items: pending, tone: 'amber' },
    { key: 'confirmed', label: '已确认', items: confirmed, tone: 'green' },
    { key: 'excluded', label: '已排除', items: excluded, tone: 'gray' },
  ];
  let rendered = 0;
  for (const group of groupDefs) {
    if (!group.items.length) continue;
    rendered += group.items.length;
    const groupNode = h('div', { class: 'candidate-group', dataset: { candidateGroup: group.key } });
    groupNode.appendChild(h('div', { class: 'candidate-group-head' },
      h('span', { text: group.label }),
      h('span', { class: `count-pill tone-${group.tone}`, text: String(group.items.length) }),
    ));
    for (const candidate of group.items) groupNode.appendChild(buildCandidateNode(candidate, state));
    groups.appendChild(groupNode);
  }
  if (!rendered) {
    groups.appendChild(h('div', { class: 'empty-mini' }, svgIcon('flag'), h('span', { text: '没有可显示的候选。' })));
  }
  card.appendChild(groups);
  card.appendChild(h('p', { class: 'card-foot-note', text: '排除只影响该候选，不会影响其他候选或本题状态；候选不会自动提交。旧材料候选会被标记为「旧材料候选」，不能当作新材料的结论。' }));
  frag.appendChild(card);
  return frag;
}

/* ------------------------------ 任务与报告 ------------------------------ */

function taskRetryAvailability(task, state) {
  const status = state.problem.status;
  if (!task) return { allowed: false, reason: '任务不存在' };
  if (task.status === 'running') return { allowed: false, reason: '任务正在运行，不能重试；请等待完成或先停止。' };
  if (task.status === 'queued') return { allowed: false, reason: '任务正在排队，不能重试；请等待或先停止。' };
  const currentAttempt = asArray(task.attempts).find((a) => a && a.id === task.current_attempt_id);
  if (currentAttempt && (currentAttempt.status === 'queued' || currentAttempt.status === 'running')) {
    return { allowed: false, reason: '任务仍有排队或运行中的尝试，不能重复重试。' };
  }
  if (status === 'stopping') return { allowed: false, reason: '正在停止，请稍候。' };
  if (status === 'stopped') return { allowed: false, reason: '题目已停止，请先重新启动后再重试任务。' };
  if (status === 'completed' || status === 'ended') return { allowed: false, reason: '本题已结束，不能重试任务。' };
  if (budgetLimitReached(state)) return { allowed: false, reason: '已达到预算或时间上限，请先调整额度后再重试任务。' };
  return { allowed: true, reason: '明确重试此任务：保留旧记录与报告，创建新的尝试。' };
}

function snapshotRestoreAvailability(task, state) {
  const status = state.problem.status;
  if (status === 'stopping') return { allowed: false, reason: '正在停止，请稍候。' };
  if (status === 'completed' || status === 'ended') return { allowed: false, reason: '本题已结束，不能从快照恢复。' };
  if (budgetLimitReached(state)) return { allowed: false, reason: '已达到预算或时间上限，请先调整额度后再恢复快照。' };
  if (task && (task.status === 'running' || task.status === 'queued')) {
    return { allowed: false, reason: '任务正在运行或排队，请等待结束后再恢复快照。' };
  }
  if (status === 'stopped') {
    return { allowed: true, reason: '从快照恢复：将沿用原任务编号创建新尝试，并自动重新启动本题。' };
  }
  return { allowed: true, reason: '从快照恢复：沿用原任务编号并生成新的尝试；旧报告只供追溯，不覆盖新结果。' };
}

function reportsForTask(task, state) {
  const map = new Map();
  if (task.latest_report && task.latest_report.id) map.set(task.latest_report.id, task.latest_report);
  for (const report of asArray(state.reports)) {
    if (report && report.task_id === task.id && report.id) {
      if (!map.has(report.id)) map.set(report.id, report);
    }
  }
  const all = Array.from(map.values()).sort(compareReportsDesc);
  const latest = task.latest_report && task.latest_report.id
    ? (map.get(task.latest_report.id) || task.latest_report)
    : (all[0] || null);
  const history = all.filter((r) => !latest || r.id !== latest.id);
  return { latest, history };
}

function snapshotsForTask(task, state) {
  const all = asArray(state.snapshots)
    .filter((s) => s && s.task_id === task.id)
    .slice()
    .sort(compareSnapshotsDesc);
  const recoverable = all.filter((s) => s.recoverable === true);
  const unrecoverable = all.filter((s) => s.recoverable !== true);
  return { all, recoverable, unrecoverable };
}

function tasksSignature(state) {
  return JSON.stringify([
    state.tasks,
    state.reports,
    state.snapshots,
    state.missing_materials,
    state.problem.status,
    budgetLimitReached(state),
    state.materials.map((m) => [m.id, m.filename, m.version_no]),
  ]);
}

function renderTasks() {
  const container = byId('tasks-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'tasks', tasksSignature(state), () => buildTasksFragment(state));
}

function buildTasksFragment(state) {
  const frag = document.createDocumentFragment();
  const tasks = state.tasks || [];
  const counts = taskCounts(tasks);
  const card = h('section', { class: 'card tasks-card', attrs: { 'aria-labelledby': 'tasks-heading' } });
  const summaryBits = [];
  if (counts.running) summaryBits.push(`运行 ${counts.running}`);
  if (counts.queued) summaryBits.push(`排队 ${counts.queued}`);
  if (counts.waiting) summaryBits.push(`等待材料 ${counts.waiting}`);
  if (counts.completed) summaryBits.push(`完成 ${counts.completed}`);
  if (counts.failed) summaryBits.push(`失败 ${counts.failed}`);
  if (counts.interrupted) summaryBits.push(`中断 ${counts.interrupted}`);
  card.appendChild(h('div', { class: 'card-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('cpu')),
      h('h2', { class: 'card-title', id: 'tasks-heading', text: '任务与报告' }),
      h('span', { class: 'count-pill', text: String(tasks.length) }),
      summaryBits.length ? h('span', { class: 'card-hint', text: summaryBits.join(' · ') }) : null,
    ),
    h('span', { class: 'card-hint', text: '每个任务在独立副本执行；报告按编号去重，旧报告仅作追溯' }),
  ));
  if (!tasks.length) {
    card.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('cpu'),
      h('span', { text: '还没有任务。协作代理会在收到目标与材料后规划任务；任务状态、尝试记录与报告会显示在这里。' }),
    ));
    frag.appendChild(card);
    return frag;
  }
  const list = h('div', { class: 'task-list' });
  for (const task of tasks) {
    if (!task || !task.id) continue;
    list.appendChild(buildTaskCard(task, state));
  }
  card.appendChild(list);
  frag.appendChild(card);
  return frag;
}

function missingGroupForTask(task, state, blocker) {
  const groups = missingGroupsFor(state);
  if (blocker) {
    const match = groups.find((g) =>
      g.name === (blocker.name || '') && (!blocker.sha256 || !g.expected_sha256 || g.expected_sha256 === blocker.sha256));
    if (match) return match;
    return {
      name: blocker.name || '未知附件',
      expected_sha256: blocker.sha256 || blocker.expected_version || null,
      message: blocker.message || '',
      task_ids: [task.id],
      task_titles: [task.title || task.id],
      report_ids: [],
      current_versions: asArray(state.materials)
        .filter((m) => m && m.filename === blocker.name)
        .map((m) => ({ material_id: m.id, version_no: m.version_no, sha256: m.sha256 })),
    };
  }
  return {
    name: '缺失材料',
    expected_sha256: null,
    message: '',
    task_ids: [task.id],
    task_titles: [task.title || task.id],
    report_ids: [],
    current_versions: [],
  };
}

function taskMissingItems(task, state) {
  const items = [];
  const seen = new Set();
  const report = latestReportForTask(task, state);
  for (const blocker of missingBlockersOfReport(report)) {
    const name = blocker.name || '未知附件';
    const sha = blocker.sha256 || blocker.expected_version || null;
    const key = `${name}|${sha || ''}`;
    if (seen.has(key)) continue;
    seen.add(key);
    items.push({ name, sha256: sha, message: blocker.message || `缺少附件 ${name}`, group: missingGroupForTask(task, state, blocker) });
  }
  for (const group of missingGroupsFor(state)) {
    if (!asArray(group.task_ids).includes(task.id)) continue;
    const name = group.name || '未知附件';
    const sha = group.expected_sha256 || null;
    const key = `${name}|${sha || ''}`;
    if (seen.has(key)) continue;
    seen.add(key);
    items.push({ name, sha256: sha, message: group.message || `缺少附件 ${name}`, group });
  }
  return items;
}

function buildTaskMissingInline(task, state, avail) {
  const items = taskMissingItems(task, state);
  if (!items.length) return null;
  const body = h('div', { class: 'missing-inline-body' });
  for (const item of items) {
    body.appendChild(h('div', null,
      h('strong', { text: `缺少材料：${item.name}` }),
      item.sha256
        ? h('span', null,
            h('span', { text: '（期望哈希 ' }),
            h('span', { class: 'mono', text: shortHash(item.sha256, 12), attrs: { title: item.sha256 } }),
            h('span', { text: '）' }),
            copyButton(item.sha256, '期望哈希'),
          )
        : null,
      h('div', { class: 'banner-sub', text: item.message }),
    ));
  }
  const groups = [];
  const seen = new Set();
  for (const item of items) {
    if (item.group && !seen.has(item.group)) {
      seen.add(item.group);
      groups.push(item.group);
    }
  }
  return h('div', { class: 'missing-inline', attrs: { role: 'note' } },
    svgIcon('alert-triangle'),
    body,
    buttonNode({
      label: '补交材料',
      icon: 'upload',
      cls: 'btn btn-sm btn-primary',
      disabled: !avail.canMaterials,
      title: avail.canMaterials ? '上传缺失的材料；只会重新评估受影响的任务' : '本题已结束，不能再补充材料',
      onClick: () => openMaterialModal({ missingGroups: groups, missingItems: items }),
    }),
  );
}

function buildBlockersNode(report, state) {
  const blockers = asArray(report.blockers);
  if (!blockers.length) return null;
  const wrap = h('div', { class: 'blocker-list' });
  for (const blocker of blockers) {
    if (!blocker || typeof blocker !== 'object') continue;
    const missing = isMissingBlocker(blocker);
    wrap.appendChild(h('div', { class: `blocker${missing ? ' blocker-missing' : ''}` },
      svgIcon(missing ? 'alert-triangle' : 'alert-circle'),
      h('div', null,
        h('span', { text: blocker.message || blocker.code || '任务阻塞' }),
        blocker.name ? h('span', { class: 'banner-sub', text: ` · 附件 ${blocker.name}${blocker.expected_version || blocker.sha256 ? `（期望 ${shortHash(blocker.expected_version || blocker.sha256, 12)}）` : ''}` }) : null,
      ),
    ));
  }
  return wrap;
}

function buildReportBox(report, state, opts) {
  const options = opts || {};
  const statusMeta = metaFor(REPORT_STATUS_META, report.status);
  const node = h('div', { class: `report-box${report.late ? ' report-late' : ''}` });
  const head = h('div', { class: 'report-head' },
    h('span', { class: 'report-label', text: options.label || '报告' }),
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true }),
    report.late ? badgeNode('迟到报告', 'violet', { title: '该报告在恢复或重试后迟到到达，仅作追溯，不覆盖当前结果' }) : null,
    report.processed_round !== null && report.processed_round !== undefined
      ? badgeNode(`第 ${report.processed_round} 轮处理`, 'blue')
      : badgeNode('尚未处理', 'gray', { title: '该报告尚未被决策轮次处理' }),
    h('span', { class: 'report-time' }, timeNode(report.created_at)),
  );
  node.appendChild(head);
  node.appendChild(h('div', {
    class: `report-summary${report.summary ? '' : ' is-empty'}`,
    text: report.summary || '（报告没有摘要）',
  }));
  if (report.error) {
    node.appendChild(h('div', { class: 'report-error', attrs: { role: 'note' } },
      svgIcon('alert-circle'),
      h('span', { text: `执行错误：${report.error}` }),
    ));
  }
  const blockersNode = buildBlockersNode(report, state);
  if (blockersNode) node.appendChild(blockersNode);

  const known = asArray(report.known);
  const unknown = asArray(report.unknown);
  if (known.length || unknown.length) {
    const grid = h('div', { class: `report-grid${known.length && unknown.length ? '' : ' single'}` });
    if (known.length) {
      grid.appendChild(h('div', { class: 'report-col tone-green' },
        h('div', { class: 'report-col-label' }, svgIcon('check-circle'), h('span', { text: '已知' })),
        h('ul', { class: 'report-list' }, known.map((item) => h('li', { text: String(item) }))),
      ));
    }
    if (unknown.length) {
      grid.appendChild(h('div', { class: 'report-col tone-amber' },
        h('div', { class: 'report-col-label' }, svgIcon('alert-circle'), h('span', { text: '未知 / 待验证' })),
        h('ul', { class: 'report-list' }, unknown.map((item) => h('li', { text: String(item) }))),
      ));
    }
    node.appendChild(grid);
  }

  const findings = asArray(report.candidates);
  if (findings.length) {
    const wrap = h('div', { class: 'report-candidates' },
      h('div', { class: 'report-col-label' }, svgIcon('flag'), h('span', { text: `报告中的候选值（${findings.length}）` })),
    );
    for (const finding of findings) {
      if (!finding || typeof finding !== 'object') continue;
      wrap.appendChild(h('div', { class: 'report-candidate' },
        h('span', { class: 'rc-value', text: finding.value || '（空）' }),
        finding.location ? h('span', { class: 'rc-loc', text: `位置：${finding.location}` }) : null,
        finding.excerpt ? h('span', { class: 'rc-loc', text: `摘录：${finding.excerpt}` }) : null,
      ));
    }
    node.appendChild(wrap);
  }

  const foot = h('div', { class: 'report-foot' });
  foot.appendChild(h('span', { text: '报告' }));
  foot.appendChild(h('span', { class: 'mono', text: shortId(report.id, 14), attrs: { title: report.id } }));
  foot.appendChild(copyButton(report.id, '报告 ID'));
  if (report.snapshot_id) {
    const snapBtn = h('button', {
      type: 'button',
      class: 'text-link',
      attrs: { title: `查看快照 ${report.snapshot_id}` },
    }, svgIcon('layers'), h('span', { text: `快照 ${shortId(report.snapshot_id, 10)}` }));
    snapBtn.addEventListener('click', () => {
      if (options.task) openSnapshotModal(options.task.id, report.snapshot_id, snapBtn);
    });
    foot.appendChild(snapBtn);
  }
  if (report.task_title && options.showTask) {
    foot.appendChild(h('span', { text: `任务：${report.task_title}` }));
  }
  if (report.log_path) {
    foot.appendChild(h('span', { text: '日志' }));
    foot.appendChild(h('span', { class: 'mono wrap-anywhere', text: report.log_path, attrs: { title: report.log_path } }));
    foot.appendChild(copyButton(report.log_path, '日志路径'));
  }
  node.appendChild(foot);
  return node;
}

function snapshotItemNode(task, snapshot, state, opts) {
  const options = opts || {};
  const avail = snapshotRestoreAvailability(task, state);
  const key = `restore:${task.id}:${snapshot.id}`;
  const statusMeta = metaFor({ ready: { label: '就绪', tone: 'green' }, ...MODULE_STATUS_META }, snapshot.status || 'ready');
  const node = h('div', { class: 'snapshot-item' });
  node.appendChild(h('span', { class: 'snap-meta' },
    h('strong', { text: `尝试 #${snapshot.attempt_no}` }),
    h('span', { text: ` · ${fmtDateTime(snapshot.created_at)} · ${snapshot.file_count} 个文件 / ${fmtBytes(snapshot.total_bytes)} · ` }),
    badgeNode(statusMeta.label, statusMeta.tone),
    options.latest ? badgeNode('最新', 'teal') : null,
  ));
  const btns = h('div', { class: 'snap-btns' });
  btns.appendChild(buttonNode({
    label: '恢复',
    icon: 'history',
    cls: 'btn btn-sm btn-ghost',
    key,
    disabled: !avail.allowed,
    title: avail.allowed ? avail.reason : avail.reason,
    onClick: () => { void restoreSnapshotTask(task.id, snapshot.id); },
  }));
  btns.appendChild(buttonNode({
    label: '详情',
    icon: 'eye',
    cls: 'btn btn-sm btn-ghost',
    title: '查看快照清单与文件',
    onClick: () => openSnapshotModal(task.id, snapshot.id),
  }));
  node.appendChild(btns);
  return node;
}

function buildTaskSnapshotBar(task, state, snapshots, avail) {
  if (!snapshots.all.length) return null;
  const recoverable = snapshots.recoverable;
  const unrecoverable = snapshots.unrecoverable;
  if (!recoverable.length) {
    return h('div', { class: 'empty-mini' },
      svgIcon('layers'),
      h('span', { text: `该任务有 ${unrecoverable.length} 个快照，但均不可恢复（可能未写完或已失效），不会被用于恢复。` }),
    );
  }
  const latest = recoverable[0];
  const restoreAvail = snapshotRestoreAvailability(task, state);
  const bar = h('div', { class: 'snapshot-bar' },
    svgIcon('layers'),
    h('div', { class: 'snap-summary' },
      h('strong', { text: '可恢复快照' }),
      h('span', { text: ` · 最新来自尝试 #${latest.attempt_no} · ${latest.file_count} 个文件 / ${fmtBytes(latest.total_bytes)} · ${fmtDateTime(latest.created_at)}` }),
    ),
    h('div', { class: 'snap-actions' },
      buttonNode({
        label: '从最新快照恢复',
        icon: 'history',
        cls: 'btn btn-sm btn-primary',
        key: `restore:${task.id}:${latest.id}`,
        disabled: !restoreAvail.allowed,
        title: restoreAvail.reason,
        onClick: () => { void restoreSnapshotTask(task.id, latest.id); },
      }),
      buttonNode({
        label: '快照详情',
        icon: 'eye',
        cls: 'btn btn-sm btn-ghost',
        title: '查看最新快照的文件清单',
        onClick: () => openSnapshotModal(task.id, latest.id),
      }),
    ),
  );
  if (recoverable.length > 1) {
    const pickerKey = `task-snapshots:${task.id}`;
    const picker = h('details', {
      class: 'snapshot-picker',
      dataset: { uiKey: pickerKey, focusKey: pickerKey },
      open: app.ui.open.has(pickerKey),
    });
    picker.appendChild(h('summary', null,
      svgIcon('chevron-right', 'icon chev'),
      h('span', { text: `选择该任务的其他快照（共 ${recoverable.length} 个）` }),
    ));
    const list = h('div', { class: 'snapshot-list' });
    recoverable.forEach((snapshot, index) => {
      list.appendChild(snapshotItemNode(task, snapshot, state, { latest: index === 0 }));
    });
    picker.appendChild(list);
    bar.appendChild(picker);
  }
  if (unrecoverable.length) {
    bar.appendChild(h('p', { class: 'card-foot-note', text: `另有 ${unrecoverable.length} 个不可恢复快照（可能未写完或已失效），不会用于恢复。` }));
  }
  return bar;
}

function buildAttemptNode(attempt, task, state, snapshots) {
  const statusMeta = metaFor(ATTEMPT_STATUS_META, attempt.status);
  const node = h('div', { class: `attempt${attempt.is_current ? ' is-current' : ''}` });
  const head = h('div', { class: 'attempt-head' },
    h('span', { class: 'attempt-no', text: `第 ${attempt.attempt_no} 次尝试` }),
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true }),
    attempt.is_current ? badgeNode('当前尝试', 'teal') : null,
    h('span', { class: 'mono', text: shortId(attempt.id, 14), attrs: { title: attempt.id } }),
    copyButton(attempt.id, '尝试 ID'),
  );
  if (attempt.restored_from_snapshot_id) {
    head.appendChild(badgeNode('从快照恢复', 'violet', { title: attempt.restored_from_snapshot_id }));
    const btn = h('button', { type: 'button', class: 'text-link' }, svgIcon('layers'), h('span', { text: '来源快照' }));
    btn.addEventListener('click', () => openSnapshotModal(task.id, attempt.restored_from_snapshot_id, btn));
    head.appendChild(btn);
  }
  if (attempt.snapshot_id) {
    const btn = h('button', { type: 'button', class: 'text-link' }, svgIcon('layers'), h('span', { text: `快照 ${shortId(attempt.snapshot_id, 10)}` }));
    btn.addEventListener('click', () => openSnapshotModal(task.id, attempt.snapshot_id, btn));
    head.appendChild(btn);
  }
  node.appendChild(head);
  const meta = h('div', { class: 'attempt-meta' });
  if (attempt.report_id) {
    meta.appendChild(h('span', null, h('span', { text: '报告 ' }), h('span', { class: 'mono', text: shortId(attempt.report_id, 12), attrs: { title: attempt.report_id } })));
  }
  if (attempt.started_at) meta.appendChild(h('span', null, h('span', { text: '开始 ' }), timeNode(attempt.started_at)));
  if (attempt.finished_at) meta.appendChild(h('span', null, h('span', { text: '结束 ' }), timeNode(attempt.finished_at)));
  if (!attempt.started_at && !attempt.finished_at) meta.appendChild(h('span', null, h('span', { text: '创建 ' }), timeNode(attempt.created_at)));
  const mats = asArray(attempt.material_versions);
  if (mats.length) {
    meta.appendChild(h('span', { text: '材料版本' }));
    for (const id of mats) {
      const material = materialById(state, id);
      const label = material ? `${material.filename} v${material.version_no}` : shortId(id, 12);
      meta.appendChild(h('span', { class: 'chip', attrs: { title: id } }, label));
    }
  }
  if (meta.children.length) node.appendChild(meta);
  if (attempt.log_path || attempt.workspace_path) {
    const paths = h('div', { class: 'attempt-meta' });
    if (attempt.log_path) {
      paths.appendChild(h('span', { text: '日志' }));
      paths.appendChild(h('span', { class: 'mono wrap-anywhere', text: attempt.log_path }));
      paths.appendChild(copyButton(attempt.log_path, '日志路径'));
    }
    if (attempt.workspace_path) {
      paths.appendChild(h('span', { text: '工作区' }));
      paths.appendChild(h('span', { class: 'mono wrap-anywhere', text: attempt.workspace_path }));
      paths.appendChild(copyButton(attempt.workspace_path, '工作区路径'));
    }
    node.appendChild(paths);
  }
  if (attempt.status === 'superseded') {
    node.appendChild(h('div', { class: 'attempt-note', text: '该尝试已被新的恢复或重试取代，仅用于追溯。' }));
  }
  if (attempt.error) {
    node.appendChild(h('div', { class: 'attempt-error', text: `错误：${attempt.error}` }));
  }
  return node;
}

function buildTaskDetails(task, state, reports, snapshots) {
  const key = `task-details:${task.id}`;
  const attempts = asArray(task.attempts).slice().sort((a, b) => {
    const na = Number(a && a.attempt_no) || 0;
    const nb = Number(b && b.attempt_no) || 0;
    if (na !== nb) return na - nb;
    return String((a && a.created_at) || '').localeCompare(String((b && b.created_at) || ''));
  });
  const details = h('details', {
    class: 'task-details ui-details',
    dataset: { uiKey: key, focusKey: key },
    open: app.ui.open.has(key),
  });
  details.appendChild(h('summary', null,
    svgIcon('chevron-right', 'icon chev'),
    h('span', { text: `任务详情 · 尝试 ${attempts.length} · 更早报告 ${reports.history.length}` }),
  ));
  const body = h('div', { class: 'task-details-body' });

  body.appendChild(h('div', { class: 'detail-subhead' }, svgIcon('terminal'), h('span', { text: '输入参数' })));
  if (task.input === null || task.input === undefined || (typeof task.input === 'object' && !Array.isArray(task.input) && !Object.keys(task.input).length)) {
    body.appendChild(h('div', { class: 'empty-mini' }, svgIcon('info'), h('span', { text: '该任务没有输入参数。' })));
  } else {
    body.appendChild(h('pre', { class: 'code-block', text: prettyJson(task.input, MAX_JSON_CHARS) }));
  }

  const attemptHead = h('div', { class: 'detail-subhead' },
    svgIcon('history'),
    h('span', { text: '尝试记录' }),
    h('span', { class: 'count-pill', text: String(attempts.length) }),
  );
  body.appendChild(attemptHead);
  if (!attempts.length) {
    body.appendChild(h('div', { class: 'empty-mini' }, svgIcon('info'), h('span', { text: '还没有尝试记录。' })));
  } else {
    const list = h('div', { class: 'attempt-list' });
    for (const attempt of attempts) list.appendChild(buildAttemptNode(attempt, task, state, snapshots));
    body.appendChild(list);
  }

  const historyHead = h('div', { class: 'detail-subhead' },
    svgIcon('file'),
    h('span', { text: '历史报告' }),
    h('span', { class: 'count-pill', text: String(reports.history.length) }),
  );
  body.appendChild(historyHead);
  if (!reports.history.length) {
    body.appendChild(h('div', { class: 'empty-mini' }, svgIcon('file'), h('span', { text: '没有更早的报告；当前最新报告已显示在上方。' })));
  } else {
    const list = h('div', { class: 'history-reports' });
    for (const report of reports.history) {
      const node = h('div', { class: 'history-report' },
        buildReportBox(report, state, { label: '历史报告', task }),
      );
      list.appendChild(node);
    }
    body.appendChild(list);
  }
  details.appendChild(body);
  return details;
}

function buildTaskCard(task, state) {
  const statusMeta = metaFor(TASK_STATUS_META, task.status);
  const kindMeta = metaFor(TASK_KIND_META, task.kind);
  const avail = controlAvailability(state);
  const reports = reportsForTask(task, state);
  const snapshots = snapshotsForTask(task, state);
  const retryAvail = taskRetryAvailability(task, state);
  const card = h('article', { class: `task-card task-${task.status || 'unknown'}`, attrs: { 'aria-label': `任务 ${task.title || ''}` } });

  const head = h('div', { class: 'task-head' });
  const titleWrap = h('div', { class: 'task-title-wrap' },
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true, pulse: statusMeta.live }),
    h('h3', { class: 'task-title', text: task.title || '未命名任务' }),
    badgeNode(kindMeta.label, kindMeta.tone),
    h('span', { class: 'mono', text: `ID ${shortId(task.id, 10)}`, attrs: { title: task.id } }),
    copyButton(task.id, '任务 ID'),
  );
  const actions = h('div', { class: 'task-actions' },
    buttonNode({
      label: '重试任务',
      icon: 'rotate-ccw',
      cls: 'btn btn-sm btn-ghost',
      key: `task-retry:${task.id}`,
      disabled: !retryAvail.allowed,
      title: retryAvail.reason,
      onClick: () => { void retryTask(task.id); },
    }),
  );
  head.appendChild(titleWrap);
  head.appendChild(actions);
  card.appendChild(head);

  const metaRow = h('div', { class: 'task-meta-row' },
    h('span', { class: 'meta-item' }, svgIcon('history'), h('span', { text: '尝试次数 ' }), h('strong', { text: String(Number(task.attempt_count) || 0) })),
    task.current_attempt_id ? h('span', { class: 'meta-item' }, h('span', { text: '当前尝试 ' }), h('span', { class: 'mono', text: shortId(task.current_attempt_id, 12), attrs: { title: task.current_attempt_id } })) : null,
    Number(task.suppressed_count) > 0
      ? h('span', {
          class: 'meta-item suppressed',
          attrs: { title: task.last_suppressed_at ? `最近一次合并：${fmtDateTime(task.last_suppressed_at)}` : '重复提议被合并' },
        }, svgIcon('layers'), h('span', { text: `重复提议已合并 ${task.suppressed_count} 次` }))
      : null,
    h('span', { class: 'meta-item' }, h('span', { text: '创建 ' }), timeNode(task.created_at, { relative: true })),
    h('span', { class: 'meta-item' }, h('span', { text: '更新 ' }), timeNode(task.updated_at, { relative: true })),
  );
  card.appendChild(metaRow);

  const requirements = asArray(task.requirements);
  if (requirements.length) {
    const reqRow = h('div', { class: 'requirements' },
      svgIcon('file'),
      h('span', { class: 'req-label', text: '所需材料' }),
    );
    for (const req of requirements) {
      if (!req) continue;
      const chip = h('span', { class: 'req-chip' },
        h('span', { text: req.name || '未知附件' }),
        req.sha256
          ? h('span', { attrs: { title: `固定内容指纹：${req.sha256}` } }, svgIcon('shield', 'icon pin'), h('span', { text: shortHash(req.sha256, 10) }))
          : h('span', { class: 'muted', text: '按文件名' }),
      );
      if (req.sha256) chip.appendChild(copyButton(req.sha256, '期望哈希'));
      reqRow.appendChild(chip);
    }
    card.appendChild(reqRow);
  }

  const missingInline = buildTaskMissingInline(task, state, avail);
  if (missingInline) card.appendChild(missingInline);

  const inputRow = h('div', { class: 'input-summary' },
    h('span', { class: 'label', text: '输入摘要' }),
    h('span', { class: 'value', text: summarizeInput(task.input) }),
  );
  card.appendChild(inputRow);

  if (reports.latest) {
    card.appendChild(buildReportBox(reports.latest, state, { label: '最新报告', task }));
  } else {
    card.appendChild(h('div', { class: 'empty-mini' }, svgIcon('file'), h('span', { text: '该任务还没有报告。' })));
  }

  const snapshotBar = buildTaskSnapshotBar(task, state, snapshots, avail);
  if (snapshotBar) card.appendChild(snapshotBar);

  card.appendChild(buildTaskDetails(task, state, reports, snapshots));
  return card;
}

/* ------------------------------ 材料版本 ------------------------------ */

function materialsSignature(state) {
  const caps = state.capabilities || app.capabilities || {};
  return JSON.stringify([
    state.materials,
    state.problem.status,
    [caps.max_upload_bytes ?? null, caps.max_files_per_upload ?? null],
  ]);
}

function renderMaterials() {
  const container = byId('materials-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'materials', materialsSignature(state), () => buildMaterialsFragment(state));
}

function probeItemNode(key, value) {
  return h('div', { class: 'probe-item' },
    h('div', { class: 'probe-key', text: key }),
    h('div', { class: 'probe-val' }, value),
  );
}

function stringListNodes(items, listClass) {
  const list = h('ul', listClass ? { class: listClass } : null);
  for (const item of items) list.appendChild(h('li', { text: String(item) }));
  return list;
}

function buildProbeNodes(material) {
  const probe = material.probe && typeof material.probe === 'object' ? material.probe : {};
  const grid = h('div', { class: 'probe-grid' });
  let hasSummary = false;
  if (probe.text && typeof probe.text === 'object') {
    hasSummary = true;
    const t = probe.text;
    grid.appendChild(probeItemNode('文本统计', `${fmtNum(t.line_count)} 行 · ${fmtNum(t.char_count)} 字符 · ${fmtNum(t.word_count)} 词`));
    grid.appendChild(probeItemNode('文本编码', `${t.utf8 ? 'UTF-8' : '非 UTF-8 或无法确认'} · 可打印比例 ${Number.isFinite(Number(t.printable_ratio)) ? (Number(t.printable_ratio) * 100).toFixed(1) + '%' : '—'}`));
  }
  if (probe.elf && typeof probe.elf === 'object') {
    hasSummary = true;
    const e = probe.elf;
    grid.appendChild(probeItemNode('ELF 信息', `${displayScalar(e.class)} · ${displayScalar(e.endianness)} · ${displayScalar(e.elf_type)} · ${displayScalar(e.machine)}`));
    grid.appendChild(probeItemNode('ELF 入口 / 符号', `入口 0x${Number(e.entry || 0).toString(16)} · ${e.stripped === true ? '已 stripped' : e.stripped === false ? '未 stripped' : '符号信息未知'}`));
  }
  if (probe.archive && typeof probe.archive === 'object') {
    hasSummary = true;
    const a = probe.archive;
    const enc = a.encrypted === true ? '已加密' : a.encrypted === false ? '未加密' : '加密状态未知';
    grid.appendChild(probeItemNode('归档信息', `${displayScalar(a.format)} · ${fmtNum(a.entry_count)} 项 · ${enc}${a.truncated ? ' · 条目列表已截断' : ''}`));
    const entries = asArray(a.entries);
    if (entries.length) {
      const names = entries.slice(0, 8).map((entry) => {
        if (!entry || typeof entry !== 'object') return String(entry);
        const size = entry.uncompressed_size !== null && entry.uncompressed_size !== undefined ? ` (${fmtBytes(entry.uncompressed_size)})` : '';
        const locked = entry.encrypted === true ? ' [加密]' : '';
        return `${entry.name || '未命名条目'}${size}${locked}`;
      });
      if (entries.length > 8) names.push(`…另有 ${entries.length - 8} 项`);
      grid.appendChild(probeItemNode('归档条目（前 8 项）', stringListNodes(names)));
    }
  }
  if (probe.pdf && typeof probe.pdf === 'object') {
    hasSummary = true;
    const p = probe.pdf;
    const enc = p.encrypted === true ? '已加密' : p.encrypted === false ? '未加密' : '加密状态未知';
    grid.appendChild(probeItemNode('PDF 信息', `${displayScalar(p.header)} · ${enc} · ${p.page_count !== null && p.page_count !== undefined ? `${fmtNum(p.page_count)} 页` : '页数未知'}`));
  }
  if (probe.image && typeof probe.image === 'object') {
    hasSummary = true;
    const img = probe.image;
    const dims = img.width !== null && img.width !== undefined && img.height !== null && img.height !== undefined
      ? `${img.width} × ${img.height}`
      : '尺寸未知';
    grid.appendChild(probeItemNode('图像信息', `${displayScalar(img.format)} · ${dims}`));
  }
  const interaction = probe.interaction && typeof probe.interaction === 'object' ? probe.interaction : null;
  let interactionNode = null;
  if (interaction && (interaction.target || asArray(interaction.provided_info).length)) {
    interactionNode = h('div', { class: 'interaction-box' },
      h('div', { class: 'label', text: '题目交互信息' }),
      interaction.target ? h('div', { class: 'wrap-anywhere', text: `交互目标：${interaction.target}` }) : null,
      asArray(interaction.provided_info).length
        ? stringListNodes(asArray(interaction.provided_info).map((s) => String(s)))
        : null,
    );
  }
  const unknown = asArray(probe.unknown_fields);
  let unknownNode = null;
  if (unknown.length) {
    unknownNode = h('div', { class: 'unknown-fields' },
      h('span', { class: 'label', text: '未知字段' }),
      unknown.map((field) => h('span', { class: 'chip', text: String(field) })),
      h('span', { class: 'banner-sub', text: '无法确定的字段保持未知，不做猜测。' }),
    );
  }
  const notes = asArray(probe.notes);
  let notesNode = null;
  if (notes.length) {
    notesNode = h('div', { class: 'interaction-box' },
      h('div', { class: 'label', text: '探测备注' }),
      stringListNodes(notes.map((s) => String(s))),
    );
  }
  let rawNode = null;
  if (Object.keys(probe).length) {
    const key = `probe:${material.id}`;
    rawNode = h('details', {
      class: 'probe-details ui-details',
      dataset: { uiKey: key, focusKey: key },
      open: app.ui.open.has(key),
    },
      h('summary', null, svgIcon('chevron-right', 'icon chev'), h('span', { text: '原始 probe 数据' })),
      h('pre', { class: 'code-block', text: prettyJson(probe, 6000) }),
    );
  }
  return { grid: hasSummary ? grid : null, interactionNode, unknownNode, notesNode, rawNode };
}

function buildMaterialCard(material, state) {
  const kindMeta = metaFor(MATERIAL_KIND_META, material.kind);
  const probe = material.probe && typeof material.probe === 'object' ? material.probe : {};
  const unknownFields = asArray(probe.unknown_fields);
  const node = h('div', { class: 'material-card' });
  const head = h('div', { class: 'material-head' },
    h('span', { class: 'material-version', text: `v${material.version_no}` }),
    badgeNode(kindMeta.label, kindMeta.tone),
    material.share_allowed
      ? badgeNode('允许外发', 'teal', { icon: 'shield', title: '该材料允许经脱敏后发送给外部服务；私有标记仍会被移除' })
      : badgeNode('仅本地', 'gray', { icon: 'shield', title: '该材料内容不会发送给外部模型或搜索服务' }),
    h('span', { class: 'file-size', text: fmtBytes(material.size) }),
    h('span', { class: 'file-size', text: material.mime || '未知 MIME' }),
    h('span', { class: 'file-time' }, timeNode(material.created_at, { relative: true })),
  );
  node.appendChild(head);
  const meta = h('div', { class: 'material-meta' },
    h('span', { class: 'meta-label', text: 'SHA-256' }),
    h('span', { class: 'sha', attrs: { title: material.sha256 || '' } },
      h('span', { text: shortHash(material.sha256, 16) }),
      copyButton(material.sha256 || '', '完整 SHA-256'),
    ),
    h('span', { class: 'sep', text: '·' }),
    h('span', { class: 'meta-label', text: '材料 ID' }),
    h('span', { class: 'mono', text: shortId(material.id, 12), attrs: { title: material.id } }),
    copyButton(material.id, '材料 ID'),
    material.encoding ? h('span', { class: 'sep', text: '·' }) : null,
    material.encoding ? h('span', { text: `编码 ${material.encoding}` }) : null,
    h('span', { class: 'sep', text: '·' }),
    h('span', { text: '版本 ' }),
    h('span', { class: 'mono', text: `v${material.version_no}` }),
  );
  node.appendChild(meta);
  const probeNodes = buildProbeNodes(material);
  if (probeNodes.grid) node.appendChild(probeNodes.grid);
  if (probeNodes.interactionNode) node.appendChild(probeNodes.interactionNode);
  if (probeNodes.unknownNode) node.appendChild(probeNodes.unknownNode);
  if (probeNodes.notesNode) node.appendChild(probeNodes.notesNode);
  if (!probeNodes.grid && !probeNodes.interactionNode && !probeNodes.unknownNode && !probeNodes.notesNode) {
    node.appendChild(h('div', { class: 'empty-mini' }, svgIcon('info'), h('span', { text: '暂无探测摘要。' })));
  }
  if (unknownFields.length === 0 && !probeNodes.grid && !probeNodes.interactionNode) {
    node.appendChild(h('p', { class: 'card-foot-note', text: '该材料未产生结构化探测信息；文件仍已只读保存。' }));
  }
  if (probeNodes.rawNode) node.appendChild(probeNodes.rawNode);
  return node;
}

function buildMaterialsFragment(state) {
  const frag = document.createDocumentFragment();
  const materials = state.materials || [];
  const avail = controlAvailability(state);
  const card = h('section', { class: 'card materials-card', attrs: { 'aria-labelledby': 'materials-heading' } });
  card.appendChild(h('div', { class: 'card-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('layers')),
      h('h2', { class: 'card-title', id: 'materials-heading', text: '材料版本' }),
      h('span', { class: 'count-pill', text: String(materials.length) }),
    ),
    buttonNode({
      label: '补充材料',
      icon: 'upload',
      cls: 'btn btn-sm btn-ghost',
      key: 'material',
      disabled: !avail.canMaterials,
      title: avail.canMaterials ? '上传新材料；同名旧版本不会被覆盖' : '本题已结束，不能再补充材料',
      onClick: () => openMaterialModal(),
    }),
  ));
  if (!materials.length) {
    card.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('file'),
      h('span', { text: '尚未上传附件。可以补充材料；只提交文字目标也可以创建题目，需要附件的任务会明确提示缺件。' }),
    ));
    card.appendChild(h('p', { class: 'card-foot-note', text: '原始附件只读保存；每次运行使用独立副本，重新上传同名文件会生成新版本而不是覆盖旧版本。' }));
    frag.appendChild(card);
    return frag;
  }
  const groups = new Map();
  for (const material of materials) {
    if (!material) continue;
    const name = material.filename || '未命名材料';
    if (!groups.has(name)) groups.set(name, []);
    groups.get(name).push(material);
  }
  const names = Array.from(groups.keys()).sort((a, b) => a.localeCompare(b, 'zh-CN'));
  const wrap = h('div', { class: 'material-groups' });
  for (const name of names) {
    const versions = groups.get(name).slice().sort((a, b) => (Number(b.version_no) || 0) - (Number(a.version_no) || 0));
    const groupNode = h('div', { class: 'material-group' });
    groupNode.appendChild(h('div', { class: 'material-group-head' },
      h('span', { class: 'file-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('file')),
      h('span', { class: 'material-group-name', text: name }),
      badgeNode(`${versions.length} 个版本`, 'gray'),
      versions.length > 1 ? badgeNode('同名多版本：旧版本保留', 'amber', { title: '旧版本与历史报告仍可追溯；旧材料候选会被标记' }) : null,
    ));
    for (const material of versions) groupNode.appendChild(buildMaterialCard(material, state));
    wrap.appendChild(groupNode);
  }
  card.appendChild(wrap);
  card.appendChild(h('p', {
    class: 'card-foot-note',
    text: '只有标记为「允许外发」的材料内容才可能经脱敏后提供给外部服务；未勾选时附件原文仅在本机处理。原件与快照均保存在本地工作目录。',
  }));
  frag.appendChild(card);
  return frag;
}

/* ------------------------------ 指纹记录 ------------------------------ */

function fingerprintsSignature(state) {
  return JSON.stringify([
    state.fingerprints,
    state.materials.map((m) => [m.id, m.filename, m.version_no, m.sha256]),
    state.tasks.map((t) => [t.id, t.title]),
  ]);
}

function renderFingerprints() {
  const container = byId('fingerprints-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'fingerprints', fingerprintsSignature(state), () => buildFingerprintsFragment(state));
}

function buildFingerprintNode(fp, state) {
  const statusKey = fp.status || 'no_match';
  const statusMeta = metaFor(MODULE_STATUS_META, statusKey);
  const kindMeta = metaFor(FINGERPRINT_KIND_META, fp.kind);
  const failure = statusKey === 'unconfigured' || statusKey === 'timeout' || statusKey === 'error';
  const cls = statusKey === 'unconfigured' ? 'fp-unconfigured' : failure ? 'fp-failure' : statusKey === 'timeout' ? 'fp-timeout' : '';
  const node = h('article', { class: `fp-card${cls ? ' ' + cls : ''}`, attrs: { 'aria-label': `指纹记录（${statusMeta.label}）` } });
  const head = h('div', { class: 'fp-head' },
    badgeNode(kindMeta.label, kindMeta.tone),
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true }),
    h('span', { class: 'fp-backend', text: fp.backend || '未知后端' }),
    h('span', { class: 'fp-time' }, timeNode(fp.created_at)),
  );
  node.appendChild(head);

  const meta = h('div', { class: 'fp-meta' });
  if (fp.material_id) {
    const material = materialById(state, fp.material_id);
    meta.appendChild(h('span', { text: '材料' }));
    meta.appendChild(h('span', { class: 'chip', attrs: { title: fp.material_id } },
      material ? `${material.filename} v${material.version_no} · ${shortHash(material.sha256, 10)}` : shortId(fp.material_id, 12)));
  }
  if (fp.task_id) {
    const title = taskTitleFor(state, fp.task_id);
    meta.appendChild(h('span', { text: '任务' }));
    meta.appendChild(h('span', { class: 'wrap-anywhere', text: title || shortId(fp.task_id, 12), attrs: { title: fp.task_id } }));
  }
  if (fp.attempt_id) {
    meta.appendChild(h('span', { text: '尝试' }));
    meta.appendChild(h('span', { class: 'mono', text: shortId(fp.attempt_id, 12), attrs: { title: fp.attempt_id } }));
  }
  meta.appendChild(h('span', { text: '记录' }));
  meta.appendChild(h('span', { class: 'mono', text: shortId(fp.id, 12), attrs: { title: fp.id } }));
  meta.appendChild(copyButton(fp.id, '指纹记录 ID'));
  node.appendChild(meta);

  if (failure) {
    const labels = {
      unconfigured: '指纹服务未配置，未执行匹配。',
      timeout: '指纹匹配超时。',
      error: '指纹匹配失败。',
    };
    node.appendChild(h('div', { class: 'fp-error', attrs: { role: 'note' } },
      svgIcon(statusKey === 'unconfigured' ? 'info' : 'alert-triangle'),
      h('span', { text: `${labels[statusKey] || '指纹服务异常。'}${fp.error ? ` ${fp.error}` : ''}` }),
    ));
  } else if (statusKey === 'no_match') {
    node.appendChild(h('p', { class: 'fp-note', text: '正常完成，未匹配到本地知识库条目（无匹配不是错误）。' }));
  } else if (statusKey === 'ok' && !asArray(fp.candidates).length) {
    node.appendChild(h('p', { class: 'fp-note', text: '匹配完成，但未返回候选条目。' }));
  }
  if (fp.error && !failure) {
    node.appendChild(h('div', { class: 'fp-error', attrs: { role: 'note' } },
      svgIcon('alert-circle'),
      h('span', { text: fp.error }),
    ));
  }

  const candidates = asArray(fp.candidates);
  if (candidates.length) {
    const wrap = h('div', { class: 'fp-candidates' });
    for (const cand of candidates) {
      if (!cand || typeof cand !== 'object') continue;
      const c = h('div', { class: 'fp-candidate' });
      const cHead = h('div', { class: 'fp-candidate-head' },
        h('span', { class: 'fp-candidate-title', text: cand.title || '未命名知识条目' }),
        h('span', { class: 'fp-score', attrs: { title: '相似度分数' } }, `score ${fmtScore(cand.score)}`),
      );
      c.appendChild(cHead);
      const cMeta = h('div', { class: 'fp-candidate-meta' });
      if (cand.kb_id) {
        cMeta.appendChild(h('span', null, h('span', { text: 'KB ' }), h('span', { class: 'mono', text: cand.kb_id }), copyButton(cand.kb_id, '知识库 ID')));
      }
      if (cand.source) {
        cMeta.appendChild(h('span', null, h('span', { text: '来源 ' }), externalLink(cand.source, cand.source)));
      }
      if (cand.material_version_id) {
        const material = materialById(state, cand.material_version_id);
        cMeta.appendChild(h('span', { class: 'chip', attrs: { title: cand.material_version_id } },
          material ? `${material.filename} v${material.version_no}` : shortId(cand.material_version_id, 12)));
      }
      c.appendChild(cMeta);
      const fields = asArray(cand.matched_fields);
      if (fields.length) {
        c.appendChild(h('div', { class: 'fp-candidate-meta' },
          h('span', { class: 'meta-label', text: '命中字段' }),
          fields.map((field) => h('span', { class: 'chip', text: String(field) })),
        ));
      }
      if (cand.excerpt) c.appendChild(h('pre', { class: 'fp-excerpt', text: String(cand.excerpt) }));
      wrap.appendChild(c);
    }
    node.appendChild(wrap);
  }
  return node;
}

function buildFingerprintsFragment(state) {
  const frag = document.createDocumentFragment();
  const fingerprints = asArray(state.fingerprints)
    .slice()
    .sort((a, b) => {
      const ta = parseDate(a && a.created_at);
      const tb = parseDate(b && b.created_at);
      return (tb ? tb.getTime() : 0) - (ta ? ta.getTime() : 0);
    });
  const card = h('section', { class: 'card fingerprints-card', attrs: { 'aria-labelledby': 'fingerprints-heading' } });
  card.appendChild(h('div', { class: 'card-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('fingerprint')),
      h('h2', { class: 'card-title', id: 'fingerprints-heading', text: '指纹记录' }),
      h('span', { class: 'count-pill', text: String(fingerprints.length) }),
    ),
    h('span', { class: 'card-hint', text: '初始指纹 / 任务指纹；无匹配、未配置、超时与错误分别记录' }),
  ));
  if (!fingerprints.length) {
    card.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('fingerprint'),
      h('span', { text: '尚无指纹记录。上传材料并运行后，初始指纹与任务指纹会记录在此；未配置或调用失败也会明确显示。' }),
    ));
    frag.appendChild(card);
    return frag;
  }
  const list = h('div', { class: 'fp-list' });
  for (const fp of fingerprints) list.appendChild(buildFingerprintNode(fp, state));
  card.appendChild(list);
  frag.appendChild(card);
  return frag;
}

/* ------------------------------ 全局认知 ------------------------------ */

function cognitionSignature(state) {
  return JSON.stringify([
    state.state || {},
    state.conflicts || [],
    state.sources || [],
    state.materials || [],
  ]);
}

function renderCognition() {
  const container = byId('cognition-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'cognition', cognitionSignature(state), () => buildCognitionFragment(state));
}

function materialVersionText(state, versions) {
  const list = asArray(versions);
  if (!list.length) return '未记录材料版本';
  return list
    .map((id) => {
      const mat = asArray(state.materials).find((m) => m && m.id === id);
      return mat ? `${mat.filename} v${mat.version_no}` : shortId(id, 12);
    })
    .join('、');
}

function originKindLabel(kind) {
  switch (kind) {
    case 'fingerprint': return '指纹';
    case 'search': return '搜索';
    case 'dialogue': return '对话';
    case 'report': return '报告';
    default: return String(kind || '来源');
  }
}

function buildConflictsCard(state) {
  const conflicts = asArray(state.conflicts);
  if (!conflicts.length) return null;
  const card = h('section', { class: 'card conflicts-card', attrs: { 'aria-labelledby': 'conflicts-heading' } });
  card.appendChild(h('div', { class: 'card-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('alert-triangle')),
      h('h2', { class: 'card-title', id: 'conflicts-heading', text: '报告结论冲突' }),
      h('span', { class: 'count-pill tone-amber', text: String(conflicts.length) }),
    ),
    h('span', { class: 'card-hint', text: '双方依据与适用材料版本并列保留，标记待人工确认；不按到达先后覆盖' }),
  ));
  const list = h('div', { class: 'conflict-list' });
  for (const conflict of conflicts) {
    const sides = asArray(conflict.sides);
    const item = h('div', { class: 'conflict-item' });
    item.appendChild(h('div', { class: 'conflict-head' },
      h('span', { class: 'conflict-key mono', text: String(conflict.key || '（未知结论项）') }),
      badgeNode(conflict.status === 'pending' ? '待确认' : String(conflict.status || '待确认'), 'amber', { dot: true, pulse: true }),
      h('span', { class: 'card-hint', text: `涉及 ${sides.length} 份报告` }),
    ));
    if (conflict.message) item.appendChild(h('p', { class: 'conflict-message', text: String(conflict.message) }));
    const sidesWrap = h('div', { class: 'conflict-sides' });
    for (const side of sides) {
      const evidence = asArray(side.evidence);
      const sideEl = h('div', { class: 'conflict-side' });
      sideEl.appendChild(h('div', { class: 'conflict-value-row' },
        h('span', { class: 'conflict-value mono wrap-anywhere', text: String(side.value || '（空）') }),
        badgeNode(`报告 ${shortId(side.report_id, 10)}`, 'gray'),
      ));
      sideEl.appendChild(h('div', { class: 'conflict-meta' },
        h('span', { text: `任务：${side.task_title || shortId(side.task_id, 10)}` }),
        h('span', { class: 'sep', text: '·' }),
        h('span', { text: `运行 ${shortId(side.attempt_id, 10)}` }),
        h('span', { class: 'sep', text: '·' }),
        h('span', { class: 'wrap-anywhere', text: `适用材料：${materialVersionText(state, side.material_versions)}` }),
      ));
      if (side.summary) sideEl.appendChild(h('div', { class: 'conflict-summary', text: String(side.summary) }));
      if (evidence.length) {
        sideEl.appendChild(h('ul', { class: 'conflict-evidence' }, evidence.map((line) => h('li', { class: 'wrap-anywhere', text: String(line) }))));
      }
      sidesWrap.appendChild(sideEl);
    }
    item.appendChild(sidesWrap);
    list.appendChild(item);
  }
  card.appendChild(list);
  return card;
}

function buildSourcesCard(state) {
  const all = asArray(state.sources).filter((s) => s && typeof s === 'object');
  if (!all.length) return null;
  const sharedCount = all.filter((s) => s.shared).length;
  const shown = all.slice(0, 24);
  const card = h('section', { class: 'card sources-card', attrs: { 'aria-labelledby': 'sources-heading' } });
  card.appendChild(h('div', { class: 'card-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('link')),
      h('h2', { class: 'card-title', id: 'sources-heading', text: '共同出处与证据来源' }),
      h('span', { class: 'count-pill', text: String(all.length) }),
    ),
    h('span', { class: 'card-hint', text: '同源按规范 URL 合并；重复转述不重复计为独立证据，只按模块种类计数，且不会自动升级为事实' }),
  ));
  if (sharedCount > 0) {
    card.appendChild(h('div', { class: 'sources-shared-note' },
      svgIcon('link'),
      h('span', { text: `发现 ${sharedCount} 个被多个模块共同引用的出处；可对照下方来源与适用材料版本。` }),
    ));
  }
  const list = h('div', { class: 'source-list' });
  for (const src of shown) {
    const origins = asArray(src.origins);
    const row = h('div', { class: `source-item${src.shared ? ' is-shared' : ''}` });
    const titleRow = h('div', { class: 'source-title-row' });
    if (src.url) {
      titleRow.appendChild(externalLink(src.url, src.title || src.url));
    } else {
      titleRow.appendChild(h('span', { class: 'source-title wrap-anywhere', text: String(src.title || src.key || '本地知识库来源') }));
    }
    if (src.shared) titleRow.appendChild(badgeNode('共同出处', 'cyan', { dot: true }));
    for (const kind of asArray(src.kinds)) {
      titleRow.appendChild(badgeNode(originKindLabel(kind), kind === 'fingerprint' ? 'teal' : kind === 'search' ? 'blue' : kind === 'dialogue' ? 'violet' : 'gray'));
    }
    titleRow.appendChild(h('span', { class: 'card-hint', text: `独立来源 ${Number(src.independent_evidence_count) || asArray(src.kinds).length} 类 · 引用 ${origins.length} 处` }));
    row.appendChild(titleRow);
    if (src.url && src.title && src.title !== src.url) {
      row.appendChild(h('div', { class: 'source-url mono wrap-anywhere', text: String(src.url) }));
    }
    const originsWrap = h('div', { class: 'source-origins' });
    for (const origin of origins) {
      const detail = [];
      if (origin.label) detail.push(String(origin.label));
      if (origin.task_id) detail.push(`任务 ${shortId(origin.task_id, 10)}`);
      detail.push(shortId(origin.ref_id, 14));
      if (Number(origin.mentions) > 1) detail.push(`转述 ${origin.mentions} 次（同一来源）`);
      if (asArray(origin.material_versions).length) detail.push(`材料 ${materialVersionText(state, origin.material_versions)}`);
      originsWrap.appendChild(h('div', { class: 'source-origin' },
        badgeNode(originKindLabel(origin.kind), 'gray'),
        h('span', { class: 'wrap-anywhere', text: detail.join(' · ') }),
      ));
    }
    row.appendChild(originsWrap);
    list.appendChild(row);
  }
  card.appendChild(list);
  if (all.length > shown.length) {
    card.appendChild(h('div', { class: 'card-hint', text: `仅显示前 ${shown.length} 个来源，共 ${all.length} 个；完整记录保存在本机状态中。` }));
  }
  return card;
}

function buildCognitionFragment(state) {
  const frag = document.createDocumentFragment();
  const factState = state.state || {};
  const facts = asArray(factState.facts);
  const assumptions = asArray(factState.assumptions);
  const excluded = asArray(factState.excluded);
  const total = facts.length + assumptions.length + excluded.length;
  const conflictsCard = buildConflictsCard(state);
  if (conflictsCard) frag.appendChild(conflictsCard);
  const card = h('section', { class: 'card cognition-card', attrs: { 'aria-labelledby': 'cognition-heading' } });
  card.appendChild(h('div', { class: 'card-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('target')),
      h('h2', { class: 'card-title', id: 'cognition-heading', text: '全局认知' }),
      h('span', { class: 'count-pill', text: String(total) }),
    ),
    h('span', { class: 'card-hint', text: '事实、假设与排除项均按纯文本展示' }),
  ));
  const defs = [
    { key: 'facts', label: '已确认事实', icon: 'check-circle', tone: 'green', items: facts, empty: '暂无已确认事实。' },
    { key: 'assumptions', label: '待验证假设', icon: 'alert-circle', tone: 'amber', items: assumptions, empty: '暂无待验证假设。' },
    { key: 'excluded', label: '已排除项', icon: 'ban', tone: 'red', items: excluded, empty: '暂无已排除项。' },
  ];
  const blocks = h('div', { class: 'cognition-blocks' });
  for (const def of defs) {
    const block = h('div', { class: `cognition-block tone-${def.tone}` });
    block.appendChild(h('div', { class: 'cognition-head' },
      svgIcon(def.icon),
      h('span', { text: def.label }),
      h('span', { class: 'count-pill', text: String(def.items.length) }),
    ));
    if (def.items.length) {
      block.appendChild(h('ul', { class: 'cognition-list' }, def.items.map((item) => h('li', { text: String(item) }))));
    } else {
      block.appendChild(h('div', { class: 'cognition-empty', text: def.empty }));
    }
    blocks.appendChild(block);
  }
  card.appendChild(blocks);
  frag.appendChild(card);
  const sourcesCard = buildSourcesCard(state);
  if (sourcesCard) frag.appendChild(sourcesCard);
  return frag;
}

/* ------------------------------ 运行与审计 ------------------------------ */

function runtimeSignature(state) {
  return JSON.stringify([
    state.runs,
    state.usage,
    state.budget,
    state.capabilities || app.capabilities || null,
  ]);
}

function renderRuntime() {
  const container = byId('runtime-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'runtime', runtimeSignature(state), () => buildRuntimeFragment(state));
}

function budgetBarNode(label, spentText, limitText, pct, tone, ariaLabel) {
  const width = clampNumber(pct, 0, 100);
  return h('div', { class: 'bar-row' },
    h('div', { class: 'bar-label' },
      h('span', { text: label }),
      h('strong', { text: `${spentText} / ${limitText}` }),
    ),
    h('div', {
      class: 'bar-track',
      attrs: {
        role: 'progressbar',
        'aria-label': ariaLabel,
        'aria-valuemin': '0',
        'aria-valuemax': '100',
        'aria-valuenow': String(Math.round(width)),
      },
    }, h('div', { class: `bar-fill${tone ? ' tone-' + tone : ''}`, style: { width: `${width.toFixed(1)}%` } })),
  );
}

function runStatusMeta(status) {
  return metaFor(RUN_STATUS_META, status, '已完成');
}

function buildRuntimeFragment(state) {
  const frag = document.createDocumentFragment();
  const usage = state.usage || {};
  const budget = state.budget || {};
  const runs = asArray(state.runs).slice().sort((a, b) => {
    const ra = Number(a && a.round_no) || 0;
    const rb = Number(b && b.round_no) || 0;
    if (ra !== rb) return rb - ra;
    return String((b && b.started_at) || '').localeCompare(String((a && a.started_at) || ''));
  });
  const caps = state.capabilities || app.capabilities || null;
  const card = h('section', { class: 'card runtime-card', attrs: { 'aria-labelledby': 'runtime-heading' } });
  card.appendChild(h('div', { class: 'card-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('activity')),
      h('h2', { class: 'card-title', id: 'runtime-heading', text: '运行与审计' }),
    ),
    h('span', { class: 'card-hint', text: '轮次、用量与预算；达到上限后可调整额度继续' }),
  ));

  const usageSection = h('div', { class: 'runtime-section' });
  usageSection.appendChild(h('div', { class: 'runtime-section-head' }, svgIcon('dollar'), h('span', { text: '用量与预算' })));
  const promptTokens = Number(usage.prompt_tokens) || 0;
  const completionTokens = Number(usage.completion_tokens) || 0;
  usageSection.appendChild(h('div', { class: 'usage-grid' },
    h('div', { class: 'usage-cell' },
      h('div', { class: 'usage-label', text: '工作流调用' }),
      h('div', { class: 'usage-value', text: fmtNum(usage.workflow_calls || 0) }),
    ),
    h('div', { class: 'usage-cell' },
      h('div', { class: 'usage-label', text: '外部调用' }),
      h('div', { class: 'usage-value', text: fmtNum(usage.external_calls || 0) }),
      h('div', { class: 'usage-sub', text: '指纹 / 搜索 / 对话等' }),
    ),
    h('div', { class: 'usage-cell' },
      h('div', { class: 'usage-label', text: 'Tokens 合计' }),
      h('div', { class: 'usage-value', text: fmtNum(promptTokens + completionTokens) }),
      h('div', { class: 'usage-sub', text: `输入 ${fmtNum(promptTokens)} · 输出 ${fmtNum(completionTokens)}` }),
    ),
    h('div', { class: 'usage-cell' },
      h('div', { class: 'usage-label', text: '累计费用' }),
      h('div', { class: 'usage-value', text: fmtCost(usage.cost_spent_usd || budget.cost_spent_usd || 0) }),
    ),
  ));

  const bars = h('div', { class: 'budget-bars' });
  const limits = budgetLimitParts(state);
  const hasCost = budget.max_cost_usd !== null && budget.max_cost_usd !== undefined;
  const hasTime = budget.max_wall_seconds !== null && budget.max_wall_seconds !== undefined;
  if (hasCost) {
    const spent = Number(budget.cost_spent_usd || 0);
    const max = Number(budget.max_cost_usd);
    const pct = max > 0 ? (spent / max) * 100 : (spent > 0 ? 100 : 100);
    bars.appendChild(budgetBarNode('费用', fmtCost(spent), fmtCost(max), pct, limits.cost || pct >= 100 ? 'red' : pct >= 85 ? 'amber' : '', '费用预算使用比例'));
  }
  if (hasTime) {
    const elapsed = Number(budget.elapsed_wall_seconds || 0);
    const max = Number(budget.max_wall_seconds);
    const pct = max > 0 ? (elapsed / max) * 100 : 100;
    bars.appendChild(budgetBarNode('已运行时间', fmtDuration(elapsed), fmtDuration(max), pct, limits.time || pct >= 100 ? 'red' : pct >= 85 ? 'amber' : '', '时间预算使用比例'));
  }
  if (!hasCost && !hasTime) {
    bars.appendChild(h('div', { class: 'budget-unset', text: '尚未设置费用与时间上限；触发限制后可在提示中调整额度继续。' }));
  }
  if (limits.cost) {
    bars.appendChild(h('div', { class: 'budget-reached' }, svgIcon('alert-triangle'), h('span', { text: '费用上限已触发：已停止发起新调用，等待你调整额度或结束本题。' })));
  }
  if (limits.time) {
    bars.appendChild(h('div', { class: 'budget-reached' }, svgIcon('alert-triangle'), h('span', { text: '时间上限已触发：已停止发起新调用，等待你调整额度或结束本题。' })));
  }
  usageSection.appendChild(bars);
  card.appendChild(usageSection);

  const runsSection = h('div', { class: 'runtime-section' });
  runsSection.appendChild(h('div', { class: 'runtime-section-head' },
    svgIcon('history'),
    h('span', { text: '决策轮次' }),
    h('span', { class: 'count-pill', text: String(runs.length) }),
  ));
  if (!runs.length) {
    runsSection.appendChild(h('div', { class: 'empty-mini' }, svgIcon('history'), h('span', { text: '尚无决策运行记录。收到目标或追问后，协作代理的每一轮规划都会记录在此。' })));
  } else {
    const list = h('div', { class: 'run-list' });
    for (const run of runs) {
      if (!run) continue;
      const statusMeta = runStatusMeta(run.status);
      const modeMeta = metaFor(RUN_MODE_META, run.mode);
      const started = parseDate(run.started_at);
      const finished = parseDate(run.finished_at);
      let durationText = '';
      if (started && finished) durationText = ` · 耗时 ${fmtDuration(Math.max(0, (finished.getTime() - started.getTime()) / 1000))}`;
      const node = h('div', { class: 'run-item' });
      node.appendChild(h('div', { class: 'run-head' },
        h('span', { class: 'run-round', text: `第 ${run.round_no} 轮` }),
        badgeNode(statusMeta.label, statusMeta.tone, { dot: true, pulse: statusMeta.live }),
        badgeNode(modeMeta.label, modeMeta.tone),
        h('span', { class: 'run-time' }, timeNode(run.started_at, { short: true }), run.finished_at ? h('span', { text: ' → ' }) : null, run.finished_at ? timeNode(run.finished_at, { short: true }) : null),
      ));
      const meta = h('div', { class: 'run-meta' },
        h('span', { text: `目标修订 r${run.target_revision} · 输入修订 r${run.input_revision}` }),
        h('span', { text: `报告 ${asArray(run.report_ids).length}` }),
        h('span', { text: `消息 ${asArray(run.message_ids).length}` }),
        durationText ? h('span', { text: durationText.replace(/^ · /, '') }) : null,
        h('span', { class: 'run-rev', text: shortId(run.id, 12), attrs: { title: run.id } }),
      );
      node.appendChild(meta);
      if (run.error_code || run.error_message) {
        node.appendChild(h('div', { class: 'run-error' },
          svgIcon('alert-circle'),
          h('span', { text: `错误${run.error_code ? `（${run.error_code}）` : ''}：${run.error_message || '无错误说明'}` }),
        ));
      }
      list.appendChild(node);
    }
    runsSection.appendChild(list);
  }
  card.appendChild(runsSection);

  const capKey = 'caps-details';
  const capDetails = h('details', {
    class: 'cap-details ui-details',
    dataset: { uiKey: capKey, focusKey: capKey },
    open: app.ui.open.has(capKey),
  });
  capDetails.appendChild(h('summary', null,
    svgIcon('chevron-right', 'icon chev'),
    h('span', { text: '运行配置与能力' }),
  ));
  if (caps) {
    const dl = h('dl', { class: 'cap-list' });
    const items = [
      ['服务版本', caps.version || '—'],
      ['最大并发 Worker', caps.max_workers !== undefined ? String(caps.max_workers) : '—'],
      ['单文件上传上限', caps.max_upload_bytes !== undefined ? fmtBytes(caps.max_upload_bytes) : '—'],
      ['每次上传文件数', caps.max_files_per_upload !== undefined ? String(caps.max_files_per_upload) : '—'],
      ['事件保留条数', caps.event_retention !== undefined && caps.event_retention !== null ? String(caps.event_retention) : '未设置上限'],
      ['支持扩展名', asArray(caps.supported_extensions).length ? asArray(caps.supported_extensions).join(' ') : '未限定'],
    ];
    for (const [key, value] of items) {
      dl.appendChild(h('div', null, h('dt', { text: key }), h('dd', { text: String(value) })));
    }
    capDetails.appendChild(dl);
    capDetails.appendChild(h('p', { class: 'card-foot-note', text: '以上为运行配置只读信息；主模型、指纹、搜索与对话的具体模式见顶部能力徽章。' }));
  } else {
    capDetails.appendChild(h('div', { class: 'empty-mini' }, svgIcon('info'), h('span', { text: '尚未取得能力信息。' })));
  }
  card.appendChild(capDetails);
  frag.appendChild(card);
  return frag;
}

/* ------------------------------ 事件流记录 ------------------------------ */

function eventsSignature() {
  return JSON.stringify([
    app.problemId,
    app.lastSeq,
    app.minSeq,
    app.events.map((ev) => [ev.seq, ev.event_id, ev.type, ev.created_at]),
  ]);
}

function renderEvents() {
  const container = byId('events-region');
  if (!container) return;
  renderRegion(container, 'events', eventsSignature(), () => buildEventsFragment());
}

function buildEventsFragment() {
  const frag = document.createDocumentFragment();
  const events = app.events.slice().sort((a, b) => a.seq - b.seq);
  const card = h('section', { class: 'card events-card', attrs: { 'aria-labelledby': 'events-heading' } });
  card.appendChild(h('div', { class: 'card-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('terminal')),
      h('h2', { class: 'card-title', id: 'events-heading', text: '事件流记录' }),
      h('span', { class: 'count-pill', text: String(events.length) }),
    ),
    h('span', { class: 'card-hint', text: '可折叠 · payload 按格式化纯文本展示' }),
  ));
  const openKey = 'events-details';
  const details = h('details', {
    class: 'events-details ui-details',
    dataset: { uiKey: openKey, focusKey: openKey },
    open: app.ui.open.has(openKey),
  });
  const lastSeqText = app.lastSeq ? `seq #${app.lastSeq}` : 'seq #0';
  details.appendChild(h('summary', null,
    svgIcon('chevron-right', 'icon chev'),
    h('span', { text: '查看最近事件' }),
    h('span', { class: 'count-pill', text: String(events.length) }),
    h('span', { class: 'card-hint', text: `当前游标 ${lastSeqText}` }),
  ));
  if (!events.length) {
    details.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('terminal'),
      h('span', {
        text: app.lastSeq > 0
          ? `已读取当前状态（事件游标 seq #${app.lastSeq}），但尚未载入此前的详细事件；新事件会实时显示。`
          : '尚未收到事件。连接建立后，状态变化、报告与候选事件会显示在这里。',
      }),
    ));
  } else {
    const list = h('div', { class: 'event-list' });
    for (const ev of events.slice().reverse()) {
      const node = h('div', { class: 'event-item' });
      node.appendChild(h('div', { class: 'event-head' },
        h('span', { class: 'event-seq', text: `#${ev.seq}` }),
        h('span', { class: 'event-type', text: ev.type || 'message' }),
        ev.event_id ? h('span', { class: 'event-seq', text: shortId(ev.event_id, 16), attrs: { title: ev.event_id } }) : null,
        ev.event_id ? copyButton(ev.event_id, '事件 ID') : null,
        h('span', { class: 'event-time' }, timeNode(ev.created_at)),
      ));
      node.appendChild(h('pre', {
        class: 'event-payload',
        text: ev.payload === null || ev.payload === undefined ? '（无 payload）' : prettyJson(ev.payload, MAX_EVENT_PAYLOAD_CHARS),
      }));
      list.appendChild(node);
    }
    details.appendChild(list);
  }
  details.appendChild(h('p', {
    class: 'event-note',
    text: `当前订阅游标 seq #${app.lastSeq}${app.minSeq ? ` · 服务端最小保留 seq #${app.minSeq}` : ''}。事件载荷来自本地服务与不可信输入，仅按纯文本格式化展示，不会被执行或解释为指令；历史不足时页面会自动重载当前状态。`,
  }));
  card.appendChild(details);
  frag.appendChild(card);
  return frag;
}

/* ------------------------------ 全量渲染入口 ------------------------------ */

function renderAll() {
  renderScreenState();
  if (app.problem) {
    renderHeader();
    renderBanners();
    renderConclusions();
    renderCandidates();
    renderTasks();
    renderMaterials();
    renderFingerprints();
    renderCognition();
    renderRuntime();
    renderEvents();
  }
  updateFollowupControls();
  renderSidebar();
  renderCapBadges();
  updateConnectionUi();
  syncBusyState();
}

/* ==========================================================================
 * 6. SSE、事件去重、补取与状态恢复
 * ========================================================================== */

function closeEventSourceOnly() {
  if (app.reconnectTimer) {
    clearTimeout(app.reconnectTimer);
    app.reconnectTimer = null;
  }
  if (app.eventSource) {
    const es = app.eventSource;
    app.eventSource = null;
    es.onopen = null;
    es.onmessage = null;
    es.onerror = null;
    try { es.close(); } catch { /* ignore */ }
  }
}

function clearRefreshTimer() {
  if (app.refreshTimer) {
    clearTimeout(app.refreshTimer);
    app.refreshTimer = null;
  }
}

function closeStream() {
  closeEventSourceOnly();
  clearRefreshTimer();
  app.refreshSeq += 1;
}

function pruneSeenSeqs() {
  if (app.seenEventSeqs.size <= 4000) return;
  const keep = new Set();
  for (const ev of app.events.slice(-600)) keep.add(ev.seq);
  keep.add(app.lastSeq);
  app.seenEventSeqs = keep;
}

function addEventToLog(ev) {
  if (!ev || !Number.isFinite(ev.seq)) return false;
  if (app.events.some((item) => item.seq === ev.seq || (ev.event_id && item.event_id === ev.event_id))) return false;
  app.events.push(ev);
  app.events.sort((a, b) => a.seq - b.seq);
  if (app.events.length > MAX_EVENTS) app.events = app.events.slice(-MAX_EVENTS);
  return true;
}

function mergeEventsIntoLog(events) {
  let changed = false;
  for (const raw of events) {
    if (!raw || typeof raw !== 'object') continue;
    const ev = normalizeEvent(raw);
    if (!ev.seq) continue;
    if (addEventToLog(ev)) changed = true;
  }
  return changed;
}

function isCandidateDetectedEvent(ev) {
  const kind = normalizeType(ev && ev.type);
  if (!kind.includes('candidate')) return false;
  if (/(updated|decided|confirmed|excluded|decision)/.test(kind)) return false;
  return /(detect|found|new|created|reported)/.test(kind);
}

function extractCandidateInfo(ev) {
  const payload = ev && ev.payload && typeof ev.payload === 'object' ? ev.payload : {};
  const nested = payload.candidate && typeof payload.candidate === 'object' ? payload.candidate : {};
  const info = {
    candidateId: firstString(
      payload.candidate_id, payload.candidateId,
      nested.id,
      payload.id,
    ),
    value: firstString(
      payload.value, payload.flag, payload.candidate_value,
      nested.value,
    ),
    taskId: firstString(
      payload.task_id, payload.taskId,
      nested.task_id,
      Array.isArray(payload.task_ids) ? payload.task_ids[0] : '',
    ),
    reportId: firstString(
      payload.report_id, payload.reportId,
      nested.report_id,
      Array.isArray(payload.report_ids) ? payload.report_ids[0] : '',
    ),
  };
  return info;
}

const NOTIFIED_CANDIDATE_KEY_PREFIX = 'baton.notifiedCandidates.v1.';

function loadNotifiedCandidateIds(pid) {
  if (!pid) return null;
  try {
    const raw = window.localStorage.getItem(NOTIFIED_CANDIDATE_KEY_PREFIX + pid);
    if (raw === null) return new Set();
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return null;
    return new Set(parsed.filter((id) => typeof id === 'string' && id));
  } catch {
    return null;
  }
}

function saveNotifiedCandidateIds(pid) {
  if (!pid) return;
  try {
    window.localStorage.setItem(
      NOTIFIED_CANDIDATE_KEY_PREFIX + pid,
      JSON.stringify(Array.from(app.notifiedCandidateIds).slice(-1000)),
    );
  } catch {
    // Storage may be unavailable (private mode/quota); in-memory dedupe still works.
  }
}

function markCandidateNotified(candidateId) {
  if (!candidateId) return;
  app.notifiedCandidateIds.add(candidateId);
  saveNotifiedCandidateIds(app.problemId);
}

/**
 * 新候选（尚未在此浏览器提醒过）在首次状态加载或状态刷新时补提醒一次；
 * 已提醒过的候选记录在 localStorage，刷新/断线重连不会重复弹旧提醒。
 */
function notifyFreshPendingCandidates(pid) {
  if (!app.problem || !pid) return;
  const fresh = asArray(app.problem.candidates).filter(
    (c) => c && c.status === 'pending' && !app.notifiedCandidateIds.has(c.id),
  );
  if (!fresh.length) return;
  for (const c of fresh) markCandidateNotified(c.id);
  showCandidateToast(
    { candidateId: fresh[0].id, value: fresh[0].value, taskId: asArray(fresh[0].task_ids)[0] },
    fresh[0],
  );
}

function showCandidateToast(info, candidate) {
  const value = (info && info.value) || (candidate && candidate.value) || '';
  const taskId = (info && info.taskId) || (candidate && asArray(candidate.task_ids)[0]) || '';
  const taskTitle = taskTitleFor(app.problem, taskId);
  const lines = [];
  if (value) lines.push(`候选值：${clipText(value, 140)}`);
  if (taskTitle) lines.push(`来源任务：${taskTitle}`);
  if (candidate && candidate.stale_material) lines.push('注意：该候选来自旧材料版本，不能当作新材料的结论。');
  lines.push('请在候选区人工确认或排除；候选不会自动提交。');
  const candidateId = (info && info.candidateId) || (candidate && candidate.id) || '';
  toastCandidate('发现新候选 Flag', lines.join('\n'), {
    action: candidateId
      ? { label: '查看候选', onClick: () => focusCandidate(candidateId) }
      : { label: '查看候选区', onClick: scrollToCandidates },
  });
}

function scrollToCandidates() {
  const region = byId('candidates-region');
  if (region) {
    try { region.scrollIntoView({ behavior: 'smooth', block: 'start' }); } catch { /* ignore */ }
  }
}

function focusCandidate(candidateId) {
  const region = byId('candidates-region');
  if (!region) return;
  const node = Array.from(region.querySelectorAll('[data-candidate-id]'))
    .find((el) => el.dataset.candidateId === candidateId);
  if (!node) {
    scrollToCandidates();
    return;
  }
  try { node.scrollIntoView({ behavior: 'smooth', block: 'center' }); } catch { /* ignore */ }
  node.classList.remove('candidate-flash');
  void node.offsetWidth;
  node.classList.add('candidate-flash');
  setTimeout(() => node.classList.remove('candidate-flash'), 1800);
  const button = node.querySelector('button');
  if (button) {
    try { button.focus({ preventScroll: true }); } catch { /* ignore */ }
  }
}

function notifyCandidateFromEvent(ev) {
  const info = extractCandidateInfo(ev);
  if (info.candidateId) {
    if (app.notifiedCandidateIds.has(info.candidateId)) return;
    markCandidateNotified(info.candidateId);
    const candidate = app.problem
      ? app.problem.candidates.find((c) => c && c.id === info.candidateId)
      : null;
    showCandidateToast(info, candidate);
    return;
  }
  if (info.value) {
    app.ui.pendingCandidateValues.push({ value: info.value, taskId: info.taskId, reportId: info.reportId });
  } else {
    app.ui.pendingCandidateUnknown = true;
  }
}

/**
 * 当 candidate_detected 载荷没有 candidate_id 时，等状态刷新后按候选值/新候选补齐提醒。
 * 每个 candidate_id 只提醒一次；初始加载与历史重载不会触发旧提醒。
 */
function reconcilePendingCandidateToasts() {
  const pendingValues = app.ui.pendingCandidateValues;
  const pendingUnknown = app.ui.pendingCandidateUnknown;
  if (!pendingValues.length && !pendingUnknown) return;
  app.ui.pendingCandidateValues = [];
  app.ui.pendingCandidateUnknown = false;
  const candidates = app.problem ? app.problem.candidates : [];
  const toastedValues = new Set();
  for (const item of pendingValues) {
    const found = candidates.find((c) => c && c.value === item.value);
    if (found) {
      if (!app.notifiedCandidateIds.has(found.id)) {
        markCandidateNotified(found.id);
        showCandidateToast({ candidateId: found.id, value: found.value, taskId: item.taskId || asArray(found.task_ids)[0] }, found);
      }
    } else if (!toastedValues.has(item.value)) {
      toastedValues.add(item.value);
      toastCandidate('发现新候选 Flag', `候选值：${clipText(item.value, 140)}\n请在候选区人工确认或排除；候选不会自动提交。`, {
        action: { label: '查看候选区', onClick: scrollToCandidates },
      });
    }
  }
  if (pendingUnknown) {
    const fresh = candidates.filter((c) => c && c.status === 'pending' && !app.notifiedCandidateIds.has(c.id));
    if (fresh.length) {
      for (const c of fresh) markCandidateNotified(c.id);
      showCandidateToast({ candidateId: fresh[0].id, value: fresh[0].value, taskId: asArray(fresh[0].task_ids)[0] }, fresh[0]);
    } else {
      toastCandidate('发现新候选 Flag', '协作代理报告了新的候选 Flag，请在候选区人工确认或排除；候选不会自动提交。', {
        action: { label: '查看候选区', onClick: scrollToCandidates },
      });
    }
  }
}

function applyEvent(ev, gen) {
  if (gen !== app.generation) return;
  if (!ev || !Number.isFinite(ev.seq) || ev.seq <= app.lastSeq) return;
  app.lastSeq = ev.seq;
  app.seenEventSeqs.add(ev.seq);
  pruneSeenSeqs();
  addEventToLog(ev);
  if (isCandidateDetectedEvent(ev)) {
    notifyCandidateFromEvent(ev);
  }
  renderEvents();
  scheduleStateRefresh(gen);
}

function scheduleStateRefresh(gen) {
  if (gen !== app.generation) return;
  if (app.refreshTimer) clearTimeout(app.refreshTimer);
  app.refreshTimer = setTimeout(() => {
    app.refreshTimer = null;
    void refreshState(gen, { reason: 'event' });
  }, STATE_REFRESH_DEBOUNCE_MS);
}

function focusBudgetIfPresent() {
  const input = byId('budget-cost') || byId('budget-time');
  if (!input) return;
  try { input.scrollIntoView({ behavior: 'smooth', block: 'center' }); } catch { /* ignore */ }
  setTimeout(() => {
    if (!input.isConnected) return;
    try { input.focus({ preventScroll: true }); } catch { /* ignore */ }
  }, 140);
}

async function refreshState(gen, opts) {
  const options = opts || {};
  const pid = app.problemId;
  if (!pid || gen !== app.generation) return false;
  const seq = ++app.refreshSeq;
  try {
    const raw = await api.getProblem(pid);
    if (gen !== app.generation || pid !== app.problemId || seq !== app.refreshSeq) return false;
    applyState(raw, 'update');
    reconcilePendingCandidateToasts();
    notifyFreshPendingCandidates(pid);
    renderAll();
    if (options.focusBudget) focusBudgetIfPresent();
    if (options.force) void catchUp(gen);
    return true;
  } catch (err) {
    if (gen !== app.generation || pid !== app.problemId || seq !== app.refreshSeq) return false;
    if (isHistoryExpired(err)) {
      await reloadAndReconnect('history_expired', gen);
      return false;
    }
    if (isApiError(err) && err.status === 404) {
      toastError('题目不存在或已被删除', '已返回题目列表。');
      await loadProblems({ quiet: true });
      clearSelection({ updateHash: true, reloadProblems: false });
      return false;
    }
    if (options.force) {
      toastError('刷新状态失败', err.message || '请稍后重试。');
    }
    if (isNetworkError(err)) checkHealthSoon();
    return false;
  }
}

async function backfillGap(gen) {
  const pid = app.problemId;
  if (!pid || gen !== app.generation) return false;
  let data;
  try {
    data = await api.getEvents(pid, app.lastSeq);
  } catch (err) {
    if (gen !== app.generation) return false;
    if (isHistoryExpired(err)) {
      await reloadAndReconnect('history_expired', gen);
      return false;
    }
    return false;
  }
  if (gen !== app.generation || pid !== app.problemId) return false;
  const events = asArray(data && data.events)
    .filter((e) => e && typeof e === 'object' && Number.isFinite(Number(e.seq)))
    .map(normalizeEvent)
    .sort((a, b) => a.seq - b.seq);
  for (const ev of events) {
    if (gen !== app.generation) return false;
    if (ev.seq <= app.lastSeq) continue;
    if (ev.seq > app.lastSeq + 1) break;
    applyEvent(ev, gen);
  }
  return true;
}

async function processIncomingEvent(raw, gen) {
  if (gen !== app.generation) return;
  const ev = normalizeEvent(raw);
  if (!ev.seq || ev.seq <= app.lastSeq) return;
  if (ev.seq > app.lastSeq + 1) {
    const ok = await backfillGap(gen);
    if (!ok || gen !== app.generation) return;
    if (ev.seq <= app.lastSeq) return;
    if (ev.seq > app.lastSeq + 1) {
      await reloadAndReconnect('event_gap', gen);
      return;
    }
  }
  applyEvent(ev, gen);
}

function enqueueEvent(raw, gen, source) {
  const task = async () => {
    if (gen !== app.generation) return;
    await processIncomingEvent(raw, gen);
  };
  const p = app.eventChain.then(task, task).catch((err) => {
    console.error('Baton: 事件处理失败', err);
  });
  app.eventChain = p;
  return p;
}

async function catchUp(gen) {
  const pid = app.problemId;
  if (!pid || gen !== app.generation) return;
  let data;
  try {
    data = await api.getEvents(pid, app.lastSeq);
  } catch (err) {
    if (gen !== app.generation || pid !== app.problemId) return;
    if (isHistoryExpired(err)) {
      await reloadAndReconnect('history_expired', gen);
    }
    return;
  }
  if (gen !== app.generation || pid !== app.problemId) return;
  const events = asArray(data && data.events)
    .filter((e) => e && typeof e === 'object' && Number.isFinite(Number(e.seq)))
    .map(normalizeEvent)
    .sort((a, b) => a.seq - b.seq);
  for (const ev of events) {
    if (gen !== app.generation) return;
    if (ev.seq <= app.lastSeq) continue;
    await enqueueEvent(ev, gen, 'catchup');
    if (gen !== app.generation) return;
  }
  if (gen === app.generation && Number.isFinite(Number(data && data.last_seq)) && Number(data.last_seq) > app.lastSeq) {
    await reloadAndReconnect('event_gap', gen);
  }
}

function scheduleStreamReconnect(gen) {
  if (gen !== app.generation) return;
  if (app.reconnectTimer) return;
  app.reconnectTimer = setTimeout(() => {
    app.reconnectTimer = null;
    if (gen !== app.generation || !app.problemId || !app.problem) return;
    if (app.eventSource && app.eventSource.readyState !== 2) return;
    connectStream(gen);
  }, 1600);
}

function connectStream(gen) {
  if (gen !== app.generation || !app.problemId) return;
  closeEventSourceOnly();
  const pid = app.problemId;
  const after = app.lastSeq;
  let es;
  try {
    es = new EventSource(EVENT_SOURCE_URL(pid, after));
  } catch (err) {
    console.error('Baton: 无法创建 EventSource', err);
    app.sseState = 'error';
    updateConnectionUi();
    scheduleStreamReconnect(gen);
    return;
  }
  app.eventSource = es;
  app.sseState = 'connecting';
  updateConnectionUi();

  es.onopen = () => {
    if (gen !== app.generation || app.eventSource !== es) return;
    const wasError = app.streamHadError || app.streamErrorToastShown;
    app.sseState = 'open';
    app.streamErrorCount = 0;
    app.streamHadError = false;
    app.streamErrorToastShown = false;
    updateConnectionUi();
    if (wasError) {
      toastSuccess('实时连接已恢复', '正在补取断线期间遗漏的事件。');
    }
    void catchUp(gen);
  };

  es.onmessage = (msg) => {
    if (gen !== app.generation || app.eventSource !== es) return;
    let raw;
    try {
      raw = JSON.parse(msg.data);
    } catch {
      console.warn('Baton: 忽略无法解析的 SSE 事件');
      return;
    }
    if (!raw || typeof raw !== 'object') return;
    if (raw.seq === undefined && msg.lastEventId && /^\d+$/.test(msg.lastEventId)) {
      raw.seq = Number(msg.lastEventId);
    }
    const ev = normalizeEvent(raw);
    if (!ev.seq) return;
    void enqueueEvent(ev, gen, 'sse');
  };

  es.addEventListener('reset', (msg) => {
    if (gen !== app.generation || app.eventSource !== es) return;
    let info = null;
    try { info = JSON.parse(msg.data); } catch { info = null; }
    void reloadAndReconnect('history_expired', gen, info);
  });

  es.onerror = () => {
    if (gen !== app.generation || app.eventSource !== es) return;
    app.sseState = 'reconnecting';
    app.streamHadError = true;
    app.streamErrorCount += 1;
    updateConnectionUi();
    if (!app.streamErrorToastShown) {
      app.streamErrorToastShown = true;
      toastWarn('实时连接中断，正在重连', 'EventSource 会自动重连；恢复后会补取遗漏事件，历史不足时重新载入当前状态。');
    }
    if (app.streamErrorCount >= 2) void catchUp(gen);
    if (es.readyState === 2) scheduleStreamReconnect(gen);
  };
}

function applyState(raw, mode) {
  const state = normalizeState(raw);
  if (!state) return null;
  app.problem = state;
  app.problemId = state.problem.id;
  if (state.capabilities) applyCapabilities(state.capabilities);
  if (mode === 'initial') {
    app.lastSeq = state.last_event_seq;
    app.minSeq = state.min_event_seq;
    app.seenEventSeqs = new Set();
    const restoredNotified = loadNotifiedCandidateIds(app.problemId);
    app.notifiedCandidateIds = restoredNotified || new Set(
      state.candidates.map((c) => c && c.id).filter(Boolean),
    );
    app.events = app.events.filter((ev) => ev && Number.isFinite(ev.seq) && ev.seq <= app.lastSeq);
    app.ui.pendingCandidateValues = [];
    app.ui.pendingCandidateUnknown = false;
  } else {
    if (Number.isFinite(state.min_event_seq) && state.min_event_seq > app.minSeq) {
      app.minSeq = state.min_event_seq;
    }
    if (!budgetLimitReached(state)) {
      app.ui.budgetDraft = { cost: '', time: '' };
    }
  }
  patchProblemSummary(state);
  return state;
}

function applyMutationState(rawState, gen, pid) {
  if (!rawState || typeof rawState !== 'object' || !rawState.problem) return false;
  const state = normalizeState(rawState);
  if (!state || state.problem.id !== pid || app.problemId !== pid) return false;
  if (gen !== app.generation) {
    // 期间发生过重连/整页重载：让当前状态刷新，避免旧响应覆盖新状态。
    scheduleStateRefresh(app.generation);
    return false;
  }
  app.refreshSeq += 1;
  applyState(state, 'update');
  renderAll();
  return true;
}

async function reloadAndReconnect(reason, expectedGen, info) {
  if (expectedGen !== undefined && expectedGen !== null && expectedGen !== app.generation) return false;
  const pid = app.problemId;
  if (!pid) return false;
  const gen = ++app.generation;
  closeStream();
  app.refreshSeq += 1;
  app.eventChain = Promise.resolve();
  app.regionSigs.clear();
  app.sseState = 'connecting';
  app.streamErrorCount = 0;
  app.streamHadError = false;
  app.streamErrorToastShown = false;
  clearRefreshTimer();
  updateConnectionUi();

  if (reason === 'history_expired') {
    toastInfo('事件历史已过期，已重新载入当前状态', '已从新的游标继续订阅实时事件；待确认候选会直接列出，不重复弹旧提醒。');
  } else if (reason === 'event_gap') {
    toastInfo('事件序号不连续，已重新载入当前状态', '为避免状态不一致，已读取最新状态并重新建立订阅。');
  }

  try {
    const raw = await api.getProblem(pid);
    if (gen !== app.generation || app.problemId !== pid) return false;
    app.refreshSeq += 1;
    applyState(raw, 'initial');
    renderAll();
    connectStream(gen);
    void loadRecentEventsHistory(gen);
    if (reason === 'stale_control_version') focusBudgetIfPresent();
    return true;
  } catch (err) {
    if (gen !== app.generation || app.problemId !== pid) return false;
    app.sseState = 'error';
    updateConnectionUi();
    if (isApiError(err) && err.status === 404) {
      toastError('题目不存在或已被删除', '已返回题目列表。');
      await loadProblems({ quiet: true });
      clearSelection({ updateHash: true, reloadProblems: false });
      return false;
    }
    toastError('重新载入状态失败', err.message || '请稍后重试。');
    if (isNetworkError(err)) checkHealthSoon();
    return false;
  }
}

async function loadRecentEventsHistory(gen) {
  const pid = app.problemId;
  if (!pid || gen !== app.generation) return;
  let after = Math.max(0, app.lastSeq - MAX_HISTORY_EVENTS);
  let data = null;
  for (let attempt = 0; attempt < 2; attempt += 1) {
    try {
      data = await api.getEvents(pid, after);
      break;
    } catch (err) {
      if (gen !== app.generation || pid !== app.problemId) return;
      if (isHistoryExpired(err) && attempt === 0) {
        const minSeq = Number(err.minSeq);
        const serverLast = Number(err.lastSeq);
        const effectiveLast = Number.isFinite(serverLast) ? serverLast : app.lastSeq;
        if (Number.isFinite(minSeq) && minSeq >= 1 && effectiveLast - minSeq <= 200) {
          after = minSeq - 1;
          continue;
        }
        return;
      }
      return;
    }
  }
  if (!data || gen !== app.generation || pid !== app.problemId) return;
  const events = asArray(data.events).filter((e) => e && Number.isFinite(Number(e.seq)) && Number(e.seq) <= app.lastSeq);
  let changed = false;
  for (const raw of events) {
    if (addEventToLog(normalizeEvent(raw))) changed = true;
  }
  if (Number.isFinite(Number(data.min_seq)) && Number(data.min_seq) > app.minSeq) {
    app.minSeq = Number(data.min_seq);
    changed = true;
  }
  if (changed) renderEvents();
}

/* ------------------------------ 题目选择与恢复 ------------------------------ */

function resetFollowupDraft() {
  const input = byId('followup-input');
  const forceRedo = byId('followup-force-redo');
  const grantRetry = byId('followup-grant-retry');
  if (input) {
    input.value = '';
    autoGrowTextarea(input);
  }
  if (forceRedo) forceRedo.checked = false;
  if (grantRetry) {
    grantRetry.checked = false;
    grantRetry.disabled = false;
  }
  app.ui.followupAutoGrant = false;
}

function resetSelectionState() {
  closeStream();
  app.refreshSeq += 1;
  clearRefreshTimer();
  app.eventChain = Promise.resolve();
  app.lastSeq = 0;
  app.minSeq = 0;
  app.seenEventSeqs = new Set();
  app.notifiedCandidateIds = new Set();
  app.events = [];
  app.problem = null;
  app.loading = false;
  app.loadError = null;
  app.sseState = 'idle';
  app.streamErrorCount = 0;
  app.streamHadError = false;
  app.streamErrorToastShown = false;
  app.ui.open = new Set();
  app.ui.budgetDraft = { cost: '', time: '' };
  app.ui.followupAutoGrant = false;
  app.ui.candidateClickAt = new Map();
  app.ui.pendingCandidateValues = [];
  app.ui.pendingCandidateUnknown = false;
  app.ui.snapshot = { taskId: null, snapshotId: null, snapshot: null, token: app.ui.snapshot.token + 1 };
  app.ui.resumeGuardAt = Date.now();
  app.regionSigs.clear();
  resetFollowupDraft();
}

function problemIdFromHash() {
  const raw = String(window.location.hash || '');
  const match = /^#\/problems\/([^/?#]+)/.exec(raw);
  if (!match) return null;
  try {
    return decodeURIComponent(match[1]);
  } catch {
    return null;
  }
}

function replaceHash(hash) {
  if (window.location.hash === hash) return;
  try {
    history.replaceState(null, '', hash);
  } catch {
    window.location.hash = hash;
  }
}

function setProblemHash(id) {
  const target = id ? `#/problems/${encodeURIComponent(id)}` : '#/';
  if (window.location.hash === target) return;
  try {
    history.pushState(null, '', target);
  } catch {
    window.location.hash = target;
  }
}

async function selectProblem(id, opts) {
  const options = opts || {};
  if (!id) {
    clearSelection(options);
    return;
  }
  closeModal({ force: true, silent: true });
  closeSidebar();
  const gen = ++app.generation;
  resetSelectionState();
  app.problemId = id;
  app.loading = true;
  app.loadError = null;
  app.sseState = 'connecting';
  if (options.updateHash !== false) setProblemHash(id);
  renderAll();
  try {
    const raw = await api.getProblem(id);
    if (gen !== app.generation || app.problemId !== id) return;
    app.loading = false;
    app.refreshSeq += 1;
    applyState(raw, 'initial');
    app.regionSigs.clear();
    renderAll();
    notifyFreshPendingCandidates(id);
    connectStream(gen);
    void loadRecentEventsHistory(gen);
  } catch (err) {
    if (gen !== app.generation || app.problemId !== id) return;
    app.loading = false;
    if (isApiError(err) && err.status === 404) {
      app.loadError = '题目不存在或已被删除。请返回首页选择其他题目，或新建一道题。';
      toastError('题目不存在', '未找到该题目，可能已被删除或链接有误。');
      void loadProblems({ quiet: true });
    } else {
      app.loadError = err && err.message ? err.message : '无法载入题目状态，请稍后重试。';
      if (isNetworkError(err)) checkHealthSoon();
    }
    renderAll();
  }
}

function onProblemClick(id) {
  if (!id) return;
  closeSidebar();
  if (app.problemId === id && app.problem) return;
  void selectProblem(id, { updateHash: true });
}

function clearSelection(opts) {
  const options = opts || {};
  closeModal({ force: true, silent: true });
  closeSidebar();
  ++app.generation;
  resetSelectionState();
  app.problemId = null;
  app.problem = null;
  app.loading = false;
  app.loadError = null;
  if (options.updateHash !== false) replaceHash('#/');
  if (options.reloadProblems !== false) void loadProblems({ quiet: true });
  renderAll();
}

function retrySelectedProblem() {
  const id = app.problemId || problemIdFromHash();
  if (id) {
    void selectProblem(id, { updateHash: false });
  } else {
    void retryConnection();
  }
}

function onHashChange() {
  const id = problemIdFromHash();
  if (id === app.problemId) return;
  if (id) void selectProblem(id, { updateHash: false });
  else clearSelection({ updateHash: false, reloadProblems: false });
}

/* ------------------------------ 健康、能力与题目列表 ------------------------------ */

async function loadHealth(opts) {
  const options = opts || {};
  const wasOffline = app.health.state === 'offline';
  try {
    const data = await api.health();
    app.health = { state: 'ok', data, error: null };
    updateVersionLabels();
    if (wasOffline && app.booted) toastSuccess('本地服务已恢复', '连接恢复正常。');
  } catch (err) {
    app.health = { state: 'offline', data: null, error: err };
    if (options.toastOnError) toastError('无法连接本地服务', err.message || '请确认 Baton 正在运行。');
  }
  updateConnectionUi();
  if (app.booted && !app.problemId) renderScreenState();
  return app.health.state === 'ok';
}

async function loadCapabilities(opts) {
  const options = opts || {};
  if (!app.capabilities) app.capabilitiesState = 'loading';
  if (!app.capabilities) renderCapBadges();
  try {
    const data = await api.capabilities();
    if (data && typeof data === 'object') {
      applyCapabilities(data);
      renderCapBadges();
      return true;
    }
    throw new ApiError(0, 'invalid_response', '能力信息为空。');
  } catch (err) {
    if (!app.capabilities) app.capabilitiesState = 'error';
    renderCapBadges();
    if (options.toastOnError) toastError('读取能力信息失败', err.message || '请检查服务端配置。');
    return false;
  }
}

async function loadProblems(opts) {
  const options = opts || {};
  if (!app.problems.length) {
    app.problemsState = 'loading';
    renderSidebar();
  }
  try {
    const res = await api.problems();
    app.problems = asArray(res && res.problems).filter((p) => p && p.id);
    app.problemsState = 'ready';
    app.problemsError = null;
    renderSidebar();
    if (!app.problemId) renderScreenState();
    return true;
  } catch (err) {
    app.problemsError = err;
    app.problemsState = app.problems.length ? 'ready' : 'error';
    renderSidebar();
    if (!app.problemId) renderScreenState();
    if (options.toastOnError) toastError('刷新题目列表失败', err.message || '请检查本地服务。');
    return false;
  }
}

async function refreshProblems(manual) {
  if (app.busy.has('problems-refresh')) return;
  app.busy.add('problems-refresh');
  syncBusyState();
  try {
    await Promise.allSettled([
      loadHealth({ toastOnError: false }),
      loadCapabilities({ toastOnError: false }),
      loadProblems({ toastOnError: Boolean(manual) }),
    ]);
    if (manual && app.problemsState === 'ready') {
      toastSuccess('题目列表已刷新', `共 ${app.problems.length} 道题。`);
    }
  } finally {
    app.busy.delete('problems-refresh');
    syncBusyState();
  }
}

async function retryConnection() {
  app.booted = true;
  const btn = byId('empty-retry-btn');
  if (btn) btn.disabled = true;
  try {
    await Promise.allSettled([
      loadHealth({ toastOnError: false }),
      loadCapabilities({ toastOnError: false }),
      loadProblems({ toastOnError: false }),
    ]);
    const id = problemIdFromHash();
    if (id) await selectProblem(id, { updateHash: false });
    else renderAll();
  } finally {
    if (btn) btn.disabled = false;
  }
}

function checkHealthSoon() {
  if (app.healthCheckTimer) return;
  app.healthCheckTimer = setTimeout(() => {
    app.healthCheckTimer = null;
    void loadHealth();
  }, 900);
}

async function onPageResume() {
  const now = Date.now();
  if (now - app.ui.resumeGuardAt < 900) return;
  app.ui.resumeGuardAt = now;
  void loadHealth();
  void loadProblems({ quiet: true });
  if (!app.problemId || !app.problem) return;
  const gen = app.generation;
  const es = app.eventSource;
  if (!es || es.readyState === 2) {
    connectStream(gen);
  } else {
    void catchUp(gen);
  }
}

async function boot() {
  if (app.booting) return;
  app.booting = true;
  app.capabilitiesState = 'loading';
  renderScreenState();
  try {
    await Promise.allSettled([
      loadHealth(),
      loadCapabilities(),
      loadProblems(),
    ]);
  } finally {
    app.booting = false;
    app.booted = true;
  }
  const hashId = problemIdFromHash();
  if (hashId) await selectProblem(hashId, { updateHash: false });
  else renderAll();
}

/* ==========================================================================
 * 7. 用户操作
 * ========================================================================== */

function autoGrowTextarea(el) {
  if (!el) return;
  try {
    el.style.height = 'auto';
    const next = Math.min(Math.max(el.scrollHeight || 84, 84), 300);
    el.style.height = `${next}px`;
  } catch {
    /* ignore */
  }
}

const CONTROL_SUCCESS_META = {
  pause: { title: '已请求暂停', message: '不会启动新任务；在途任务仍可交回报告。' },
  resume: { title: '已请求继续', message: '排队任务将恢复调度，决策继续进行。' },
  retry: { title: '已请求明确重试', message: '将从上次有效状态重新规划，旧记录保留。' },
  stop: { title: '已请求停止', message: '正在取消排队任务并请求终止运行中的任务。' },
  restart: { title: '已请求重新启动', message: '已从停止状态恢复运行，等待协作代理继续。' },
};

function shouldCloseModalOnError(err) {
  if (!isApiError(err)) return false;
  return err.status === 409 || err.status === 410 || err.status === 404;
}

async function runAction(key, fn, opts) {
  const options = opts || {};
  if (app.busy.has(key)) return { ok: false, skipped: true };
  const gen = app.generation;
  const pid = app.problemId;
  app.busy.add(key);
  syncBusyState();
  try {
    const data = await fn();
    if (options.applyResultState !== false && data && data.state) {
      applyMutationState(data.state, gen, pid);
    }
    if (options.idempotencyScope) clearRequestId(options.idempotencyScope);
    if (options.success) {
      toastSuccess(options.success, options.successMessage || '');
    }
    return { ok: true, data };
  } catch (err) {
    const handled = await handleApiError(err, { context: options.context || 'action' });
    if (options.idempotencyScope && !(isApiError(err) && (err.status === 0 || err.status >= 500))) {
      clearRequestId(options.idempotencyScope);
    }
    return {
      ok: false,
      error: err,
      handled,
      closeModal: shouldCloseModalOnError(err),
    };
  } finally {
    app.busy.delete(key);
    syncBusyState();
  }
}

async function handleApiError(err, ctx) {
  const context = ctx && ctx.context ? ctx.context : 'action';
  if (!isApiError(err)) {
    console.error('Baton: 未知错误', err);
    toastError('操作失败', '发生未知错误，请重试或刷新页面。');
    return false;
  }
  const gen = app.generation;
  const pid = app.problemId;
  const touchesCurrent = context !== 'create' && Boolean(pid) && pid === app.problemId;
  const refreshCurrent = async (options) => {
    if (!touchesCurrent || gen !== app.generation || app.problemId !== pid) return;
    await refreshState(gen, options || { force: true });
  };

  if (err.code === 'stale_control_version') {
    toastInfo('页面状态已过期，已刷新', '已重新载入最新状态，请确认后再操作。');
    if (touchesCurrent && gen === app.generation && app.problemId === pid) {
      await reloadAndReconnect('stale_control_version', gen);
    }
    return true;
  }

  if (err.status === 409) {
    switch (err.code) {
      case 'budget_limit_reached':
        toastWarn('已达到预算或时间上限', '已刷新当前状态，请调整额度后再继续。');
        await refreshCurrent({ force: true, focusBudget: true });
        return true;
      case 'request_id_conflict':
        toastError('请求编号冲突，已刷新状态', '请重新提交；若仍失败请刷新页面。');
        await refreshCurrent({ force: true });
        return true;
      case 'invalid_state':
        toastWarn('当前状态不允许此操作，已刷新状态', err.message || '请根据最新状态重试。');
        await refreshCurrent({ force: true });
        return true;
      case 'problem_finished':
        toastWarn('本题已结束', err.message || '已刷新当前状态。');
        await refreshCurrent({ force: true });
        return true;
      case 'problem_stopping':
        toastWarn('题目正在停止', '已刷新当前状态，请稍候再操作。');
        await refreshCurrent({ force: true });
        return true;
      case 'problem_stopped':
        toastWarn('题目已停止', '请先重新启动本题，再执行此操作。');
        await refreshCurrent({ force: true });
        return true;
      case 'task_active':
        toastWarn('任务仍在运行或排队', '已刷新当前状态；请等待任务结束后再试。');
        await refreshCurrent({ force: true });
        return true;
      default:
        toastWarn(`操作冲突${err.code ? `（${err.code}）` : ''}，已刷新状态`, err.message || '请根据最新状态重试。');
        await refreshCurrent({ force: true });
        return true;
    }
  }

  if (err.status === 410 || err.code === 'history_expired') {
    toastInfo('事件历史已过期', '正在重新载入当前状态并恢复订阅。');
    if (touchesCurrent && gen === app.generation && app.problemId === pid) {
      await reloadAndReconnect('history_expired', gen);
    }
    return true;
  }

  if (err.status === 404) {
    toastError('题目或资源不存在', err.message || '可能已被删除。');
    if (touchesCurrent) await refreshCurrent({ force: true });
    return true;
  }

  if (err.status === 422) {
    toastError('请求无法完成', err.message || '内容未通过校验。');
    return false;
  }
  if (err.status === 413) {
    toastError('上传内容过大', err.message || '请减少文件数量或体积后重试。');
    return false;
  }
  if (err.status === 400 || err.status === 403 || err.status === 415) {
    toastError('请求未通过校验', err.message || '请检查输入后重试。');
    return false;
  }
  if (err.status === 0 || err.code === 'network_error' || err.code === 'timeout') {
    toastError(err.code === 'timeout' ? '请求超时' : '无法连接本地服务', err.message || '请确认 Baton 正在运行后重试。');
    checkHealthSoon();
    return false;
  }
  if (err.status >= 500) {
    toastError('服务端处理失败', err.message || '请稍后重试，并查看本地服务日志。');
    checkHealthSoon();
    return false;
  }
  toastError('操作失败', err.message || '请稍后重试。');
  return false;
}

async function runControl(action, opts) {
  const options = opts || {};
  const state = app.problem;
  if (!state || !state.problem) return { ok: false, error: new Error('当前没有选中的题目') };
  const p = state.problem;
  const pid = p.id;
  const extra = options.extra || {};
  const payload = { action, expected_control_version: p.control_version, ...extra };
  const scope = `control:${pid}:${action}`;
  const requestId = stableRequestId(scope, JSON.stringify(payload));
  const body = { request_id: requestId, ...payload };
  const meta = CONTROL_SUCCESS_META[action] || { title: '操作已提交', message: '' };
  return runAction(`control:${action}`, () => api.control(pid, body), {
    success: options.success || meta.title,
    successMessage: options.successMessage !== undefined ? options.successMessage : meta.message,
    context: 'control',
    idempotencyScope: scope,
  });
}

async function submitBudgetAdjustment(action) {
  const state = app.problem;
  if (!state || !state.problem) return;
  const p = state.problem;
  const budget = state.budget || {};
  const limits = budgetLimitParts(state);
  const costInput = byId('budget-cost');
  const timeInput = byId('budget-time');
  const errorEl = byId('budget-error');
  const fail = (message, focusEl) => {
    if (errorEl) errorEl.textContent = message;
    if (focusEl) {
      try { focusEl.focus({ preventScroll: true }); } catch { /* ignore */ }
    }
  };
  const costRaw = (costInput ? costInput.value : app.ui.budgetDraft.cost || '').trim();
  const timeRaw = (timeInput ? timeInput.value : app.ui.budgetDraft.time || '').trim();
  app.ui.budgetDraft = { cost: costRaw, time: timeRaw };
  if (limits.cost && !costRaw) {
    fail('费用上限已触发，请填写新的费用上限（必须高于当前已花费金额）。', costInput);
    return;
  }
  if (limits.time && !timeRaw) {
    fail('时间上限已触发，请填写新的时间上限（整数秒；调整后会从当前时刻重新计时）。', timeInput);
    return;
  }
  if (!costRaw && !timeRaw) {
    fail('请至少填写一项新的上限。', costInput || timeInput);
    return;
  }
  const spent = Number(budget.cost_spent_usd) || 0;
  const adjustment = {};
  if (costRaw) {
    const cost = Number(costRaw);
    if (!Number.isFinite(cost) || cost < 0) {
      fail('费用上限必须是非负数字。', costInput);
      return;
    }
    if (cost <= spent) {
      fail(`新的费用上限必须高于当前已花费 ${fmtCost(spent)}。`, costInput);
      return;
    }
    adjustment.max_cost_usd = Math.round(cost * 1e6) / 1e6;
  }
  if (timeRaw) {
    const time = Number(timeRaw);
    if (!Number.isFinite(time) || time < 1 || !Number.isInteger(time)) {
      fail('时间上限必须是大于 0 的整数秒。', timeInput);
      return;
    }
    adjustment.max_wall_seconds = time;
  }
  if (!Object.keys(adjustment).length) {
    fail('请至少填写一项新的上限。', costInput);
    return;
  }
  if (errorEl) errorEl.textContent = '';
  let successTitle = '已调整额度并重试';
  let successMessage = '预算/时间上限已更新，将从上次有效状态重新规划。';
  if (action === 'resume') {
    successTitle = '已调整额度并继续运行';
    successMessage = '预算/时间上限已更新，任务调度与决策将恢复。';
  } else if (action === 'restart') {
    successTitle = '已调整额度并重新启动';
    successMessage = '预算/时间上限已更新，本题已从停止状态恢复运行。';
  }
  const result = await runControl(action, {
    extra: { budget_adjustment: adjustment },
    success: successTitle,
    successMessage,
  });
  if (result.ok) {
    app.ui.budgetDraft = { cost: '', time: '' };
  } else if (result.error) {
    const el = byId('budget-error');
    if (el) el.textContent = result.error.message || '调整未生效，请检查额度后重试。';
  }
}

/* ------------------------------ 通用确认框 ------------------------------ */

function openConfirm(config) {
  const cfg = config || {};
  const opener = document.activeElement;
  setText(byId('confirm-title'), cfg.title || '请确认');
  setText(byId('confirm-message'), cfg.message || '');
  const detailEl = byId('confirm-detail');
  if (detailEl) {
    detailEl.textContent = cfg.detail || '';
    detailEl.hidden = !cfg.detail;
  }
  setModalError('confirm-error', '');
  const ok = byId('confirm-ok');
  if (!ok) return;
  const tone = cfg.tone || 'danger';
  const cls = tone === 'danger' ? 'btn btn-danger' : tone === 'warn' ? 'btn btn-warn' : 'btn btn-primary';
  ok.className = cls;
  ok.textContent = cfg.confirmLabel || '确认';
  ok.dataset.actionKey = cfg.actionKey || '';
  ok.dataset.baseDisabled = '0';
  ok.disabled = false;
  ok.removeAttribute('aria-disabled');
  ok.onclick = async () => {
    if (typeof cfg.onConfirm !== 'function') {
      closeModal({ force: true });
      return;
    }
    let result;
    try {
      result = await cfg.onConfirm();
    } catch (err) {
      console.error('Baton: 确认操作失败', err);
      result = { ok: false, error: err };
    }
    if (result && (result.ok || result.closeModal || result.skipped)) {
      closeModal({ force: true });
    } else if (result && result.error) {
      setModalError('confirm-error', result.error.message || '操作失败，请重试。');
    }
  };
  openModal('modal-confirm', { opener });
  syncBusyState();
}

function openStopConfirm() {
  const state = app.problem;
  if (!state) return;
  const avail = controlAvailability(state);
  if (!avail.canStop) {
    toastWarn('当前不能停止', controlReason('stop', state));
    return;
  }
  openConfirm({
    title: '停止本题？',
    message: '停止后，排队中的任务会被取消，运行中的任务会收到终止请求；停止生效后不会启动新工作。',
    detail: '已完成的报告、候选与快照会保留。停止完成后可以「重新启动」继续，或「结束本题」。',
    confirmLabel: '确认停止',
    tone: 'danger',
    actionKey: 'control:stop',
    onConfirm: () => runControl('stop', {
      success: '已请求停止',
      successMessage: '正在取消排队任务并请求终止运行中的任务。',
    }),
  });
}

/* ------------------------------ 更正目标 ------------------------------ */

function openTargetModal() {
  const state = app.problem;
  if (!state) return;
  const avail = controlAvailability(state);
  if (!avail.canTarget) {
    toastWarn('当前不能更正目标', controlReason('target', state));
    return;
  }
  const p = state.problem;
  byId('target-input').value = p.target || '';
  byId('target-force-redo').checked = false;
  setModalError('target-error', '');
  setText(byId('target-info'), `当前控制版本 v${p.control_version} · 目标修订 r${p.target_revision}。更正目标会创建新的目标修订并触发新一轮决策；旧报告与结论仍会保留。`);
  openModal('modal-target', { opener: document.activeElement });
  autoGrowTextarea(byId('target-input'));
}

async function handleTargetSubmit(event) {
  event.preventDefault();
  const state = app.problem;
  if (!state) return;
  if (app.busy.has('target')) return;
  const p = state.problem;
  const input = byId('target-input');
  const target = input.value.trim();
  const forceRedo = byId('target-force-redo').checked;
  if (!target) {
    setModalError('target-error', '请填写新的目标描述。');
    try { input.focus(); } catch { /* ignore */ }
    return;
  }
  if (target === String(p.target || '').trim() && !forceRedo) {
    setModalError('target-error', '新目标与当前目标相同。如只需重试，请使用「明确重试」；批量重做请勾选「同时明确重做」。');
    try { input.focus(); } catch { /* ignore */ }
    return;
  }
  setModalError('target-error', '');
  const pid = p.id;
  const scope = `target:${pid}`;
  const payload = { target, force_redo: forceRedo };
  const requestId = stableRequestId(scope, JSON.stringify(payload));
  const body = { request_id: requestId, ...payload };
  const result = await runAction('target', () => api.updateTarget(pid, body), {
    success: '目标已更正',
    successMessage: forceRedo
      ? '已创建新的目标修订，并将明确重做；旧报告与结论保留可追溯。'
      : '已创建新的目标修订；旧报告与结论保留可追溯。',
    context: 'target',
    idempotencyScope: scope,
  });
  if (result.ok || result.closeModal) {
    closeModal({ force: true });
  } else if (result.error) {
    setModalError('target-error', result.error.message || '目标更正失败，请重试。');
  }
}

/* ------------------------------ 结束本题 ------------------------------ */

function finishConfirmedCandidates(state) {
  return asArray(state.candidates).filter((c) => c && c.status === 'confirmed');
}

function buildFinishCandidates(state) {
  const wrap = byId('finish-candidates');
  const emptyHint = byId('finish-candidates-empty');
  if (!wrap) return;
  clearNode(wrap);
  const confirmed = finishConfirmedCandidates(state);
  if (emptyHint) emptyHint.hidden = confirmed.length > 0;
  for (const candidate of confirmed) {
    const checkbox = h('input', { type: 'checkbox', name: 'finish-candidate', value: candidate.id, checked: true });
    const metaBits = [];
    const materialChips = candidateMaterialChips(candidate, state);
    if (materialChips.length) metaBits.push(...materialChips);
    if (candidate.decided_at) metaBits.push(h('span', { text: `确认于 ${fmtDateTime(candidate.decided_at)}` }));
    if (candidate.stale_material) metaBits.push(badgeNode('旧材料候选', 'red'));
    const label = h('label', { class: 'finish-candidate' },
      checkbox,
      h('span', { class: 'min-w-0' },
        h('span', { class: 'fc-value', text: candidate.value || '（空候选值）' }),
        metaBits.length ? h('span', { class: 'fc-meta' }, metaBits) : null,
      ),
    );
    wrap.appendChild(label);
  }
}

function updateFinishForm() {
  const outcomeInput = document.querySelector('input[name="finish-outcome"]:checked');
  const outcome = outcomeInput ? outcomeInput.value : '';
  for (const card of $$('.choice-card', byId('modal-finish'))) {
    card.classList.toggle('is-selected', card.dataset.outcome === outcome);
  }
  const solvedFields = byId('finish-solved-fields');
  if (solvedFields) solvedFields.hidden = outcome !== 'solved';
  const submit = byId('finish-submit');
  const label = byId('finish-submit-label');
  if (submit) {
    if (outcome === 'solved') {
      submit.className = 'btn btn-success';
      if (label) label.textContent = '确认已解决并结束';
    } else if (outcome === 'ended') {
      submit.className = 'btn btn-danger';
      if (label) label.textContent = '确认未解决结束';
    } else {
      submit.className = 'btn btn-success';
      if (label) label.textContent = '请先选择结束方式';
    }
  }
}

function openFinishModal() {
  const state = app.problem;
  if (!state) return;
  const avail = controlAvailability(state);
  if (!avail.canFinish) {
    toastWarn('当前不能结束本题', controlReason('finish', state));
    return;
  }
  const p = state.problem;
  const opener = document.activeElement;
  setModalError('finish-error', '');
  setText(byId('finish-info'), `当前状态：${problemStatusMeta(p.status).label} · 控制版本 v${p.control_version} · 目标修订 r${p.target_revision}。结束是终态操作：之后不能继续追问、重试任务或恢复快照；所有记录仍会保留。`);
  const form = byId('finish-form');
  for (const radio of $$('input[name="finish-outcome"]', form)) radio.checked = false;
  byId('finish-evidence').value = '';
  byId('finish-note').value = '';
  buildFinishCandidates(state);
  updateFinishForm();
  openModal('modal-finish', { opener, focusSelector: '#finish-outcome-solved' });
  syncBusyState();
}

async function handleFinishSubmit(event) {
  event.preventDefault();
  const state = app.problem;
  if (!state) return;
  if (app.busy.has('control:finish')) return;
  const p = state.problem;
  const outcomeInput = document.querySelector('input[name="finish-outcome"]:checked');
  const outcome = outcomeInput ? outcomeInput.value : '';
  if (outcome !== 'solved' && outcome !== 'ended') {
    setModalError('finish-error', '请先选择结束方式：已确认解决，或未解决结束。');
    try { byId('finish-outcome-solved').focus(); } catch { /* ignore */ }
    return;
  }
  const note = byId('finish-note').value.trim();
  const evidence = byId('finish-evidence').value.trim();
  const selectedCandidates = $$('input[name="finish-candidate"]:checked').map((el) => el.value).filter(Boolean);
  if (outcome === 'solved' && !evidence && !selectedCandidates.length) {
    setModalError('finish-error', '已确认解决必须保留依据：请填写确认依据，或勾选至少一个已确认候选。');
    try { byId('finish-evidence').focus(); } catch { /* ignore */ }
    return;
  }
  setModalError('finish-error', '');
  const pid = p.id;
  const solved = outcome === 'solved';
  const payload = {
    action: 'finish',
    expected_control_version: p.control_version,
    solved,
    candidate_ids: solved ? selectedCandidates : [],
  };
  if (note) payload.note = note;
  if (solved && evidence) payload.evidence = evidence;
  const scope = `finish:${pid}`;
  const requestId = stableRequestId(scope, JSON.stringify(payload));
  const body = { request_id: requestId, ...payload };
  const result = await runAction('control:finish', () => api.control(pid, body), {
    success: solved ? '已确认解决，本题已结束' : '本题已结束（未解决）',
    successMessage: solved
      ? '确认依据与已确认候选已随完成记录保留；后续不能再追问或派发任务。'
      : '题目已停止，不声明已解决；所有记录仍可查看。',
    context: 'finish',
    idempotencyScope: scope,
  });
  if (result.ok || result.closeModal) {
    closeModal({ force: true });
  } else if (result.error) {
    setModalError('finish-error', result.error.message || '结束操作失败，请重试。');
  }
}

/* ------------------------------ 补充材料 ------------------------------ */

const NEW_PROBLEM_PICKER = {
  filesKey: 'newProblemFiles',
  dropzoneId: 'np-dropzone',
  inputId: 'np-files',
  listId: 'np-file-list',
  summaryId: 'np-file-summary',
  limitsId: 'np-file-limits',
};

const MATERIAL_PICKER = {
  filesKey: 'materialFiles',
  dropzoneId: 'material-dropzone',
  inputId: 'material-files',
  listId: 'material-file-list',
  summaryId: 'material-file-summary',
  limitsId: 'material-limits',
};

function resetNewProblemForm() {
  byId('np-target').value = '';
  byId('np-title').value = '';
  byId('np-private-markers').value = '';
  byId('np-allow-external').checked = false;
  byId('np-max-cost').value = '';
  byId('np-max-wall').value = '';
  setModalError('np-error', '');
  app.ui.newProblemFiles = [];
  const input = byId('np-files');
  if (input) input.value = '';
  updateFilePickerUI(NEW_PROBLEM_PICKER);
}

function openNewProblemModal() {
  closeSidebar();
  resetNewProblemForm();
  openModal('modal-new-problem', { opener: document.activeElement });
  updateFilePickerUI(NEW_PROBLEM_PICKER);
}

function materialContextText(groups, items) {
  const list = asArray(groups).filter(Boolean);
  if (!list.length) {
    return '补充材料会登记为新的材料版本；同名旧版本不会被覆盖。等待材料或等待补充的任务会自动重新评估，未使用该材料的已有结果不受影响。';
  }
  const parts = list.map((group) => {
    const sha = group.expected_sha256 || null;
    const tasks = asArray(group.task_titles).filter(Boolean);
    const taskText = tasks.length ? `；受影响任务：${tasks.join('、')}` : '';
    return `${group.name || '未知附件'}${sha ? `（期望 sha256 ${sha}）` : ''}${taskText}`;
  });
  const suffix = '补交后只会重新评估受影响的任务；同名但内容不同的旧版本不会被覆盖。';
  const extra = asArray(items).length && !list.some((g) => g.expected_sha256) ? ' 请核对缺失提示中的期望哈希。' : '';
  return `补齐缺失材料：${parts.join('；')}。${suffix}${extra}`;
}

function openMaterialModal(opts) {
  const options = opts || {};
  const state = app.problem;
  if (!state) return;
  const avail = controlAvailability(state);
  if (!avail.canMaterials) {
    toastWarn('当前无法补充材料', '本题已结束，不能再补充材料。');
    return;
  }
  const opener = document.activeElement;
  app.ui.materialFiles = [];
  const input = byId('material-files');
  if (input) input.value = '';
  byId('material-allow-external').checked = false;
  setModalError('material-error', '');
  let groups = [];
  if (Array.isArray(options.missingGroups)) groups = options.missingGroups;
  else if (options.missingGroup) groups = [options.missingGroup];
  setText(byId('material-context'), materialContextText(groups, options.missingItems || []));
  updateFilePickerUI(MATERIAL_PICKER);
  openModal('modal-material', { opener, focusSelector: '#material-files' });
}

async function handleMaterialSubmit(event) {
  event.preventDefault();
  const state = app.problem;
  if (!state) return;
  if (app.busy.has('material')) return;
  const files = app.ui.materialFiles || [];
  const limitError = validateSelectedFiles(files, { required: true });
  if (limitError) {
    setModalError('material-error', limitError);
    try { byId('material-files').focus(); } catch { /* ignore */ }
    return;
  }
  setModalError('material-error', '');
  const p = state.problem;
  const pid = p.id;
  const allowExternal = byId('material-allow-external').checked;
  const statusBefore = p.status;
  const scope = `material:${pid}`;
  const sig = JSON.stringify({ files: filesSignature(files), allowExternal });
  const requestId = stableRequestId(scope, sig);
  const formData = new FormData();
  formData.append('request_id', requestId);
  formData.append('allow_external', allowExternal ? 'true' : 'false');
  for (const file of files) formData.append('files', file, file.name);
  let successMessage = '新材料已登记为新版本；受影响的任务会重新评估。';
  if (statusBefore === 'stopped') successMessage = '题目已停止，新材料已保存；重新启动后生效。';
  else if (statusBefore === 'stopping') successMessage = '正在停止，材料已保存；重新启动后生效。';
  else if (statusBefore === 'waiting_user') successMessage = '材料已上传；如已满足缺件，受影响的任务会自动重新评估并恢复运行。';
  const result = await runAction('material', () => api.addMaterials(pid, formData), {
    success: '材料已上传',
    successMessage,
    context: 'material',
    idempotencyScope: scope,
  });
  if (result.ok || result.closeModal) {
    closeModal({ force: true });
    app.ui.materialFiles = [];
    const input = byId('material-files');
    if (input) input.value = '';
  } else if (result.error) {
    setModalError('material-error', result.error.message || '材料上传失败，请重试。');
  }
}

/* ------------------------------ 新建题目 ------------------------------ */

async function handleNewProblemSubmit(event) {
  event.preventDefault();
  if (app.busy.has('create')) return;
  const targetInput = byId('np-target');
  const target = targetInput.value.trim();
  if (!target) {
    setModalError('np-error', '请填写题目目标。');
    try { targetInput.focus(); } catch { /* ignore */ }
    return;
  }
  const files = app.ui.newProblemFiles || [];
  const limitError = validateSelectedFiles(files, { required: false });
  if (limitError) {
    setModalError('np-error', limitError);
    return;
  }
  const costRaw = byId('np-max-cost').value.trim();
  const wallRaw = byId('np-max-wall').value.trim();
  let maxCost = null;
  let maxWall = null;
  if (costRaw !== '') {
    maxCost = Number(costRaw);
    if (!Number.isFinite(maxCost) || maxCost <= 0) {
      setModalError('np-error', '费用上限必须是大于 0 的数字；留空表示不设上限。');
      try { byId('np-max-cost').focus(); } catch { /* ignore */ }
      return;
    }
  }
  if (wallRaw !== '') {
    maxWall = Number(wallRaw);
    if (!Number.isFinite(maxWall) || maxWall < 1 || !Number.isInteger(maxWall)) {
      setModalError('np-error', '时间上限必须是大于 0 的整数秒；留空表示不设上限。');
      try { byId('np-max-wall').focus(); } catch { /* ignore */ }
      return;
    }
  }
  setModalError('np-error', '');
  const title = byId('np-title').value.trim();
  const markers = parsePrivateMarkers(byId('np-private-markers').value);
  const allowExternal = byId('np-allow-external').checked;
  const sig = JSON.stringify({
    target,
    title,
    markers,
    allowExternal,
    files: filesSignature(files),
    maxCost,
    maxWall,
  });
  const scope = 'create';
  const requestId = stableRequestId(scope, sig);
  const formData = new FormData();
  formData.append('target', target);
  if (title) formData.append('title', title);
  formData.append('request_id', requestId);
  formData.append('private_markers', JSON.stringify(markers));
  formData.append('allow_external', allowExternal ? 'true' : 'false');
  for (const file of files) formData.append('files', file, file.name);
  if (maxCost !== null) formData.append('max_cost_usd', String(maxCost));
  if (maxWall !== null) formData.append('max_wall_seconds', String(maxWall));
  const result = await runAction('create', () => api.createProblem(formData), {
    applyResultState: false,
    context: 'create',
    idempotencyScope: scope,
  });
  if (!result.ok) {
    setModalError('np-error', (result.error && result.error.message) || '创建失败，请重试。');
    return;
  }
  const data = result.data || {};
  if (!data.problem_id) {
    setModalError('np-error', '服务未返回题目编号，请刷新后重试。');
    return;
  }
  closeModal({ force: true });
  resetNewProblemForm();
  const replayed = data.replayed === true;
  toastSuccess(replayed ? '已复用已有题目' : '题目已创建', replayed
    ? '相同请求已处理过，没有重复创建题目；已为您打开对应题目。'
    : '已选中新题目；刷新页面不会重复派发任务。');
  await loadProblems({ quiet: true });
  await selectProblem(data.problem_id, { updateHash: true });
}

/* ------------------------------ 快照详情与恢复 ------------------------------ */

function snapshotStatusMeta(status) {
  const map = {
    ready: { label: '就绪', tone: 'green' },
    pending: { label: '写入中', tone: 'amber' },
    invalid: { label: '无效', tone: 'red' },
    failed: { label: '写入失败', tone: 'red' },
  };
  return map[status] || { label: status || '未知', tone: 'gray' };
}

function renderSnapshotMeta(snapshot) {
  const wrap = byId('snapshot-meta');
  if (!wrap) return;
  clearNode(wrap);
  const statusMeta = snapshotStatusMeta(snapshot.status);
  const rows = [
    ['快照 ID', h('span', { class: 'inline-flex' }, h('span', { class: 'mono', text: snapshot.id }), copyButton(snapshot.id, '快照 ID'))],
    ['任务 / 尝试', h('span', null,
      h('span', { class: 'mono', text: shortId(snapshot.task_id, 14) }),
      h('span', { text: ` · 第 ${snapshot.attempt_no} 次尝试 ` }),
      h('span', { class: 'mono', text: shortId(snapshot.attempt_id, 14) }),
      copyButton(snapshot.task_id, '任务 ID'),
    )],
    ['状态', h('span', null, badgeNode(statusMeta.label, statusMeta.tone), ' ', badgeNode(snapshot.recoverable ? '可恢复' : '不可恢复', snapshot.recoverable ? 'green' : 'red'))],
    ['文件', h('span', { text: `${Number(snapshot.file_count) || 0} 个文件 · ${fmtBytes(snapshot.total_bytes)}` })],
    ['创建时间', timeNode(snapshot.created_at)],
    ['清单路径', h('span', null, h('span', { class: 'mono wrap-anywhere', text: snapshot.manifest_path || '—' }), snapshot.manifest_path ? copyButton(snapshot.manifest_path, '清单路径') : null)],
  ];
  const versions = asArray(snapshot.material_versions);
  if (versions.length) {
    rows.push(['材料版本', h('span', { class: 'missing-chips' }, versions.map((id) => {
      const material = materialById(app.problem, id);
      return h('span', { class: 'chip', attrs: { title: id } }, material ? `${material.filename} v${material.version_no}` : shortId(id, 12));
    }))]);
  }
  for (const [key, value] of rows) {
    wrap.appendChild(h('div', { class: 'kv' },
      h('span', { class: 'k', text: key }),
      h('span', { class: 'v' }, value),
    ));
  }
}

function renderSnapshotFiles(files) {
  const body = byId('snapshot-body');
  if (!body) return;
  clearNode(body);
  const list = asArray(files);
  if (!list.length) {
    body.appendChild(h('div', { class: 'snapshot-empty', text: '快照清单中没有文件。' }));
    return;
  }
  const head = h('div', { class: 'detail-subhead' }, svgIcon('file'), h('span', { text: `快照文件（${list.length}）` }));
  body.appendChild(head);
  for (const file of list) {
    if (!file) continue;
    body.appendChild(h('div', { class: 'snapshot-file' },
      h('span', { class: 'sf-path', text: file.path || '（未知路径）' }),
      h('span', { class: 'sf-size', text: fmtBytes(file.size) }),
      h('span', { class: 'sf-sha', attrs: { title: file.sha256 || '' }, text: `sha256 ${shortHash(file.sha256, 16)}` }),
      copyButton(file.sha256 || '', '文件哈希'),
    ));
  }
}

async function openSnapshotModal(taskId, snapshotId, opener) {
  const state = app.problem;
  if (!state || !taskId || !snapshotId) return;
  const pid = state.problem.id;
  const token = app.ui.snapshot.token + 1;
  app.ui.snapshot = { taskId, snapshotId, snapshot: null, token };
  setModalError('snapshot-error', '');
  clearNode(byId('snapshot-meta'));
  clearNode(byId('snapshot-body'));
  byId('snapshot-body').appendChild(h('div', { class: 'snapshot-empty' },
    h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }),
    h('span', { text: ' 正在读取快照详情…' }),
  ));
  const restoreBtn = byId('snapshot-restore');
  if (restoreBtn) {
    restoreBtn.hidden = true;
    restoreBtn.dataset.actionKey = '';
    restoreBtn.disabled = true;
    restoreBtn.onclick = null;
  }
  openModal('modal-snapshot', { opener: opener || document.activeElement });
  try {
    const data = await api.getSnapshot(pid, snapshotId);
    if (app.ui.snapshot.token !== token || app.problemId !== pid || app.modal.id !== 'modal-snapshot') return;
    const snapshot = data && data.snapshot ? data.snapshot : null;
    if (!snapshot) throw new ApiError(0, 'invalid_response', '快照详情为空。');
    app.ui.snapshot.snapshot = snapshot;
    const snapTaskId = snapshot.task_id || taskId;
    app.ui.snapshot.taskId = snapTaskId;
    renderSnapshotMeta(snapshot);
    renderSnapshotFiles(data.files || []);
    if (restoreBtn) {
      if (!snapshot.recoverable) {
        restoreBtn.hidden = true;
        byId('snapshot-body').appendChild(h('div', { class: 'fp-error' },
          svgIcon('alert-triangle'),
          h('span', { text: '该快照不可恢复（可能未写完或已失效），不会用于恢复。请选择其他有效快照或重试任务。' }),
        ));
        return;
      }
      const task = asArray(app.problem.tasks).find((t) => t.id === snapTaskId) || null;
      const avail = snapshotRestoreAvailability(task, app.problem);
      restoreBtn.hidden = false;
      restoreBtn.dataset.actionKey = `restore:${snapTaskId}:${snapshotId}`;
      restoreBtn.dataset.baseDisabled = avail.allowed ? '0' : '1';
      restoreBtn.title = avail.allowed ? avail.reason : avail.reason;
      restoreBtn.onclick = () => { void restoreFromSnapshotModal(); };
      setBaseDisabled(restoreBtn, !avail.allowed);
      syncBusyState();
    }
  } catch (err) {
    if (app.ui.snapshot.token !== token || app.problemId !== pid || app.modal.id !== 'modal-snapshot') return;
    const body = byId('snapshot-body');
    clearNode(body);
    body.appendChild(h('div', { class: 'snapshot-empty', text: '无法读取快照详情。' }));
    setModalError('snapshot-error', err && err.message ? err.message : '无法读取快照详情。');
  }
}

async function restoreFromSnapshotModal() {
  const snap = app.ui.snapshot;
  const state = app.problem;
  if (!state || !snap.taskId || !snap.snapshotId) return;
  const task = asArray(state.tasks).find((t) => t.id === snap.taskId) || null;
  const avail = snapshotRestoreAvailability(task, state);
  if (!avail.allowed) {
    setModalError('snapshot-error', avail.reason);
    return;
  }
  setModalError('snapshot-error', '');
  const result = await restoreSnapshotTask(snap.taskId, snap.snapshotId);
  if (result.ok || result.closeModal) {
    closeModal({ force: true });
  } else if (result.error) {
    setModalError('snapshot-error', result.error.message || '恢复失败，请稍后重试。');
  }
}

/* ------------------------------ 候选、任务、快照恢复操作 ------------------------------ */

async function decideCandidate(candidateId, action) {
  const state = app.problem;
  if (!state || !candidateId) return;
  const now = Date.now();
  const last = app.ui.candidateClickAt.get(candidateId) || 0;
  if (now - last < CANDIDATE_CLICK_DEBOUNCE_MS) return;
  app.ui.candidateClickAt.set(candidateId, now);
  const key = `candidate:${candidateId}`;
  if (app.busy.has(key)) return;
  if (action !== 'confirm' && action !== 'exclude') return;
  const pid = state.problem.id;
  const scope = `candidate:${pid}:${candidateId}`;
  const payload = { action };
  const requestId = stableRequestId(scope, JSON.stringify(payload));
  const body = { request_id: requestId, action };
  const confirm = action === 'confirm';
  await runAction(key, () => api.decideCandidate(pid, candidateId, body), {
    success: confirm ? '候选已确认' : '候选已排除',
    successMessage: confirm
      ? '已记录人工确认；不会自动提交 Flag，也不会结束本题。'
      : '排除只影响该候选；同一候选的重复事件不会再次提醒，其他候选不受影响。',
    context: 'candidate',
    idempotencyScope: scope,
  });
}

async function retryTask(taskId) {
  const state = app.problem;
  if (!state || !taskId) return { ok: false };
  const task = asArray(state.tasks).find((t) => t.id === taskId) || null;
  const avail = taskRetryAvailability(task, state);
  if (!avail.allowed) {
    toastWarn('当前不能重试任务', avail.reason);
    return { ok: false };
  }
  const p = state.problem;
  const pid = p.id;
  const scope = `task-retry:${pid}:${taskId}`;
  const payload = { expected_control_version: p.control_version };
  const requestId = stableRequestId(scope, JSON.stringify(payload));
  const body = { request_id: requestId, ...payload };
  return runAction(`task-retry:${taskId}`, () => api.retryTask(pid, taskId, body), {
    success: '已请求重试任务',
    successMessage: '将在保留旧记录与报告的前提下创建新的尝试；旧报告仅作追溯。',
    context: 'task-retry',
    idempotencyScope: scope,
  });
}

async function restoreSnapshotTask(taskId, snapshotId) {
  const state = app.problem;
  if (!state || !taskId || !snapshotId) return { ok: false };
  const task = asArray(state.tasks).find((t) => t.id === taskId) || null;
  const avail = snapshotRestoreAvailability(task, state);
  if (!avail.allowed) {
    toastWarn('当前不能从快照恢复', avail.reason);
    return { ok: false, error: new Error(avail.reason) };
  }
  const p = state.problem;
  const pid = p.id;
  const statusBefore = p.status;
  const scope = `restore:${pid}:${taskId}:${snapshotId}`;
  const payload = { expected_control_version: p.control_version };
  const requestId = stableRequestId(scope, JSON.stringify(payload));
  const body = { request_id: requestId, ...payload };
  return runAction(`restore:${taskId}:${snapshotId}`, () => api.restoreSnapshot(pid, snapshotId, body), {
    success: '已从快照恢复任务',
    successMessage: statusBefore === 'stopped'
      ? '沿用原任务编号创建了新尝试；本题已自动重新启动，等待执行。'
      : '沿用原任务编号创建了新尝试；旧报告仅作追溯，不会覆盖新结果。',
    context: 'restore',
    idempotencyScope: scope,
  });
}

/* ------------------------------ 追问 ------------------------------ */

async function handleFollowupSubmit(event) {
  event.preventDefault();
  const state = app.problem;
  if (!state) return;
  const status = state.problem.status;
  if (FOLLOWUP_LOCKED.has(status)) {
    toastWarn('当前无法发送追问', followupLockedMessage(status));
    return;
  }
  if (app.busy.has('followup')) return;
  const input = byId('followup-input');
  const content = input.value.trim();
  if (!content) {
    toastWarn('请输入追问内容', '在输入框中写下补充信息、澄清或问题。');
    try { input.focus(); } catch { /* ignore */ }
    return;
  }
  const forceRedo = byId('followup-force-redo').checked;
  const grantRetry = forceRedo || byId('followup-grant-retry').checked;
  const p = state.problem;
  const pid = p.id;
  const scope = `followup:${pid}`;
  const payload = { content, force_redo: forceRedo, grant_retry: grantRetry };
  const requestId = stableRequestId(scope, JSON.stringify(payload));
  const body = { request_id: requestId, ...payload };
  const result = await runAction('followup', () => api.sendMessage(pid, body), {
    success: forceRedo ? '追问已发送，将明确重做' : '追问已发送',
    successMessage: forceRedo
      ? '已保留旧结论并创建新运行；旧记录仍可追溯。'
      : '协作代理会在下一轮决策中读取这条消息。',
    context: 'message',
    idempotencyScope: scope,
  });
  if (result.ok) {
    input.value = '';
    autoGrowTextarea(input);
    byId('followup-force-redo').checked = false;
    byId('followup-grant-retry').checked = false;
    app.ui.followupAutoGrant = false;
    updateFollowupControls();
    try { input.focus({ preventScroll: true }); } catch { /* ignore */ }
  }
}

function onForceRedoChange() {
  const forceRedo = byId('followup-force-redo');
  const grantRetry = byId('followup-grant-retry');
  if (!forceRedo || !grantRetry) return;
  if (forceRedo.checked) {
    app.ui.followupAutoGrant = !grantRetry.checked;
    grantRetry.checked = true;
  } else if (app.ui.followupAutoGrant) {
    grantRetry.checked = false;
    app.ui.followupAutoGrant = false;
  }
  updateFollowupControls();
}

/* ------------------------------ 移动端侧栏 ------------------------------ */

function openSidebar() {
  if (window.matchMedia('(min-width: 1024px)').matches) return;
  app.ui.sidebarOpen = true;
  document.body.classList.add('sidebar-open');
  const backdrop = byId('sidebar-backdrop');
  if (backdrop) backdrop.hidden = false;
  const btn = byId('menu-btn');
  if (btn) btn.setAttribute('aria-expanded', 'true');
  const sidebar = byId('sidebar');
  const target = sidebar ? sidebar.querySelector('button, a[href], [tabindex]') : null;
  if (target) {
    setTimeout(() => {
      if (app.ui.sidebarOpen) {
        try { target.focus({ preventScroll: true }); } catch { /* ignore */ }
      }
    }, 80);
  }
}

function closeSidebar() {
  const wasOpen = app.ui.sidebarOpen;
  app.ui.sidebarOpen = false;
  document.body.classList.remove('sidebar-open');
  const backdrop = byId('sidebar-backdrop');
  if (backdrop) backdrop.hidden = true;
  const btn = byId('menu-btn');
  if (btn) btn.setAttribute('aria-expanded', 'false');
  if (wasOpen) {
    const menu = byId('menu-btn');
    if (menu && window.matchMedia('(max-width: 1023px)').matches) {
      try { menu.focus({ preventScroll: true }); } catch { /* ignore */ }
    }
  }
}

/* ==========================================================================
 * 8. 启动与全局事件绑定
 * ========================================================================== */

function bindStaticEvents() {
  const refreshBtn = byId('refresh-problems-btn');
  if (refreshBtn) {
    refreshBtn.dataset.actionKey = 'problems-refresh';
    refreshBtn.addEventListener('click', () => { void refreshProblems(true); });
  }
  const newBtn = byId('new-problem-btn');
  if (newBtn) newBtn.addEventListener('click', openNewProblemModal);
  const emptyNewBtn = byId('empty-new-btn');
  if (emptyNewBtn) emptyNewBtn.addEventListener('click', openNewProblemModal);
  const emptyRetryBtn = byId('empty-retry-btn');
  if (emptyRetryBtn) emptyRetryBtn.addEventListener('click', () => { void retryConnection(); });
  const errorRetryBtn = byId('error-retry-btn');
  if (errorRetryBtn) errorRetryBtn.addEventListener('click', retrySelectedProblem);
  const errorHomeBtn = byId('error-home-btn');
  if (errorHomeBtn) errorHomeBtn.addEventListener('click', () => clearSelection({ updateHash: true }));
  const menuBtn = byId('menu-btn');
  if (menuBtn) menuBtn.addEventListener('click', openSidebar);
  const backdrop = byId('sidebar-backdrop');
  if (backdrop) backdrop.addEventListener('click', closeSidebar);

  const modalRoot = byId('modal-root');
  if (modalRoot) {
    modalRoot.addEventListener('click', (event) => {
      const target = event.target;
      if (target && typeof target.closest === 'function' && target.closest('[data-modal-close]')) {
        requestCloseModal();
      }
    });
  }

  const workspace = byId('workspace');
  if (workspace) {
    workspace.addEventListener('click', (event) => {
      const target = event.target;
      if (!target || typeof target.closest !== 'function') return;
      const summary = target.closest('summary');
      if (!summary) return;
      const details = summary.parentElement;
      if (!details || details.tagName !== 'DETAILS') return;
      const key = details.dataset.uiKey;
      if (!key) return;
      // 原生 toggle 在 click 之后发生，这里按即将切换到的状态记录。
      if (details.open) app.ui.open.delete(key);
      else app.ui.open.add(key);
    });
  }

  const followupForm = byId('followup-form');
  if (followupForm) followupForm.addEventListener('submit', (event) => { void handleFollowupSubmit(event); });
  const followupInput = byId('followup-input');
  if (followupInput) {
    followupInput.addEventListener('input', () => autoGrowTextarea(followupInput));
  }
  const forceRedo = byId('followup-force-redo');
  if (forceRedo) forceRedo.addEventListener('change', onForceRedoChange);
  const grantRetry = byId('followup-grant-retry');
  if (grantRetry) grantRetry.addEventListener('change', updateFollowupControls);

  const newProblemForm = byId('new-problem-form');
  if (newProblemForm) newProblemForm.addEventListener('submit', (event) => { void handleNewProblemSubmit(event); });
  const targetForm = byId('target-form');
  if (targetForm) targetForm.addEventListener('submit', (event) => { void handleTargetSubmit(event); });
  const finishForm = byId('finish-form');
  if (finishForm) {
    finishForm.addEventListener('submit', (event) => { void handleFinishSubmit(event); });
    finishForm.addEventListener('change', (event) => {
      if (event.target && event.target.name === 'finish-outcome') updateFinishForm();
    });
  }
  const materialForm = byId('material-form');
  if (materialForm) materialForm.addEventListener('submit', (event) => { void handleMaterialSubmit(event); });

  setupFilePicker(NEW_PROBLEM_PICKER);
  setupFilePicker(MATERIAL_PICKER);
  updateFilePickerUI(NEW_PROBLEM_PICKER);
  updateFilePickerUI(MATERIAL_PICKER);

  document.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      if (app.modal.id) {
        event.preventDefault();
        requestCloseModal();
        return;
      }
      if (app.ui.sidebarOpen) {
        event.preventDefault();
        closeSidebar();
        return;
      }
      return;
    }
    if (event.key === 'Tab' && app.modal.id) {
      trapFocus(event);
      return;
    }
    if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)) {
      const t = event.target;
      if (t && t.id === 'followup-input') {
        event.preventDefault();
        if (followupForm) {
          if (typeof followupForm.requestSubmit === 'function') followupForm.requestSubmit();
          else followupForm.dispatchEvent(new Event('submit', { cancelable: true, bubbles: true }));
        }
      }
    }
  });

  window.addEventListener('hashchange', onHashChange);
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) void onPageResume();
  });
  window.addEventListener('focus', () => { void onPageResume(); });
  window.addEventListener('online', () => {
    toastInfo('网络已恢复', '正在检查本地服务与事件连接…');
    void onPageResume();
  });
  window.addEventListener('offline', () => {
    toastWarn('网络已断开', '本地服务可能暂时不可用；恢复后会自动重连并补取事件。');
    if (app.problemId && app.problem) {
      // Chromium may keep an already-open SSE socket alive briefly while the
      // browser is offline. Close it proactively so the header reflects the
      // disconnect and the `online` handler reconnects from the last seq.
      closeEventSourceOnly();
      app.sseState = 'reconnecting';
      app.streamHadError = true;
      updateConnectionUi();
    }
  });
  window.addEventListener('resize', () => {
    if (window.matchMedia('(min-width: 1024px)').matches && app.ui.sidebarOpen) closeSidebar();
  });
  setInterval(() => {
    if (!document.hidden && app.booted) void loadHealth();
  }, 30000);
}

function startApp() {
  bindStaticEvents();
  updateFollowupControls();
  void boot();
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', startApp, { once: true });
} else {
  startApp();
}
