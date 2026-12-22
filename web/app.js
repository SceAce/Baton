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
const UPLOAD_TIMEOUT_MS = 30 * 60 * 1000;

const PROBLEM_STATUS_META = {
  running: { label: '运行中', tone: 'green', live: true },
  paused: { label: '已暂停', tone: 'amber', live: false },
  stopping: { label: '停止中', tone: 'amber', live: true },
  stopped: { label: '已停止', tone: 'gray', live: false },
  waiting_user: { label: '等待处理', tone: 'cyan', live: false },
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

const WAITING_ICON = {
  missing_material: 'layers',
  awaiting_user: 'chat',
  need_clarification: 'chat',
  model_invalid: 'alert-triangle',
  model_error: 'alert-triangle',
  unconfigured: 'alert-triangle',
  budget_limit: 'dollar',
  time_limit: 'clock',
  blocked: 'alert-triangle',
  no_progress: 'history',
};

const WAITING_BANNER_CLASS = {
  red: 'banner-danger',
  amber: 'banner-warn',
  blue: 'banner-info',
  violet: 'banner-violet',
  cyan: 'banner-info',
  green: 'banner-success',
  gray: 'banner-neutral',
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
  custom: { label: '自定义工具', tone: 'teal' },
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
  report: { label: '报告指纹', tone: 'violet' },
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

function waitingReasonCode(waitingReason) {
  if (!waitingReason) return null;
  if (typeof waitingReason === 'string') return waitingReason.trim() || null;
  if (typeof waitingReason === 'object' && waitingReason.code !== null && waitingReason.code !== undefined) {
    const code = String(waitingReason.code).trim();
    return code || null;
  }
  return null;
}

function waitingReasonMeta(code, fallbackLabel) {
  if (!code) return { label: fallbackLabel || '等待处理', tone: 'cyan' };
  if (Object.prototype.hasOwnProperty.call(WAITING_META, code)) return WAITING_META[code];
  return { label: fallbackLabel || '等待处理', tone: 'gray' };
}

function problemStatusMeta(status, waitingReason) {
  if (status === 'waiting_user') {
    const code = waitingReasonCode(waitingReason);
    if (code) return waitingReasonMeta(code, '等待处理');
    return { label: '等待处理', tone: 'cyan', live: false };
  }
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

function serverNowMs() {
  const offset = app && Number.isFinite(app.clockOffsetMs) ? app.clockOffsetMs : 0;
  return Date.now() + offset;
}

function syncServerClock(state) {
  const raw = state && state.server_time;
  if (raw === null || raw === undefined || raw === '') return;
  let ms = null;
  if (typeof raw === 'number' && Number.isFinite(raw)) {
    ms = raw > 1e12 ? raw : raw * 1000;
  } else {
    const d = parseDate(raw);
    if (d) ms = d.getTime();
  }
  if (ms === null) return;
  app.clockOffsetMs = ms - Date.now();
}

function relativeTimeAt(value, nowMs) {
  const d = parseDate(value);
  if (!d) return value ? String(value) : '—';
  const now = Number.isFinite(nowMs) ? nowMs : serverNowMs();
  const diff = now - d.getTime();
  if (diff < 0) return fmtShortTime(value);
  const sec = Math.floor(diff / 1000);
  if (sec < 60) return '刚刚';
  const min = Math.floor(sec / 60);
  if (min < 60) return `${min} 分钟前`;
  const hour = Math.floor(min / 60);
  if (hour < 24) return `${hour} 小时前`;
  const day = Math.floor(hour / 24);
  if (day < 30) return `${day} 天前`;
  return fmtShortTime(value);
}

function relativeTime(value) {
  return relativeTimeAt(value, serverNowMs());
}

function timeNode(value, opts) {
  const options = opts || {};
  const d = parseDate(value);
  const text = options.relative ? relativeTime(value) : options.short ? fmtShortTime(value) : fmtDateTime(value);
  const attrs = d ? { datetime: d.toISOString(), title: fmtDateTime(value) } : { title: value ? String(value) : '' };
  if (d && options.relative) attrs['data-live-relative'] = d.toISOString();
  return h('time', { class: options.className || '', attrs }, text);
}

function fmtLiveClock(seconds) {
  const n = Number(seconds);
  if (!Number.isFinite(n)) return '00:00';
  const total = Math.floor(Math.max(0, n));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return h > 0 ? `${h}:${pad2(m)}:${pad2(s)}` : `${pad2(m)}:${pad2(s)}`;
}

function fmtLiveClockTenths(seconds) {
  const n = Number(seconds);
  if (!Number.isFinite(n)) return '00:00.0';
  const totalTenths = Math.floor(Math.max(0, n) * 10);
  const tenth = totalTenths % 10;
  const total = Math.floor(totalTenths / 10);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return h > 0 ? `${h}:${pad2(m)}:${pad2(s)}.${tenth}` : `${pad2(m)}:${pad2(s)}.${tenth}`;
}

function fmtMilestoneOffset(ms) {
  const n = Number(ms);
  if (!Number.isFinite(n)) return '—';
  const totalTenths = Math.floor(Math.max(0, n) / 100);
  const tenth = totalTenths % 10;
  const total = Math.floor(totalTenths / 10);
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  const body = h > 0 ? `${h}:${pad2(m)}:${pad2(s)}.${tenth}` : `${pad2(m)}:${pad2(s)}.${tenth}`;
  return `+${body}`;
}

function fmtLocalClock(value) {
  const d = parseDate(value);
  if (!d) return '—';
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

function liveElapsedNode(startValue, opts) {
  const o = opts || {};
  const start = parseDate(startValue);
  if (!start) {
    return h('span', { class: o.className ? `live-elapsed ${o.className}` : 'live-elapsed', text: o.fallback || '—' });
  }
  const end = o.end ? parseDate(o.end) : null;
  const attrs = {
    class: o.className ? `live-elapsed ${o.className}` : 'live-elapsed',
    'data-live-start': start.toISOString(),
    'data-live-mode': 'elapsed',
    title: end ? `开始 ${fmtDateTime(start)} · 冻结于 ${fmtDateTime(end)}` : `开始 ${fmtDateTime(start)}`,
  };
  if (o.prefix) attrs['data-live-prefix'] = o.prefix;
  if (o.tenths) attrs['data-live-tenths'] = '1';
  if (end) attrs['data-live-end'] = end.toISOString();
  const seconds = Math.max(0, ((end ? end.getTime() : serverNowMs()) - start.getTime()) / 1000);
  const text = (o.prefix || '') + (o.tenths ? fmtLiveClockTenths(seconds) : fmtLiveClock(seconds));
  return h('span', { attrs }, text);
}

function updateLiveTimers() {
  const now = serverNowMs();
  $$('[data-live-start]').forEach((el) => {
    const start = parseDate(el.dataset.liveStart);
    if (!start) return;
    const endRaw = el.dataset.liveEnd;
    const end = endRaw ? parseDate(endRaw) : null;
    const seconds = Math.max(0, ((end ? end.getTime() : now) - start.getTime()) / 1000);
    const text = `${el.dataset.livePrefix || ''}${el.dataset.liveTenths === '1' ? fmtLiveClockTenths(seconds) : fmtLiveClock(seconds)}`;
    if (el.textContent !== text) el.textContent = text;
  });
  $$('[data-live-relative]').forEach((el) => {
    const text = relativeTimeAt(el.dataset.liveRelative, now);
    if (el.textContent !== text) el.textContent = text;
  });
}

function ensureLiveTicker() {
  if (app.liveTickerId) return;
  app.liveTickerId = setInterval(() => {
    if (document.hidden) return;
    updateLiveTimers();
  }, 1000);
}

function stopLiveTicker() {
  if (!app.liveTickerId) return;
  clearInterval(app.liveTickerId);
  app.liveTickerId = null;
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
  createProblem: (formData) => apiRequest('/problems', { method: 'POST', formData, timeoutMs: UPLOAD_TIMEOUT_MS }),
  getProblem: (id) => apiRequest(`/problems/${encodeURIComponent(id)}`, { timeoutMs: 15000 }),
  sendMessage: (id, body) => apiRequest(`/problems/${encodeURIComponent(id)}/messages`, { method: 'POST', body, timeoutMs: 30000 }),
  updateTarget: (id, body) => apiRequest(`/problems/${encodeURIComponent(id)}/target`, { method: 'PATCH', body, timeoutMs: 30000 }),
  addMaterials: (id, formData) => apiRequest(`/problems/${encodeURIComponent(id)}/materials`, { method: 'POST', formData, timeoutMs: UPLOAD_TIMEOUT_MS }),
  control: (id, body) => apiRequest(`/problems/${encodeURIComponent(id)}/control`, { method: 'POST', body, timeoutMs: 30000 }),
  retryTask: (id, taskId, body) => apiRequest(`/problems/${encodeURIComponent(id)}/tasks/${encodeURIComponent(taskId)}/retry`, { method: 'POST', body, timeoutMs: 30000 }),
  restoreSnapshot: (id, snapshotId, body) => apiRequest(`/problems/${encodeURIComponent(id)}/snapshots/${encodeURIComponent(snapshotId)}/restore`, { method: 'POST', body, timeoutMs: 30000 }),
  decideCandidate: (id, candidateId, body) => apiRequest(`/problems/${encodeURIComponent(id)}/candidates/${encodeURIComponent(candidateId)}/decision`, { method: 'POST', body, timeoutMs: 30000 }),
  getEvents: (id, after) => apiRequest(`/problems/${encodeURIComponent(id)}/events?after=${encodeURIComponent(String(after))}`, { timeoutMs: 15000 }),
  getSnapshot: (id, snapshotId) => apiRequest(`/problems/${encodeURIComponent(id)}/snapshots/${encodeURIComponent(snapshotId)}`, { timeoutMs: 15000 }),
  getConfig: () => apiRequest('/config', { timeoutMs: 15000 }),
  getTools: () => apiRequest('/tools', { timeoutMs: 15000 }),
  createTool: (body) => apiRequest('/tools', { method: 'POST', body, timeoutMs: 20000 }),
  updateTool: (name, body) => apiRequest(`/tools/${encodeURIComponent(name)}`, { method: 'PUT', body, timeoutMs: 20000 }),
  deleteTool: (name) => apiRequest(`/tools/${encodeURIComponent(name)}`, { method: 'DELETE', timeoutMs: 20000 }),
  refreshTools: () => apiRequest('/tools/refresh', { method: 'POST', timeoutMs: 60000 }),
  getSshHosts: () => apiRequest('/ssh-hosts', { timeoutMs: 15000 }),
  createSshHost: (body) => apiRequest('/ssh-hosts', { method: 'POST', body, timeoutMs: 30000 }),
  updateSshHost: (id, body) => apiRequest(`/ssh-hosts/${encodeURIComponent(id)}`, { method: 'PUT', body, timeoutMs: 30000 }),
  deleteSshHost: (id) => apiRequest(`/ssh-hosts/${encodeURIComponent(id)}`, { method: 'DELETE', timeoutMs: 20000 }),
  testSshHost: (id) => apiRequest(`/ssh-hosts/${encodeURIComponent(id)}/test`, { method: 'POST', timeoutMs: 60000 }),
  setLocalSudoPassword: (body) => apiRequest('/ssh-hosts/local', { method: 'PUT', body, timeoutMs: 20000 }),
  getMcpServers: () => apiRequest('/mcp-servers', { timeoutMs: 20000 }),
  createMcpServer: (body) => apiRequest('/mcp-servers', { method: 'POST', body, timeoutMs: 90000 }),
  updateMcpServer: (id, body) => apiRequest(`/mcp-servers/${encodeURIComponent(id)}`, { method: 'PUT', body, timeoutMs: 90000 }),
  deleteMcpServer: (id) => apiRequest(`/mcp-servers/${encodeURIComponent(id)}`, { method: 'DELETE', timeoutMs: 20000 }),
  testMcpServer: (id) => apiRequest(`/mcp-servers/${encodeURIComponent(id)}/test`, { method: 'POST', timeoutMs: 90000 }),
  importTools: (body) => apiRequest('/tools/import', { method: 'POST', body, timeoutMs: 90000 }),
  exportTools: () => apiRequest('/tools/export', { timeoutMs: 20000 }),
  getImportPrompt: () => apiRequest('/tools/import-prompt', { timeoutMs: 20000 }),
  putConfig: (body) => apiRequest('/config', { method: 'PUT', body, timeoutMs: 30000 }),
  getConfigProfiles: () => apiRequest('/config/profiles', { timeoutMs: 15000 }),
  createConfigProfile: (body) => apiRequest('/config/profiles', { method: 'POST', body, timeoutMs: 30000 }),
  updateConfigProfile: (name, body) => apiRequest(`/config/profiles/${encodeURIComponent(name)}`, { method: 'PUT', body, timeoutMs: 30000 }),
  deleteConfigProfile: (name) => apiRequest(`/config/profiles/${encodeURIComponent(name)}`, { method: 'DELETE', timeoutMs: 20000 }),
  applyConfigProfile: (name) => apiRequest(`/config/profiles/${encodeURIComponent(name)}/apply`, { method: 'POST', timeoutMs: 60000 }),
  testConfig: (body) => apiRequest('/config/test', { method: 'POST', body, timeoutMs: 90000 }),
  fetchProviderModels: (body) => apiRequest('/config/provider-models', { method: 'POST', body, timeoutMs: 30000 }),
};

/* --------------------------------------------------------------------------
 * 3. 应用状态、请求编号与幂等
 * -------------------------------------------------------------------------- */

const app = {
  booted: false,
  booting: false,
  clockOffsetMs: 0,
  liveTickerId: null,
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
    inspectorTab: 'tasks',
    pendingCandidateValues: [],
    pendingCandidateUnknown: false,
    snapshot: { taskId: null, snapshotId: null, snapshot: null, token: 0 },
    resumeGuardAt: 0,
    config: {
      token: 0,
      loading: false,
      loaded: false,
      draft: null,
      dirty: false,
      error: null,
      saveStatus: null,
      testResults: new Map(),
      modelFetch: { loading: false, providerIndex: -1, token: 0, error: '', errorTone: 'red' },
      modelPicker: null,
      activeTab: 'providers',
      selectedProviderIndex: 0,
      selectedModelIndex: -1,
      selectedPoolIndex: 0,
      selectedRoleKey: 'workflow_main',
      newProvider: null,
      confirm: null,
      toolSubTab: 'list',
      toolFilters: { query: '', status: 'all', kind: 'all' },
      toolEditor: null,
      toolBusy: new Set(),
      toolDetailsOpen: new Set(),
      tools: null,
      toolsLoading: false,
      toolsError: null,
      toolsToken: 0,
      toolsLoaded: false,
      mcpServers: null,
      mcpLoading: false,
      mcpError: null,
      mcpToken: 0,
      mcpLoaded: false,
      mcpSearch: '',
      mcpEditor: null,
      mcpTestResults: new Map(),
      sshHosts: null,
      sshLoading: false,
      sshError: null,
      sshToken: 0,
      sshLoaded: false,
      localSudoConfigured: false,
      localSudoInput: '',
      sshEditor: null,
      sshTestResults: new Map(),
      ioPrompt: '',
      ioPromptLoaded: false,
      ioPromptLoading: false,
      ioPromptError: null,
      ioText: '',
      ioPolicy: 'skip',
      ioPreview: null,
      ioPreviewLoading: false,
      ioImporting: false,
      ioError: '',
      ioExportText: '',
      ioExportLoading: false,
      ioExportError: '',
      ioAgentHost: '',
      ioAgentPreview: '',
      ioAgentPreviewOpen: false,
      ioAgentPreviewLoading: false,
      ioAgentPreviewError: '',
      ioAgentCopyFallback: '',
      ioAgentPreviewToken: 0,
      profiles: null,
      profilesLoading: false,
      profilesError: '',
      profilesToken: 0,
      profilesSignature: '',
      selectedProfile: '',
      profileDialog: null,
    },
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
  const dedupeKey = options.dedupeKey
    ? `${type}|key:${String(options.dedupeKey)}`
    : `${type}|${cleanTitle}|${cleanMessage}`;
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
  if (app.modal.id === 'modal-config' && app.ui.config.profileDialog && app.ui.config.profileDialog.busy) return true;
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
  if (app.modal.id === 'modal-config') {
    if (app.ui.config.modelPicker) closeModelPicker({ silent: true });
    if (app.ui.config.profileDialog) closeConfigProfileDialog({ silent: true, force: true });
  }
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
  if (app.modal.id === 'modal-config') {
    const cfg = app.ui.config;
    if (cfg.profileDialog) {
      if (!cfg.profileDialog.busy) closeConfigProfileDialog();
      return;
    }
    if (cfg.modelPicker) {
      closeModelPicker();
      return;
    }
    if (cfg.confirm) {
      closeConfigConfirm();
      return;
    }
    if (cfg.draft && cfg.loading) {
      closeModal();
      return;
    }
    const editorOpen = Boolean(cfg.toolEditor || cfg.mcpEditor || cfg.sshEditor);
    const draftDirty = Boolean((cfg.draft && cfg.dirty) || cfg.newProvider);
    if (editorOpen || draftDirty) {
      const parts = [];
      if (draftDirty) parts.push('模型、默认模型、模型池、搜索或指纹配置');
      if (editorOpen) parts.push('工具层中尚未保存的表单');
      openConfigConfirm({
        title: '放弃未保存的修改并关闭',
        message: `${parts.join('、')}有未保存的修改，关闭后将丢弃。`,
        detail: '已保存的 CLI 工具、MCP 服务、SSH 主机与导入记录会保留；只有尚未提交的表单会被丢弃。',
        confirmLabel: '放弃并关闭',
        tone: 'warn',
        errorTitle: '关闭失败',
        onConfirm: () => {
          const current = app.ui.config;
          current.confirm = null;
          renderConfigConfirm();
          closeModal({ force: true });
        },
      });
      return;
    }
  }
  closeModal();
}

function syncConfigOverlayInert() {
  const root = byId('modal-root');
  const stage = root ? $('.modal-stage', root) : null;
  if (!stage || !('inert' in stage)) return;
  const cfg = app.ui.config;
  stage.inert = Boolean(cfg && (cfg.modelPicker || cfg.profileDialog));
}

function activeFocusTrapRoot() {
  if (app.modal.id === 'modal-config' && app.ui.config.profileDialog) {
    const layer = byId('config-profile-dialog-layer');
    const dialog = byId('modal-config-profile');
    if (layer && !layer.hidden && dialog && !dialog.hidden) return dialog;
  }
  if (app.modal.id === 'modal-config' && app.ui.config.modelPicker) {
    const layer = byId('config-model-picker-layer');
    const dialog = byId('config-model-picker');
    if (layer && !layer.hidden && dialog) return dialog;
  }
  return app.modal.id ? byId(app.modal.id) : null;
}

function trapFocus(event) {
  if (!app.modal.id) return;
  const modal = activeFocusTrapRoot();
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
  if (!modal.contains(active) || active === modal) {
    event.preventDefault();
    (event.shiftKey ? last : first).focus();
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

function fileSignature(file) {
  const f = file || {};
  return `${f.name || ''}:${Number(f.size) || 0}:${Number(f.lastModified) || 0}`;
}

function filesSignature(files) {
  return (files || []).map(fileSignature).join('|');
}

function mergeUniqueFiles(existing, incoming) {
  const merged = Array.isArray(existing) ? existing.slice() : [];
  const known = new Set(merged.map(fileSignature));
  for (const file of incoming || []) {
    if (!file) continue;
    const key = fileSignature(file);
    if (known.has(key)) continue;
    known.add(key);
    merged.push(file);
  }
  return merged;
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
  const resetInput = () => {
    try { input.value = ''; } catch { /* ignore */ }
  };
  input.addEventListener('change', () => {
    const selected = Array.from(input.files || []);
    if (selected.length) {
      app.ui[config.filesKey] = mergeUniqueFiles(app.ui[config.filesKey] || [], selected);
      if (config.onChange) config.onChange();
    }
    // Clearing the native input lets the same file be picked again later;
    // app.ui[filesKey] is the single source of truth for the selected list.
    resetInput();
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
    app.ui[config.filesKey] = mergeUniqueFiles(app.ui[config.filesKey] || [], dropped);
    resetInput();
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
    const rawCount = caps ? Number(caps.max_files_per_upload) : NaN;
    const count = Number.isFinite(rawCount) && rawCount > 0 ? rawCount : null;
    const rawBytes = caps ? Number(caps.max_upload_bytes) : NaN;
    // 0 (or missing) means no upload-size limit on the server.
    const bytes = Number.isFinite(rawBytes) && rawBytes > 0 ? rawBytes : null;
    let hint;
    if (config.filesKey === 'newProblemFiles') {
      hint = '支持多文件；原始附件只读保存，每次运行使用独立副本。';
    } else {
      hint = '重新上传同名但内容不同的文件不会覆盖旧版本，而会生成新的材料版本。';
    }
    if (count && bytes) hint += `单次最多 ${count} 个文件、共 ${fmtBytes(bytes)}。`;
    else if (count) hint += `单次最多 ${count} 个文件，附件大小不限。`;
    else if (bytes) hint += `单次上传总大小不超过 ${fmtBytes(bytes)}。`;
    else hint += '附件大小不限。';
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
        const inputEl = byId(config.inputId);
        if (inputEl) {
          try { inputEl.value = ''; } catch { /* ignore */ }
        }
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
  if (app.modal.id === 'modal-config') {
    renderConfigProfilesBar();
    syncConfigProfileDialogBusy();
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
    let fk = active.getAttribute('data-focus-key');
    if (!fk && active.tagName === 'SUMMARY' && active.parentElement && active.parentElement.tagName === 'DETAILS') {
      fk = active.parentElement.getAttribute('data-focus-key');
    }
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
    let target = findByFocusKey(container, focusInfo.key);
    if (target && target.tagName === 'DETAILS') {
      target = Array.from(target.children).find((child) => child.tagName === 'SUMMARY') || target;
    }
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
    knowledge: asArray(raw.knowledge),
    state: {
      facts: asArray(factState.facts),
      claims: asArray(factState.claims),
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
      if (s === 'waiting_user') return `当前为「${problemStatusMeta(s, p.waiting_reason).label}」；暂停后可回放候选事件，继续后重新评估。`;
      return '当前状态不能暂停。';
    case 'resume':
      if (avail.canResume) return '继续运行：恢复任务调度与决策。';
      if (s === 'paused' && avail.limitReached) return '已达到预算或时间上限，请先在提示中调整额度后继续。';
      if (s === 'waiting_user') return `当前为「${problemStatusMeta(s, p.waiting_reason).label}」；请使用「明确重试」，或在提示中调整额度后重试。`;
      if (s === 'running') return '题目正在运行中。';
      return '仅暂停状态可继续。';
    case 'retry':
      if (avail.canRetry) return '明确重试：保留旧记录，从上次有效状态重新规划。';
      if (avail.limitReached) return '已达到预算或时间上限，请先在提示中调整额度。';
      if (s === 'waiting_user') return `当前为「${problemStatusMeta(s, p.waiting_reason).label}」，暂不可明确重试。`;
      return '仅在等待处理状态可明确重试。';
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
    const meta = problemStatusMeta(item.status, item.waiting_reason);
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
      timeNode(item.updated_at || item.created_at, { relative: true, className: 'problem-item-time' }),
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
  document.body.classList.toggle('problem-open', hasProblem);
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
    runs.map((run) => [run && run.id, run && run.status, run && run.round_no, run && run.started_at, run && run.finished_at]),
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
    cls: `btn ${cls}`,
    key: `control:${action}`,
    disabled: !enabled,
    title: enabled ? reason : reason,
    onClick,
  });
}

function buildHeaderFragment(state) {
  const p = state.problem;
  const statusMeta = problemStatusMeta(p.status, p.waiting_reason);
  const counts = taskCounts(state.tasks);
  const pending = state.candidates.filter((c) => c.status === 'pending').length;
  const confirmed = state.candidates.filter((c) => c.status === 'confirmed').length;
  const excluded = state.candidates.filter((c) => c.status === 'excluded').length;
  const runs = state.runs || [];
  const usage = state.usage || {};
  const budget = state.budget || {};
  const latestRound = runs.reduce((max, r) => Math.max(max, Number(r.round_no) || 0), 0);
  const latestRun = runs.reduce((best, run) => {
    if (!run) return best;
    if (!best) return run;
    const cur = Number(run.round_no) || 0;
    const prev = Number(best.round_no) || 0;
    if (cur !== prev) return cur > prev ? run : best;
    return String(run.started_at || '') > String(best.started_at || '') ? run : best;
  }, null);
  const latestRunLive = latestRun && latestRun.status === 'running' && latestRun.started_at && !latestRun.finished_at ? latestRun : null;
  const problemTerminal = TERMINAL_STATUSES.has(p.status);
  const elapsedEndRaw = problemTerminal
    ? ((p.completion && p.completion.finished_at) || p.updated_at || '')
    : '';
  const frag = document.createDocumentFragment();
  const card = h('section', { class: 'hero-card', attrs: { 'aria-label': '题目概览' } });

  const outcomeMeta = p.outcome ? metaFor(OUTCOME_META, p.outcome) : null;
  const titleRow = h('div', { class: 'hero-title-row' },
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true, pulse: statusMeta.live }),
    outcomeMeta && outcomeMeta.label !== statusMeta.label
      ? badgeNode(outcomeMeta.label, outcomeMeta.tone)
      : null,
    h('h1', { class: 'hero-title', text: p.title || '未命名题目' }),
  );
  const sub = h('div', { class: 'hero-sub' },
    h('span', { class: 'hero-sub-item' },
      h('span', { text: '控制版本' }),
      h('span', { class: 'mono', text: `v${p.control_version}` }),
    ),
    h('span', { class: 'hero-sub-item' },
      h('span', { text: '目标修订' }),
      h('span', { class: 'mono', text: `r${p.target_revision}` }),
    ),
    h('span', { class: 'hero-sub-item' },
      h('span', { text: '题目 ID' }),
      h('span', { class: 'mono', text: shortId(p.id, 12) }),
      copyButton(p.id, '题目 ID'),
    ),
    h('span', { class: 'hero-sub-item' },
      h('span', { text: '创建' }),
      timeNode(p.created_at, { short: true }),
    ),
    h('span', { class: 'hero-sub-item' },
      h('span', { text: '更新' }),
      timeNode(p.updated_at, { relative: true }),
    ),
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

  const targetKey = 'header-target';
  const targetText = h('pre', {
    class: `target-text${p.target ? '' : ' is-empty'}`,
    text: p.target || '（未填写目标）',
  });
  const targetPreview = clipText(String(p.target || '').replace(/\s+/g, ' ').trim(), 150) || '（未填写目标）';
  const targetPanel = h('details', {
    class: 'target-panel target-details ui-details',
    dataset: { uiKey: targetKey, focusKey: targetKey },
    open: app.ui.open.has(targetKey),
  },
    h('summary', { class: 'target-summary' },
      svgIcon('target'),
      h('span', { class: 'target-summary-label', text: '题目目标' }),
      h('span', { class: 'target-rev', text: `目标修订 r${p.target_revision}` }),
      h('span', { class: `target-preview${p.target ? '' : ' is-empty'}`, text: targetPreview }),
      svgIcon('chevron-right', 'icon chev'),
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
      latestRunLive
        ? h('div', { class: 'stat-sub', attrs: { title: `第 ${latestRunLive.round_no} 轮运行中` } },
            h('span', { text: `最新第 ${latestRound} 轮 · 运行 ` }),
            liveElapsedNode(latestRunLive.started_at, { className: 'stat-live-inline' }))
        : h('div', { class: 'stat-sub', text: latestRound ? `最新第 ${latestRound} 轮` : '尚无决策运行' }),
    ),
    h('div', { class: `stat${costTone ? ' tone-amber' : ''}` },
      h('div', { class: 'stat-label' }, svgIcon('dollar'), h('span', { text: '已花费' })),
      h('div', { class: 'stat-value', text: fmtCost(usage.cost_spent_usd || 0) }),
      h('div', { class: 'stat-sub', text: costLimit ? `费用上限 ${fmtCost(budget.max_cost_usd)}` : '未设置费用上限' }),
    ),
    h('div', { class: `stat${timeTone ? ' tone-amber' : ''}`, attrs: { title: problemTerminal ? '从题目创建到结束的用时' : '从题目创建开始实时计时' } },
      h('div', { class: 'stat-label' }, svgIcon('clock'), h('span', { text: '运行用时' })),
      h('div', { class: 'stat-value' },
        liveElapsedNode(p.created_at, {
          end: elapsedEndRaw || undefined,
          className: 'stat-live-time',
          fallback: fmtDuration(budget.elapsed_wall_seconds || 0),
        }),
      ),
      h('div', { class: 'stat-sub', text: timeLimit ? `时间上限 ${fmtDuration(budget.max_wall_seconds)}` : '未设置时间上限' }),
    ),
  );
  card.appendChild(stats);
  frag.appendChild(card);
  return frag;
}

/* ------------------------------ 模型尝试（决策轮次诊断） ------------------------------ */

function fmtLatencyMs(value) {
  const n = Number(value);
  if (!Number.isFinite(n) || n < 0) return '—';
  if (n < 1000) return `${Math.round(n)} ms`;
  if (n % 1000 === 0) return `${n / 1000} 秒`;
  return `${(n / 1000).toFixed(1)} 秒`;
}

function normalizeModelAttempts(raw) {
  return asArray(raw)
    .filter((item) => item && typeof item === 'object')
    .map((item) => {
      const rawStatus = item.status;
      let status = null;
      if (rawStatus !== null && rawStatus !== undefined && rawStatus !== '') {
        const num = Number(rawStatus);
        status = Number.isFinite(num) ? num : String(rawStatus);
      }
      const error = item.error ? String(item.error) : '';
      let ok;
      if (typeof item.ok === 'boolean') ok = item.ok;
      else {
        ok = !error && (status === null || (typeof status === 'number' && status >= 200 && status < 300));
      }
      const latencyRaw = item.latency_ms;
      const latency = latencyRaw === null || latencyRaw === undefined || latencyRaw === '' ? null : Number(latencyRaw);
      return {
        provider: item.provider ? String(item.provider) : '',
        model: item.model ? String(item.model) : '',
        status,
        ok,
        error,
        latency_ms: latency !== null && Number.isFinite(latency) ? latency : null,
      };
    });
}

function attemptStatusLabel(attempt) {
  if (!attempt || attempt.status === null || attempt.status === undefined) return '';
  if (typeof attempt.status === 'number') return `HTTP ${attempt.status}`;
  const text = String(attempt.status);
  return /^HTTP\b/i.test(text) ? text : `HTTP ${text}`;
}

function buildModelAttemptNode(attempt) {
  const node = h('li', { class: `run-attempt${attempt.ok ? '' : ' is-failed'}` });
  node.appendChild(badgeNode(attempt.ok ? '成功' : '失败', attempt.ok ? 'green' : 'red', { dot: true }));
  const identity = [attempt.provider, attempt.model].filter(Boolean).join(' / ') || '未知提供方';
  node.appendChild(h('span', { class: 'run-attempt-model', text: identity, attrs: { title: identity } }));
  const statusLabel = attemptStatusLabel(attempt);
  if (statusLabel && !(attempt.error && attempt.error.includes(String(attempt.status)))) {
    node.appendChild(h('span', { class: 'run-attempt-status mono', text: statusLabel }));
  }
  if (attempt.error) {
    node.appendChild(h('span', { class: 'run-attempt-error', text: attempt.error, attrs: { title: attempt.error } }));
  }
  if (attempt.latency_ms !== null) {
    node.appendChild(h('span', { class: 'run-attempt-latency', text: `耗时 ${fmtLatencyMs(attempt.latency_ms)}` }));
  }
  return node;
}

function buildAttemptsList(attempts, opts) {
  const options = opts || {};
  const list = h('ul', { class: `run-attempt-list${options.className ? ' ' + options.className : ''}` });
  for (const attempt of asArray(attempts)) list.appendChild(buildModelAttemptNode(attempt));
  return list;
}

function runOrderDesc(a, b) {
  const ra = Number(a && a.round_no) || 0;
  const rb = Number(b && b.round_no) || 0;
  if (ra !== rb) return rb - ra;
  return String((b && b.started_at) || '').localeCompare(String((a && a.started_at) || ''));
}

function runIsFailed(run) {
  if (!run) return false;
  return run.status === 'failed' || run.status === 'error' || run.status === 'invalid'
    || Boolean(run.error_code || run.error_message);
}

function latestFailedRunAttempts(state) {
  const runs = asArray(state && state.runs).slice().sort(runOrderDesc);
  for (const run of runs) {
    if (!runIsFailed(run)) continue;
    const attempts = normalizeModelAttempts(run.attempts);
    if (attempts.length) return attempts;
  }
  return [];
}

function waitingDetailsAttempts(wr) {
  const details = wr && wr.details;
  if (!details || typeof details !== 'object') return [];
  const fromAttempts = normalizeModelAttempts(details.attempts);
  if (fromAttempts.length) return fromAttempts;
  return normalizeModelAttempts(details.model_attempts);
}

function errorAttemptsForState(state, wr, code) {
  if (code !== 'model_error' && code !== 'model_invalid') return [];
  const fromDetails = waitingDetailsAttempts(wr);
  if (fromDetails.length) return fromDetails;
  return latestFailedRunAttempts(state);
}

function buildWaitDetailsNode(wr, attempts, title) {
  const hasDetails = wr && wr.details !== null && wr.details !== undefined;
  const list = asArray(attempts);
  if (!hasDetails && !list.length) return null;
  const node = h('details', { class: 'banner-details', dataset: { uiKey: 'banner-details', focusKey: 'banner-details' } },
    h('summary', null, svgIcon('chevron-right', 'icon chev'), h('span', { text: title || '查看详情' })));
  if (list.length) {
    node.appendChild(h('div', { class: 'banner-attempts' },
      h('div', { class: 'banner-attempts-title' }, svgIcon('cpu'), h('span', { text: `模型尝试（${list.length}）` })),
      buildAttemptsList(list, { className: 'banner-attempt-list' }),
    ));
  }
  if (hasDetails) {
    node.appendChild(h('pre', { class: 'code-block', text: prettyJson(wr.details, MAX_JSON_BYTES_LIMIT()) }));
  }
  return node;
}

function buildRunAttemptsBlock(run, attempts) {
  const failedCount = attempts.filter((attempt) => !attempt.ok).length;
  const attemptsKey = `run-attempts:${run.id || run.round_no}`;
  const summaryChildren = [
    svgIcon('chevron-right', 'icon chev'),
    h('span', { text: `模型尝试（${attempts.length}）` }),
    failedCount ? badgeNode(`失败 ${failedCount}`, 'red') : null,
  ];
  if (failedCount && attempts.length <= 3) {
    return h('div', { class: 'run-attempts is-failed' },
      h('div', { class: 'run-attempts-title' }, svgIcon('cpu'), h('span', { text: `模型尝试（${attempts.length}）` }), failedCount ? badgeNode(`失败 ${failedCount}`, 'red') : null),
      buildAttemptsList(attempts),
    );
  }
  return h('details', {
    class: `run-attempts${failedCount ? ' is-failed' : ''}`,
    dataset: { uiKey: attemptsKey, focusKey: attemptsKey },
    open: failedCount > 0 || app.ui.open.has(attemptsKey),
  },
    h('summary', null, ...summaryChildren),
    buildAttemptsList(attempts),
  );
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
    state.runs.map((run) => [
      run && run.id, run && run.status, run && run.error_code, run && run.error_message,
      normalizeModelAttempts(run && run.attempts),
    ]),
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
  const meta = waitingReasonMeta(code, '模型调用失败');
  const titles = {
    model_invalid: '模型答复无效',
    model_error: '模型调用失败',
    unconfigured: '模型服务未配置',
  };
  const title = meta.label || titles[code] || '模型调用失败';
  const hints = {
    model_invalid: '主模型返回的答复未通过严格校验，本次未提交新状态、也未派发新任务。重试会从上次有效状态重新规划。',
    model_error: '主模型调用失败或超时。已有报告、候选与结论不会丢失；可稍后明确重试。',
    unconfigured: '主模型尚未配置。请检查服务端配置；配置完成后点击「明确重试」。',
  };
  const banner = h('section', { class: 'banner banner-danger', attrs: { role: 'alert', 'aria-label': title } });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('alert-triangle')));
  const content = h('div', { class: 'banner-content' });
  content.appendChild(h('div', { class: 'banner-title-row' },
    h('h2', { class: 'banner-title', text: title }),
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
  const attempts = errorAttemptsForState(state, wr, code);
  const detailsNode = buildWaitDetailsNode(wr, attempts, '查看错误详情');
  if (detailsNode) content.appendChild(detailsNode);
  banner.appendChild(content);
  return banner;
}

function buildWaitingBanner(state, wr, wrCode, avail) {
  const meta = wrCode ? waitingReasonMeta(wrCode, '等待处理') : { label: '等待处理', tone: 'cyan' };
  const generic = !wr || !wrCode;
  const title = generic ? '等待处理' : (meta.label || '等待处理');
  const hints = {
    awaiting_user: '请在下方「追问与补充」中回复；协作代理收到新消息后会继续决策。等待期间不会发起新的模型调用。',
    need_clarification: '请在下方「追问与补充」中说明目标或约束；收到新消息后会继续决策。',
    missing_material: '请补充缺失的材料；补交后只重新评估受影响的任务。',
    model_error: '主模型调用失败或超时。已有报告、候选与结论不会丢失；可稍后明确重试。',
    model_invalid: '主模型返回的答复未通过严格校验，本次未提交新状态、也未派发新任务。重试会从上次有效状态重新规划。',
    unconfigured: '主模型尚未配置。请检查服务端配置；配置完成后点击「明确重试」。',
    budget_limit: '已达到费用上限，已停止发起新调用。请调整额度后重试，或结束本题。',
    time_limit: '已达到时间上限，已停止发起新调用。请调整额度后重试，或结束本题。',
    blocked: '可补充材料、发送追问、明确重试，或结束本题。',
    no_progress: '当前没有新的可执行事项。可补充信息、明确重试，或结束本题。',
  };
  const hint = hints[wrCode] || '可发送追问、明确重试，或在提示出现时补充材料；结束本题由你决定。';
  const bannerClass = WAITING_BANNER_CLASS[meta.tone] || 'banner-info';
  const banner = h('section', {
    class: `banner ${bannerClass}`,
    attrs: { role: 'status', 'aria-label': title },
  });
  banner.appendChild(h('span', { class: 'banner-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon(WAITING_ICON[wrCode] || 'chat')));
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
  if (wrCode === 'missing_material' && avail.canMaterials) {
    actions.push(buttonNode({
      label: '补交材料',
      icon: 'upload',
      cls: 'btn btn-sm btn-primary',
      onClick: () => openMaterialModal({ missingGroup: null }),
    }));
  }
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
  const attempts = errorAttemptsForState(state, wr, wrCode);
  const detailsNode = buildWaitDetailsNode(wr, attempts, '查看等待详情');
  if (detailsNode) content.appendChild(detailsNode);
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
    badgeNode(waitingReasonMeta('missing_material', '缺少材料').label, waitingReasonMeta('missing_material', '缺少材料').tone),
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

/* ------------------------------ 关键时间线 / 里程碑 ------------------------------ */

function candidateSeenMs(candidate) {
  if (!candidate) return null;
  const d = parseDate(candidate.first_seen_at || candidate.updated_at || candidate.created_at || '');
  return d ? d.getTime() : null;
}

function conclusionRunStartMs(state, conclusion) {
  const runId = conclusion && conclusion.run_id ? String(conclusion.run_id) : '';
  if (!runId) return null;
  const run = asArray(state && state.runs).find((item) => item && String(item.id || '') === runId);
  if (!run) return null;
  const d = parseDate(run.started_at);
  return d ? d.getTime() : null;
}

function conclusionIsPostCandidate(state, conclusion, candidateMs) {
  const cDate = parseDate(conclusion && conclusion.created_at);
  if (!cDate || cDate.getTime() < candidateMs) return false;
  const runStartMs = conclusionRunStartMs(state, conclusion);
  // When the run record is unavailable, keep the legacy created_at check.
  if (runStartMs === null) return true;
  return runStartMs >= candidateMs;
}

function milestoneCandidates(state) {
  const seen = new Set();
  const entries = [];
  asArray(state && state.candidates).forEach((candidate, index) => {
    if (!candidate || typeof candidate !== 'object') return;
    const key = candidate.id || `index:${index}`;
    if (seen.has(key)) return;
    seen.add(key);
    entries.push({ candidate, index, timeMs: candidateSeenMs(candidate) });
  });
  entries.sort((a, b) => {
    const ta = a.timeMs === null ? Number.POSITIVE_INFINITY : a.timeMs;
    const tb = b.timeMs === null ? Number.POSITIVE_INFINITY : b.timeMs;
    if (ta !== tb) return ta - tb;
    return a.index - b.index;
  });
  return entries;
}

function milestoneSignature(state) {
  const p = state.problem;
  const terminal = TERMINAL_STATUSES.has(p.status);
  const frozenEnd = terminal ? ((p.completion && p.completion.finished_at) || p.updated_at || null) : null;
  const candidates = milestoneCandidates(state).map(({ candidate }) => [
    candidate.id || null,
    candidate.value || '',
    candidate.status || '',
    candidate.first_seen_at || null,
    candidate.updated_at || null,
    candidate.decided_at || null,
  ]);
  const conclusions = sortedConclusions(state).map((conclusion) => [
    conclusion.id || null,
    conclusion.run_id || null,
    conclusion.round_no === null || conclusion.round_no === undefined ? null : conclusion.round_no,
    conclusion.created_at || null,
    clipText(String(conclusion.content || ''), 140),
  ]);
  const runIds = new Set(asArray(state.conclusions)
    .map((conclusion) => (conclusion && conclusion.run_id ? String(conclusion.run_id) : ''))
    .filter(Boolean));
  const runStarts = asArray(state.runs)
    .filter((run) => run && runIds.has(String(run.id || '')))
    .map((run) => [run.id || null, run.started_at || null]);
  return JSON.stringify([p.created_at || null, p.status, frozenEnd, candidates, conclusions, runStarts]);
}

function buildMilestoneRow(startMs, item) {
  const when = h('div', { class: 'milestone-when' });
  const hasTime = item.timeMs !== null && item.timeMs !== undefined && Number.isFinite(item.timeMs);
  if (hasTime) {
    const offsetMs = startMs !== null ? Math.max(0, item.timeMs - startMs) : null;
    when.appendChild(h('span', {
      class: 'milestone-offset',
      text: offsetMs !== null ? fmtMilestoneOffset(offsetMs) : '—',
      attrs: { title: offsetMs !== null ? '相对开始时间' : '开始时间未知' },
    }));
    when.appendChild(h('time', {
      class: 'milestone-clock',
      text: fmtLocalClock(item.timeRaw),
      attrs: item.timeRaw ? { datetime: (parseDate(item.timeRaw) || new Date()).toISOString(), title: fmtDateTime(item.timeRaw) } : null,
    }));
  } else {
    when.appendChild(h('span', { class: 'milestone-offset is-pending', text: item.pendingLabel || '等待中' }));
  }
  const main = h('div', { class: 'milestone-main' });
  const titleRow = h('div', { class: 'milestone-title-row' }, h('span', { class: 'milestone-title', text: item.title || '' }));
  for (const badge of asArray(item.badges)) {
    if (badge) titleRow.appendChild(badge);
  }
  main.appendChild(titleRow);
  if (item.descNode) {
    main.appendChild(item.descNode);
  } else if (item.descText) {
    main.appendChild(h('div', {
      class: 'milestone-desc',
      text: item.descText,
      attrs: item.descTitle ? { title: item.descTitle } : null,
    }));
  }
  if (item.noteText) main.appendChild(h('div', { class: 'milestone-note', text: item.noteText }));
  return h('div', {
    class: `milestone-row kind-${item.kind || 'info'}${hasTime ? '' : ' is-pending'}`,
    attrs: { role: 'listitem' },
  }, when, main);
}

function buildMilestonesFragment(state) {
  const p = state.problem;
  const frag = document.createDocumentFragment();
  const startDate = parseDate(p.created_at);
  const startMs = startDate ? startDate.getTime() : null;
  const terminal = TERMINAL_STATUSES.has(p.status);
  const frozenEnd = terminal ? ((p.completion && p.completion.finished_at) || p.updated_at || '') : '';
  const candidates = milestoneCandidates(state);
  const conclusions = sortedConclusions(state);
  const items = [];

  items.push({
    sortMs: startMs === null ? Number.POSITIVE_INFINITY : startMs,
    order: 0,
    kind: 'start',
    title: '开始',
    timeMs: startMs,
    timeRaw: p.created_at || null,
    descText: p.title ? `题目创建：${clipText(String(p.title), 60)}，开始计时。` : '题目创建并开始计时。',
    descTitle: p.title ? String(p.title) : null,
  });

  if (!candidates.length) {
    const emptyDesc = h('div', { class: 'milestone-desc' },
      h('span', { text: '当前用时 ' }),
      liveElapsedNode(p.created_at, { prefix: '+', end: frozenEnd || undefined, className: 'milestone-live-inline' }),
      h('span', { text: ' · Observer 尚未报告候选 Flag。' }),
    );
    items.push({
      sortMs: startMs === null ? Number.POSITIVE_INFINITY : startMs,
      order: 1,
      kind: 'empty',
      title: '尚未发现疑似 Flag',
      descNode: emptyDesc,
      customNode: h('div', { class: 'milestone-row kind-empty is-pending', attrs: { role: 'listitem' } },
        h('div', { class: 'milestone-when' }, h('span', { class: 'milestone-offset is-pending', text: '观察中' })),
        h('div', { class: 'milestone-main' },
          h('div', { class: 'milestone-title-row' }, h('span', { class: 'milestone-title', text: '尚未发现疑似 Flag' })),
          emptyDesc,
        ),
      ),
    });
  }

  candidates.forEach((entry, index) => {
    const candidate = entry.candidate;
    const status = candidate.status || 'pending';
    const statusMeta = metaFor(CANDIDATE_STATUS_META, status);
    const rawValue = String(candidate.value || '');
    const descNode = h('div', { class: 'milestone-desc' },
      h('span', { text: '候选值：' }),
      h('code', { class: 'milestone-value', text: clipText(rawValue || '（空候选值）', 96), attrs: rawValue ? { title: rawValue } : null }),
    );
    items.push({
      sortMs: entry.timeMs === null ? Number.POSITIVE_INFINITY : entry.timeMs,
      order: 10 + index,
      kind: 'observer',
      title: `Observer 疑似 Flag 第 ${index + 1} 次`,
      timeMs: entry.timeMs,
      timeRaw: candidate.first_seen_at || candidate.updated_at || candidate.created_at || null,
      badges: [badgeNode(statusMeta.label, statusMeta.tone, { dot: true, pulse: status === 'pending' })],
      descNode,
    });
  });

  let earliestCandidateMs = null;
  for (const entry of candidates) {
    if (entry.timeMs !== null && (earliestCandidateMs === null || entry.timeMs < earliestCandidateMs)) {
      earliestCandidateMs = entry.timeMs;
    }
  }
  let workflowConclusion = null;
  let workflowMode = 'pending';
  if (candidates.length) {
    if (earliestCandidateMs !== null) {
      workflowConclusion = conclusions.find((conclusion) => conclusionIsPostCandidate(state, conclusion, earliestCandidateMs)) || null;
      if (workflowConclusion) {
        workflowMode = 'after_candidate';
      } else if (conclusions.length) {
        workflowConclusion = conclusions.find((conclusion) => parseDate(conclusion && conclusion.created_at)) || conclusions[0] || null;
        workflowMode = 'neutral';
      }
    } else {
      workflowConclusion = conclusions.find((conclusion) => parseDate(conclusion && conclusion.created_at)) || null;
      workflowMode = workflowConclusion ? 'after_candidate' : 'pending';
    }
  } else if (conclusions.length) {
    workflowConclusion = conclusions.find((conclusion) => parseDate(conclusion && conclusion.created_at)) || conclusions[0] || null;
    workflowMode = workflowConclusion ? 'no_candidate' : 'pending';
  }

  if (workflowConclusion) {
    const wcDate = parseDate(workflowConclusion.created_at);
    const timeMs = wcDate ? wcDate.getTime() : null;
    const roundNo = workflowConclusion.round_no;
    const hasRound = roundNo !== null && roundNo !== undefined;
    const roundText = hasRound ? `第 ${roundNo} 轮` : '首轮';
    const contentRaw = String(workflowConclusion.content || '').replace(/\s+/g, ' ').trim();
    const content = clipText(contentRaw, 110);
    let title;
    let descText;
    if (workflowMode === 'after_candidate') {
      title = '候选后首个 Workflow 结论';
      descText = `候选出现后的首个 Workflow 结论（${roundText}），仅供参考，不代表已验证该候选；候选仍由人工核验确认。${content ? `内容：${content}` : ''}`;
    } else if (workflowMode === 'no_candidate') {
      title = 'Workflow 首次结论（无候选）';
      descText = `尚无候选时形成的首个 Workflow 结论（${roundText}），仅供参考，不代表已验证任何候选。${content ? `内容：${content}` : ''}`;
    } else {
      title = earliestCandidateMs !== null ? `Workflow 结论（候选出现前，${roundText}）` : `Workflow 首次结论（${roundText}）`;
      if (workflowMode === 'neutral' && earliestCandidateMs !== null) {
        const beforeCandidate = timeMs !== null && timeMs < earliestCandidateMs;
        descText = beforeCandidate
          ? `该结论出现在候选之前，仅作历史记录，不代表已验证该候选（${roundText}）${content ? `：${content}` : '。'}`
          : `该轮在候选出现前启动，所得结论不视为对候选的验证，仅供参考（${roundText}）${content ? `：${content}` : '。'}`;
      } else {
        descText = content ? `首个结论：${content}` : 'Workflow 已形成首个结论。';
      }
    }
    items.push({
      sortMs: timeMs === null ? Number.POSITIVE_INFINITY : timeMs,
      order: 1000,
      kind: 'workflow',
      title,
      timeMs,
      timeRaw: workflowConclusion.created_at || null,
      badges: [badgeNode(roundText, 'blue')],
      descText,
      descTitle: contentRaw || null,
    });
  } else {
    const pendingTitle = '等待候选后的 Workflow 结论';
    const pendingDesc = candidates.length
      ? 'Observer 已发现疑似 Flag，正在等待 Workflow 在此之后形成结论；Workflow 不直接验证候选，结论仅供参考，候选仍由人工核验确认，且不会被自动提交。'
      : '题目尚未产生结论；Workflow 形成首个结论后会在此记录时间（不代表已人工确认 Flag）。';
    items.push({
      sortMs: Number.POSITIVE_INFINITY,
      order: 1000,
      kind: 'workflow',
      title: pendingTitle,
      timeMs: null,
      pendingLabel: '等待中',
      descText: pendingDesc,
    });
  }

  const confirmedEntries = candidates
    .map((entry) => {
      const d = parseDate(entry.candidate.decided_at);
      return { ...entry, decidedMs: d ? d.getTime() : null };
    })
    .filter((entry) => entry.candidate.status === 'confirmed' && entry.candidate.decided_at)
    .sort((a, b) => {
      const ta = a.decidedMs === null ? Number.POSITIVE_INFINITY : a.decidedMs;
      const tb = b.decidedMs === null ? Number.POSITIVE_INFINITY : b.decidedMs;
      if (ta !== tb) return ta - tb;
      return a.index - b.index;
    });
  const firstConfirmed = confirmedEntries.find((entry) => entry.decidedMs !== null) || null;
  if (firstConfirmed) {
    const candidate = firstConfirmed.candidate;
    const rawValue = String(candidate.value || '');
    const descNode = h('div', { class: 'milestone-desc' },
      h('span', { text: '确认候选：' }),
      h('code', { class: 'milestone-value', text: clipText(rawValue || '（空候选值）', 96), attrs: rawValue ? { title: rawValue } : null }),
    );
    items.push({
      sortMs: firstConfirmed.decidedMs,
      order: 2000,
      kind: 'confirm',
      title: '人工确认 Flag',
      timeMs: firstConfirmed.decidedMs,
      timeRaw: candidate.decided_at || null,
      badges: [
        badgeNode('已确认', 'green', { dot: true }),
        confirmedEntries.length > 1 ? badgeNode(`共 ${confirmedEntries.length} 个已确认`, 'gray') : null,
      ],
      descNode,
    });
  }

  items.sort((a, b) => {
    const sa = a.sortMs === null || a.sortMs === undefined ? Number.POSITIVE_INFINITY : a.sortMs;
    const sb = b.sortMs === null || b.sortMs === undefined ? Number.POSITIVE_INFINITY : b.sortMs;
    if (sa !== sb) return sa - sb;
    return (a.order || 0) - (b.order || 0);
  });

  const currentElapsed = liveElapsedNode(p.created_at, {
    prefix: '+',
    end: frozenEnd || undefined,
    className: 'milestones-live-time',
    fallback: '—',
  });
  const head = h('div', { class: 'milestones-head' },
    h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('clock')),
    h('h3', { class: 'milestones-title', text: '关键时间线' }),
    h('span', { class: 'milestones-hint', text: '从题目开始 · 自动记录' }),
    h('span', { class: 'milestones-live' },
      h('span', { text: '当前用时 ' }),
      currentElapsed,
    ),
  );

  const list = h('div', { class: 'milestones-list', attrs: { role: 'list', 'aria-label': '从开始到当前的关键里程碑' } });
  for (const item of items) {
    if (item.customNode) list.appendChild(item.customNode);
    else list.appendChild(buildMilestoneRow(startMs, item));
  }

  frag.appendChild(head);
  frag.appendChild(list);
  if (candidates.length && !firstConfirmed) {
    frag.appendChild(h('div', { class: 'milestones-foot', text: '尚未人工确认 Flag；候选需由你核验后确认或排除，不会自动提交。' }));
  }
  return frag;
}

function renderMilestones() {
  const container = byId('milestones-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  const existingList = container.querySelector('.milestones-list');
  const previousScroll = existingList ? existingList.scrollTop : 0;
  const changed = renderRegion(container, 'milestones', milestoneSignature(state), () => buildMilestonesFragment(state));
  if (changed && previousScroll > 0) {
    const nextList = container.querySelector('.milestones-list');
    if (nextList) nextList.scrollTop = previousScroll;
  }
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
  const total = conclusions.length;
  const latest = total ? conclusions[total - 1] : null;
  const history = total > 1
    ? conclusions.slice(0, -1).map((item, index) => ({ item, index }))
    : [];
  const countEl = byId('conclusions-count');
  if (countEl) countEl.textContent = String(total);

  renderRegion(
    byId('conclusions-primary'),
    'conclusion-primary',
    JSON.stringify(latest || null),
    () => buildLatestConclusionFragment(state, latest),
  );

  const historyEl = byId('conclusion-history');
  const historyCountEl = byId('conclusions-history-count');
  if (historyCountEl) historyCountEl.textContent = String(history.length);
  if (historyEl) {
    historyEl.hidden = history.length === 0;
    historyEl.open = app.ui.open.has('conclusion-history');
  }
  renderRegion(
    byId('conclusions-list'),
    'conclusions-history',
    JSON.stringify(history),
    () => buildHistoryConclusionsFragment(state, history),
  );

  const messages = sortedMessages(state);
  const messagesSig = JSON.stringify(messages);
  const msgCountEl = byId('messages-count');
  if (msgCountEl) msgCountEl.textContent = String(messages.length);
  const messagesEl = byId('messages-details');
  if (messagesEl) messagesEl.open = app.ui.open.has('messages-details');
  renderRegion(byId('messages-list'), 'messages', messagesSig, () => buildMessagesFragment(state, messages));

  const humanMessages = messages.filter(isHumanMessage);
  const latestHuman = humanMessages.length ? humanMessages[humanMessages.length - 1] : null;
  renderRegion(
    byId('latest-message'),
    'latest-message',
    JSON.stringify(latestHuman || null),
    () => buildLatestMessageFragment(latestHuman),
  );
}

function isHumanMessage(message) {
  if (!message) return false;
  const role = String(message.role || '').toLowerCase();
  if (role === 'user' || role === 'human' || role === 'owner') return true;
  if (role === 'assistant' || role === 'agent' || role === 'workflow' || role === 'system') return false;
  return message.kind === 'followup' || message.kind === 'target_update';
}

function buildLatestMessageFragment(message) {
  const frag = document.createDocumentFragment();
  if (!message) return frag;
  frag.appendChild(h('div', { class: 'latest-human-message', attrs: { 'aria-label': '最近一条人类消息' } },
    h('div', { class: 'latest-human-head' },
      h('span', { class: 'latest-human-label' }, svgIcon('chat'), h('span', { text: '最近追问' })),
      message.force_redo ? badgeNode('明确重做', 'amber') : null,
      message.grant_retry ? badgeNode('允许重试', 'blue') : null,
      h('span', { class: 'conclusion-time' }, timeNode(message.created_at)),
    ),
    h('div', { class: 'latest-human-content', text: message.content || '（空消息）' }),
  ));
  return frag;
}

function buildLatestConclusionFragment(state, conclusion) {
  const frag = document.createDocumentFragment();
  if (!conclusion) {
    frag.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('sparkle'),
      h('span', { text: '还没有结论。发送追问或等待协作代理完成一轮决策；最新结论会固定显示在这里，事实与依据默认折叠。' }),
    ));
    return frag;
  }
  frag.appendChild(buildConclusionNode(state, conclusion, sortedConclusions(state).length - 1, { latest: true }));
  return frag;
}

function buildHistoryConclusionsFragment(state, entries) {
  const frag = document.createDocumentFragment();
  if (!entries.length) {
    frag.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('sparkle'),
      h('span', { text: '没有更早的历史结论。' }),
    ));
    return frag;
  }
  for (const entry of entries) {
    frag.appendChild(buildConclusionNode(state, entry.item, entry.index, { latest: false }));
  }
  return frag;
}

function buildConclusionNode(state, conclusion, index, opts) {
  const options = opts || {};
  const isLatest = options.latest === true;
  const reused = Boolean(conclusion.reused_from);
  let reusedLabel = '';
  if (reused) {
    const all = sortedConclusions(state);
    const sourceIndex = all.findIndex((c) => c && c.id === conclusion.reused_from);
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
  const contentText = conclusion.content || '';
  const contentCls = `conclusion-content${contentText ? '' : ' muted'}`;
  if (contentText.length > 420) {
    node.appendChild(h('div', { class: contentCls, text: clipText(contentText, 360) }));
    const fullKey = `conclusion-full:${conclusion.id || `idx-${index}`}`;
    node.appendChild(h('details', {
      class: 'conclusion-full-details rail-details ui-details',
      dataset: { uiKey: fullKey, focusKey: fullKey },
      open: app.ui.open.has(fullKey),
    },
      h('summary', null,
        svgIcon('chevron-right', 'icon chev'),
        h('span', { text: `展开完整结论（${contentText.length} 字）` }),
      ),
      h('div', { class: 'conclusion-content conclusion-content-full', text: contentText }),
    ));
  } else {
    node.appendChild(h('div', { class: contentCls, text: contentText || '（结论内容为空）' }));
  }
  if (reused) {
    node.appendChild(h('div', { class: 'conclusion-reused-note' },
      svgIcon('rotate-ccw'),
      h('span', { text: `${reusedLabel}${conclusion.reused_from ? `（来源：${conclusion.reused_from}）` : ''}。旧结论仍保留可追溯。` }),
    ));
  }
  const evidence = asArray(conclusion.evidence);
  const facts = asArray(conclusion.facts);
  if (evidence.length || facts.length) {
    const evidenceKey = `conclusion-evidence:${conclusion.id || `idx-${index}`}`;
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
    node.appendChild(h('details', {
      class: 'conclusion-evidence rail-details ui-details',
      dataset: { uiKey: evidenceKey, focusKey: evidenceKey },
      open: app.ui.open.has(evidenceKey),
    },
      h('summary', null,
        svgIcon('chevron-right', 'icon chev'),
        h('span', { text: `事实与证据（事实 ${facts.length} · 证据 ${evidence.length}）` }),
      ),
      sections,
    ));
  }
  const meta = [];
  if (conclusion.run_id) meta.push(h('span', null, h('span', { text: '运行 ' }), h('span', { class: 'mono', text: shortId(conclusion.run_id) })));
  if (conclusion.id) meta.push(h('span', null, h('span', { text: '结论 ID ' }), h('span', { class: 'mono', text: shortId(conclusion.id) }), copyButton(conclusion.id, '结论 ID')));
  if (conclusion.request_text || meta.length) {
    const metaKey = `conclusion-meta:${conclusion.id || `idx-${index}`}`;
    node.appendChild(h('details', {
      class: 'conclusion-meta-details rail-details ui-details',
      dataset: { uiKey: metaKey, focusKey: metaKey },
      open: app.ui.open.has(metaKey),
    },
      h('summary', null,
        svgIcon('chevron-right', 'icon chev'),
        h('span', { text: '对应追问与元数据' }),
      ),
      conclusion.request_text ? h('div', { class: 'conclusion-request' },
        h('strong', { text: '对应追问：' }),
        h('span', { text: conclusion.request_text }),
      ) : null,
      meta.length ? h('div', { class: 'conclusion-meta' }, meta) : null,
    ));
  }
  return node;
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
  const sources = collectCandidateSources(candidate);
  const primaryTaskId = asArray(candidate.task_ids).find(Boolean) || (sources.find((s) => s.task_id) || {}).task_id || null;
  const primaryTaskTitle = taskTitleFor(state, primaryTaskId);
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

  const quickMeta = h('div', { class: 'candidate-quick-meta' });
  if (primaryTaskTitle || primaryTaskId) {
    quickMeta.appendChild(h('span', { class: 'candidate-source-task', attrs: { title: primaryTaskId || '' } },
      svgIcon('cpu'), h('span', { text: clipText(primaryTaskTitle || shortId(primaryTaskId, 12), 40) })));
  }
  quickMeta.appendChild(h('span', null, h('span', { text: '更新 ' }), timeNode(candidate.updated_at, { relative: true })));
  if (sources.length) {
    quickMeta.appendChild(h('span', { class: 'candidate-source-count', text: `来源 ${sources.length} 处` }));
  }
  node.appendChild(quickMeta);

  // Show the primary log location inline so the flag's source location is
  // visible without expanding the details ("来源、日志与摘录").
  const primaryLocSource = sources.find((s) => s && s.log_path) || null;
  if (primaryLocSource) {
    const locText = `${primaryLocSource.log_path}${primaryLocSource.line !== null && primaryLocSource.line !== undefined ? `:${primaryLocSource.line}` : ''}`;
    node.appendChild(h('div', { class: 'candidate-loc-row' },
      svgIcon('terminal'),
      h('span', { class: 'candidate-loc-text', text: locText, attrs: { title: locText } }),
      copyButton(locText, '日志位置'),
    ));
  }

  if (stale) {
    node.appendChild(h('div', { class: 'candidate-stale-note', attrs: { role: 'note' } },
      svgIcon('alert-triangle'),
      h('div', null,
        h('strong', { text: '旧材料候选：' }),
        h('span', { text: '来源于旧材料版本，不能视为当前材料的结论；请重新验证后再确认。' }),
      ),
    ));
  }

  if (candidate.decision_note) {
    node.appendChild(h('div', { class: 'candidate-decision-note', text: `人工备注：${candidate.decision_note}` }));
  }

  const actionKey = `candidate:${candidate.id}`;
  const actions = h('div', { class: 'candidate-actions' });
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
    actions.appendChild(h('span', { class: 'hint', text: '核验来源后决定', attrs: { title: '请人工核验来源与原文后再决定' } }));
  } else if (status === 'confirmed') {
    actions.appendChild(buttonNode({
      label: '改为排除',
      icon: 'ban',
      cls: 'btn btn-sm btn-ghost',
      key: actionKey,
      title: '将人工决定改为排除；只影响该候选',
      onClick: () => { void decideCandidate(candidate.id, 'exclude'); },
    }));
    actions.appendChild(h('span', { class: 'hint', text: '已确认', attrs: { title: '已确认：结束本题时会将已确认候选一并保留为依据' } }));
  } else {
    actions.appendChild(buttonNode({
      label: '改为确认',
      icon: 'check',
      cls: 'btn btn-sm btn-ghost',
      key: actionKey,
      title: '将人工决定改为确认；只影响该候选',
      onClick: () => { void decideCandidate(candidate.id, 'confirm'); },
    }));
    actions.appendChild(h('span', { class: 'hint', text: '已排除', attrs: { title: '已排除：旧事件与新来源不会再次提醒；不影响其他候选' } }));
  }
  node.appendChild(actions);

  const sourceKey = `candidate-sources:${candidate.id}`;
  const detail = h('details', {
    class: 'candidate-details rail-details ui-details',
    dataset: { uiKey: sourceKey, focusKey: sourceKey },
    open: app.ui.open.has(sourceKey),
  });
  detail.appendChild(h('summary', null,
    svgIcon('chevron-right', 'icon chev'),
    h('span', { text: `来源、日志与摘录（${sources.length}）` }),
  ));
  const detailBody = h('div', { class: 'candidate-details-body' });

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
  detailBody.appendChild(h('div', { class: 'candidate-meta' }, metaParts));

  const sourceWrap = h('div', { class: 'candidate-sources' },
    h('div', { class: 'candidate-sources-label', text: `全部来源（${sources.length}）` }),
  );
  for (const source of sources) sourceWrap.appendChild(candidateSourceNode(source, state));
  detailBody.appendChild(sourceWrap);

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
    detailBody.appendChild(extra);
  }
  detail.appendChild(detailBody);
  node.appendChild(detail);
  return node;
}

function buildCandidatesFragment(state) {
  const frag = document.createDocumentFragment();
  const candidates = state.candidates || [];
  const pending = candidates.filter((c) => c.status === 'pending');
  const confirmed = candidates.filter((c) => c.status === 'confirmed');
  const excluded = candidates.filter((c) => c.status === 'excluded');
  const card = h('section', { class: 'card candidates-card flag-panel', attrs: { 'aria-labelledby': 'candidates-heading' } });
  card.appendChild(h('div', { class: 'card-head flag-head' },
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
    h('span', { class: 'card-hint', text: '实时 · 人工确认 · 不自动提交' }),
  ));
  if (!candidates.length) {
    card.appendChild(h('div', { class: 'empty-mini flag-empty' },
      svgIcon('flag'),
      h('span', { text: '还没有候选 Flag。Observer 发现疑似 Flag 会在此实时提醒；所有候选都必须由你人工确认或排除。' }),
    ));
    frag.appendChild(card);
    return frag;
  }
  if (pending.length) {
    const pendingList = h('div', { class: 'flag-pending-list' });
    for (const candidate of pending) pendingList.appendChild(buildCandidateNode(candidate, state));
    card.appendChild(pendingList);
  } else if (!confirmed.length) {
    card.appendChild(h('div', { class: 'empty-mini flag-empty' },
      svgIcon('flag'),
      h('span', { text: '当前没有待确认 Flag。' }),
    ));
  }
  // Confirmed flags stay visible in the panel (never hidden behind a
  // collapsed section), so the actual flag and its source location remain
  // one glance away while the problem is active or completed.
  if (confirmed.length) {
    const confirmedWrap = h('div', { class: 'flag-confirmed-list', id: 'flag-confirmed-list' },
      h('div', { class: 'flag-group-label' },
        svgIcon('check-circle'),
        h('span', { text: `已确认 Flag（${confirmed.length}）` }),
      ),
    );
    for (const candidate of confirmed) confirmedWrap.appendChild(buildCandidateNode(candidate, state));
    card.appendChild(confirmedWrap);
  }
  const historyItems = [...excluded];
  if (historyItems.length) {
    const historyKey = 'candidates-history';
    const history = h('details', {
      class: 'flag-history rail-details ui-details',
      dataset: { uiKey: historyKey, focusKey: historyKey },
      open: app.ui.open.has(historyKey),
    });
    history.appendChild(h('summary', null,
      svgIcon('chevron-right', 'icon chev'),
      h('span', { text: `已排除候选（已排除 ${excluded.length}）` }),
    ));
    const list = h('div', { class: 'flag-history-list' });
    for (const candidate of historyItems) list.appendChild(buildCandidateNode(candidate, state));
    history.appendChild(list);
    card.appendChild(history);
  }
  card.appendChild(h('p', { class: 'card-foot-note flag-foot', text: '确认/排除仅影响该候选；不会自动提交，也不会结束本题。旧材料候选不能当作新材料的结论。' }));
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

function taskModuleInfo(task) {
  const kind = task && task.kind ? String(task.kind) : '';
  const meta = metaFor(TASK_KIND_META, kind);
  if (kind === 'custom') {
    const rawInput = task && task.input && typeof task.input === 'object' ? task.input : {};
    const tool = rawInput._tool || rawInput.tool || rawInput.name || null;
    if (tool) {
      const toolName = String(tool);
      if (toolName.startsWith('mcp__')) {
        const rest = toolName.replace(/^mcp__/, '').replace(/__/g, ' / ');
        return { key: `mcp:${toolName}`, label: `MCP · ${rest}`, shortLabel: 'MCP', tone: 'teal', icon: 'bolt' };
      }
      return { key: `custom:${toolName}`, label: `自定义工具 · ${toolName}`, shortLabel: '自定义', tone: 'teal', icon: 'bolt' };
    }
    return { key: 'custom', label: meta.label || '自定义工具', shortLabel: '自定义', tone: meta.tone || 'teal', icon: 'bolt' };
  }
  return {
    key: kind || 'other',
    label: meta.label || kind || '其他任务',
    shortLabel: meta.label || kind || '其他',
    tone: meta.tone || 'gray',
    icon: kind === 'shell' ? 'terminal' : kind === 'search' ? 'search' : kind === 'fingerprint' ? 'fingerprint' : kind === 'dialogue' ? 'chat' : kind === 'text_analysis' ? 'file' : 'cpu',
  };
}

function taskIsAnomaly(task, state) {
  if (!task) return false;
  if (task.status === 'failed' || task.status === 'interrupted' || task.status === 'waiting_material') return true;
  const report = latestReportForTask(task, state);
  if (report && (report.status === 'failed' || report.error || missingBlockersOfReport(report).length)) return true;
  return false;
}

function taskLatestAttempt(task) {
  const attempts = asArray(task && task.attempts).slice().sort((a, b) => {
    const na = Number(a && a.attempt_no) || 0;
    const nb = Number(b && b.attempt_no) || 0;
    if (na !== nb) return na - nb;
    return String((a && a.created_at) || '').localeCompare(String((b && b.created_at) || ''));
  });
  return attempts.find((a) => a && a.is_current) || attempts[attempts.length - 1] || null;
}

function taskTimingInfo(task) {
  const attempt = taskLatestAttempt(task);
  const startRaw = (attempt && attempt.started_at) || (task && task.created_at) || '';
  const start = parseDate(startRaw);
  const finishRaw = (attempt && attempt.finished_at) || '';
  const finished = parseDate(finishRaw);
  const running = Boolean(task && task.status === 'running' && start && !finished);
  return { attempt, startRaw, start, finishRaw, finished, running };
}

function taskDurationText(task) {
  const timing = taskTimingInfo(task);
  if (!timing.start) return '';
  if (timing.running) {
    return fmtLiveClock(Math.max(0, (serverNowMs() - timing.start.getTime()) / 1000));
  }
  const finished = timing.finished || parseDate(task && task.updated_at);
  if (!finished) return '';
  const seconds = Math.max(0, (finished.getTime() - timing.start.getTime()) / 1000);
  return seconds ? fmtDuration(seconds) : '';
}

function taskRowSnippet(task, state) {
  const report = latestReportForTask(task, state);
  if (report && report.error) return { kind: 'error', text: `错误：${report.error}` };
  if (report && report.status === 'failed') return { kind: 'error', text: '最新报告状态：失败' };
  if (report && report.summary) return { kind: 'summary', text: report.summary };
  const missing = taskMissingItems(task, state);
  if (missing.length) return { kind: 'warn', text: `缺少材料：${missing.map((m) => m.name).join('、')}` };
  if (task.status === 'running') return { kind: 'muted', text: '任务运行中，等待报告…' };
  if (task.status === 'queued') return { kind: 'muted', text: '排队等待执行…' };
  if (task.status === 'completed') return { kind: 'muted', text: '任务已完成，暂无报告摘要。' };
  if (task.status === 'cancelled') return { kind: 'muted', text: '任务已取消。' };
  return { kind: 'muted', text: '暂无摘要。' };
}

function buildTasksFragment(state) {
  const frag = document.createDocumentFragment();
  const tasks = (state.tasks || []).filter((task) => task && task.id);
  const counts = taskCounts(tasks);
  const card = h('section', { class: 'card tasks-card rail-section', attrs: { 'aria-labelledby': 'tasks-heading' } });
  const summaryBits = [];
  if (counts.running) summaryBits.push(`运行 ${counts.running}`);
  if (counts.queued) summaryBits.push(`排队 ${counts.queued}`);
  if (counts.waiting) summaryBits.push(`等待材料 ${counts.waiting}`);
  if (counts.completed) summaryBits.push(`完成 ${counts.completed}`);
  if (counts.failed) summaryBits.push(`失败 ${counts.failed}`);
  if (counts.interrupted) summaryBits.push(`中断 ${counts.interrupted}`);
  card.appendChild(h('div', { class: 'card-head rail-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('cpu')),
      h('h2', { class: 'card-title', id: 'tasks-heading', text: '任务' }),
      h('span', { class: 'count-pill', text: String(tasks.length) }),
      summaryBits.length ? h('span', { class: 'card-hint', text: summaryBits.join(' · ') }) : null,
    ),
    h('span', { class: 'card-hint', text: '按模块分组 · 默认折叠 · 点击展开' }),
  ));
  if (!tasks.length) {
    card.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('cpu'),
      h('span', { text: '还没有任务。协作代理会在收到目标与材料后规划任务；任务状态、尝试记录与报告会显示在这里。' }),
    ));
    frag.appendChild(card);
    return frag;
  }

  const anomalyTasks = tasks.filter((task) => taskIsAnomaly(task, state));
  const rest = tasks.filter((task) => !anomalyTasks.includes(task));
  const groups = [];
  if (anomalyTasks.length) {
    groups.push({
      key: 'anomaly',
      label: '异常与受阻',
      tone: 'red',
      icon: 'alert-triangle',
      tasks: anomalyTasks,
      error: true,
    });
  }
  const moduleMap = new Map();
  for (const task of rest) {
    const info = taskModuleInfo(task);
    if (!moduleMap.has(info.key)) moduleMap.set(info.key, { key: info.key, label: info.label, tone: info.tone, icon: info.icon, tasks: [], error: false });
    moduleMap.get(info.key).tasks.push(task);
  }
  for (const group of moduleMap.values()) groups.push(group);

  const groupWrap = h('div', { class: 'rail-groups task-groups' });
  for (const group of groups) {
    const groupKey = `task-group:${group.key}`;
    const groupDetails = h('details', {
      class: `rail-group task-group${group.error ? ' is-error' : ''}`,
      dataset: { uiKey: groupKey, focusKey: groupKey, taskGroup: group.key },
      open: app.ui.open.has(groupKey),
    });
    const groupCounts = taskCounts(group.tasks);
    const groupMetaBits = [];
    if (groupCounts.running) groupMetaBits.push(`运行 ${groupCounts.running}`);
    if (groupCounts.queued) groupMetaBits.push(`排队 ${groupCounts.queued}`);
    if (groupCounts.failed) groupMetaBits.push(`失败 ${groupCounts.failed}`);
    if (groupCounts.waiting) groupMetaBits.push(`等待材料 ${groupCounts.waiting}`);
    if (groupCounts.interrupted) groupMetaBits.push(`中断 ${groupCounts.interrupted}`);
    if (groupCounts.completed) groupMetaBits.push(`完成 ${groupCounts.completed}`);
    if (group.error || groupCounts.failed || groupCounts.interrupted || groupCounts.waiting) {
      groupDetails.classList.add('has-alert');
    }
    groupDetails.appendChild(h('summary', { class: 'rail-group-summary' },
      svgIcon('chevron-right', 'icon chev'),
      svgIcon(group.icon || 'cpu', 'icon rail-group-icon'),
      h('span', { class: 'rail-group-title', text: group.label }),
      h('span', { class: `count-pill${group.error ? ' tone-red' : ''}`, text: String(group.tasks.length) }),
      groupMetaBits.length ? h('span', { class: 'rail-group-meta', text: groupMetaBits.join(' · ') }) : null,
    ));
    const body = h('div', { class: 'rail-group-body task-group-body' });
    for (const task of group.tasks) body.appendChild(buildTaskCard(task, state));
    groupDetails.appendChild(body);
    groupWrap.appendChild(groupDetails);
  }
  card.appendChild(groupWrap);
  frag.appendChild(card);
  return frag;
}

function renderTasks(force) {
  const container = byId('tasks-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'tasks', tasksSignature(state), () => buildTasksFragment(state), { force: force === true });
}

/* ------------------------------ 报告（检查器） ------------------------------ */

function reportsSignature(state) {
  return JSON.stringify([
    state.reports,
    state.tasks.map((t) => [t.id, t.title, t.kind, t.input && typeof t.input === 'object' ? (t.input._tool || t.input.tool || null) : null]),
    state.snapshots.map((s) => [s.id, s.task_id, s.status]),
    state.problem.status,
  ]);
}

function allReports(state) {
  const map = new Map();
  for (const report of asArray(state && state.reports)) {
    if (report && report.id && !map.has(report.id)) map.set(report.id, report);
  }
  for (const task of asArray(state && state.tasks)) {
    const latest = task && task.latest_report;
    if (latest && latest.id && !map.has(latest.id)) map.set(latest.id, { ...latest, task_id: latest.task_id || task.id, task_title: latest.task_title || task.title });
  }
  return Array.from(map.values()).sort(compareReportsDesc);
}

function taskForReport(state, report) {
  if (!report || !report.task_id) return null;
  return asArray(state && state.tasks).find((task) => task && task.id === report.task_id) || null;
}

function reportGroupInfo(state, report) {
  const task = taskForReport(state, report);
  if (task) return taskModuleInfo(task);
  return { key: 'other', label: '未关联任务', shortLabel: '其他', tone: 'gray', icon: 'file' };
}

function reportHasError(report) {
  return Boolean(report && (report.error || report.status === 'failed'));
}

function renderReports(force) {
  const container = byId('reports-region');
  if (!container || !app.problem) return;
  const state = app.problem;
  renderRegion(container, 'reports', reportsSignature(state), () => buildReportsFragment(state), { force: force === true });
}

function buildReportsFragment(state) {
  const frag = document.createDocumentFragment();
  const reports = allReports(state);
  const errorCount = reports.filter(reportHasError).length;
  const card = h('section', { class: 'card reports-card rail-section', attrs: { 'aria-labelledby': 'reports-heading' } });
  card.appendChild(h('div', { class: 'card-head rail-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('file')),
      h('h2', { class: 'card-title', id: 'reports-heading', text: '报告' }),
      h('span', { class: 'count-pill', text: String(reports.length) }),
      errorCount ? badgeNode(`${errorCount} 异常`, 'red', { dot: true }) : null,
    ),
    h('span', { class: 'card-hint', text: '缩略显示 · 按模块分组 · 点击展开完整报告' }),
  ));
  if (!reports.length) {
    card.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('file'),
      h('span', { text: '还没有报告。任务完成后报告会以缩略形式汇总在这里；旧报告仅作追溯，不覆盖新结果。' }),
    ));
    frag.appendChild(card);
    return frag;
  }
  const groupMap = new Map();
  for (const report of reports) {
    const info = reportGroupInfo(state, report);
    if (!groupMap.has(info.key)) {
      groupMap.set(info.key, {
        key: info.key,
        label: info.label,
        tone: info.tone,
        icon: info.icon,
        reports: [],
        errors: 0,
        latestAt: 0,
      });
    }
    const group = groupMap.get(info.key);
    group.reports.push(report);
    if (reportHasError(report)) group.errors += 1;
    const t = parseDate(report.created_at);
    group.latestAt = Math.max(group.latestAt, t ? t.getTime() : 0);
  }
  const groups = Array.from(groupMap.values()).sort((a, b) => {
    if (a.errors !== b.errors) return b.errors - a.errors;
    if (a.latestAt !== b.latestAt) return b.latestAt - a.latestAt;
    return a.label.localeCompare(b.label, 'zh-CN');
  });
  const wrap = h('div', { class: 'rail-groups report-groups' });
  for (const group of groups) {
    const groupKey = `report-group:${group.key}`;
    const groupDetails = h('details', {
      class: `rail-group report-group${group.errors ? ' is-error has-alert' : ''}`,
      dataset: { uiKey: groupKey, focusKey: groupKey, reportGroup: group.key },
      open: app.ui.open.has(groupKey),
    });
    const roundSet = new Set();
    for (const report of group.reports) {
      if (report.processed_round !== null && report.processed_round !== undefined) roundSet.add(String(report.processed_round));
    }
    const rounds = Array.from(roundSet).sort((a, b) => Number(b) - Number(a));
    const metaBits = [];
    if (rounds.length) metaBits.push(`轮次 ${rounds.slice(0, 5).join(' / ')}${rounds.length > 5 ? '…' : ''}`);
    groupDetails.appendChild(h('summary', { class: 'rail-group-summary' },
      svgIcon('chevron-right', 'icon chev'),
      svgIcon(group.icon || 'file', 'icon rail-group-icon'),
      h('span', { class: 'rail-group-title', text: group.label }),
      h('span', { class: `count-pill${group.errors ? ' tone-red' : ''}`, text: String(group.reports.length) }),
      group.errors ? badgeNode(`${group.errors} 异常`, 'red', { dot: true }) : null,
      metaBits.length ? h('span', { class: 'rail-group-meta', text: metaBits.join(' · ') }) : null,
    ));
    const body = h('div', { class: 'rail-group-body report-group-body' });
    for (const report of group.reports) {
      body.appendChild(buildReportRow(report, state, taskForReport(state, report)));
    }
    groupDetails.appendChild(body);
    wrap.appendChild(groupDetails);
  }
  card.appendChild(wrap);
  frag.appendChild(card);
  return frag;
}

function buildReportRow(report, state, task) {
  const key = `report-row:${report.id}`;
  const statusMeta = metaFor(REPORT_STATUS_META, report.status);
  const hasError = reportHasError(report);
  const known = asArray(report.known);
  const unknown = asArray(report.unknown);
  const findings = asArray(report.candidates);
  const blockers = asArray(report.blockers);
  const details = h('details', {
    class: `report-row rail-report${hasError ? ' is-error' : ''}${report.late ? ' report-late' : ''}`,
    dataset: { uiKey: key, focusKey: key, reportId: report.id },
    open: app.ui.open.has(key),
  });
  const roundText = report.processed_round !== null && report.processed_round !== undefined
    ? `第 ${report.processed_round} 轮处理`
    : '尚未处理';
  const statsBits = [`已知 ${known.length}`, `未知 ${unknown.length}`];
  if (findings.length) statsBits.push(`候选 ${findings.length}`);
  if (blockers.length) statsBits.push(`阻断 ${blockers.length}`);
  details.appendChild(h('summary', { class: 'report-row-summary' },
    h('span', { class: 'report-row-top' },
      h('span', { class: `status-dot tone-${statusMeta.tone}${statusMeta.live ? ' is-live' : ''}`, attrs: { 'aria-hidden': 'true' } }),
      badgeNode(statusMeta.label, statusMeta.tone),
      h('span', { class: 'report-row-title', text: report.task_title || (task && task.title) || '未命名任务' }),
      h('span', { class: 'report-row-time' }, timeNode(report.created_at)),
      svgIcon('chevron-right', 'icon chev report-row-chev'),
    ),
    h('span', { class: 'report-row-tags' },
      h('span', { class: 'tag', text: roundText }),
      report.late ? h('span', { class: 'tag tone-violet', text: '迟到报告' }) : null,
      h('span', { class: 'report-row-stats', text: statsBits.join(' · ') }),
    ),
    hasError ? h('span', { class: 'report-row-error', text: `错误：${report.error || '报告状态为失败'}` }) : null,
    h('span', { class: `report-row-snippet${report.summary ? '' : ' is-empty'}`, text: clipText(report.summary || '（报告没有摘要）', 260) }),
  ));
  const body = h('div', { class: 'report-row-body' });
  if (task) {
    body.appendChild(h('div', { class: 'report-row-actions' },
      buttonNode({
        label: '定位任务',
        icon: 'cpu',
        cls: 'btn btn-sm btn-ghost',
        onClick: () => openTaskInInspector(task.id),
      }),
    ));
  }
  body.appendChild(buildReportBox(report, state, {
    label: '完整报告',
    task: task || (report.task_id ? { id: report.task_id } : null),
    showTask: true,
  }));
  details.appendChild(body);
  return details;
}

function buildTaskReportThumb(task, report, state) {
  const statusMeta = metaFor(REPORT_STATUS_META, report.status);
  const known = asArray(report.known);
  const unknown = asArray(report.unknown);
  const findings = asArray(report.candidates);
  const blockers = asArray(report.blockers);
  const hasError = reportHasError(report);
  const box = h('div', { class: `task-report-thumb${hasError ? ' is-error' : ''}${report.late ? ' report-late' : ''}` });
  box.appendChild(h('div', { class: 'report-head' },
    h('span', { class: 'report-label', text: '最新报告' }),
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true }),
    report.late ? badgeNode('迟到报告', 'violet', { title: '该报告在恢复或重试后迟到到达，仅作追溯，不覆盖当前结果' }) : null,
    report.processed_round !== null && report.processed_round !== undefined
      ? badgeNode(`第 ${report.processed_round} 轮处理`, 'blue')
      : badgeNode('尚未处理', 'gray'),
    h('span', { class: 'report-time' }, timeNode(report.created_at)),
  ));
  box.appendChild(h('div', {
    class: `report-summary${report.summary ? '' : ' is-empty'}`,
    text: clipText(report.summary || '（报告没有摘要）', 320),
  }));
  if (report.error) {
    box.appendChild(h('div', { class: 'report-error', attrs: { role: 'note' } },
      svgIcon('alert-circle'),
      h('span', { text: `执行错误：${report.error}` }),
    ));
  }
  const blockersNode = buildBlockersNode(report, state);
  if (blockersNode) box.appendChild(blockersNode);
  const stats = [`已知 ${known.length}`, `未知 ${unknown.length}`];
  if (findings.length) stats.push(`候选 ${findings.length}`);
  const foot = h('div', { class: 'report-foot' },
    h('span', { text: stats.join(' · ') }),
    h('span', { class: 'mono', text: shortId(report.id, 12), attrs: { title: report.id } }),
    copyButton(report.id, '报告 ID'),
  );
  if (report.snapshot_id) {
    const snapBtn = h('button', {
      type: 'button',
      class: 'text-link',
      attrs: { title: `查看快照 ${report.snapshot_id}` },
    }, svgIcon('layers'), h('span', { text: `快照 ${shortId(report.snapshot_id, 10)}` }));
    snapBtn.addEventListener('click', () => openSnapshotModal(task.id, report.snapshot_id, snapBtn));
    foot.appendChild(snapBtn);
  }
  box.appendChild(foot);
  return box;
}

function focusInspectorRow(panelId, attr, value, uiKey) {
  const panel = byId(panelId);
  if (!panel) return;
  const row = Array.from(panel.querySelectorAll(`[${attr}]`)).find((el) => el.getAttribute(attr) === value);
  if (!row) return;
  if (row.tagName === 'DETAILS') row.open = true;
  try { row.scrollIntoView({ behavior: 'smooth', block: 'nearest' }); } catch { /* ignore */ }
  const summary = row.querySelector('summary');
  if (summary && typeof summary.focus === 'function') {
    try { summary.focus({ preventScroll: true }); } catch { /* ignore */ }
  }
  row.classList.remove('row-flash');
  void row.offsetWidth;
  row.classList.add('row-flash');
  setTimeout(() => row.classList.remove('row-flash'), 1600);
  if (uiKey && !app.ui.open.has(uiKey)) app.ui.open.add(uiKey);
}

function openReportInInspector(reportId) {
  if (!app.problem || !reportId) return;
  const report = allReports(app.problem).find((item) => item && item.id === reportId);
  if (!report) return;
  const info = reportGroupInfo(app.problem, report);
  app.ui.open.add(`report-group:${info.key}`);
  app.ui.open.add(`report-row:${reportId}`);
  selectInspectorTab('reports');
  renderReports(true);
  focusInspectorRow('inspector-panel-reports', 'data-report-id', reportId, `report-row:${reportId}`);
}

function openTaskInInspector(taskId) {
  if (!app.problem || !taskId) return;
  const task = asArray(app.problem.tasks).find((item) => item && item.id === taskId);
  if (!task) return;
  const groupKey = taskIsAnomaly(task, app.problem) ? 'anomaly' : taskModuleInfo(task).key;
  app.ui.open.add(`task-group:${groupKey}`);
  app.ui.open.add(`task-row:${taskId}`);
  selectInspectorTab('tasks');
  renderTasks(true);
  focusInspectorRow('inspector-panel-tasks', 'data-task-id', taskId, `task-row:${taskId}`);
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
  if (attempt.started_at && !attempt.finished_at && (attempt.status === 'running' || (attempt.is_current && task && task.status === 'running'))) {
    meta.appendChild(h('span', { class: 'attempt-live' }, h('span', { text: '耗时 ' }), liveElapsedNode(attempt.started_at, { className: 'task-live-elapsed' })));
  }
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
    h('span', { text: `尝试记录与历史报告 · 尝试 ${attempts.length} · 更早报告 ${reports.history.length}` }),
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
      const itemKey = `task-history-report:${task.id}:${report.id}`;
      const statusMeta = metaFor(REPORT_STATUS_META, report.status);
      const item = h('details', {
        class: `history-report rail-report-item${reportHasError(report) ? ' is-error' : ''}${report.late ? ' report-late' : ''}`,
        dataset: { uiKey: itemKey, focusKey: itemKey },
        open: app.ui.open.has(itemKey),
      });
      item.appendChild(h('summary', { class: 'history-report-summary-row' },
        svgIcon('chevron-right', 'icon chev'),
        badgeNode(statusMeta.label, statusMeta.tone, { dot: true }),
        h('span', { class: 'history-report-label', text: '历史报告' }),
        report.processed_round !== null && report.processed_round !== undefined
          ? badgeNode(`第 ${report.processed_round} 轮`, 'blue')
          : badgeNode('未处理', 'gray'),
        h('span', { class: 'report-time' }, timeNode(report.created_at)),
      ));
      item.appendChild(h('div', { class: 'history-report-body' },
        h('div', { class: 'history-report-summary', text: clipText(report.summary || '（报告没有摘要）', 260) }),
        report.error ? h('div', { class: 'report-error', attrs: { role: 'note' } }, svgIcon('alert-circle'), h('span', { text: `执行错误：${report.error}` })) : null,
        buildReportBox(report, state, { label: '历史报告', task }),
      ));
      list.appendChild(item);
    }
    body.appendChild(list);
  }
  details.appendChild(body);
  return details;
}

function buildTaskCard(task, state) {
  const statusMeta = metaFor(TASK_STATUS_META, task.status);
  const moduleInfo = taskModuleInfo(task);
  const avail = controlAvailability(state);
  const reports = reportsForTask(task, state);
  const snapshots = snapshotsForTask(task, state);
  const retryAvail = taskRetryAvailability(task, state);
  const rowKey = `task-row:${task.id}`;
  const snippet = taskRowSnippet(task, state);
  const attemptsCount = Number(task.attempt_count) || asArray(task.attempts).length || 0;
  const timing = taskTimingInfo(task);
  const duration = taskDurationText(task);
  const latestAttempt = taskLatestAttempt(task);
  const logPath = (reports.latest && reports.latest.log_path) || (latestAttempt && latestAttempt.log_path) || '';
  const workspacePath = (latestAttempt && latestAttempt.workspace_path) || '';

  const row = h('details', {
    class: `task-row rail-task task-${task.status || 'unknown'}${taskIsAnomaly(task, state) ? ' is-anomaly' : ''}`,
    dataset: { uiKey: rowKey, focusKey: rowKey, taskId: task.id },
    attrs: { 'aria-label': `任务 ${task.title || ''}` },
    open: app.ui.open.has(rowKey),
  });
  row.appendChild(h('summary', { class: 'task-row-summary' },
    h('span', { class: 'task-row-top' },
      h('span', { class: `status-dot tone-${statusMeta.tone}${statusMeta.live ? ' is-live' : ''}`, attrs: { 'aria-hidden': 'true' } }),
      badgeNode(statusMeta.label, statusMeta.tone),
      h('span', { class: 'task-row-title', text: task.title || '未命名任务' }),
      h('span', { class: 'report-row-time' }, timeNode(task.updated_at, { relative: true })),
      svgIcon('chevron-right', 'icon chev task-row-chev'),
    ),
    h('span', { class: 'task-row-meta' },
      h('span', { class: `tag tone-${moduleInfo.tone}`, text: moduleInfo.label }),
      h('span', { class: 'task-row-time', text: `尝试 ${attemptsCount}` }),
      timing.running && timing.start
        ? h('span', { class: 'task-row-time task-live-time' }, h('span', { text: '耗时 ' }), liveElapsedNode(timing.startRaw, { className: 'task-live-elapsed' }))
        : (duration ? h('span', { class: 'task-row-time', text: `耗时 ${duration}` }) : null),
      Number(task.suppressed_count) > 0 ? h('span', { class: 'task-row-time suppressed', text: `合并 ${task.suppressed_count} 次` }) : null,
    ),
    h('span', {
      class: `task-row-snippet${snippet.kind === 'error' ? ' is-error' : snippet.kind === 'warn' ? ' is-warn' : ''}`,
      text: clipText(snippet.text, 260),
    }),
  ));

  const body = h('div', { class: 'task-row-body' });
  const toolbar = h('div', { class: 'task-row-toolbar' });
  toolbar.appendChild(buttonNode({
    label: '重试任务',
    icon: 'rotate-ccw',
    cls: 'btn btn-sm btn-ghost',
    key: `task-retry:${task.id}`,
    disabled: !retryAvail.allowed,
    title: retryAvail.reason,
    onClick: () => { void retryTask(task.id); },
  }));
  if (reports.latest) {
    toolbar.appendChild(buttonNode({
      label: '完整报告',
      icon: 'arrow-right',
      cls: 'btn btn-sm btn-ghost',
      title: '切换到报告页签并展开该任务的完整报告',
      onClick: () => openReportInInspector(reports.latest.id),
    }));
  }
  if (logPath) {
    toolbar.appendChild(buttonNode({
      label: '复制日志路径',
      icon: 'copy',
      cls: 'btn btn-sm btn-ghost',
      title: logPath,
      onClick: () => { void copyToClipboard(logPath, '日志路径'); },
    }));
  }
  if (workspacePath) {
    toolbar.appendChild(buttonNode({
      label: '复制工作区路径',
      icon: 'copy',
      cls: 'btn btn-sm btn-ghost',
      title: workspacePath,
      onClick: () => { void copyToClipboard(workspacePath, '工作区路径'); },
    }));
  }
  body.appendChild(toolbar);

  const metaRow = h('div', { class: 'task-meta-row' },
    h('span', { class: 'meta-item' }, h('span', { text: 'ID ' }), h('span', { class: 'mono', text: shortId(task.id, 12), attrs: { title: task.id } }), copyButton(task.id, '任务 ID')),
    h('span', { class: 'meta-item' }, svgIcon('history'), h('span', { text: '尝试 ' }), h('strong', { text: String(attemptsCount) })),
    task.current_attempt_id ? h('span', { class: 'meta-item' }, h('span', { text: '当前 ' }), h('span', { class: 'mono', text: shortId(task.current_attempt_id, 12), attrs: { title: task.current_attempt_id } })) : null,
    Number(task.suppressed_count) > 0
      ? h('span', {
          class: 'meta-item suppressed',
          attrs: { title: task.last_suppressed_at ? `最近一次合并：${fmtDateTime(task.last_suppressed_at)}` : '重复提议被合并' },
        }, svgIcon('layers'), h('span', { text: `重复提议已合并 ${task.suppressed_count} 次` }))
      : null,
    h('span', { class: 'meta-item' }, h('span', { text: '创建 ' }), timeNode(task.created_at, { relative: true })),
    h('span', { class: 'meta-item' }, h('span', { text: '更新 ' }), timeNode(task.updated_at, { relative: true })),
    timing.running && timing.start
      ? h('span', { class: 'meta-item task-live-time' }, svgIcon('clock'), h('span', { text: '已运行 ' }), liveElapsedNode(timing.startRaw, { className: 'task-live-elapsed' }))
      : null,
  );
  body.appendChild(metaRow);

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
    body.appendChild(reqRow);
  }

  const missingInline = buildTaskMissingInline(task, state, avail);
  if (missingInline) body.appendChild(missingInline);

  const inputRow = h('div', { class: 'input-summary' },
    h('span', { class: 'label', text: '输入摘要' }),
    h('span', { class: 'value', text: summarizeInput(task.input) }),
  );
  body.appendChild(inputRow);

  if (reports.latest) {
    body.appendChild(buildTaskReportThumb(task, reports.latest, state));
  } else {
    body.appendChild(h('div', { class: 'empty-mini' }, svgIcon('file'), h('span', { text: '该任务还没有报告。' })));
  }

  const snapshotBar = buildTaskSnapshotBar(task, state, snapshots, avail);
  if (snapshotBar) body.appendChild(snapshotBar);

  body.appendChild(buildTaskDetails(task, state, reports, snapshots));
  row.appendChild(body);
  return row;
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
  const key = `material-details:${material.id}`;
  const node = h('details', {
    class: 'material-card material-details rail-details ui-details',
    dataset: { uiKey: key, focusKey: key, materialId: material.id },
    open: app.ui.open.has(key),
  });
  node.appendChild(h('summary', { class: 'material-summary' },
    svgIcon('chevron-right', 'icon chev'),
    h('span', { class: 'material-version', text: `v${material.version_no}` }),
    badgeNode(kindMeta.label, kindMeta.tone),
    material.share_allowed
      ? badgeNode('可外发', 'teal', { icon: 'shield', title: '该材料允许经脱敏后发送给外部服务；私有标记仍会被移除' })
      : badgeNode('仅本地', 'gray', { icon: 'shield', title: '该材料内容不会发送给外部模型或搜索服务' }),
    h('span', { class: 'file-size', text: fmtBytes(material.size) }),
    h('span', { class: 'file-time' }, timeNode(material.created_at, { relative: true })),
  ));
  const body = h('div', { class: 'material-body' });
  const head = h('div', { class: 'material-head' },
    h('span', { class: 'material-version', text: `v${material.version_no}` }),
    badgeNode(kindMeta.label, kindMeta.tone),
    h('span', { class: 'file-size', text: fmtBytes(material.size) }),
    h('span', { class: 'file-size', text: material.mime || '未知 MIME' }),
    h('span', { class: 'file-time' }, timeNode(material.created_at, { relative: true })),
  );
  body.appendChild(head);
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
  body.appendChild(meta);
  const probeNodes = buildProbeNodes(material);
  if (probeNodes.grid) body.appendChild(probeNodes.grid);
  if (probeNodes.interactionNode) body.appendChild(probeNodes.interactionNode);
  if (probeNodes.unknownNode) body.appendChild(probeNodes.unknownNode);
  if (probeNodes.notesNode) body.appendChild(probeNodes.notesNode);
  if (!probeNodes.grid && !probeNodes.interactionNode && !probeNodes.unknownNode && !probeNodes.notesNode) {
    body.appendChild(h('div', { class: 'empty-mini' }, svgIcon('info'), h('span', { text: '暂无探测摘要。' })));
  }
  if (unknownFields.length === 0 && !probeNodes.grid && !probeNodes.interactionNode) {
    body.appendChild(h('p', { class: 'card-foot-note', text: '该材料未产生结构化探测信息；文件仍已只读保存。' }));
  }
  if (probeNodes.rawNode) body.appendChild(probeNodes.rawNode);
  node.appendChild(body);
  return node;
}

function buildMaterialsFragment(state) {
  const frag = document.createDocumentFragment();
  const materials = state.materials || [];
  const avail = controlAvailability(state);
  const card = h('section', { class: 'card materials-card rail-section', attrs: { 'aria-labelledby': 'materials-heading' } });
  card.appendChild(h('div', { class: 'card-head rail-head' },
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
    card.appendChild(h('p', { class: 'card-foot-note', text: '原始附件只读保存；重新上传同名文件会生成新版本而不是覆盖旧版本。' }));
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
      versions.length > 1 ? badgeNode('旧版本保留', 'amber', { title: '同名多版本：旧版本与历史报告仍可追溯；旧材料候选会被标记' }) : null,
    ));
    for (const material of versions) groupNode.appendChild(buildMaterialCard(material, state));
    wrap.appendChild(groupNode);
  }
  card.appendChild(wrap);
  card.appendChild(h('p', {
    class: 'card-foot-note',
    text: '只有标记为「允许外发」的材料内容才可能经脱敏后提供给外部服务；原件与快照均保存在本地工作目录。',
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
  const key = `fp-row:${fp.id}`;
  const candidates = asArray(fp.candidates);
  const node = h('details', {
    class: `fp-card fp-row rail-details${cls ? ' ' + cls : ''}`,
    dataset: { uiKey: key, focusKey: key, fpId: fp.id },
    attrs: { 'aria-label': `指纹记录（${statusMeta.label}）` },
    open: app.ui.open.has(key),
  });

  let matchText = '';
  if (failure) {
    const labels = { unconfigured: '服务未配置', timeout: '匹配超时', error: '匹配失败' };
    matchText = `${labels[statusKey] || '指纹异常'}${fp.error ? ` · ${clipText(fp.error, 60)}` : ''}`;
  } else if (statusKey === 'no_match') {
    matchText = '无匹配（正常）';
  } else if (candidates.length) {
    const first = candidates[0];
    matchText = `候选 ${candidates.length} · ${clipText((first && first.title) || '未命名条目', 36)}`;
  } else {
    matchText = '匹配完成，无候选';
  }
  node.appendChild(h('summary', { class: 'fp-summary' },
    svgIcon('chevron-right', 'icon chev'),
    badgeNode(kindMeta.label, kindMeta.tone),
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true }),
    h('span', { class: `fp-match-summary${failure ? ' is-error' : ''}`, text: matchText }),
    h('span', { class: 'fp-backend', text: fp.backend || '未知后端' }),
    h('span', { class: 'fp-time' }, timeNode(fp.created_at, { relative: true })),
  ));

  const body = h('div', { class: 'fp-body' });
  const head = h('div', { class: 'fp-head' },
    badgeNode(kindMeta.label, kindMeta.tone),
    badgeNode(statusMeta.label, statusMeta.tone, { dot: true }),
    h('span', { class: 'fp-backend', text: fp.backend || '未知后端' }),
    h('span', { class: 'fp-time' }, timeNode(fp.created_at)),
  );
  body.appendChild(head);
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
  body.appendChild(meta);

  if (failure) {
    const labels = {
      unconfigured: '指纹服务未配置，未执行匹配。',
      timeout: '指纹匹配超时。',
      error: '指纹匹配失败。',
    };
    body.appendChild(h('div', { class: 'fp-error', attrs: { role: 'note' } },
      svgIcon(statusKey === 'unconfigured' ? 'info' : 'alert-triangle'),
      h('span', { text: `${labels[statusKey] || '指纹服务异常。'}${fp.error ? ` ${fp.error}` : ''}` }),
    ));
  } else if (statusKey === 'no_match') {
    body.appendChild(h('p', { class: 'fp-note', text: '正常完成，未匹配到本地知识库条目（无匹配不是错误）。' }));
  } else if (statusKey === 'ok' && !candidates.length) {
    body.appendChild(h('p', { class: 'fp-note', text: '匹配完成，但未返回候选条目。' }));
  }
  if (fp.error && !failure) {
    body.appendChild(h('div', { class: 'fp-error', attrs: { role: 'note' } },
      svgIcon('alert-circle'),
      h('span', { text: fp.error }),
    ));
  }

  if (candidates.length) {
    const wrap = h('div', { class: 'fp-candidates' });
    candidates.forEach((cand, index) => {
      if (!cand || typeof cand !== 'object') return;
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
      if (cand.excerpt) {
        const excerptKey = `fp-excerpt:${fp.id}:${index}`;
        c.appendChild(h('details', {
          class: 'fp-excerpt-details rail-details ui-details',
          dataset: { uiKey: excerptKey, focusKey: excerptKey },
          open: app.ui.open.has(excerptKey),
        },
          h('summary', null, svgIcon('chevron-right', 'icon chev'), h('span', { text: '查看摘录' })),
          h('pre', { class: 'fp-excerpt', text: String(cand.excerpt) }),
        ));
      }
      wrap.appendChild(c);
    });
    body.appendChild(wrap);
  }
  node.appendChild(body);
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
  const card = h('section', { class: 'card fingerprints-card rail-section', attrs: { 'aria-labelledby': 'fingerprints-heading' } });
  card.appendChild(h('div', { class: 'card-head rail-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('fingerprint')),
      h('h2', { class: 'card-title', id: 'fingerprints-heading', text: '指纹记录' }),
      h('span', { class: 'count-pill', text: String(fingerprints.length) }),
    ),
    h('span', { class: 'card-hint', text: '初始 / 报告 / 任务指纹 · 缩略显示 · 点击展开' }),
  ));
  if (!fingerprints.length) {
    card.appendChild(h('div', { class: 'empty-mini' },
      svgIcon('fingerprint'),
      h('span', { text: '尚无指纹记录。上传材料并运行后，初始指纹、报告指纹与任务指纹会记录在此；未配置或调用失败也会明确显示。' }),
    ));
    frag.appendChild(card);
    return frag;
  }
  const kindOrder = ['initial', 'report', 'task'];
  const groups = new Map();
  for (const fp of fingerprints) {
    const kind = fp && fp.kind ? String(fp.kind) : 'unknown';
    if (!groups.has(kind)) groups.set(kind, []);
    groups.get(kind).push(fp);
  }
  const kinds = Array.from(groups.keys()).sort((a, b) => {
    const ia = kindOrder.indexOf(a);
    const ib = kindOrder.indexOf(b);
    if (ia !== ib) return (ia < 0 ? 99 : ia) - (ib < 0 ? 99 : ib);
    return a.localeCompare(b);
  });
  const wrap = h('div', { class: 'fp-groups' });
  for (const kind of kinds) {
    const listItems = groups.get(kind);
    const kindMeta = metaFor(FINGERPRINT_KIND_META, kind);
    const group = h('div', { class: 'fp-group' });
    group.appendChild(h('div', { class: 'fp-kind-head' },
      badgeNode(kindMeta.label, kindMeta.tone),
      h('span', { class: 'count-pill', text: String(listItems.length) }),
    ));
    const list = h('div', { class: 'fp-list' });
    for (const fp of listItems) list.appendChild(buildFingerprintNode(fp, state));
    group.appendChild(list);
    wrap.appendChild(group);
  }
  card.appendChild(wrap);
  frag.appendChild(card);
  return frag;
}

/* ------------------------------ 全局认知 ------------------------------ */

function cognitionSignature(state) {
  return JSON.stringify([
    state.state || {},
    state.knowledge || [],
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
  conflicts.forEach((conflict, index) => {
    const sides = asArray(conflict.sides);
    const key = `conflict:${index}:${conflict.key || ''}`;
    const item = h('details', {
      class: 'conflict-item conflict-details rail-details ui-details',
      dataset: { uiKey: key, focusKey: key },
      open: app.ui.open.has(key),
    });
    item.appendChild(h('summary', { class: 'conflict-head' },
      svgIcon('chevron-right', 'icon chev'),
      h('span', { class: 'conflict-key mono', text: String(conflict.key || '（未知结论项）') }),
      badgeNode(conflict.status === 'pending' ? '待确认' : String(conflict.status || '待确认'), 'amber', { dot: true, pulse: true }),
      h('span', { class: 'card-hint', text: `涉及 ${sides.length} 份报告` }),
    ));
    const body = h('div', { class: 'conflict-body' });
    if (conflict.message) body.appendChild(h('p', { class: 'conflict-message', text: String(conflict.message) }));
    const sidesWrap = h('div', { class: 'conflict-sides' });
    sides.forEach((side, sideIndex) => {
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
        const evKey = `conflict-evidence:${index}:${sideIndex}`;
        sideEl.appendChild(h('details', {
          class: 'conflict-evidence-details rail-details ui-details',
          dataset: { uiKey: evKey, focusKey: evKey },
          open: app.ui.open.has(evKey),
        },
          h('summary', null, svgIcon('chevron-right', 'icon chev'), h('span', { text: `证据（${evidence.length}）` })),
          h('ul', { class: 'conflict-evidence' }, evidence.map((line) => h('li', { class: 'wrap-anywhere', text: String(line) }))),
        ));
      }
      sidesWrap.appendChild(sideEl);
    });
    body.appendChild(sidesWrap);
    item.appendChild(body);
    list.appendChild(item);
  });
  card.appendChild(list);
  return card;
}

function buildSourcesCard(state) {
  const all = asArray(state.sources).filter((s) => s && typeof s === 'object');
  if (!all.length) return null;
  const sharedCount = all.filter((s) => s.shared).length;
  const shown = all.slice(0, 24);
  const card = h('section', { class: 'card sources-card rail-section', attrs: { 'aria-labelledby': 'sources-heading' } });
  card.appendChild(h('div', { class: 'card-head rail-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('link')),
      h('h2', { class: 'card-title', id: 'sources-heading', text: '共同出处与证据来源' }),
      h('span', { class: 'count-pill', text: String(all.length) }),
    ),
    h('span', { class: 'card-hint', text: '同源按 URL 合并 · 默认折叠 · 点击展开' }),
  ));
  if (sharedCount > 0) {
    card.appendChild(h('div', { class: 'sources-shared-note' },
      svgIcon('link'),
      h('span', { text: `${sharedCount} 个出处被多个模块共同引用；不会自动升级为事实。` }),
    ));
  }
  const list = h('div', { class: 'source-list' });
  shown.forEach((src, index) => {
    const origins = asArray(src.origins);
    const key = `source:${index}:${src.key || src.url || src.title || ''}`;
    const row = h('details', {
      class: `source-item source-details rail-details${src.shared ? ' is-shared' : ''}`,
      dataset: { uiKey: key, focusKey: key },
      open: app.ui.open.has(key),
    });
    const titleRow = h('summary', { class: 'source-title-row' },
      svgIcon('chevron-right', 'icon chev'),
      h('span', { class: 'source-title wrap-anywhere', text: String(src.title || src.key || src.url || '本地知识库来源') }),
      src.shared ? badgeNode('共同出处', 'cyan', { dot: true }) : null,
      ...asArray(src.kinds).map((kind) => badgeNode(originKindLabel(kind), kind === 'fingerprint' ? 'teal' : kind === 'search' ? 'blue' : kind === 'dialogue' ? 'violet' : 'gray')),
      h('span', { class: 'card-hint', text: `${Number(src.independent_evidence_count) || asArray(src.kinds).length} 类 · ${origins.length} 处` }),
    );
    row.appendChild(titleRow);
    const body = h('div', { class: 'source-body' });
    if (src.url) {
      body.appendChild(h('div', { class: 'source-url-line' },
        externalLink(src.url, src.title || src.url),
        src.url && src.title && src.title !== src.url ? h('div', { class: 'source-url mono wrap-anywhere', text: String(src.url) }) : null,
      ));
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
    body.appendChild(originsWrap);
    row.appendChild(body);
    list.appendChild(row);
  });
  card.appendChild(list);
  if (all.length > shown.length) {
    card.appendChild(h('div', { class: 'card-hint', text: `仅显示前 ${shown.length} 个来源，共 ${all.length} 个；完整记录保存在本机状态中。` }));
  }
  return card;
}

function knowledgeKindLabel(kind) {
  switch (kind) {
    case 'fact': return '事实';
    case 'assumption': return '假设';
    case 'excluded': return '排除';
    default: return String(kind || '条目');
  }
}

function knowledgeStatusLabel(status) {
  switch (status) {
    case 'active': return '生效';
    case 'superseded': return '已替换';
    case 'retracted': return '已撤回';
    default: return String(status || '未知');
  }
}

function knowledgeVerificationLabel(verification) {
  switch (verification) {
    case 'verified': return '已核验';
    case 'disputed': return '有争议';
    case 'refuted': return '已证伪';
    case 'unverified': return '未核验';
    default: return String(verification || '未核验');
  }
}

function knowledgeNatureLabel(nature) {
  switch (nature) {
    case 'observation': return '观察';
    case 'claim': return '陈述';
    case 'assumption': return '假设';
    case 'conclusion': return '结论';
    case 'exclusion': return '排除判断';
    default: return String(nature || '');
  }
}

function knowledgeConfidenceLabel(confidence) {
  switch (confidence) {
    case 'high': return '高置信';
    case 'medium': return '中置信';
    case 'low': return '低置信';
    default: return String(confidence || '未标注');
  }
}

function knowledgeEvidenceText(ref) {
  if (!ref || typeof ref !== 'object') return String(ref || '');
  const kind = String(ref.kind || 'ref');
  const id = String(ref.id || '');
  const version = ref.material_version_id ? `（材料版本 ${shortId(ref.material_version_id, 12)}）` : '';
  return `${kind}:${id}${version}`;
}

function buildKnowledgeCard(state) {
  const items = asArray(state.knowledge).filter((item) => item && typeof item === 'object');
  if (!items.length) return null;
  const active = items.filter((item) => (item.lifecycle || item.status) === 'active');
  const history = items.filter((item) => (item.lifecycle || item.status) !== 'active');
  const card = h('section', { class: 'card knowledge-card rail-section', attrs: { 'aria-labelledby': 'knowledge-heading' } });
  card.appendChild(h('div', { class: 'card-head rail-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('target')),
      h('h2', { class: 'card-title', id: 'knowledge-heading', text: '规范化知识条目' }),
      h('span', { class: 'count-pill', text: String(active.length) }),
    ),
    h('span', { class: 'card-hint', text: '带证据引用与生命周期 · 历史保留' }),
  ));
  const renderItem = (item) => {
    const refs = asArray(item.evidence_refs);
    const tone = item.kind === 'fact' ? 'green' : item.kind === 'assumption' ? 'amber' : 'red';
    const statusTone = item.status === 'active' ? 'green' : item.status === 'superseded' ? 'amber' : 'gray';
    const verification = String(item.verification || 'unverified');
    const verificationTone = verification === 'verified' ? 'green' : verification === 'disputed' ? 'amber' : verification === 'refuted' ? 'red' : 'gray';
    const row = h('div', { class: `knowledge-item tone-${tone}` });
    row.appendChild(h('div', { class: 'knowledge-row' },
      badgeNode(knowledgeKindLabel(item.kind), tone),
      badgeNode(knowledgeStatusLabel(item.lifecycle || item.status), statusTone),
      badgeNode(knowledgeVerificationLabel(verification), verificationTone),
      badgeNode(knowledgeConfidenceLabel(item.confidence), 'gray'),
      h('span', { class: 'knowledge-text wrap-anywhere', text: String(item.text || '') }),
    ));
    const meta = [];
    if (item.revision != null) meta.push(`修订 r${item.revision}`);
    if (item.nature) meta.push(`性质：${knowledgeNatureLabel(item.nature)}`);
    if (item.project_revision != null) meta.push(`工程版本 r${item.project_revision}`);
    if (item.id) meta.push(`id ${shortId(item.id, 14)}`);
    if (item.verify_by) meta.push(`验证方式：${item.verify_by}`);
    if (item.created_round != null) meta.push(`第 ${item.created_round} 轮创建`);
    if (item.updated_round != null && item.updated_round !== item.created_round) meta.push(`第 ${item.updated_round} 轮更新`);
    if (item.supersedes) meta.push(`替换 ${shortId(item.supersedes, 14)}`);
    if (item.superseded_by) meta.push(`被 ${shortId(item.superseded_by, 14)} 替代`);
    const scope = item.material_scope;
    if (scope && typeof scope === 'object' && scope.kind === 'material_set' && Array.isArray(scope.materials)) {
      meta.push(`材料范围：${scope.materials.length} 个版本`);
    } else if (scope && typeof scope === 'object' && scope.kind === 'unknown') {
      meta.push('材料范围：未知');
    }
    if (meta.length) row.appendChild(h('div', { class: 'knowledge-meta', text: meta.join(' · ') }));
    if (refs.length) {
      row.appendChild(h('div', { class: 'knowledge-evidence' },
        h('span', { class: 'knowledge-evidence-label', text: '证据引用：' }),
        ...refs.map((ref) => h('code', { class: 'knowledge-ref mono', text: knowledgeEvidenceText(ref) })),
      ));
    } else {
      row.appendChild(h('div', { class: 'knowledge-meta', text: '证据引用：无（旧版兼容条目）' }));
    }
    return row;
  };
  const activeList = h('div', { class: 'knowledge-list' }, active.length
    ? active.map(renderItem)
    : [h('div', { class: 'cognition-empty', text: '暂无生效的规范化知识条目。' })]);
  card.appendChild(activeList);
  if (history.length) {
    const key = 'knowledge:history';
    const details = h('details', {
      class: 'knowledge-history rail-details ui-details',
      dataset: { uiKey: key, focusKey: key },
      open: app.ui.open.has(key),
    });
    details.appendChild(h('summary', null,
      svgIcon('chevron-right', 'icon chev'),
      h('span', { text: `历史条目（已替换/已撤回 ${history.length}）` }),
    ));
    details.appendChild(h('div', { class: 'knowledge-list' }, history.map(renderItem)));
    card.appendChild(details);
  }
  return card;
}

function buildCognitionFragment(state) {
  const frag = document.createDocumentFragment();
  const factState = state.state || {};
  const facts = asArray(factState.facts);
  const claims = asArray(factState.claims);
  const assumptions = asArray(factState.assumptions);
  const excluded = asArray(factState.excluded);
  const total = facts.length + claims.length + assumptions.length + excluded.length;
  const conflictsCard = buildConflictsCard(state);
  if (conflictsCard) frag.appendChild(conflictsCard);
  const knowledgeCard = buildKnowledgeCard(state);
  if (knowledgeCard) frag.appendChild(knowledgeCard);
  const card = h('section', { class: 'card cognition-card rail-section', attrs: { 'aria-labelledby': 'cognition-heading' } });
  card.appendChild(h('div', { class: 'card-head rail-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('target')),
      h('h2', { class: 'card-title', id: 'cognition-heading', text: '全局认知' }),
      h('span', { class: 'count-pill', text: String(total) }),
    ),
    h('span', { class: 'card-hint', text: '已核验事实 / 待核验陈述 / 假设 / 排除项 · 默认折叠' }),
  ));
  const defs = [
    { key: 'facts', label: '已核验事实', icon: 'check-circle', tone: 'green', items: facts, empty: '暂无已核验事实（未核验陈述见“待核验陈述”）。' },
    { key: 'claims', label: '待核验陈述', icon: 'alert-circle', tone: 'amber', items: claims, empty: '暂无待核验陈述。' },
    { key: 'assumptions', label: '待验证假设', icon: 'alert-circle', tone: 'amber', items: assumptions, empty: '暂无待验证假设。' },
    { key: 'excluded', label: '已排除项', icon: 'ban', tone: 'red', items: excluded, empty: '暂无已排除项。' },
  ];
  if (claims.length && !facts.length) {
    card.appendChild(h('div', {
      class: 'card-hint',
      text: '说明：state.facts 现在只显示人工已核验事实；未核验陈述已移至“待核验陈述”。旧客户端若只读取 facts，请升级以显示 claims。',
    }));
  }
  const blocks = h('div', { class: 'cognition-blocks' });
  for (const def of defs) {
    const key = `cognition:${def.key}`;
    const block = h('details', {
      class: `cognition-block cognition-details rail-details tone-${def.tone}`,
      dataset: { uiKey: key, focusKey: key },
      open: app.ui.open.has(key),
    });
    block.appendChild(h('summary', { class: 'cognition-head' },
      svgIcon('chevron-right', 'icon chev'),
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
  const card = h('section', { class: 'card runtime-card rail-section', attrs: { 'aria-labelledby': 'runtime-heading' } });
  card.appendChild(h('div', { class: 'card-head rail-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('activity')),
      h('h2', { class: 'card-title', id: 'runtime-heading', text: '运行与审计' }),
    ),
    h('span', { class: 'card-hint', text: '用量与预算 · 轮次默认折叠' }),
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
      const liveRun = Boolean(started && !finished && (run.status === 'running' || statusMeta.live));
      let durationText = '';
      if (started && finished) durationText = ` · 耗时 ${fmtDuration(Math.max(0, (finished.getTime() - started.getTime()) / 1000))}`;
      const attempts = normalizeModelAttempts(run.attempts);
      const failedAttempts = attempts.filter((attempt) => !attempt.ok);
      const hasError = runIsFailed(run);
      const runKey = `run:${run.id || run.round_no}`;
      const node = h('details', {
        class: `run-item run-details rail-details${hasError ? ' is-error' : ''}`,
        dataset: { uiKey: runKey, focusKey: runKey },
        open: app.ui.open.has(runKey),
      });
      let briefNode = null;
      if (failedAttempts.length) {
        const first = failedAttempts[0];
        const reason = first.error || attemptStatusLabel(first) || '失败';
        const briefText = `模型尝试失败：${reason}${failedAttempts.length > 1 ? `（共 ${failedAttempts.length} 条失败）` : ''}`;
        const briefTitle = failedAttempts.map((attempt) => {
          const who = [attempt.provider, attempt.model].filter(Boolean).join('/') || '未知';
          return `${who}：${attempt.error || attemptStatusLabel(attempt) || '失败'}`;
        }).join('\n');
        briefNode = h('span', { class: 'run-attempt-brief', text: briefText, attrs: { title: briefTitle } });
      }
      node.appendChild(h('summary', { class: 'run-head run-summary' },
        svgIcon('chevron-right', 'icon chev'),
        h('span', { class: 'run-round', text: `第 ${run.round_no} 轮` }),
        badgeNode(statusMeta.label, statusMeta.tone, { dot: true, pulse: statusMeta.live }),
        badgeNode(modeMeta.label, modeMeta.tone),
        hasError ? badgeNode('错误', 'red', { dot: true }) : null,
        h('span', { class: 'run-time' },
          timeNode(run.started_at, { short: true }),
          run.finished_at ? h('span', { text: ' → ' }) : null,
          run.finished_at ? timeNode(run.finished_at, { short: true }) : null,
          liveRun
            ? h('span', { class: 'run-live' }, h('span', { text: ' · 耗时 ' }), liveElapsedNode(run.started_at, { className: 'run-live-elapsed' }))
            : null,
        ),
        briefNode,
      ));
      const body = h('div', { class: 'run-body' });
      const meta = h('div', { class: 'run-meta' },
        h('span', { text: `目标修订 r${run.target_revision} · 输入修订 r${run.input_revision}` }),
        h('span', { text: `报告 ${asArray(run.report_ids).length}` }),
        h('span', { text: `消息 ${asArray(run.message_ids).length}` }),
        attempts.length ? h('span', { text: `模型尝试 ${attempts.length}` }) : null,
        liveRun
          ? h('span', { class: 'run-live-meta' }, h('span', { text: '耗时 ' }), liveElapsedNode(run.started_at, { className: 'run-live-elapsed' }))
          : (durationText ? h('span', { text: durationText.replace(/^ · /, '') }) : null),
        h('span', { class: 'run-rev', text: shortId(run.id, 12), attrs: { title: run.id } }),
        copyButton(run.id || '', '运行 ID'),
      );
      body.appendChild(meta);
      if (hasError) {
        body.appendChild(h('div', { class: 'run-error' },
          svgIcon('alert-circle'),
          h('span', { text: `错误${run.error_code ? `（${run.error_code}）` : ''}：${run.error_message || '无错误说明'}` }),
        ));
      }
      if (attempts.length) body.appendChild(buildRunAttemptsBlock(run, attempts));
      node.appendChild(body);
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
      ['单次上传大小上限', Number(caps.max_upload_bytes) > 0 ? fmtBytes(caps.max_upload_bytes) : '不限制'],
      ['每次上传文件数', caps.max_files_per_upload !== undefined && Number(caps.max_files_per_upload) > 0 ? String(caps.max_files_per_upload) : '不限制'],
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
  if (app.problem) updateInspectorTabMeta(app.problem);
}

function buildEventsFragment() {
  const frag = document.createDocumentFragment();
  const events = app.events.slice().sort((a, b) => a.seq - b.seq);
  const card = h('section', { class: 'card events-card rail-section', attrs: { 'aria-labelledby': 'events-heading' } });
  card.appendChild(h('div', { class: 'card-head rail-head' },
    h('div', { class: 'card-title-wrap' },
      h('span', { class: 'card-icon', attrs: { 'aria-hidden': 'true' } }, svgIcon('terminal')),
      h('h2', { class: 'card-title', id: 'events-heading', text: '事件流记录' }),
      h('span', { class: 'count-pill', text: String(events.length) }),
    ),
    h('span', { class: 'card-hint', text: '默认折叠 · payload 纯文本展示' }),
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
      const evKey = `event:${ev.seq}`;
      const node = h('details', {
        class: 'event-item event-detail rail-details ui-details',
        dataset: { uiKey: evKey, focusKey: evKey },
        open: app.ui.open.has(evKey),
      });
      node.appendChild(h('summary', { class: 'event-head event-summary' },
        svgIcon('chevron-right', 'icon chev'),
        h('span', { class: 'event-seq', text: `#${ev.seq}` }),
        h('span', { class: 'event-type', text: ev.type || 'message' }),
        ev.event_id ? h('span', { class: 'event-seq', text: shortId(ev.event_id, 16), attrs: { title: ev.event_id } }) : null,
        h('span', { class: 'event-time' }, timeNode(ev.created_at)),
      ));
      const evBody = h('div', { class: 'event-body' });
      if (ev.event_id) {
        evBody.appendChild(h('div', { class: 'event-id-row' },
          h('span', { class: 'event-id-label', text: '事件 ID' }),
          h('span', { class: 'mono wrap-anywhere', text: ev.event_id }),
          copyButton(ev.event_id, '事件 ID'),
        ));
      }
      evBody.appendChild(h('pre', {
        class: 'event-payload',
        text: ev.payload === null || ev.payload === undefined ? '（无 payload）' : prettyJson(ev.payload, MAX_EVENT_PAYLOAD_CHARS),
      }));
      node.appendChild(evBody);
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

/* ------------------------------ 检查器页签 ------------------------------ */

const INSPECTOR_TABS = ['tasks', 'reports', 'fingerprints', 'cognition', 'runtime', 'events'];

function inspectorTabButtons() {
  const tabs = byId('inspector-tabs');
  return tabs ? $$('[data-inspector-tab]', tabs) : [];
}

function syncInspectorTabs() {
  const active = INSPECTOR_TABS.includes(app.ui.inspectorTab) ? app.ui.inspectorTab : 'tasks';
  app.ui.inspectorTab = active;
  for (const btn of inspectorTabButtons()) {
    const isActive = btn.dataset.inspectorTab === active;
    btn.classList.toggle('is-active', isActive);
    btn.setAttribute('aria-selected', isActive ? 'true' : 'false');
    btn.tabIndex = isActive ? 0 : -1;
  }
  const panels = $$('#inspector-tabpanels [data-inspector-panel]');
  for (const panel of panels) {
    panel.hidden = panel.dataset.inspectorPanel !== active;
  }
}

function selectInspectorTab(tab, opts) {
  if (!INSPECTOR_TABS.includes(tab)) return;
  app.ui.inspectorTab = tab;
  syncInspectorTabs();
  if (opts && opts.focus) {
    const btn = byId(`inspector-tab-${tab}`);
    if (btn && typeof btn.focus === 'function') {
      try { btn.focus({ preventScroll: true }); } catch { btn.focus(); }
    }
  }
}

function setInspectorTabMeta(tab, count, alerts, alertTitle) {
  const countEl = byId(`inspector-tab-${tab}-count`);
  if (countEl) countEl.textContent = String(count);
  const alertEl = byId(`inspector-tab-${tab}-alert`);
  if (alertEl) {
    if (alerts > 0) {
      alertEl.hidden = false;
      alertEl.textContent = String(alerts);
      alertEl.setAttribute('title', alertTitle || `${alerts} 项异常`);
    } else {
      alertEl.hidden = true;
      alertEl.textContent = '';
      alertEl.removeAttribute('title');
    }
  }
  const btn = byId(`inspector-tab-${tab}`);
  if (btn) btn.classList.toggle('has-alert', alerts > 0);
}

function updateInspectorTabMeta(state) {
  if (!state) return;
  const tasks = asArray(state.tasks);
  const taskAlerts = tasks.filter((task) => taskIsAnomaly(task, state)).length;
  setInspectorTabMeta('tasks', tasks.length, taskAlerts, `${taskAlerts} 个任务异常或受阻`);

  const reports = allReports(state);
  const reportAlerts = reports.filter(reportHasError).length;
  setInspectorTabMeta('reports', reports.length, reportAlerts, `${reportAlerts} 份报告异常`);

  const fingerprints = asArray(state.fingerprints);
  const fpAlerts = fingerprints.filter((fp) => {
    const s = fp && fp.status;
    return s === 'error' || s === 'timeout' || s === 'unconfigured';
  }).length;
  setInspectorTabMeta('fingerprints', fingerprints.length, fpAlerts, `${fpAlerts} 条指纹未命中/失败`);

  const factState = state.state || {};
  const cognitionCount = asArray(state.materials).length
    + asArray(factState.facts).length
    + asArray(factState.assumptions).length
    + asArray(factState.excluded).length
    + asArray(state.conflicts).length
    + asArray(state.sources).length;
  const conflictAlerts = asArray(state.conflicts).length;
  setInspectorTabMeta('cognition', cognitionCount, conflictAlerts, `${conflictAlerts} 项认知冲突`);

  const runs = asArray(state.runs);
  const runAlerts = runs.filter((run) => run && (run.error_code || run.error_message)).length;
  setInspectorTabMeta('runtime', runs.length, runAlerts, `${runAlerts} 个决策轮次错误`);

  setInspectorTabMeta('events', asArray(app.events).length, 0);
}

/* ------------------------------ 全量渲染入口 ------------------------------ */

function renderAll() {
  renderScreenState();
  if (app.problem) {
    renderHeader();
    renderBanners();
    renderMilestones();
    renderConclusions();
    renderCandidates();
    renderTasks();
    renderReports();
    renderMaterials();
    renderFingerprints();
    renderCognition();
    renderRuntime();
    renderEvents();
    updateInspectorTabMeta(app.problem);
  }
  syncInspectorTabs();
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
  const fresh = asArray(app.problem.candidates)
    .filter((c) => c && c.status === 'pending' && !app.notifiedCandidateIds.has(c.id))
    .sort((a, b) => {
      const ta = candidateSeenMs(a);
      const tb = candidateSeenMs(b);
      const va = ta === null ? Number.POSITIVE_INFINITY : ta;
      const vb = tb === null ? Number.POSITIVE_INFINITY : tb;
      return va - vb;
    });
  if (!fresh.length) return;
  for (const c of fresh) {
    markCandidateNotified(c.id);
    showCandidateToast(
      { candidateId: c.id, value: c.value, taskId: asArray(c.task_ids)[0] },
      c,
    );
  }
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
    dedupeKey: candidateId ? `candidate:${candidateId}` : (value ? `candidate-value:${value}` : undefined),
    action: candidateId
      ? { label: '查看候选', onClick: () => focusCandidate(candidateId) }
      : { label: '查看候选区', onClick: scrollToCandidates },
  });
}

function scrollToCandidates() {
  const region = byId('candidates-region');
  if (!region) return;
  try { region.scrollTo({ top: 0, behavior: 'smooth' }); } catch { region.scrollTop = 0; }
  region.classList.remove('candidate-flash');
  void region.offsetWidth;
  region.classList.add('candidate-flash');
  setTimeout(() => region.classList.remove('candidate-flash'), 1600);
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
  const parentDetails = node.parentElement && node.parentElement.closest ? node.parentElement.closest('details') : null;
  if (parentDetails) {
    parentDetails.open = true;
    if (parentDetails.dataset.uiKey) app.ui.open.add(parentDetails.dataset.uiKey);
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
    const matches = candidates.filter((c) => c && item.value && c.value === item.value);
    if (matches.length) {
      for (const found of matches) {
        if (app.notifiedCandidateIds.has(found.id)) continue;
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
    const fresh = candidates
      .filter((c) => c && c.status === 'pending' && !app.notifiedCandidateIds.has(c.id))
      .sort((a, b) => {
        const ta = candidateSeenMs(a);
        const tb = candidateSeenMs(b);
        const va = ta === null ? Number.POSITIVE_INFINITY : ta;
        const vb = tb === null ? Number.POSITIVE_INFINITY : tb;
        return va - vb;
      });
    if (fresh.length) {
      for (const c of fresh) {
        markCandidateNotified(c.id);
        showCandidateToast({ candidateId: c.id, value: c.value, taskId: asArray(c.task_ids)[0] }, c);
      }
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
  syncServerClock(state);
  ensureLiveTicker();
  if (state.capabilities) applyCapabilities(state.capabilities);
  if (mode === 'initial') {
    app.lastSeq = state.last_event_seq;
    app.minSeq = state.min_event_seq;
    app.seenEventSeqs = new Set();
    const restoredNotified = loadNotifiedCandidateIds(app.problemId);
    app.notifiedCandidateIds = restoredNotified || new Set();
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
    reconcilePendingCandidateToasts();
    notifyFreshPendingCandidates(pid);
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
  stopLiveTicker();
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
    const results = await Promise.allSettled([
      loadHealth({ toastOnError: false }),
      loadCapabilities({ toastOnError: false }),
      loadProblems({ toastOnError: Boolean(manual) }),
    ]);
    const problemsResult = results[2];
    const problemsOk = Boolean(problemsResult && problemsResult.status === 'fulfilled' && problemsResult.value === true);
    if (manual && problemsOk) {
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
    const isFollowup = el.id === 'followup-input';
    const min = isFollowup ? 60 : 84;
    const max = isFollowup ? 180 : 300;
    const next = Math.min(Math.max(el.scrollHeight || min, min), max);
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
  const payload = { target, force_redo: forceRedo, expected_project_revision: p.target_revision };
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
  setText(byId('finish-info'), `当前状态：${problemStatusMeta(p.status, p.waiting_reason).label} · 控制版本 v${p.control_version} · 目标修订 r${p.target_revision}。结束是终态操作：之后不能继续追问、重试任务或恢复快照；所有记录仍会保留。`);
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
  const candidate = asArray(state.candidates).find((c) => c && c.id === candidateId) || null;
  const expectedStatus = candidate ? candidate.status : undefined;
  const scope = `candidate:${pid}:${candidateId}`;
  const payload = expectedStatus ? { action, expected_status: expectedStatus } : { action };
  const requestId = stableRequestId(scope, JSON.stringify(payload));
  const body = expectedStatus
    ? { request_id: requestId, action, expected_status: expectedStatus }
    : { request_id: requestId, action };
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
  const gen = app.generation;
  const sentText = input.value;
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
    const currentInput = byId('followup-input');
    const currentState = app.problem;
    const stillSameProblem = app.generation === gen
      && app.problemId === pid
      && currentState
      && currentState.problem
      && currentState.problem.id === pid;
    if (stillSameProblem && currentInput === input && input.value === sentText) {
      input.value = '';
      autoGrowTextarea(input);
      const forceRedoBox = byId('followup-force-redo');
      if (forceRedoBox) forceRedoBox.checked = false;
      const grantRetryBox = byId('followup-grant-retry');
      if (grantRetryBox) grantRetryBox.checked = false;
      app.ui.followupAutoGrant = false;
      updateFollowupControls();
      try { input.focus({ preventScroll: true }); } catch { /* ignore */ }
    }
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
 * 7.5 配置中心（供应商与模型 / 默认模型 / 模型池 / 搜索 / 指纹 / 工具层 / 系统）
 *
 * 安全约定：配置内容全部来自服务端/用户输入，只通过 textContent / value /
 * 属性写入 DOM；API Key 输入框永不从服务端回填，也不在日志或提示中回显。
 * 工具层的写入直接调用 /api/tools，不进入配置 draft，也不受“保存配置”影响。
 * ========================================================================== */

const CONFIG_TABS = [
  { key: 'providers', label: '供应商和模型', icon: 'cpu' },
  { key: 'roles', label: '默认模型', icon: 'target' },
  { key: 'pools', label: '模型池', icon: 'layers' },
  { key: 'search', label: '搜索', icon: 'search' },
  { key: 'fingerprint', label: '指纹', icon: 'fingerprint' },
  { key: 'tools', label: '工具层', icon: 'terminal' },
  { key: 'system', label: '系统', icon: 'info' },
];
const CONFIG_TAB_KEYS = CONFIG_TABS.map((tab) => tab.key);

const CONFIG_ROLE_DEFS = [
  {
    key: 'workflow_main',
    label: '主决策模型',
    desc: 'Workflow 每轮读取题目状态、新消息与报告，决定下一步任务或等待用户；常用日常池（daily）。',
  },
  {
    key: 'exploration',
    label: '探索模型',
    desc: '执行探索与分析任务，常用低层池（low）；优先考虑成本与速度。',
  },
  {
    key: 'dialogue_organizer',
    label: '对话背景整理',
    desc: 'Dialogue 第一阶段：用小模型整理可分享背景，避免泄露私有标记。',
  },
  {
    key: 'dialogue_reasoning',
    label: '对话推理',
    desc: 'Dialogue 第二阶段：向推理模型咨询建议与依据；建议不会直接改写事实或创建任务。',
  },
  {
    key: 'embedding',
    label: '语义 / 嵌入模型',
    desc: '指纹匹配与语义检索使用的嵌入模型或模型池。',
  },
];

const CONFIG_REASONING_EFFORT_OPTIONS = [
  { value: '', label: '默认（不发送 reasoning_effort）', shortLabel: '默认' },
  { value: 'none', label: '关闭思考（发送 none）', shortLabel: '关闭' },
  { value: 'minimal', label: '最低（minimal）', shortLabel: '最低' },
  { value: 'low', label: '低（low）', shortLabel: '低' },
  { value: 'medium', label: '中（medium）', shortLabel: '中' },
  { value: 'high', label: '高（high）', shortLabel: '高' },
];
const CONFIG_REASONING_EFFORT_VALUES = ['none', 'minimal', 'low', 'medium', 'high'];

const CONFIG_CONTEXT_LENGTH_PRESETS = [
  { value: '', label: '默认' },
  { value: 8192, label: '8K' },
  { value: 32768, label: '32K' },
  { value: 65536, label: '64K' },
  { value: 131072, label: '128K' },
  { value: 200000, label: '200K' },
];
const CONFIG_MAX_TOKENS_PRESETS = [
  { value: '', label: '默认' },
  { value: 1024, label: '1K' },
  { value: 4096, label: '4K' },
  { value: 8192, label: '8K' },
  { value: 16384, label: '16K' },
  { value: 32768, label: '32K' },
];

const CONFIG_SEARCH_PROVIDER_OPTIONS = [
  { value: 'deepseek', label: 'deepseek（DeepSeek 搜索）' },
  { value: 'searxng', label: 'searxng（SearXNG · 自建）' },
  { value: 'tavily', label: 'tavily（Tavily）' },
  { value: 'brave', label: 'brave（Brave Search）' },
  { value: 'duckduckgo', label: 'duckduckgo（DuckDuckGo · 无 Key）' },
];

const CONFIG_FINGERPRINT_MODE_OPTIONS = [
  { value: 'local', label: 'local（本地知识库）' },
  { value: 'embedding', label: 'embedding（远程 Embedding）' },
  { value: 'local_model', label: 'local_model（本地小模型）' },
  { value: 'unconfigured', label: 'unconfigured（关闭）' },
];

const CONFIG_CORE_POOLS = [
  { name: 'high', label: '旗舰 · 高智商', tone: 'violet', desc: '高智商池：承担需要更强推理能力的环节（如对话推理 dialogue_reasoning）。' },
  { name: 'daily', label: '日常', tone: 'teal', desc: '日常池：Workflow 主决策模型默认使用，负责常规决策与规划。' },
  { name: 'low', label: '低层', tone: 'gray', desc: '低层池：低成本 / 本地小模型，适合探索执行与对话背景整理。' },
];

const CONFIG_PROVIDER_PRESETS = [
  { id: 'deepseek', label: 'DeepSeek', name: 'deepseek', base_url: 'https://api.deepseek.com/v1', hint: '官方 OpenAI 兼容接口' },
  { id: 'openai', label: 'OpenAI', name: 'openai', base_url: 'https://api.openai.com/v1', hint: 'OpenAI 官方接口' },
  { id: 'openrouter', label: 'OpenRouter', name: 'openrouter', base_url: 'https://openrouter.ai/api/v1', hint: '多模型聚合网关' },
  { id: 'moonshot', label: 'Moonshot', name: 'moonshot', base_url: 'https://api.moonshot.cn/v1', hint: 'Kimi / Moonshot' },
  { id: 'zhipu', label: '智谱 GLM', name: 'zhipu', base_url: 'https://open.bigmodel.cn/api/paas/v4', hint: '智谱 BigModel' },
  { id: 'dashscope', label: '通义千问', name: 'qwen', base_url: 'https://dashscope.aliyuncs.com/compatible-mode/v1', hint: '阿里云 DashScope' },
  { id: 'minimax', label: 'MiniMax', name: 'minimax', base_url: 'https://api.minimax.chat/v1', hint: 'MiniMax 开放平台' },
  { id: 'local', label: '本地 Qwen / llama.cpp', name: 'local', base_url: 'http://127.0.0.1:8080/v1', hint: '本机服务，可不填 Key' },
  { id: 'custom', label: '自定义', name: '', base_url: '', hint: '手动填写名称与地址' },
];

const CONFIG_SEARCH_TEST_NAME = 'search';
const CONFIG_FINGERPRINT_TEST_NAME = 'fingerprint';

/* --------------------------- 配置数据与校验 --------------------------- */

function configString(value) {
  return value === null || value === undefined ? '' : String(value);
}

function configTrim(value) {
  return configString(value).trim();
}

function configNumberString(value, fallback) {
  if (value === null || value === undefined || value === '') {
    return fallback === null || fallback === undefined ? '' : String(fallback);
  }
  return String(value);
}

function configTokenShort(raw) {
  const value = Number(raw);
  if (!Number.isFinite(value) || value <= 0) return '';
  if (value >= 1024 && value % 1024 === 0) return `${value / 1024}K`;
  if (value >= 10000) return `${Number((value / 1000).toFixed(1))}K`;
  return String(value);
}

function configReasoningEffortShort(raw) {
  const value = configTrim(raw).toLowerCase();
  if (!value) return '默认';
  const found = CONFIG_REASONING_EFFORT_OPTIONS.find((item) => item.value === value);
  return found ? found.shortLabel : value;
}

function configModelParamsSummary(model, opts) {
  const options = opts || {};
  const contextRaw = configNumberString(model && model.context_length, '');
  const maxRaw = configNumberString(model && model.max_tokens, '');
  const effort = configTrim(model && model.reasoning_effort).toLowerCase();
  const temperature = configNumberString(model && model.temperature, '');
  const parts = [];
  const contextNumber = Number(contextRaw);
  parts.push(contextRaw !== '' && Number.isFinite(contextNumber) && contextNumber > 0
    ? `上下文 ${configTokenShort(contextNumber)}`
    : '上下文 默认');
  const maxNumber = Number(maxRaw);
  if (maxRaw !== '' && Number.isFinite(maxNumber) && maxNumber > 0) {
    parts.push(`输出 ≤${options.compact ? configTokenShort(maxNumber) : maxNumber}`);
  } else {
    parts.push('输出 默认');
  }
  parts.push(`思考 ${options.compact ? configReasoningEffortShort(effort) : (effort || '默认')}`);
  if (options.includeTemperature) {
    parts.push(`temperature ${temperature === '' ? '默认' : temperature}`);
  }
  return parts.join(' · ');
}

function configPoolParamsSummary(pool) {
  const draft = app.ui.config.draft;
  const poolName = configTrim(pool && pool.name) || '未命名池';
  const memberNames = asArray(pool && pool.members).map((member) => configTrim(member)).filter(Boolean);
  const models = draft ? asArray(draft.models) : [];
  const resolved = memberNames.map((name) => ({
    name,
    model: models.find((m) => configTrim(m.name) === name) || null,
  }));
  if (!memberNames.length) {
    return { detail: `池 ${poolName}：暂无成员`, compact: '暂无成员', members: [] };
  }
  const resolvedModels = resolved.map((entry) => entry.model).filter(Boolean);
  const contextValues = resolvedModels
    .map((m) => Number(configNumberString(m.context_length, '')))
    .filter((n) => Number.isFinite(n) && n > 0);
  const outputValues = resolvedModels
    .map((m) => Number(configNumberString(m.max_tokens, '')))
    .filter((n) => Number.isFinite(n) && n > 0);
  let contextText = '最小上下文 默认';
  if (contextValues.length) {
    const minContext = Math.min(...contextValues);
    const suffix = contextValues.length < resolvedModels.length ? '（部分默认）' : '';
    contextText = `最小上下文 ${configTokenShort(minContext)}${suffix}`;
  }
  let outputText = '输出 默认';
  if (outputValues.length) {
    const minOutput = Math.min(...outputValues);
    const maxOutput = Math.max(...outputValues);
    const suffix = outputValues.length < resolvedModels.length ? '（部分默认）' : '';
    outputText = minOutput === maxOutput ? `输出 ≤${maxOutput}${suffix}` : `输出 ≤${minOutput}~${maxOutput}${suffix}`;
  }
  const effortValues = resolvedModels.map((m) => configTrim(m.reasoning_effort).toLowerCase());
  const effortOrder = ['', 'none', 'minimal', 'low', 'medium', 'high'];
  const orderedEfforts = effortOrder.filter((effort) => effortValues.includes(effort));
  for (const effort of effortValues) {
    if (!effortOrder.includes(effort) && !orderedEfforts.includes(effort)) orderedEfforts.push(effort);
  }
  let effortText = '思考 默认';
  if (orderedEfforts.length) {
    const labels = orderedEfforts.map((effort) => configReasoningEffortShort(effort));
    effortText = labels.length === 1 ? `思考 ${labels[0]}` : `思考 ${labels[0]}~${labels[labels.length - 1]}`;
  }
  const memberSummaries = resolved.map((entry) => ({
    name: entry.name,
    model: entry.model,
    summary: entry.model ? configModelParamsSummary(entry.model, { compact: true }) : '未找到对应模型',
  }));
  return {
    detail: `池 ${poolName}：${memberNames.length} 个模型 · ${contextText} · ${outputText} · ${effortText}`,
    compact: `${memberNames.length} 个模型 · ${contextText} · ${outputText} · ${effortText}`,
    members: memberSummaries,
  };
}

function configRoleParamsInfo(info) {
  if (!info) return null;
  if (info.kind === 'model' && info.model) {
    return {
      kind: 'model',
      compact: configModelParamsSummary(info.model, { compact: true }),
      detail: configModelParamsSummary(info.model, { includeTemperature: true }),
      members: [],
    };
  }
  if (info.kind === 'pool' && info.pool) {
    const pool = configPoolParamsSummary(info.pool);
    return { kind: 'pool', compact: pool.compact, detail: pool.detail, members: pool.members };
  }
  return null;
}

function configRoleEditTarget(info) {
  const draft = app.ui.config.draft;
  if (!draft || !info) return null;
  const models = asArray(draft.models);
  if (info.kind === 'model' && info.model) {
    const index = models.indexOf(info.model);
    if (index >= 0) return { index, name: configTrim(info.model.name) };
    return null;
  }
  if (info.kind === 'pool' && info.pool) {
    for (const member of asArray(info.pool.members)) {
      const name = configTrim(member);
      if (!name) continue;
      const index = models.findIndex((m) => configTrim(m.name) === name);
      if (index >= 0) return { index, name };
    }
  }
  return null;
}

function configEntryList(raw) {
  if (Array.isArray(raw)) {
    return raw.filter((item) => item && typeof item === 'object').map((item) => item);
  }
  if (raw && typeof raw === 'object') {
    return Object.entries(raw).map(([name, item]) => ({
      ...(item && typeof item === 'object' ? item : {}),
      name,
    }));
  }
  return [];
}

function configPoolList(raw) {
  const normalizeMembers = (members) => asArray(members).map((member) => configString(member));
  if (Array.isArray(raw)) {
    return raw.filter((item) => item && typeof item === 'object').map((item) => ({
      name: configString(item.name),
      members: normalizeMembers(item.members),
    }));
  }
  if (raw && typeof raw === 'object') {
    return Object.entries(raw).map(([name, members]) => ({
      name,
      members: normalizeMembers(members),
    }));
  }
  return [];
}

function buildConfigDraft(raw) {
  const cfg = raw && typeof raw === 'object' ? raw : {};

  const providers = configEntryList(cfg.providers).map((p) => {
    const name = configTrim(p.name);
    return {
      name,
      committedName: name,
      savedName: name,
      kind: configTrim(p.kind) || 'openai_compatible',
      base_url: configTrim(p.base_url),
      api_key_env: configString(p.api_key_env),
      api_key_configured: p.api_key_configured === true,
      api_key_input: '',
      clear_api_key: false,
      timeout_secs: configNumberString(p.timeout_secs, 60),
    };
  });

  const models = configEntryList(cfg.models).map((m) => {
    const name = configTrim(m.name);
    return {
      name,
      committedName: name,
      provider: configTrim(m.provider),
      model: configString(m.model),
      temperature: configNumberString(m.temperature, 0.1),
      context_length: configNumberString(m.context_length, ''),
      max_tokens: m.max_tokens === null || m.max_tokens === undefined ? '' : String(m.max_tokens),
      reasoning_effort: configString(m.reasoning_effort),
      input_cost_per_1k: configNumberString(m.input_cost_per_1k, 0),
      output_cost_per_1k: configNumberString(m.output_cost_per_1k, 0),
      timeout_secs: configNumberString(m.timeout_secs, 60),
    };
  });

  let pools = configPoolList(cfg.pools).map((pool) => ({
    name: configTrim(pool.name),
    committedName: configTrim(pool.name),
    members: asArray(pool.members).map((member) => configString(member)),
  }));
  const orderedPools = [];
  const usedPools = new Set();
  for (const core of CONFIG_CORE_POOLS) {
    const found = pools.find((p) => p.name === core.name);
    if (found) {
      orderedPools.push(found);
      usedPools.add(found);
    }
  }
  for (const pool of pools) {
    if (!usedPools.has(pool)) orderedPools.push(pool);
  }
  pools = orderedPools;

  const roleRaw = cfg.roles && typeof cfg.roles === 'object' ? cfg.roles : {};
  const roles = {};
  for (const def of CONFIG_ROLE_DEFS) roles[def.key] = configString(roleRaw[def.key]);

  const s = cfg.search && typeof cfg.search === 'object' ? cfg.search : {};
  const search = {
    provider: configString(s.provider),
    base_url: configString(s.base_url),
    api_key_env: configString(s.api_key_env),
    api_key_configured: s.api_key_configured === true,
    api_key_input: '',
    clear_api_key: false,
    timeout_secs: configNumberString(s.timeout_secs, 20),
    max_results: configNumberString(s.max_results, 6),
    count: configNumberString(s.count, configNumberString(s.max_results, 6)),
    need_content: s.need_content === true,
  };

  const f = cfg.fingerprint && typeof cfg.fingerprint === 'object' ? cfg.fingerprint : {};
  const fingerprint = {
    mode: configString(f.mode) || 'local',
    kb_path: configString(f.kb_path),
    index_path: configString(f.index_path),
    min_score: configNumberString(f.min_score, 0.28),
    max_candidates: configNumberString(f.max_candidates, 3),
    timeout_secs: configNumberString(f.timeout_secs, 30),
    fusion: f.fusion === true,
    base_url: configString(f.base_url),
    model: configString(f.model),
    api_key_env: configString(f.api_key_env),
    api_key_configured: f.api_key_configured === true,
    api_key_input: '',
    clear_api_key: false,
  };

  return {
    config_path: configString(cfg.config_path),
    config_exists: cfg.config_exists !== false,
    writable: cfg.writable !== false,
    restart_required: cfg.restart_required === true,
    providers,
    models,
    pools,
    roles,
    search,
    fingerprint,
    limits: cfg.limits && typeof cfg.limits === 'object' ? cfg.limits : null,
    server: cfg.server && typeof cfg.server === 'object' ? cfg.server : null,
  };
}

class ConfigValidationError extends Error {
  constructor(message, focusKey) {
    super(message);
    this.name = 'ConfigValidationError';
    this.focusKey = focusKey || null;
  }
}

function configValidationFail(message, focusKey) {
  throw new ConfigValidationError(message, focusKey);
}

function configReadNumber(raw, label, focusKey, opts) {
  const options = opts || {};
  const text = configTrim(raw);
  if (!text) configValidationFail(`${label} 不能为空。`, focusKey);
  const value = Number(text);
  if (!Number.isFinite(value)) configValidationFail(`${label} 必须是有效数字。`, focusKey);
  if (options.integer && !Number.isInteger(value)) configValidationFail(`${label} 必须是整数。`, focusKey);
  if (options.min !== undefined && value < options.min) configValidationFail(`${label} 不能小于 ${options.min}。`, focusKey);
  if (options.max !== undefined && value > options.max) configValidationFail(`${label} 不能大于 ${options.max}。`, focusKey);
  return value;
}

function configReadOptionalNumber(raw, label, focusKey, opts) {
  const options = opts || {};
  const text = configTrim(raw);
  if (!text) return null;
  const value = Number(text);
  if (!Number.isFinite(value)) configValidationFail(`${label} 必须是有效数字，或留空。`, focusKey);
  if (options.integer && !Number.isInteger(value)) configValidationFail(`${label} 必须是整数，或留空。`, focusKey);
  if (options.min !== undefined && value < options.min) configValidationFail(`${label} 不能小于 ${options.min}。`, focusKey);
  if (options.max !== undefined && value > options.max) configValidationFail(`${label} 不能大于 ${options.max}。`, focusKey);
  return value;
}

function configIsHttpUrl(value) {
  try {
    const url = new URL(String(value));
    return (url.protocol === 'http:' || url.protocol === 'https:') && Boolean(url.hostname);
  } catch {
    return false;
  }
}

function configIsEnvName(value) {
  const text = configTrim(value);
  return /^[A-Za-z_][A-Za-z0-9_]*$/.test(text) && !/^sk-/i.test(text);
}

function configValidateEnvName(raw, label, focusKey) {
  const text = configTrim(raw);
  if (!text) return null;
  if (!configIsEnvName(text)) {
    const hint = /^sk-/i.test(text)
      ? '这里应填写环境变量名（如 DEEPSEEK_API_KEY），不能直接粘贴 API Key；请把密钥填入下方的 API Key 字段。'
      : '必须是环境变量名：以字母或下划线开头，仅包含字母、数字、下划线。';
    configValidationFail(`${label}：${hint}`, focusKey);
  }
  return text;
}

function buildConfigPayload(draft) {
  const providers = {};
  const providerNames = new Map();
  const providerList = asArray(draft.providers);
  providerList.forEach((p, i) => {
    const name = configTrim(p.name);
    if (!name) configValidationFail(`第 ${i + 1} 个供应商的名称不能为空。`, `cfg-provider-${i}-name`);
    if (providerNames.has(name)) {
      configValidationFail(`供应商名称重复：${name}。请为每个供应商使用唯一名称。`, `cfg-provider-${i}-name`);
    }
    providerNames.set(name, i);
    const baseUrl = configTrim(p.base_url);
    if (!baseUrl) configValidationFail(`供应商「${name}」的 Base URL 不能为空。`, `cfg-provider-${i}-base-url`);
    if (!configIsHttpUrl(baseUrl)) {
      configValidationFail(`供应商「${name}」的 Base URL 不是有效的 http/https URL。`, `cfg-provider-${i}-base-url`);
    }
    const timeoutSecs = configReadNumber(p.timeout_secs, `供应商「${name}」的 timeout_secs`, `cfg-provider-${i}-timeout`, { integer: true, min: 1 });
    const providerEnv = configValidateEnvName(p.api_key_env, `供应商「${name}」的 API Key 环境变量`, `cfg-provider-${i}-api-key-env`);
    const entry = {
      kind: configTrim(p.kind) || 'openai_compatible',
      base_url: baseUrl,
      api_key_env: providerEnv,
      clear_api_key: Boolean(p.clear_api_key),
      timeout_secs: timeoutSecs,
    };
    const rawKey = configString(p.api_key_input);
    if (!p.clear_api_key && rawKey.trim()) entry.api_key = rawKey;
    providers[name] = entry;
  });

  const models = {};
  const modelNames = new Map();
  const modelList = asArray(draft.models);
  modelList.forEach((m, i) => {
    const name = configTrim(m.name);
    if (!name) configValidationFail(`第 ${i + 1} 个模型的本地别名不能为空。`, `cfg-model-${i}-name`);
    if (modelNames.has(name)) configValidationFail(`模型名称重复：${name}。`, `cfg-model-${i}-name`);
    const provider = configTrim(m.provider);
    if (!provider) configValidationFail(`模型「${name}」尚未选择所属供应商。`, `cfg-model-${i}-name`);
    if (!providerNames.has(provider)) {
      configValidationFail(`模型「${name}」引用了未定义的供应商「${provider}」。`, `cfg-model-${i}-name`);
    }
    const modelId = configTrim(m.model);
    if (!modelId) configValidationFail(`模型「${name}」的上游模型 ID 不能为空。`, `cfg-model-${i}-model`);
    const temperature = configReadNumber(m.temperature, `模型「${name}」的 temperature`, `cfg-model-${i}-temperature`, { min: 0 });
    const contextLength = configReadOptionalNumber(m.context_length, `模型「${name}」的上下文长度 context_length`, `cfg-model-${i}-context-length`, { integer: true, min: 1, max: 10000000 });
    const maxTokens = configReadOptionalNumber(m.max_tokens, `模型「${name}」的 max_tokens`, `cfg-model-${i}-max-tokens`, { integer: true, min: 1, max: 1000000 });
    const reasoningEffortRaw = configTrim(m.reasoning_effort).toLowerCase();
    if (reasoningEffortRaw && !CONFIG_REASONING_EFFORT_VALUES.includes(reasoningEffortRaw)) {
      configValidationFail(
        `模型「${name}」的思考强度 reasoning_effort 无效：${reasoningEffortRaw}。允许 none、minimal、low、medium、high 或留空（默认）。`,
        `cfg-model-${i}-reasoning-effort`,
      );
    }
    const reasoningEffort = reasoningEffortRaw || null;
    const inputCost = configReadNumber(m.input_cost_per_1k, `模型「${name}」的输入费用`, `cfg-model-${i}-input-cost`, { min: 0 });
    const outputCost = configReadNumber(m.output_cost_per_1k, `模型「${name}」的输出费用`, `cfg-model-${i}-output-cost`, { min: 0 });
    const timeoutSecs = configReadNumber(m.timeout_secs, `模型「${name}」的 timeout_secs`, `cfg-model-${i}-timeout`, { integer: true, min: 1 });
    modelNames.set(name, i);
    models[name] = {
      provider,
      model: modelId,
      temperature,
      context_length: contextLength,
      max_tokens: maxTokens,
      reasoning_effort: reasoningEffort,
      input_cost_per_1k: inputCost,
      output_cost_per_1k: outputCost,
      timeout_secs: timeoutSecs,
    };
  });

  const pools = {};
  const poolNames = new Map();
  const poolList = asArray(draft.pools);
  poolList.forEach((p, i) => {
    const name = configTrim(p.name);
    if (!name) configValidationFail(`第 ${i + 1} 个模型池的名称不能为空。`, `cfg-pool-${i}-name`);
    if (poolNames.has(name)) configValidationFail(`模型池名称重复：${name}。`, `cfg-pool-${i}-name`);
    const members = asArray(p.members).map((member) => configTrim(member));
    if (!members.length) configValidationFail(`模型池「${name}」至少需要一个模型成员；请先添加成员再保存。`, `cfg-pool-${i}-add`);
    const seen = new Set();
    members.forEach((member) => {
      if (!member) configValidationFail(`模型池「${name}」包含空的模型成员。`, `cfg-pool-${i}-add`);
      if (seen.has(member)) configValidationFail(`模型池「${name}」重复包含模型「${member}」。`, `cfg-pool-${i}-add`);
      if (!modelNames.has(member)) configValidationFail(`模型池「${name}」引用了未定义的模型「${member}」。`, `cfg-pool-${i}-add`);
      seen.add(member);
    });
    poolNames.set(name, i);
    pools[name] = members;
  });

  const roles = {};
  const roleValues = draft.roles && typeof draft.roles === 'object' ? draft.roles : {};
  for (const def of CONFIG_ROLE_DEFS) {
    const value = configTrim(roleValues[def.key]);
    if (!value) {
      roles[def.key] = null;
      continue;
    }
    if (!poolNames.has(value) && !modelNames.has(value)) {
      configValidationFail(`角色「${def.label}」引用了未定义的模型池或模型「${value}」。`, `cfg-role-${def.key}`);
    }
    roles[def.key] = value;
  }

  const s = draft.search || {};
  const searchProvider = configTrim(s.provider);
  const searchBaseUrl = configTrim(s.base_url);
  if (searchBaseUrl && !configIsHttpUrl(searchBaseUrl)) {
    configValidationFail('搜索 Base URL 不是有效的 http/https URL。', 'cfg-search-base-url');
  }
  if (searchProvider === 'searxng' && !searchBaseUrl) {
    configValidationFail('SearXNG 搜索需要填写 Base URL。', 'cfg-search-base-url');
  }
  const searchEnv = configValidateEnvName(s.api_key_env, '搜索 API Key 环境变量', 'cfg-search-api-key-env');
  const search = {
    provider: searchProvider || null,
    base_url: searchBaseUrl || null,
    api_key_env: searchEnv,
    clear_api_key: Boolean(s.clear_api_key),
    timeout_secs: configReadNumber(s.timeout_secs, '搜索 timeout_secs', 'cfg-search-timeout', { integer: true, min: 1 }),
    max_results: configReadNumber(s.max_results, '搜索 max_results', 'cfg-search-max-results', { integer: true, min: 1, max: 20 }),
    count: configReadNumber(s.count, '搜索 count', 'cfg-search-count', { integer: true, min: 1, max: 50 }),
    need_content: Boolean(s.need_content),
  };
  const searchKey = configString(s.api_key_input);
  if (!s.clear_api_key && searchKey.trim()) search.api_key = searchKey;

  const f = draft.fingerprint || {};
  const fpMode = configTrim(f.mode) || 'local';
  const kbPath = configTrim(f.kb_path);
  if (fpMode !== 'unconfigured' && !kbPath) {
    configValidationFail('指纹知识库路径 kb_path 不能为空。', 'cfg-fingerprint-kb-path');
  }
  const fpBaseUrl = configTrim(f.base_url);
  if (fpBaseUrl && !configIsHttpUrl(fpBaseUrl)) {
    configValidationFail('指纹 Base URL 不是有效的 http/https URL。', 'cfg-fingerprint-base-url');
  }
  const fpEnv = configValidateEnvName(f.api_key_env, '指纹 API Key 环境变量', 'cfg-fingerprint-api-key-env');
  const fingerprint = {
    mode: fpMode,
    min_score: configReadNumber(f.min_score, '指纹 min_score', 'cfg-fingerprint-min-score', { min: 0, max: 1 }),
    max_candidates: configReadNumber(f.max_candidates, '指纹 max_candidates', 'cfg-fingerprint-max-candidates', { integer: true, min: 1 }),
    timeout_secs: configReadNumber(f.timeout_secs, '指纹 timeout_secs', 'cfg-fingerprint-timeout', { integer: true, min: 1 }),
    fusion: Boolean(f.fusion),
    index_path: configTrim(f.index_path) || null,
    base_url: fpBaseUrl || null,
    model: configTrim(f.model) || null,
    api_key_env: fpEnv || null,
    clear_api_key: Boolean(f.clear_api_key),
  };
  if (kbPath) fingerprint.kb_path = kbPath;
  const fpKey = configString(f.api_key_input);
  if (!f.clear_api_key && fpKey.trim()) fingerprint.api_key = fpKey;

  return { providers, models, pools, roles, search, fingerprint };
}

/* ------------------------------ 表单基础件 ------------------------------ */

function cfgInput(opts) {
  const o = opts || {};
  const attrs = { autocomplete: o.autocomplete || 'off' };
  if (o.list) attrs.list = o.list;
  if (o.inputmode) attrs.inputmode = o.inputmode;
  if (o.min !== undefined && o.min !== null) attrs.min = String(o.min);
  if (o.max !== undefined && o.max !== null) attrs.max = String(o.max);
  if (o.step !== undefined && o.step !== null) attrs.step = String(o.step);
  if (o.maxlength) attrs.maxlength = String(o.maxlength);
  if (o.spellcheck !== undefined) attrs.spellcheck = o.spellcheck ? 'true' : 'false';
  if (o.placeholder) attrs.placeholder = o.placeholder;
  if (o.name) attrs.name = o.name;
  if (o.ariaLabel) attrs['aria-label'] = o.ariaLabel;
  if (o.readOnly) attrs.readonly = true;
  return h('input', {
    id: o.id,
    class: 'input' + (o.className ? ' ' + o.className : ''),
    type: o.type || 'text',
    value: o.value === null || o.value === undefined ? '' : String(o.value),
    disabled: Boolean(o.disabled),
    dataset: { focusKey: o.focusKey || o.id },
    attrs,
  });
}

function cfgTextarea(opts) {
  const o = opts || {};
  const attrs = { autocomplete: 'off' };
  if (o.rows) attrs.rows = String(o.rows);
  if (o.maxlength) attrs.maxlength = String(o.maxlength);
  if (o.spellcheck !== undefined) attrs.spellcheck = o.spellcheck ? 'true' : 'false';
  if (o.placeholder) attrs.placeholder = o.placeholder;
  if (o.ariaLabel) attrs['aria-label'] = o.ariaLabel;
  return h('textarea', {
    id: o.id,
    class: 'textarea' + (o.className ? ' ' + o.className : ''),
    value: o.value === null || o.value === undefined ? '' : String(o.value),
    disabled: Boolean(o.disabled),
    dataset: { focusKey: o.focusKey || o.id },
    attrs,
  });
}

function cfgSelect(opts) {
  const o = opts || {};
  const sel = h('select', {
    id: o.id,
    class: 'input config-select' + (o.className ? ' ' + o.className : ''),
    disabled: Boolean(o.disabled),
    dataset: { focusKey: o.focusKey || o.id },
    attrs: o.ariaLabel ? { 'aria-label': o.ariaLabel } : null,
  });
  const groups = Array.isArray(o.groups) ? o.groups : [{ options: o.options || [] }];
  for (const group of groups) {
    const items = asArray(group && group.options);
    if (group && group.label) {
      const og = h('optgroup', { attrs: { label: group.label } });
      for (const item of items) {
        og.appendChild(h('option', {
          value: item && item.value !== undefined && item.value !== null ? String(item.value) : '',
          text: item && item.label !== undefined ? String(item.label) : '',
        }));
      }
      sel.appendChild(og);
    } else {
      for (const item of items) {
        sel.appendChild(h('option', {
          value: item && item.value !== undefined && item.value !== null ? String(item.value) : '',
          text: item && item.label !== undefined ? String(item.label) : '',
        }));
      }
    }
  }
  const value = o.value === null || o.value === undefined ? '' : String(o.value);
  let exists = false;
  for (const opt of Array.from(sel.options)) {
    if (opt.value === value) {
      exists = true;
      break;
    }
  }
  if (!exists) {
    const label = value ? `${value}（当前值，未在选项中）` : '（未设置）';
    sel.insertBefore(h('option', { value, text: label }), sel.firstChild);
  }
  sel.value = value;
  return sel;
}

function cfgField(opts, inputEl) {
  const o = opts || {};
  const labelBits = [o.label];
  if (o.optional) labelBits.push(h('span', { class: 'optional', text: o.optional }));
  if (o.badge) labelBits.push(o.badge);
  const inputId = o.forId || (inputEl && inputEl.id ? inputEl.id : undefined);
  return h('div', {
    class: `field${o.span ? ' ' + o.span : ''}${o.className ? ' ' + o.className : ''}`,
  },
    h('label', { class: 'field-label', attrs: inputId ? { for: inputId } : null }, labelBits),
    inputEl,
    o.hint ? h('p', { class: 'field-hint', text: o.hint }) : null,
  );
}

function configClearTestKey(options) {
  if (!options || !options.clearTestKey) return null;
  return typeof options.clearTestKey === 'function' ? options.clearTestKey() : options.clearTestKey;
}

function bindConfigInput(inputEl, apply, opts) {
  const options = opts || {};
  inputEl.addEventListener('input', () => {
    apply(inputEl.value);
    const key = configClearTestKey(options);
    if (key) clearConfigTestResultByKey(key);
    markConfigDirty();
    clearConfigModalError();
  });
  if (options.onChange) inputEl.addEventListener('change', options.onChange);
}

function bindConfigSelect(selectEl, apply, opts) {
  const options = opts || {};
  selectEl.addEventListener('change', () => {
    apply(selectEl.value);
    const key = configClearTestKey(options);
    if (key) clearConfigTestResultByKey(key);
    markConfigDirty();
    clearConfigModalError();
    if (options.onChange) options.onChange();
  });
}

function buildConfigSecretField(opts) {
  const o = opts || {};
  const input = cfgInput({
    id: o.id,
    type: 'password',
    value: o.clear ? '' : (o.value || ''),
    placeholder: o.configured ? '已配置，留空保持不变' : '未配置，可填写新的 API Key',
    maxlength: 4096,
    autocomplete: 'off',
    spellcheck: false,
    disabled: Boolean(o.clear || o.disabled),
    focusKey: o.id,
    ariaLabel: o.ariaLabel || o.label || 'API Key',
  });
  const clearId = `${o.id}-clear`;
  const clearBox = h('input', {
    type: 'checkbox',
    id: clearId,
    checked: Boolean(o.clear),
    disabled: !o.configured || Boolean(o.disabled),
  });
  const clearLabel = h('label', {
    class: `check config-key-clear${o.configured ? '' : ' disabled'}`,
    attrs: {
      for: clearId,
      title: o.configured ? '保存后清除已保存的密钥' : '当前未配置已保存的 API Key',
    },
  }, clearBox, h('span', { class: 'check-text' }, h('span', { text: '清除已保存的 Key（保存后生效）' })));

  input.addEventListener('input', () => {
    if (o.onInput) o.onInput(input.value);
    const key = configClearTestKey(o);
    if (key) clearConfigTestResultByKey(key);
    if (o.trackDirty !== false) {
      markConfigDirty();
      clearConfigModalError();
    }
  });
  clearBox.addEventListener('change', () => {
    const checked = clearBox.checked;
    if (o.onClear) o.onClear(checked);
    if (checked) {
      input.value = '';
      if (o.onInput) o.onInput('');
    }
    input.disabled = checked || Boolean(o.disabled);
    const key = configClearTestKey(o);
    if (key) clearConfigTestResultByKey(key);
    if (o.trackDirty !== false) {
      markConfigDirty();
      clearConfigModalError();
    }
  });

  const badge = o.configured
    ? badgeNode('Key 已配置', 'green', { dot: true })
    : badgeNode('Key 未配置', 'amber', { dot: true });
  const children = [
    h('label', { class: 'field-label', attrs: { for: o.id } }, o.label || 'API Key', badge),
    input,
  ];
  if (o.configured) children.push(clearLabel);
  children.push(h('p', {
    class: 'field-hint',
    text: o.hint || '只写不回显：已保存的密钥不会显示；留空保持不变。也可改用环境变量名。',
  }));
  return h('div', {
    class: `field cfg-key-field${o.span ? ' ' + o.span : ''}${o.className ? ' ' + o.className : ''}`,
  }, children);
}

/* ------------------------------ 测试结果 ------------------------------ */

function buildConfigTestResultNode(result) {
  if (!result) return fragment();
  if (result.state === 'running') {
    return h('span', { class: 'config-test-running' },
      h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }),
      h('span', { text: '测试中…' }),
    );
  }
  if (result.state === 'ok') {
    const bits = [badgeNode('测试通过', 'green', { dot: true })];
    if (result.detail) bits.push(h('span', { class: 'config-test-detail', text: result.detail }));
    const meta = [];
    if (result.latency_ms !== null && result.latency_ms !== undefined && Number.isFinite(Number(result.latency_ms))) {
      meta.push(`延迟 ${Number(result.latency_ms)} ms`);
    }
    if (result.model) meta.push(`模型 ${result.model}`);
    if (result.provider) meta.push(`供应商 ${result.provider}`);
    if (meta.length) bits.push(h('span', { class: 'config-test-meta', text: meta.join(' · ') }));
    return h('span', { class: 'config-test-ok' }, bits);
  }
  return h('span', { class: 'config-test-error' },
    badgeNode('测试失败', 'red', { dot: true }),
    h('span', { class: 'config-test-detail', text: result.error || '测试失败' }),
  );
}

function configTestResultContainers(key) {
  const root = byId('modal-config');
  if (!root) return [];
  return $$('[data-test-result-key]', root).filter((el) => el.dataset.testResultKey === key);
}

function renderConfigTestResult(key) {
  const result = app.ui.config.testResults ? app.ui.config.testResults.get(key) : null;
  for (const el of configTestResultContainers(key)) {
    clearNode(el);
    el.classList.toggle('is-ok', Boolean(result && result.state === 'ok'));
    el.classList.toggle('is-error', Boolean(result && result.state === 'error'));
    if (result) el.appendChild(buildConfigTestResultNode(result));
  }
}

function renderAllConfigTestResults() {
  const root = byId('modal-config');
  if (!root) return;
  const results = app.ui.config.testResults;
  for (const el of $$('[data-test-result-key]', root)) {
    const key = el.dataset.testResultKey;
    const result = results ? results.get(key) : null;
    clearNode(el);
    el.classList.toggle('is-ok', Boolean(result && result.state === 'ok'));
    el.classList.toggle('is-error', Boolean(result && result.state === 'error'));
    if (result) el.appendChild(buildConfigTestResultNode(result));
  }
}

function clearConfigTestResultByKey(key) {
  const cfg = app.ui.config;
  if (!key || !cfg.testResults || !cfg.testResults.has(key)) return;
  cfg.testResults.delete(key);
  renderConfigTestResult(key);
}

function clearAllConfigTestResults() {
  const cfg = app.ui.config;
  if (cfg.testResults) cfg.testResults.clear();
  renderAllConfigTestResults();
}

function configTestResultBlock(key) {
  return h('div', {
    class: 'config-test-result',
    dataset: { testResultKey: key },
    attrs: { role: 'status', 'aria-live': 'polite' },
  });
}

function buildConfigTestButton(opts) {
  const o = opts || {};
  const btn = buttonNode({
    label: o.label || '测试连接',
    icon: 'bolt',
    cls: 'btn btn-ghost btn-sm config-test-btn',
    key: `config:test:${o.target}:${o.name}`,
    focusKey: o.focusKey,
    ariaLabel: o.ariaLabel || `测试 ${o.labelName || o.name || ''}`,
    title: o.title || '基于服务端当前已保存配置测试连接；如需测试草稿请先保存',
    onClick: () => {
      let name = '';
      if (typeof o.getName === 'function') name = configTrim(o.getName());
      else name = configTrim(o.name);
      if (!name) {
        showConfigInlineIssue(o.missingMessage || '请先填写名称再测试。', o.focusKey);
        return;
      }
      void runConfigTest(o.target, name, btn, { resultKey: o.resultKey });
    },
  });
  if (o.id) btn.id = o.id;
  return btn;
}

function buildConfigDeleteButton(opts) {
  const o = opts || {};
  const btn = buttonNode({
    label: o.label || '删除',
    icon: 'trash',
    cls: 'btn btn-ghost btn-sm cfg-danger-btn',
    focusKey: o.focusKey,
    disabled: o.disabled,
    reason: o.reason,
    ariaLabel: o.ariaLabel,
    title: o.title || '删除',
    onClick: o.onClick,
  });
  if (o.id) btn.id = o.id;
  return btn;
}

/* ------------------------------ 状态与弹窗外壳 ------------------------------ */

function renderConfigTabs() {
  const cfg = app.ui.config;
  const root = byId('config-tabs');
  if (!root) return;
  for (const tabBtn of $$('[data-config-tab]', root)) {
    const key = tabBtn.dataset.configTab;
    const active = key === cfg.activeTab;
    tabBtn.classList.toggle('is-active', active);
    tabBtn.setAttribute('aria-selected', active ? 'true' : 'false');
    tabBtn.tabIndex = active ? 0 : -1;
  }
  const countEl = byId('config-tab-tools-count');
  if (countEl) {
    if (Array.isArray(cfg.tools)) {
      countEl.textContent = String(cfg.tools.length);
      countEl.hidden = false;
    } else {
      countEl.textContent = '';
      countEl.hidden = true;
    }
  }
}

function renderConfigStatus() {
  const el = byId('config-status');
  if (!el) return;
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) {
    const text = cfg.loading ? '正在读取配置信息…' : cfg.error ? '配置读取失败' : '尚未读取配置';
    el.replaceChildren(fragment(
      h('div', { class: 'config-meta-row' },
        h('span', { class: 'config-meta-label', text: '配置文件' }),
        h('span', { class: 'config-status-placeholder', text }),
      ),
    ));
    return;
  }
  const path = draft.config_path;
  const pathRow = h('div', { class: 'config-meta-row' },
    h('span', { class: 'config-meta-label', text: '配置文件' }),
    path
      ? h('span', { class: 'config-meta-path' },
          h('span', { class: 'config-path', text: path }),
          copyButton(path, '配置路径'),
        )
      : h('span', { class: 'config-status-placeholder', text: '服务未返回配置文件路径' }),
  );
  const badges = [
    draft.writable ? badgeNode('可写', 'green', { dot: true }) : badgeNode('只读 · 不可写', 'red', { dot: true }),
  ];
  if (!draft.config_exists) badges.push(badgeNode('配置文件尚未创建 · 保存时创建', 'amber', { dot: true }));
  if (draft.restart_required) badges.push(badgeNode('需要重启服务生效', 'amber', { icon: 'alert-triangle' }));
  else badges.push(badgeNode('当前生效', 'green', { dot: true }));
  if (cfg.dirty) badges.push(badgeNode('有未保存修改', 'amber', { dot: true }));
  if (cfg.loading) badges.push(badgeNode('正在刷新…', 'blue', { dot: true }));
  const children = [pathRow, h('div', { class: 'config-badge-row' }, badges)];
  if (draft.writable === false) {
    children.push(h('p', { class: 'field-hint', text: '配置文件当前不可写：保存按钮已禁用。请检查文件权限后点击「刷新」。' }));
  }
  el.replaceChildren(fragment(...children));
}

function renderConfigSaveStatus() {
  const el = byId('config-save-status');
  if (!el) return;
  const status = app.ui.config.saveStatus;
  clearNode(el);
  if (!status) {
    el.hidden = true;
    el.className = 'config-save-status';
    return;
  }
  el.hidden = false;
  const tone = status.tone || 'info';
  el.className = `config-save-status tone-${tone}`;
  const iconName = tone === 'success' ? 'check-circle' : tone === 'error' ? 'alert-circle' : tone === 'warn' ? 'alert-triangle' : 'info';
  const children = [
    h('div', { class: 'config-save-title' }, svgIcon(iconName), h('span', { text: status.title || '配置状态' })),
  ];
  if (status.message) children.push(h('div', { class: 'config-save-message', text: status.message }));
  const warnings = asArray(status.warnings).filter((w) => w !== null && w !== undefined && String(w).trim());
  if (warnings.length) {
    children.push(h('ul', { class: 'config-save-warnings' }, warnings.map((w) => h('li', { text: String(w) }))));
  }
  el.appendChild(fragment(...children));
}

function updateConfigSaveAvailability() {
  const cfg = app.ui.config;
  const btn = byId('config-save');
  if (btn) {
    const draft = cfg.draft;
    let disabled = false;
    let title = '将配置写入 TOML 文件并立即生效';
    if (cfg.loading) {
      disabled = true;
      title = '正在读取配置，请稍候…';
    } else if (!draft) {
      disabled = true;
      title = '配置尚未载入';
    } else if (draft.writable === false) {
      disabled = true;
      title = '配置文件不可写，请检查文件权限。';
    } else if (cfg.confirm) {
      disabled = true;
      title = '请先确认或取消当前确认提示。';
    } else if (app.busy.has('config:save')) {
      title = '正在保存配置…';
    }
    setBaseDisabled(btn, disabled);
    btn.title = title;
    if (disabled) btn.setAttribute('aria-disabled', 'true');
  }
  const refreshBtn = byId('config-refresh-btn');
  if (refreshBtn) {
    const loading = Boolean(cfg.loading && !app.busy.has('config:refresh'));
    const blockedByConfirm = Boolean(cfg.confirm);
    setBaseDisabled(refreshBtn, loading || blockedByConfirm);
    refreshBtn.title = blockedByConfirm
      ? '请先确认或取消当前确认提示后再刷新。'
      : '重新读取磁盘配置（未保存修改会丢弃）';
  }
  const discardBtn = byId('config-discard-btn');
  if (discardBtn) {
    const canDiscard = Boolean(cfg.draft && cfg.dirty && !cfg.loading && !cfg.confirm && !app.busy.has('config:save') && !app.busy.has('config:confirm'));
    setBaseDisabled(discardBtn, !canDiscard);
    discardBtn.title = canDiscard ? '放弃未保存的配置修改并重新读取' : '没有可放弃的未保存修改';
  }
}

function syncConfigChrome() {
  const cfg = app.ui.config;
  const isTools = cfg.activeTab === 'tools';
  const hasDraft = Boolean(cfg.draft);
  const loadingEl = byId('config-loading');
  const errorEl = byId('config-load-error');
  const contentEl = byId('config-content');
  const showContent = isTools || hasDraft;
  const showLoading = !isTools && !hasDraft && cfg.loading;
  const showError = !isTools && !hasDraft && !cfg.loading && Boolean(cfg.error);
  if (loadingEl) loadingEl.hidden = !showLoading;
  if (errorEl) errorEl.hidden = !showError;
  if (contentEl) contentEl.hidden = !showContent;

  const pill = byId('config-dirty-pill');
  if (pill) pill.hidden = !(hasDraft && cfg.dirty);

  const footNote = byId('config-foot-note');
  if (footNote) {
    if (cfg.activeTab === 'tools') {
      footNote.textContent = '工具层的启用 / 禁用、CLI 工具、MCP 服务、SSH 主机与导入 / 导出操作立即持久化，不需要点击「保存配置」；「保存配置」只保存模型、角色、搜索与指纹配置。';
    } else if (cfg.dirty) {
      footNote.textContent = '有未保存的配置修改。保存会写入 TOML 配置文件并刷新能力状态；部分配置变更可能需要重启 Baton 服务后生效。';
    } else {
      footNote.textContent = '保存会写入 TOML 配置文件并刷新能力状态；部分配置变更可能需要重启 Baton 服务后生效。';
    }
  }
  renderConfigTabs();
  renderConfigStatus();
  updateConfigSaveAvailability();
  renderConfigProfilesBar();
}

function setConfigLoadError(err) {
  const textEl = byId('config-load-error-text');
  if (!textEl) return;
  const message = err && err.message ? String(err.message) : '无法读取配置，请稍后重试。';
  const hint = '请确认本地 Baton 服务已提供 /api/config 配置接口；若配置读取失败，可点击重试读取，或先切换到「工具层」查看工具列表。';
  textEl.textContent = `${message}\n${hint}`;
}

function clearConfigModalError() {
  const el = byId('config-error');
  if (el && !el.hidden) {
    el.textContent = '';
    el.hidden = true;
  }
}

function showConfigInlineIssue(message, focusKey) {
  const text = message === null || message === undefined ? '' : String(message);
  setModalError('config-error', text);
  if (focusKey) {
    const root = byId('config-panel-host') || document;
    const target = findByFocusKey(root, focusKey);
    if (target) {
      try { target.focus({ preventScroll: true }); } catch { /* ignore */ }
      if (typeof target.scrollIntoView === 'function') {
        try { target.scrollIntoView({ block: 'nearest' }); } catch { /* ignore */ }
      }
    }
  }
  if (text) toastWarn('配置提示', text);
}

function showConfigError(message, focusKey, title) {
  const text = message === null || message === undefined ? '' : String(message);
  setModalError('config-error', text);
  if (focusKey) {
    const root = byId('config-panel-host') || document;
    const target = findByFocusKey(root, focusKey);
    if (target) {
      try { target.focus({ preventScroll: true }); } catch { /* ignore */ }
      if (typeof target.scrollIntoView === 'function') {
        try { target.scrollIntoView({ block: 'center' }); } catch { /* ignore */ }
      }
    }
  } else {
    const errEl = byId('config-error');
    if (errEl && typeof errEl.scrollIntoView === 'function') {
      try { errEl.scrollIntoView({ block: 'nearest' }); } catch { /* ignore */ }
    }
  }
  if (title) toastError(title, text);
}

function markConfigDirty() {
  const cfg = app.ui.config;
  if (!cfg.draft) return;
  const wasDirty = cfg.dirty;
  cfg.dirty = true;
  if (cfg.saveStatus) {
    cfg.saveStatus = null;
    renderConfigSaveStatus();
  }
  syncConfigChrome();
  if (!wasDirty) { /* status and footer already updated */ }
}

function configHasBusyAction(excludeKey) {
  for (const key of app.busy) {
    if (key === excludeKey) continue;
    if (key.startsWith('config:')) return true;
  }
  const cfg = app.ui.config;
  if (cfg && cfg.confirm && excludeKey !== 'config:confirm') return true;
  return false;
}

function guardConfigIdle() {
  if (configHasBusyAction()) {
    toastWarn('配置操作进行中', '请先确认或取消当前确认提示，并等待正在进行的配置测试、保存或确认操作完成后再继续。');
    return false;
  }
  return true;
}

/* ------------------------------ 面板内确认条 ------------------------------ */

function renderConfigConfirm() {
  const bar = byId('config-inline-confirm');
  if (!bar) return;
  const cfg = app.ui.config;
  const confirm = cfg.confirm;
  if (!confirm) {
    bar.hidden = true;
    bar.className = 'config-confirm';
    const okReset = byId('config-confirm-ok');
    if (okReset) {
      okReset.disabled = false;
      okReset.classList.remove('is-busy');
    }
    const cancelReset = byId('config-confirm-cancel');
    if (cancelReset) cancelReset.disabled = false;
    if (app.modal.id === 'modal-config') {
      updateConfigSaveAvailability();
      updateConfigProfilesBarAvailability();
    }
    return;
  }
  bar.hidden = false;
  bar.className = `config-confirm ${confirm.tone === 'warn' ? 'is-warn' : 'is-danger'}${confirm.busy ? ' is-busy' : ''}`;
  setText(byId('config-confirm-title'), confirm.title || '请确认');
  setText(byId('config-confirm-message'), confirm.message || '');
  const detailEl = byId('config-confirm-detail');
  if (detailEl) {
    detailEl.textContent = confirm.detail || '';
    detailEl.hidden = !confirm.detail;
  }
  const ok = byId('config-confirm-ok');
  if (ok) {
    ok.textContent = confirm.confirmLabel || '确认';
    ok.className = confirm.tone === 'warn' ? 'btn btn-warn btn-sm' : 'btn btn-danger btn-sm';
    ok.disabled = Boolean(confirm.busy);
    ok.classList.toggle('is-busy', Boolean(confirm.busy));
    ok.dataset.actionKey = 'config:confirm';
  }
  const cancel = byId('config-confirm-cancel');
  if (cancel) cancel.disabled = Boolean(confirm.busy);
  if (app.modal.id === 'modal-config') {
    updateConfigSaveAvailability();
    updateConfigProfilesBarAvailability();
  }
}

function openConfigConfirm(opts) {
  const cfg = app.ui.config;
  const o = opts || {};
  clearConfigModalError();
  cfg.confirm = {
    title: o.title || '请确认',
    message: o.message || '',
    detail: o.detail || '',
    confirmLabel: o.confirmLabel || '确认删除',
    tone: o.tone || 'danger',
    errorTitle: o.errorTitle || '操作失败',
    onConfirm: o.onConfirm,
    busy: false,
    opener: document.activeElement,
  };
  renderConfigConfirm();
  const cancel = byId('config-confirm-cancel');
  if (cancel) {
    requestAnimationFrame(() => {
      try { cancel.focus({ preventScroll: true }); } catch { /* ignore */ }
    });
  }
}

function closeConfigConfirm(opts) {
  const cfg = app.ui.config;
  const confirm = cfg.confirm;
  if (!confirm) return;
  const opener = confirm.opener;
  cfg.confirm = null;
  renderConfigConfirm();
  const options = opts || {};
  if (!options.silent && opener && opener.isConnected && typeof opener.focus === 'function' && !opener.disabled) {
    requestAnimationFrame(() => {
      try { opener.focus({ preventScroll: true }); } catch { /* ignore */ }
    });
  }
}

async function runConfigConfirm() {
  const cfg = app.ui.config;
  const confirm = cfg.confirm;
  if (!confirm || confirm.busy || typeof confirm.onConfirm !== 'function') return;
  confirm.busy = true;
  renderConfigConfirm();
  app.busy.add('config:confirm');
  syncBusyState();
  try {
    await confirm.onConfirm();
    clearConfigModalError();
    if (cfg.confirm === confirm) closeConfigConfirm();
  } catch (err) {
    confirm.busy = false;
    const msg = err && err.message ? String(err.message) : '请稍后重试。';
    if (cfg.confirm === confirm) closeConfigConfirm();
    if (app.modal.id === 'modal-config') {
      setModalError('config-error', msg);
      const errEl = byId('config-error');
      if (errEl && typeof errEl.scrollIntoView === 'function') {
        try { errEl.scrollIntoView({ block: 'nearest' }); } catch { /* ignore */ }
      }
    }
    toastError(confirm.errorTitle || '操作失败', msg);
  } finally {
    app.busy.delete('config:confirm');
    if (cfg.confirm === confirm) {
      confirm.busy = false;
      renderConfigConfirm();
    }
    syncBusyState();
  }
}

/* ------------------------------ 面板框架与选择状态 ------------------------------ */

function configCurrentProvider() {
  const draft = app.ui.config.draft;
  if (!draft) return null;
  return asArray(draft.providers)[app.ui.config.selectedProviderIndex] || null;
}

function configProviderModels(provider) {
  const draft = app.ui.config.draft;
  if (!draft || !provider) return [];
  const providerName = configTrim(provider.name);
  const entries = [];
  asArray(draft.models).forEach((model, index) => {
    if (configTrim(model.provider) === providerName) entries.push({ model, index });
  });
  return entries;
}

function configSelectFirstModelForProvider() {
  const cfg = app.ui.config;
  const provider = configCurrentProvider();
  if (!provider) {
    cfg.selectedModelIndex = -1;
    return;
  }
  const entries = configProviderModels(provider);
  cfg.selectedModelIndex = entries.length ? entries[0].index : -1;
}

function configEnsureSelections(preserve) {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return;
  const providerCount = asArray(draft.providers).length;
  if (!preserve || !Number.isInteger(cfg.selectedProviderIndex) || cfg.selectedProviderIndex < 0 || cfg.selectedProviderIndex >= providerCount) {
    cfg.selectedProviderIndex = providerCount ? 0 : -1;
  }
  const provider = configCurrentProvider();
  const entries = provider ? configProviderModels(provider) : [];
  const currentValid = entries.some((entry) => entry.index === cfg.selectedModelIndex);
  if (!currentValid) cfg.selectedModelIndex = entries.length ? entries[0].index : -1;
  const poolCount = asArray(draft.pools).length;
  if (!preserve || !Number.isInteger(cfg.selectedPoolIndex) || cfg.selectedPoolIndex < 0 || cfg.selectedPoolIndex >= poolCount) {
    cfg.selectedPoolIndex = poolCount ? 0 : -1;
  }
  if (!CONFIG_ROLE_DEFS.some((def) => def.key === cfg.selectedRoleKey)) {
    cfg.selectedRoleKey = CONFIG_ROLE_DEFS[0].key;
  }
}

function updateConfigPanelText(attr, index, text) {
  const root = byId('config-panel-host');
  if (!root) return;
  const selector = `[${attr}="${String(index)}"]`;
  for (const el of root.querySelectorAll(selector)) el.textContent = text;
}

function captureConfigPanelState(panel) {
  const state = { focusKey: null, selection: null, scrolls: {} };
  if (!panel) return state;
  const active = document.activeElement;
  if (active && panel.contains(active)) {
    const fk = active.getAttribute('data-focus-key');
    if (fk) {
      state.focusKey = fk;
      state.selection = {
        start: safeSelection(active, 'selectionStart'),
        end: safeSelection(active, 'selectionEnd'),
      };
    }
  }
  for (const el of panel.querySelectorAll('[data-scroll-key]')) {
    state.scrolls[el.dataset.scrollKey] = el.scrollTop;
  }
  return state;
}

function restoreConfigPanelState(panel, state, focusKey) {
  if (!panel) return;
  if (state && state.scrolls) {
    for (const el of panel.querySelectorAll('[data-scroll-key]')) {
      const value = state.scrolls[el.dataset.scrollKey];
      if (typeof value === 'number' && value > 0) el.scrollTop = value;
    }
  }
  const key = focusKey || (state && state.focusKey);
  if (!key) return;
  const target = findByFocusKey(panel, key);
  if (!target || target.disabled) return;
  try {
    target.focus({ preventScroll: true });
    if (state && state.focusKey === key && state.selection && state.selection.start !== null && state.selection.end !== null && typeof target.setSelectionRange === 'function') {
      target.setSelectionRange(state.selection.start, state.selection.end);
    }
    if (typeof target.scrollIntoView === 'function') target.scrollIntoView({ block: 'nearest' });
  } catch {
    /* ignore focus restoration errors */
  }
}

function renderConfigPanel(opts) {
  const cfg = app.ui.config;
  const host = byId('config-panel-host');
  if (!host) return;
  const tab = cfg.activeTab;
  if (tab !== 'tools' && !cfg.draft) {
    host.replaceChildren();
    return;
  }
  const options = opts || {};
  const existing = host.querySelector('[data-config-panel]');
  const state = options.reset ? null : captureConfigPanelState(existing);
  let content = null;
  switch (tab) {
    case 'providers': content = buildConfigProvidersPanel(); break;
    case 'roles': content = buildConfigRolesPanel(); break;
    case 'pools': content = buildConfigPoolsPanel(); break;
    case 'search': content = buildConfigSearchPanel(); break;
    case 'fingerprint': content = buildConfigFingerprintPanel(); break;
    case 'tools': content = buildConfigToolsPanel(); break;
    case 'system': content = buildConfigSystemPanel(); break;
    default: content = h('div', { class: 'cfg-empty' }, h('p', { text: '未知的配置分区。' }));
  }
  const panel = h('div', {
    class: `config-panel cfg-panel-${tab}`,
    id: `config-panel-${tab}`,
    dataset: { configPanel: tab },
    attrs: { role: 'tabpanel', 'aria-labelledby': `config-tab-${tab}` },
  });
  if (content) panel.appendChild(content);
  host.replaceChildren(panel);
  if (tab === 'tools') {
    mountConfigToolsPanel();
    if (options.focusKey) {
      const target = findByFocusKey(panel, options.focusKey);
      if (target && !target.disabled) {
        try {
          target.focus({ preventScroll: true });
          if (typeof target.scrollIntoView === 'function') target.scrollIntoView({ block: 'nearest' });
        } catch { /* ignore */ }
      }
    }
  } else {
    restoreConfigPanelState(panel, state, options.focusKey);
    renderAllConfigTestResults();
  }
}

function selectConfigTab(tab) {
  if (!CONFIG_TAB_KEYS.includes(tab)) return;
  const cfg = app.ui.config;
  if (cfg.confirm && cfg.confirm.busy) return;
  if (cfg.confirm) closeConfigConfirm({ silent: true });
  if (cfg.activeTab === tab && byId('config-panel-host') && byId('config-panel-host').querySelector(`[data-config-panel="${tab}"]`)) {
    return;
  }
  if (tab !== 'providers' || cfg.activeTab !== 'providers') {
    resetConfigModelFetch(tab === 'providers' ? cfg.selectedProviderIndex : -1);
  }
  cfg.activeTab = tab;
  syncConfigChrome();
  if (tab === 'tools') {
    renderConfigPanel({ reset: true });
    if (!cfg.toolsLoaded && !cfg.toolsLoading) void loadConfigTools({ reset: true, silent: true });
  } else if (cfg.draft) {
    renderConfigPanel({ reset: true });
  } else {
    const host = byId('config-panel-host');
    if (host) host.replaceChildren();
  }
}

/* ------------------------------ 供应商模型自动获取 ------------------------------ */

function resetConfigModelFetch(providerIndex) {
  const cfg = app.ui.config;
  const prevToken = cfg.modelFetch && Number.isFinite(Number(cfg.modelFetch.token)) ? Number(cfg.modelFetch.token) : 0;
  cfg.modelFetch = {
    loading: false,
    providerIndex: typeof providerIndex === 'number' ? providerIndex : -1,
    token: prevToken + 1,
    error: '',
    errorTone: 'red',
  };
}

function clearConfigModelFetchError() {
  const cfg = app.ui.config;
  const mf = cfg.modelFetch;
  if (!mf) return;
  mf.error = '';
  mf.errorTone = 'red';
  const el = byId('cfg-model-fetch-error');
  if (el) el.remove();
}

function normalizeProviderModelList(raw) {
  const seen = new Set();
  const out = [];
  for (const item of asArray(raw)) {
    let id = '';
    let ownedBy = '';
    let created = null;
    if (typeof item === 'string') {
      id = configTrim(item);
    } else if (item && typeof item === 'object') {
      const rawId = item.id !== undefined && item.id !== null ? item.id : item.name;
      id = configTrim(rawId);
      const rawOwner = item.owned_by !== undefined && item.owned_by !== null ? item.owned_by : item.ownedBy;
      ownedBy = configTrim(rawOwner);
      if (item.created !== undefined && item.created !== null) created = item.created;
    }
    if (!id || seen.has(id)) continue;
    seen.add(id);
    out.push({ id, owned_by: ownedBy, created });
  }
  return out;
}

function providerModelsErrorMessage(res) {
  if (res && res.ok === false) {
    if (typeof res.error === 'string' && res.error.trim()) return res.error.trim();
    if (res.error && typeof res.error === 'object' && typeof res.error.message === 'string' && res.error.message.trim()) {
      return res.error.message.trim();
    }
    return '上游服务未能返回模型列表。';
  }
  return '获取模型列表失败。';
}

function buildProviderModelsRequest(provider) {
  const timeoutNumber = Number(configTrim(provider.timeout_secs));
  const body = {
    provider: configTrim(provider.savedName) || configTrim(provider.name) || null,
    base_url: configTrim(provider.base_url),
    timeout_secs: Number.isFinite(timeoutNumber) && timeoutNumber > 0 ? timeoutNumber : 60,
    kind: configTrim(provider.kind) || 'openai_compatible',
  };
  if (!provider.clear_api_key) {
    const key = configString(provider.api_key_input).trim();
    if (key) body.api_key = key;
  }
  const env = configTrim(provider.api_key_env);
  if (env) body.api_key_env = env;
  return body;
}

function updateModelFetchButtonUi(loading) {
  const btn = byId('cfg-model-fetch-btn');
  if (!btn) return;
  btn.disabled = Boolean(loading);
  btn.classList.toggle('is-busy', Boolean(loading));
  btn.setAttribute('aria-busy', loading ? 'true' : 'false');
  btn.replaceChildren(
    loading ? h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }) : svgIcon('refresh'),
    h('span', { text: loading ? '获取中…' : '获取模型列表' }),
  );
}

function isCurrentModelFetch(token, draft, providerIndex, provider) {
  const cfg = app.ui.config;
  if (app.modal.id !== 'modal-config') return false;
  if (cfg.draft !== draft) return false;
  if (cfg.activeTab !== 'providers') return false;
  if (!cfg.modelFetch || cfg.modelFetch.token !== token) return false;
  return asArray(draft.providers)[providerIndex] === provider;
}

async function handleFetchProviderModels() {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) {
    toastWarn('配置尚未载入', '请等待配置读取完成后再获取模型列表。');
    return;
  }
  if (cfg.modelFetch && cfg.modelFetch.loading) return;
  const providerIndex = cfg.selectedProviderIndex;
  const provider = asArray(draft.providers)[providerIndex];
  if (!provider || cfg.newProvider) {
    const message = '请先选择或创建供应商，再获取模型列表。';
    cfg.modelFetch.error = message;
    cfg.modelFetch.errorTone = 'red';
    cfg.modelFetch.providerIndex = providerIndex;
    showConfigInlineIssue(message, 'cfg-provider-new-btn');
    return;
  }
  const name = configTrim(provider.name);
  if (!name) {
    const message = '请先填写供应商名称，再获取模型列表。';
    cfg.modelFetch.error = message;
    cfg.modelFetch.errorTone = 'red';
    cfg.modelFetch.providerIndex = providerIndex;
    renderConfigPanel({ focusKey: `cfg-provider-${providerIndex}-name` });
    toastWarn('无法获取模型列表', message);
    return;
  }
  const baseUrl = configTrim(provider.base_url);
  if (!baseUrl) {
    const message = '请先填写 Base URL，再获取模型列表。';
    cfg.modelFetch.error = message;
    cfg.modelFetch.errorTone = 'red';
    cfg.modelFetch.providerIndex = providerIndex;
    renderConfigPanel({ focusKey: `cfg-provider-${providerIndex}-base-url` });
    toastWarn('无法获取模型列表', message);
    return;
  }
  if (!configIsHttpUrl(baseUrl)) {
    const message = 'Base URL 不是有效的 http/https 地址，请检查后再获取模型列表。';
    cfg.modelFetch.error = message;
    cfg.modelFetch.errorTone = 'red';
    cfg.modelFetch.providerIndex = providerIndex;
    renderConfigPanel({ focusKey: `cfg-provider-${providerIndex}-base-url` });
    toastWarn('无法获取模型列表', message);
    return;
  }
  const prevToken = cfg.modelFetch && Number.isFinite(Number(cfg.modelFetch.token)) ? Number(cfg.modelFetch.token) : 0;
  const token = prevToken + 1;
  cfg.modelFetch = { loading: true, providerIndex, token, error: '', errorTone: 'red' };
  const staleError = byId('cfg-model-fetch-error');
  if (staleError) staleError.remove();
  updateModelFetchButtonUi(true);
  const requestBody = buildProviderModelsRequest(provider);
  try {
    let res;
    try {
      res = await api.fetchProviderModels(requestBody);
    } catch (err) {
      if (!isCurrentModelFetch(token, draft, providerIndex, provider)) return;
      cfg.modelFetch.loading = false;
      cfg.modelFetch.error = err && err.message ? String(err.message) : '获取模型列表失败，请稍后重试。';
      cfg.modelFetch.errorTone = 'red';
      renderConfigPanel({ focusKey: 'cfg-model-fetch-btn' });
      toastError('获取模型列表失败', cfg.modelFetch.error);
      return;
    }
    if (!isCurrentModelFetch(token, draft, providerIndex, provider)) return;
    cfg.modelFetch.loading = false;
    if (!res || res.ok !== true) {
      cfg.modelFetch.error = providerModelsErrorMessage(res);
      cfg.modelFetch.errorTone = 'red';
      renderConfigPanel({ focusKey: 'cfg-model-fetch-btn' });
      toastError('获取模型列表失败', cfg.modelFetch.error);
      return;
    }
    const models = normalizeProviderModelList(res.models);
    if (!models.length) {
      cfg.modelFetch.error = '上游未返回可用模型。';
      cfg.modelFetch.errorTone = 'amber';
      renderConfigPanel({ focusKey: 'cfg-model-fetch-btn' });
      toastWarn('未获取到模型', cfg.modelFetch.error);
      return;
    }
    cfg.modelFetch.error = '';
    cfg.modelFetch.errorTone = 'red';
    renderConfigPanel({ focusKey: 'cfg-model-fetch-btn' });
    openConfigModelPicker({ providerIndex, models });
  } finally {
    if (cfg.modelFetch && cfg.modelFetch.token === token && cfg.modelFetch.loading) {
      cfg.modelFetch.loading = false;
      if (app.modal.id === 'modal-config') {
        updateModelFetchButtonUi(false);
        if (isCurrentModelFetch(token, draft, providerIndex, provider)) {
          renderConfigPanel({ focusKey: 'cfg-model-fetch-btn' });
        }
      }
    }
  }
}

function modelPickerSearchFilter(list, search, onlySelected, checked) {
  const q = configTrim(search).toLowerCase();
  return list.filter((model) => {
    if (onlySelected && !checked.has(model.id)) return false;
    if (!q) return true;
    return model.id.toLowerCase().includes(q) || model.owned_by.toLowerCase().includes(q);
  });
}

function modelPickerVisibleModels(picker) {
  if (!picker) return [];
  return modelPickerSearchFilter(picker.models, picker.search, picker.onlySelected, picker.checked);
}

function openConfigModelPicker(opts) {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return;
  const providerIndex = opts.providerIndex;
  const provider = asArray(draft.providers)[providerIndex];
  if (!provider) return;
  const providerName = configTrim(provider.name);
  const models = asArray(opts.models);
  const fetchedIds = new Set(models.map((m) => m.id));
  const checked = new Set();
  for (const model of asArray(draft.models)) {
    if (configTrim(model.provider) !== providerName) continue;
    const upstream = configTrim(model.model);
    if (upstream && fetchedIds.has(upstream)) checked.add(upstream);
  }
  cfg.modelPicker = {
    providerIndex,
    providerName,
    models,
    checked,
    search: '',
    onlySelected: false,
    loading: false,
    error: '',
    token: 0,
  };
  const layer = byId('config-model-picker-layer');
  if (layer) {
    const backdrop = $('.config-model-picker-backdrop', layer);
    if (backdrop) backdrop.onclick = () => closeModelPicker();
    layer.hidden = false;
  }
  const stage = byId('modal-root') ? $('.modal-stage', byId('modal-root')) : null;
  if (stage && 'inert' in stage) stage.inert = true;
  syncConfigOverlayInert();
  renderConfigModelPicker({ focus: 'search' });
}

function closeModelPicker(opts) {
  const cfg = app.ui.config;
  if (!cfg.modelPicker) return;
  const options = opts || {};
  cfg.modelPicker = null;
  const layer = byId('config-model-picker-layer');
  const dialog = byId('config-model-picker');
  if (layer) layer.hidden = true;
  if (dialog) dialog.replaceChildren();
  const stage = byId('modal-root') ? $('.modal-stage', byId('modal-root')) : null;
  if (stage && 'inert' in stage) stage.inert = false;
  syncConfigOverlayInert();
  if (!options.silent && app.modal.id === 'modal-config') {
    const target = findByFocusKey(byId('config-panel-host') || document, 'cfg-model-fetch-btn');
    if (target && !target.disabled) {
      requestAnimationFrame(() => {
        try { target.focus({ preventScroll: true }); } catch { /* ignore */ }
      });
    }
  }
}

function renderConfigModelPicker(opts) {
  const cfg = app.ui.config;
  const picker = cfg.modelPicker;
  const layer = byId('config-model-picker-layer');
  const dialog = byId('config-model-picker');
  if (!picker || !dialog) {
    if (layer) layer.hidden = true;
    return;
  }
  const options = opts || {};
  const refreshBtn = buttonNode({
    label: picker.loading ? '刷新中…' : '刷新',
    icon: picker.loading ? null : 'refresh',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-model-picker-refresh-btn',
    disabled: picker.loading,
    title: '重新从上游获取模型列表（保留仍存在的已勾选模型）',
    ariaLabel: '刷新模型列表',
    onClick: () => { void refreshConfigModelPicker(); },
  });
  refreshBtn.id = 'config-model-picker-refresh-btn';
  if (picker.loading) refreshBtn.insertBefore(h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), refreshBtn.firstChild);

  const searchInput = h('input', {
    type: 'text',
    id: 'config-model-picker-search',
    class: 'input',
    value: picker.search,
    placeholder: '搜索模型 ID 或 owned_by',
    dataset: { focusKey: 'config-model-picker-search' },
    attrs: { autocomplete: 'off', spellcheck: 'false', 'aria-label': '搜索模型 ID 或 owned_by' },
  });
  searchInput.addEventListener('input', () => {
    const current = cfg.modelPicker;
    if (!current) return;
    current.search = searchInput.value;
    renderModelPickerList();
  });

  const selectAllBtn = buttonNode({
    label: '全选',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-model-picker-select-all',
    title: '勾选当前筛选结果中的全部模型',
    onClick: () => setModelPickerVisibleSelection(true),
  });
  selectAllBtn.id = 'config-model-picker-select-all';
  const selectNoneBtn = buttonNode({
    label: '全不选',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-model-picker-select-none',
    title: '取消勾选当前筛选结果中的全部模型',
    onClick: () => setModelPickerVisibleSelection(false),
  });
  selectNoneBtn.id = 'config-model-picker-select-none';

  const onlyBox = h('input', {
    type: 'checkbox',
    id: 'config-model-picker-only-selected',
    checked: picker.onlySelected,
    dataset: { focusKey: 'config-model-picker-only-selected' },
  });
  onlyBox.addEventListener('change', () => {
    const current = cfg.modelPicker;
    if (!current) return;
    current.onlySelected = onlyBox.checked;
    renderModelPickerList();
  });

  const cancelBtn = buttonNode({
    label: '取消',
    cls: 'btn btn-ghost',
    focusKey: 'config-model-picker-cancel',
    onClick: () => closeModelPicker(),
  });
  cancelBtn.id = 'config-model-picker-cancel';
  const applyBtn = buttonNode({
    label: '应用',
    cls: 'btn btn-primary',
    focusKey: 'config-model-picker-apply',
    disabled: picker.loading,
    title: '将勾选的模型加入草稿列表，并移除取消勾选的已有模型',
    onClick: () => applyConfigModelPicker(),
  });
  applyBtn.id = 'config-model-picker-apply';

  const children = [
    h('div', { class: 'cmp-head' },
      h('div', { class: 'cmp-head-text' },
        h('h3', { class: 'cmp-title', id: 'config-model-picker-title', text: '选择模型' }),
        h('p', { class: 'cmp-sub', id: 'config-model-picker-desc', text: '勾选的模型会加入列表，取消勾选会从列表中移除。' }),
      ),
      h('div', { class: 'cmp-head-actions' }, refreshBtn),
    ),
    h('div', { class: 'cmp-body' },
      picker.error ? h('div', { class: 'cfg-alert tone-red cmp-error', id: 'config-model-picker-error', attrs: { role: 'alert' } },
        svgIcon('alert-triangle'),
        h('span', { text: picker.error }),
      ) : null,
      h('div', { class: 'cmp-toolbar' },
        h('div', { class: 'cmp-search' }, svgIcon('search'), searchInput),
        selectAllBtn,
        selectNoneBtn,
        h('label', { class: 'check cmp-only-selected', attrs: { for: 'config-model-picker-only-selected' } },
          onlyBox,
          h('span', { class: 'check-text', text: '只看已选' }),
        ),
        h('span', { class: 'cmp-count', id: 'config-model-picker-count', attrs: { 'aria-live': 'polite' } }),
      ),
      h('p', { class: 'cmp-hint', text: '全选 / 全不选作用于当前筛选结果；已存在的模型默认勾选，新获取的模型默认不选。' }),
      h('div', {
        class: 'cmp-list',
        id: 'config-model-picker-list',
        dataset: { scrollKey: 'model-picker-list' },
        attrs: { role: 'group', 'aria-label': '上游模型列表' },
      }),
    ),
    h('div', { class: 'cmp-foot' }, cancelBtn, applyBtn),
  ];
  dialog.replaceChildren(...children);
  if (layer) layer.hidden = false;
  renderModelPickerList();
  const focusTarget = options.focus === 'refresh' ? refreshBtn : searchInput;
  if (focusTarget) {
    requestAnimationFrame(() => {
      if (cfg.modelPicker !== picker) return;
      try { focusTarget.focus({ preventScroll: true }); } catch { /* ignore */ }
    });
  }
}

function renderModelPickerList() {
  const cfg = app.ui.config;
  const picker = cfg.modelPicker;
  const list = byId('config-model-picker-list');
  if (!picker || !list) return;
  const active = document.activeElement;
  const focusRowId = active && list.contains(active) && active.dataset ? active.dataset.modelId : null;
  const visible = modelPickerVisibleModels(picker);
  list.replaceChildren();
  if (!visible.length) {
    let emptyText = '没有匹配的模型，请调整搜索条件。';
    if (!picker.models.length) emptyText = '上游未返回可用模型。';
    else if (picker.onlySelected) emptyText = picker.search ? '当前搜索条件下没有已选模型。' : '尚未勾选任何模型。';
    list.appendChild(h('div', { class: 'cmp-empty', text: emptyText }));
  } else {
    for (const model of visible) {
      const checked = picker.checked.has(model.id);
      const checkbox = h('input', {
        type: 'checkbox',
        checked,
        dataset: { modelId: model.id, pickerModelCheckbox: '1' },
        attrs: { 'aria-label': `选择模型 ${model.id}` },
      });
      checkbox.addEventListener('change', () => {
        const current = cfg.modelPicker;
        if (!current) return;
        if (checkbox.checked) current.checked.add(model.id);
        else current.checked.delete(model.id);
        handleModelPickerCheckChange(model.id, checkbox.checked);
      });
      list.appendChild(h('label', {
        class: `cmp-row${checked ? ' is-checked' : ''}`,
        dataset: { modelId: model.id },
      },
        checkbox,
        h('span', { class: 'cmp-row-id mono', text: model.id }),
        model.owned_by
          ? h('span', { class: 'cmp-row-owner', text: model.owned_by, attrs: { title: model.owned_by } })
          : null,
      ));
    }
  }
  updateModelPickerToolbarState();
  if (focusRowId) {
    const rebuilt = $$('input[data-picker-model-checkbox]', list).find((el) => el.dataset.modelId === focusRowId);
    if (rebuilt) {
      try { rebuilt.focus({ preventScroll: true }); } catch { /* ignore */ }
    }
  }
}

function handleModelPickerCheckChange(modelId, checked) {
  const cfg = app.ui.config;
  const picker = cfg.modelPicker;
  if (!picker) return;
  const list = byId('config-model-picker-list');
  if (list) {
    const rows = $$('.cmp-row', list);
    for (const row of rows) {
      if (row.dataset.modelId === modelId) row.classList.toggle('is-checked', Boolean(checked));
    }
  }
  if (picker.onlySelected && !checked) {
    renderModelPickerList();
    const search = byId('config-model-picker-search');
    if (search) {
      try { search.focus({ preventScroll: true }); } catch { /* ignore */ }
    }
    return;
  }
  updateModelPickerToolbarState();
}

function updateModelPickerToolbarState() {
  const cfg = app.ui.config;
  const picker = cfg.modelPicker;
  if (!picker) return;
  const visible = modelPickerVisibleModels(picker);
  const countEl = byId('config-model-picker-count');
  if (countEl) {
    const parts = [`已选 ${picker.checked.size} / 总数 ${picker.models.length}`];
    if (visible.length !== picker.models.length) parts.push(`显示 ${visible.length}`);
    countEl.textContent = parts.join(' · ');
  }
  const filtered = Boolean(configTrim(picker.search)) || picker.onlySelected;
  for (const id of ['config-model-picker-select-all', 'config-model-picker-select-none']) {
    const btn = byId(id);
    if (!btn) continue;
    const disabled = picker.loading || !visible.length;
    btn.disabled = disabled;
    btn.setAttribute('aria-disabled', disabled ? 'true' : 'false');
  }
  const applyBtn = byId('config-model-picker-apply');
  if (applyBtn) {
    const disabled = picker.loading;
    applyBtn.disabled = disabled;
    applyBtn.setAttribute('aria-disabled', disabled ? 'true' : 'false');
    applyBtn.title = filtered ? '将当前勾选结果应用到草稿列表' : '将勾选的模型加入草稿列表，并移除取消勾选的已有模型';
  }
}

function setModelPickerVisibleSelection(select) {
  const cfg = app.ui.config;
  const picker = cfg.modelPicker;
  if (!picker || picker.loading) return;
  const visible = modelPickerVisibleModels(picker);
  for (const model of visible) {
    if (select) picker.checked.add(model.id);
    else picker.checked.delete(model.id);
  }
  renderModelPickerList();
}

async function refreshConfigModelPicker() {
  const cfg = app.ui.config;
  const picker = cfg.modelPicker;
  if (!picker || picker.loading) return;
  const draft = cfg.draft;
  if (!draft) return;
  const provider = asArray(draft.providers)[picker.providerIndex];
  if (!provider) {
    closeModelPicker();
    return;
  }
  const token = picker.token + 1;
  picker.token = token;
  picker.loading = true;
  picker.error = '';
  const oldModels = picker.models.slice();
  const oldChecked = new Set(picker.checked);
  renderConfigModelPicker({ focus: 'refresh' });
  let res;
  try {
    res = await api.fetchProviderModels(buildProviderModelsRequest(provider));
  } catch (err) {
    if (cfg.modelPicker !== picker || picker.token !== token) return;
    picker.loading = false;
    picker.error = err && err.message ? String(err.message) : '刷新模型列表失败，请稍后重试。';
    renderConfigModelPicker({ focus: 'refresh' });
    toastError('刷新模型列表失败', picker.error);
    return;
  }
  if (cfg.modelPicker !== picker || picker.token !== token) return;
  picker.loading = false;
  if (!res || res.ok !== true) {
    picker.error = providerModelsErrorMessage(res);
    renderConfigModelPicker({ focus: 'refresh' });
    toastError('刷新模型列表失败', picker.error);
    return;
  }
  const nextModels = normalizeProviderModelList(res.models);
  if (!nextModels.length) {
    picker.error = '上游未返回可用模型。';
    renderConfigModelPicker({ focus: 'refresh' });
    toastWarn('未获取到模型', picker.error);
    return;
  }
  const nextIds = new Set(nextModels.map((m) => m.id));
  const oldIds = new Set(oldModels.map((m) => m.id));
  const providerName = configTrim(provider.name);
  const existingUpstream = new Set(
    asArray(draft.models)
      .filter((m) => configTrim(m.provider) === providerName)
      .map((m) => configTrim(m.model))
      .filter(Boolean),
  );
  const nextChecked = new Set();
  for (const id of oldChecked) {
    if (nextIds.has(id)) nextChecked.add(id);
  }
  for (const id of nextIds) {
    if (!oldIds.has(id) && existingUpstream.has(id)) nextChecked.add(id);
  }
  picker.models = nextModels;
  picker.checked = nextChecked;
  picker.error = '';
  renderConfigModelPicker({ focus: 'refresh' });
}

function uniqueConfigModelName(draft, rawBase) {
  const existing = new Set(asArray(draft.models).map((m) => configTrim(m.name)).filter(Boolean));
  let base = configTrim(rawBase) || 'model';
  if (base.length > 80) base = base.slice(0, 80).trim() || 'model';
  if (!existing.has(base)) return base;
  let n = 2;
  while (existing.has(`${base}-${n}`)) n += 1;
  return `${base}-${n}`;
}

function applyConfigModelPicker() {
  const cfg = app.ui.config;
  const picker = cfg.modelPicker;
  if (!picker || picker.loading) return;
  const draft = cfg.draft;
  if (!draft) {
    closeModelPicker();
    return;
  }
  const provider = asArray(draft.providers)[picker.providerIndex];
  if (!provider) {
    closeModelPicker({ silent: true });
    showConfigInlineIssue('当前供应商已不存在，无法应用模型选择。', 'cfg-provider-new-btn');
    return;
  }
  const providerName = configTrim(provider.name);
  if (!providerName) {
    closeModelPicker({ silent: true });
    showConfigInlineIssue('供应商名称为空，无法添加模型。', `cfg-provider-${picker.providerIndex}-name`);
    return;
  }
  const modelsBefore = asArray(draft.models).slice();
  const selectedBefore = cfg.selectedModelIndex >= 0 ? modelsBefore[cfg.selectedModelIndex] || null : null;
  const fetchedIds = new Set(picker.models.map((m) => m.id));
  const existingUpstream = new Set();
  for (const model of modelsBefore) {
    if (configTrim(model.provider) !== providerName) continue;
    const upstream = configTrim(model.model);
    if (upstream) existingUpstream.add(upstream);
  }

  let added = 0;
  for (const modelInfo of picker.models) {
    const id = modelInfo.id;
    if (!id || !picker.checked.has(id)) continue;
    if (existingUpstream.has(id)) continue;
    existingUpstream.add(id);
    const alias = uniqueConfigModelName(draft, id);
    draft.models.push({
      name: alias,
      committedName: alias,
      provider: providerName,
      model: id,
      temperature: '0.1',
      context_length: '',
      max_tokens: '',
      reasoning_effort: '',
      input_cost_per_1k: '0',
      output_cost_per_1k: '0',
      timeout_secs: '60',
    });
    added += 1;
  }

  const removedModels = [];
  for (const model of modelsBefore) {
    if (configTrim(model.provider) !== providerName) continue;
    const upstream = configTrim(model.model);
    if (!upstream || !fetchedIds.has(upstream)) continue;
    if (picker.checked.has(upstream)) continue;
    removedModels.push(model);
  }
  const removedAliases = new Set();
  if (removedModels.length) {
    for (const model of removedModels) {
      const alias = configTrim(model.name);
      if (alias) removedAliases.add(alias);
    }
    for (let i = draft.models.length - 1; i >= 0; i -= 1) {
      if (removedModels.includes(draft.models[i])) draft.models.splice(i, 1);
    }
  }

  const removedPoolNames = new Set();
  let poolsRemoved = 0;
  if (removedAliases.size) {
    const keptPools = [];
    for (const pool of asArray(draft.pools)) {
      const membersBefore = asArray(pool.members);
      const touched = membersBefore.some((member) => removedAliases.has(configTrim(member)));
      if (!touched) {
        keptPools.push(pool);
        continue;
      }
      const nextMembers = membersBefore.filter((member) => !removedAliases.has(configTrim(member)));
      pool.members = nextMembers;
      if (!nextMembers.length) {
        removedPoolNames.add(configTrim(pool.name));
        poolsRemoved += 1;
      } else {
        keptPools.push(pool);
      }
    }
    draft.pools = keptPools;
    if (draft.roles && typeof draft.roles === 'object') {
      for (const key of Object.keys(draft.roles)) {
        const value = configTrim(draft.roles[key]);
        if (value && (removedAliases.has(value) || removedPoolNames.has(value))) {
          draft.roles[key] = null;
        }
      }
    }
  }

  if (selectedBefore && draft.models.includes(selectedBefore)) {
    cfg.selectedModelIndex = draft.models.indexOf(selectedBefore);
  } else {
    cfg.selectedModelIndex = -1;
  }
  configEnsureSelections(true);
  if (cfg.selectedModelIndex < 0) configSelectFirstModelForProvider();
  clearAllConfigTestResults();
  clearConfigModalError();
  if (!cfg.modelFetch) resetConfigModelFetch(picker.providerIndex);
  cfg.modelFetch.error = '';
  cfg.modelFetch.errorTone = 'red';
  closeModelPicker({ silent: true });
  markConfigDirty();
  renderConfigPanel({ focusKey: 'cfg-model-fetch-btn' });

  const summary = `已添加 ${added} 个模型，移除 ${removedModels.length} 个模型${poolsRemoved ? `；已清理 ${poolsRemoved} 个空模型池` : ''}。`;
  if (added || removedModels.length || poolsRemoved) {
    toastSuccess('模型列表已更新', `${summary}点击「保存配置」写入 TOML。`);
  } else {
    toastInfo('模型列表未变化', summary);
  }
}

/* ------------------------------ 供应商与模型 ------------------------------ */

function configProviderTestKey(index) { return `provider@${index}`; }
function configModelTestKey(index) { return `model@${index}`; }
function configPoolTestKey(index) { return `pool@${index}`; }

function startNewConfigProvider() {
  const cfg = app.ui.config;
  if (!cfg.draft) return;
  cfg.newProvider = {
    presetId: 'custom',
    name: '',
    nameTouched: false,
    base_url: '',
    api_key_input: '',
    api_key_env: '',
    timeout_secs: '60',
    error: null,
  };
  resetConfigModelFetch(-1);
  clearConfigModalError();
  renderConfigPanel({ focusKey: 'cfg-new-provider-name' });
}

function cancelNewConfigProvider() {
  const cfg = app.ui.config;
  cfg.newProvider = null;
  clearConfigModalError();
  renderConfigPanel({ focusKey: 'cfg-provider-new-btn' });
}

function applyConfigProviderPreset(presetId) {
  const cfg = app.ui.config;
  const np = cfg.newProvider;
  if (!np) return;
  const preset = CONFIG_PROVIDER_PRESETS.find((item) => item.id === presetId) || CONFIG_PROVIDER_PRESETS[CONFIG_PROVIDER_PRESETS.length - 1];
  np.presetId = preset.id;
  np.base_url = preset.base_url;
  if (!np.nameTouched) np.name = preset.name;
  np.error = null;
  renderConfigPanel({ focusKey: 'cfg-new-provider-name' });
}

function buildNewConfigProviderEditor() {
  const cfg = app.ui.config;
  const np = cfg.newProvider;
  const preset = CONFIG_PROVIDER_PRESETS.find((item) => item.id === np.presetId) || CONFIG_PROVIDER_PRESETS[CONFIG_PROVIDER_PRESETS.length - 1];

  const presetButtons = CONFIG_PROVIDER_PRESETS.map((item) => h('button', {
    type: 'button',
    class: `cfg-preset-chip${item.id === preset.id ? ' is-active' : ''}`,
    dataset: { focusKey: `cfg-preset-${item.id}` },
    attrs: { title: item.hint || '' },
    on: {
      click: () => applyConfigProviderPreset(item.id),
    },
  },
    h('span', { class: 'cfg-preset-name', text: item.label }),
    h('span', { class: 'cfg-preset-hint mono', text: item.base_url || '自定义地址' }),
  ));

  const nameInput = cfgInput({
    id: 'cfg-new-provider-name',
    value: np.name,
    placeholder: '如 deepseek、openai、local',
    maxlength: 80,
    focusKey: 'cfg-new-provider-name',
  });
  nameInput.addEventListener('input', () => {
    np.name = nameInput.value;
    np.nameTouched = nameInput.value.length > 0;
    np.error = null;
    const errEl = byId('cfg-new-provider-error');
    if (errEl) errEl.hidden = true;
  });
  nameInput.addEventListener('change', () => {
    const trimmed = configTrim(nameInput.value);
    if (inputValueDiffers(nameInput, trimmed)) nameInput.value = trimmed;
    np.name = trimmed;
  });

  const baseInput = cfgInput({
    id: 'cfg-new-provider-base-url',
    value: np.base_url,
    placeholder: 'https://api.example.com/v1',
    maxlength: 512,
    inputmode: 'url',
    focusKey: 'cfg-new-provider-base-url',
  });
  baseInput.addEventListener('input', () => {
    np.base_url = baseInput.value;
    np.error = null;
    const errEl = byId('cfg-new-provider-error');
    if (errEl) errEl.hidden = true;
  });

  const envInput = cfgInput({
    id: 'cfg-new-provider-env',
    value: np.api_key_env,
    placeholder: '如 DEEPSEEK_API_KEY（可选）',
    maxlength: 128,
    focusKey: 'cfg-new-provider-env',
  });
  envInput.addEventListener('input', () => { np.api_key_env = envInput.value; np.error = null; });

  const timeoutInput = cfgInput({
    id: 'cfg-new-provider-timeout',
    type: 'number',
    min: 1,
    step: 1,
    value: np.timeout_secs,
    placeholder: '60',
    inputmode: 'numeric',
    focusKey: 'cfg-new-provider-timeout',
  });
  timeoutInput.addEventListener('input', () => { np.timeout_secs = timeoutInput.value; np.error = null; });

  const keyField = buildConfigSecretField({
    id: 'cfg-new-provider-api-key',
    label: 'API Key',
    configured: false,
    value: np.api_key_input,
    clear: false,
    onInput: (value) => { np.api_key_input = value; np.error = null; },
    onClear: () => {},
    trackDirty: false,
    hint: 'API Key 只写不回显；新建供应商时可以先留空，稍后补充或改用环境变量名。',
    span: 'span-2',
  });

  const errEl = h('div', {
    class: 'cfg-alert tone-red',
    id: 'cfg-new-provider-error',
    role: 'alert',
    hidden: !np.error,
  }, svgIcon('alert-triangle'), h('span', { text: np.error || '' }));

  const cancelBtn = buttonNode({
    label: '取消',
    cls: 'btn btn-ghost',
    focusKey: 'cfg-new-provider-cancel-bottom',
    onClick: () => cancelNewConfigProvider(),
  });
  const createBtn = buttonNode({
    label: '创建供应商',
    icon: 'check',
    cls: 'btn btn-primary',
    focusKey: 'cfg-new-provider-create',
    onClick: createConfigProviderFromNew,
  });
  createBtn.id = 'cfg-new-provider-create';

  return h('div', { class: 'cfg-detail', dataset: { scrollKey: 'providers-detail' } },
    h('div', { class: 'cfg-detail-head' },
      h('div', { class: 'cfg-detail-title-wrap' },
        h('h3', { text: '添加供应商' }),
        h('p', { class: 'cfg-detail-sub', text: preset.hint || '选择预设自动填写 Base URL 与建议名称，也可以自由修改。' }),
      ),
      buttonNode({
        label: '取消',
        cls: 'btn btn-ghost btn-sm',
        focusKey: 'cfg-new-provider-cancel',
        onClick: () => cancelNewConfigProvider(),
      }),
    ),
    h('div', { class: 'cfg-card' },
      h('div', { class: 'cfg-card-head' },
        h('div', { class: 'cfg-card-title', text: '选择预设模板' }),
        h('span', { class: 'cfg-card-hint', text: '点击后自动填入，仍可编辑全部字段' }),
      ),
      h('div', { class: 'cfg-preset-grid' }, presetButtons),
    ),
    h('div', { class: 'cfg-card' },
      h('div', { class: 'cfg-card-head' },
        h('div', { class: 'cfg-card-title', text: '连接信息' }),
        badgeNode('OpenAI 兼容 · openai_compatible', 'teal', { dot: true }),
      ),
      h('div', { class: 'cfg-form-grid' },
        cfgField({ label: '名称（ID）', hint: '唯一标识，会被模型与配置引用。' }, nameInput),
        cfgField({ label: '接口类型 kind', hint: '当前仅支持 OpenAI 兼容接口。' }, h('div', { class: 'cfg-static-value mono', text: 'openai_compatible' })),
        cfgField({ label: 'Base URL', span: 'span-2', hint: 'OpenAI 兼容接口根地址，通常以 /v1 结尾。' }, baseInput),
        keyField,
        cfgField({ label: 'API Key 环境变量', optional: '可选', hint: '与直接填写的 Key 二选一；填写环境变量名可避免把密钥写入配置文件。' }, envInput),
        cfgField({ label: '超时（秒）', hint: '单次上游请求超时，默认 60 秒。' }, timeoutInput),
      ),
    ),
    errEl,
    h('div', { class: 'cfg-form-actions' }, cancelBtn, createBtn),
  );
}

function createConfigProviderFromNew() {
  if (!guardConfigIdle()) return;
  const cfg = app.ui.config;
  const draft = cfg.draft;
  const np = cfg.newProvider;
  if (!draft || !np) return;
  const fail = (message, focusKey) => {
    np.error = message;
    renderConfigPanel({ focusKey });
    toastWarn('供应商信息不完整', message);
  };
  const name = configTrim(np.name);
  if (!name) { fail('供应商名称（ID）不能为空。', 'cfg-new-provider-name'); return; }
  if (asArray(draft.providers).some((p) => configTrim(p.name) === name)) {
    fail(`供应商「${name}」已存在，请使用唯一名称。`, 'cfg-new-provider-name');
    return;
  }
  const baseUrl = configTrim(np.base_url);
  if (!baseUrl) { fail(`供应商「${name}」的 Base URL 不能为空。`, 'cfg-new-provider-base-url'); return; }
  if (!configIsHttpUrl(baseUrl)) { fail(`供应商「${name}」的 Base URL 不是有效的 http/https URL。`, 'cfg-new-provider-base-url'); return; }
  if (configTrim(np.api_key_env) && !configIsEnvName(np.api_key_env)) {
    fail('API Key 环境变量应填写环境变量名（如 DEEPSEEK_API_KEY），不能直接粘贴 API Key；请把密钥填入 API Key 字段。', 'cfg-new-provider-env');
    return;
  }
  let timeoutSecs = 60;
  try {
    timeoutSecs = configReadNumber(np.timeout_secs, `供应商「${name}」的超时`, 'cfg-new-provider-timeout', { integer: true, min: 1 });
  } catch (err) {
    if (err instanceof ConfigValidationError) { fail(err.message, err.focusKey || 'cfg-new-provider-timeout'); return; }
    fail('超时时间无效。', 'cfg-new-provider-timeout'); return;
  }
  const apiKey = configString(np.api_key_input);
  draft.providers.push({
    name,
    committedName: name,
    savedName: '',
    kind: 'openai_compatible',
    base_url: baseUrl,
    api_key_env: configTrim(np.api_key_env),
    api_key_configured: Boolean(apiKey.trim()),
    api_key_input: apiKey,
    clear_api_key: false,
    timeout_secs: String(timeoutSecs),
  });
  cfg.newProvider = null;
  cfg.selectedProviderIndex = draft.providers.length - 1;
  cfg.selectedModelIndex = -1;
  resetConfigModelFetch(cfg.selectedProviderIndex);
  clearConfigModalError();
  markConfigDirty();
  renderConfigPanel({ focusKey: `cfg-provider-${cfg.selectedProviderIndex}-name` });
}

function buildConfigProvidersSide() {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  const providers = asArray(draft.providers);
  const addBtn = buttonNode({
    label: '添加供应商',
    icon: 'plus',
    cls: `btn btn-ghost btn-sm${cfg.newProvider ? ' is-active' : ''}`,
    focusKey: 'cfg-provider-new-btn',
    ariaLabel: '添加供应商',
    title: '添加供应商',
    onClick: () => startNewConfigProvider(),
  });
  addBtn.id = 'cfg-provider-new-btn';
  const side = h('aside', { class: 'cfg-side', id: 'config-providers' },
    h('div', { class: 'cfg-side-head' },
      h('div', { class: 'cfg-side-heading' },
        h('span', { class: 'cfg-side-title', text: '供应商' }),
        h('span', { class: 'count-pill', text: String(providers.length), attrs: { 'aria-label': '供应商数量' } }),
      ),
      addBtn,
    ),
    h('div', { class: 'cfg-side-scroll', dataset: { scrollKey: 'providers-side' } },
      providers.length
        ? providers.map((provider, index) => {
            const name = configTrim(provider.name);
            const modelCount = configProviderModels(provider).length;
            const selected = !cfg.newProvider && index === cfg.selectedProviderIndex;
            return h('button', {
              type: 'button',
              class: `cfg-list-item${selected ? ' is-selected' : ''}`,
              dataset: { configProviderIndex: String(index), focusKey: `cfg-provider-item-${index}` },
              attrs: { 'aria-pressed': selected ? 'true' : 'false' },
              on: {
                click: () => {
                  if (!guardConfigIdle()) return;
                  const changed = cfg.selectedProviderIndex !== index;
                  cfg.newProvider = null;
                  cfg.selectedProviderIndex = index;
                  configSelectFirstModelForProvider();
                  if (changed || !cfg.modelFetch || cfg.modelFetch.providerIndex !== index) resetConfigModelFetch(index);
                  clearConfigModalError();
                  renderConfigPanel({ focusKey: `cfg-provider-${index}-name` });
                },
              },
            },
              h('span', { class: 'cfg-list-main' },
                h('span', { class: 'cfg-list-title mono', dataset: { providerLabel: String(index) }, text: name || '未命名供应商' }),
                h('span', { class: 'cfg-list-sub', text: `${modelCount} 个模型` }),
              ),
              h('span', { class: 'cfg-count', text: String(modelCount), attrs: { title: `${modelCount} 个模型` } }),
            );
          })
        : h('div', { class: 'cfg-side-empty' },
            svgIcon('cpu'),
            h('p', { text: '还没有供应商' }),
            h('span', { text: '点击右上角「添加」创建第一个上游供应商。' }),
          ),
      h('p', { class: 'cfg-side-hint', text: '选择供应商后，可在右侧编辑连接信息并管理其模型。' }),
    ),
  );
  return side;
}

function buildConfigProviderDetail(index, provider) {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  const p = provider;
  if (!cfg.modelFetch) resetConfigModelFetch(index);
  const testResultKey = configProviderTestKey(index);
  const nameId = `cfg-provider-${index}-name`;
  const baseId = `cfg-provider-${index}-base-url`;
  const envId = `cfg-provider-${index}-api-key-env`;
  const timeoutId = `cfg-provider-${index}-timeout`;

  const initialProviderName = configTrim(p.committedName) || configTrim(p.savedName) || configTrim(p.name);
  const originalProviderName = () => configTrim(p.committedName) || configTrim(p.savedName) || initialProviderName;
  const refreshProviderNameLabels = (rawValue) => {
    const label = configTrim(rawValue) || '未命名供应商';
    updateConfigPanelText('data-provider-label', index, label);
    updateConfigPanelText('data-provider-name-mirror', index, label);
  };
  const syncProviderNameDraft = (rawValue) => {
    p.name = rawValue;
    refreshProviderNameLabels(rawValue);
    clearConfigTestResultByKey(testResultKey);
    clearConfigModelFetchError();
    markConfigDirty();
    clearConfigModalError();
  };
  const revertProviderNameInput = () => {
    const original = originalProviderName();
    syncProviderNameDraft(original);
    if (inputValueDiffers(nameInput, original)) nameInput.value = original;
  };
  const commitProviderName = () => {
    const trimmed = configTrim(nameInput.value);
    const original = originalProviderName();
    const duplicate = Boolean(trimmed && trimmed !== original && asArray(draft.providers).some((other) => other !== p && configTrim(other.name) === trimmed));
    if (!trimmed || duplicate) {
      syncProviderNameDraft(original);
      if (inputValueDiffers(nameInput, original)) nameInput.value = original;
      showConfigInlineIssue(duplicate ? `供应商名称重复：${trimmed}，已恢复为「${original || '未命名供应商'}」。` : '供应商名称不能为空，已恢复原名。', nameId);
      return;
    }
    if (original && trimmed !== original) {
      for (const model of asArray(draft.models)) {
        if (configTrim(model.provider) === original) model.provider = trimmed;
      }
    }
    p.committedName = trimmed;
    syncProviderNameDraft(trimmed);
    if (inputValueDiffers(nameInput, trimmed)) nameInput.value = trimmed;
  };

  const nameInput = cfgInput({ id: nameId, value: p.name, placeholder: '供应商名称（ID）', maxlength: 80, focusKey: nameId });
  nameInput.addEventListener('input', () => syncProviderNameDraft(nameInput.value));
  nameInput.addEventListener('change', commitProviderName);
  nameInput.addEventListener('keydown', (event) => {
    if (event.key !== 'Escape') return;
    if (nameInput.value === originalProviderName()) return;
    event.preventDefault();
    event.stopPropagation();
    revertProviderNameInput();
  });

  const baseInput = cfgInput({
    id: baseId,
    value: p.base_url,
    placeholder: 'https://api.example.com/v1',
    maxlength: 512,
    inputmode: 'url',
    focusKey: baseId,
  });
  bindConfigInput(baseInput, (value) => {
    p.base_url = value;
    clearConfigModelFetchError();
    updateConfigPanelText('data-provider-base-mirror', index, configTrim(value) || '未填写 Base URL');
  }, { clearTestKey: testResultKey });

  const envInput = cfgInput({
    id: envId,
    value: p.api_key_env,
    placeholder: '如 DEEPSEEK_API_KEY（可选）',
    maxlength: 128,
    focusKey: envId,
  });
  bindConfigInput(envInput, (value) => { p.api_key_env = value; clearConfigModelFetchError(); }, { clearTestKey: testResultKey });

  const timeoutInput = cfgInput({
    id: timeoutId,
    type: 'number',
    min: 1,
    step: 1,
    value: p.timeout_secs,
    placeholder: '60',
    inputmode: 'numeric',
    focusKey: timeoutId,
  });
  bindConfigInput(timeoutInput, (value) => { p.timeout_secs = value; clearConfigModelFetchError(); }, { clearTestKey: testResultKey });

  const keyField = buildConfigSecretField({
    id: `cfg-provider-${index}-api-key`,
    label: 'API Key',
    ariaLabel: `供应商 ${configTrim(p.name) || index + 1} 的 API Key`,
    configured: p.api_key_configured,
    value: p.api_key_input,
    clear: p.clear_api_key,
    onInput: (value) => { p.api_key_input = value; clearConfigModelFetchError(); },
    onClear: (checked) => { p.clear_api_key = checked; clearConfigModelFetchError(); },
    clearTestKey: testResultKey,
    span: 'span-2',
  });

  const testBtn = buildConfigTestButton({
    target: 'provider',
    getName: () => p.name,
    resultKey: testResultKey,
    labelName: p.name,
    focusKey: `cfg-provider-${index}-test`,
    id: `cfg-provider-${index}-test`,
    ariaLabel: `测试供应商 ${p.name || index + 1}`,
    missingMessage: '请先填写供应商名称再测试。',
  });

  const deleteBtn = buildConfigDeleteButton({
    id: `cfg-provider-${index}-delete`,
    focusKey: `cfg-provider-${index}-delete`,
    ariaLabel: `删除供应商 ${p.name || index + 1}`,
    title: '删除供应商',
    onClick: () => requestRemoveConfigProvider(index),
  });

  const entries = configProviderModels(p);
  if (!entries.some((entry) => entry.index === cfg.selectedModelIndex)) {
    cfg.selectedModelIndex = entries.length ? entries[0].index : -1;
  }

  const mf = cfg.modelFetch || {};
  const modelFetchLoading = Boolean(mf.loading && mf.providerIndex === index);
  const fetchError = !mf.loading && mf.providerIndex === index && mf.error ? mf.error : '';
  const fetchErrorTone = mf.errorTone === 'amber' ? 'amber' : 'red';

  const modelFetchBtn = h('button', {
    type: 'button',
    id: 'cfg-model-fetch-btn',
    class: `btn btn-ghost btn-sm cfg-fetch-btn${modelFetchLoading ? ' is-busy' : ''}`,
    disabled: modelFetchLoading,
    dataset: { focusKey: 'cfg-model-fetch-btn' },
    attrs: {
      title: '从上游 OpenAI 兼容接口获取可用模型列表并选择添加',
      'aria-label': `获取供应商 ${p.name || index + 1} 的模型列表`,
      'aria-busy': modelFetchLoading ? 'true' : 'false',
    },
    on: { click: () => { void handleFetchProviderModels(); } },
  },
    modelFetchLoading ? h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }) : svgIcon('refresh'),
    h('span', { text: modelFetchLoading ? '获取中…' : '获取模型列表' }),
  );

  const modelAddBtn = buttonNode({
    label: '手动添加',
    icon: 'plus',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'cfg-model-add-btn',
    ariaLabel: `为供应商 ${p.name || index + 1} 添加模型`,
    title: '手动添加模型（默认归属当前供应商）',
    onClick: addConfigModel,
  });
  modelAddBtn.id = 'cfg-model-add-btn';

  const modelRows = entries.map(({ model, index: modelIndex }) => {
    const alias = configTrim(model.name) || '未命名模型';
    const upstream = configTrim(model.model) || '未填写上游模型 ID';
    const selected = modelIndex === cfg.selectedModelIndex;
    return h('button', {
      type: 'button',
      class: `cfg-model-row${selected ? ' is-selected' : ''}`,
      dataset: { configModelIndex: String(modelIndex), focusKey: `cfg-model-row-${modelIndex}` },
      attrs: { 'aria-pressed': selected ? 'true' : 'false' },
      on: {
        click: () => {
          cfg.selectedModelIndex = modelIndex;
          clearConfigModalError();
          renderConfigPanel({ focusKey: `cfg-model-${modelIndex}-name` });
        },
      },
    },
      h('span', { class: 'cfg-model-row-main' },
        h('span', { class: 'cfg-model-alias mono', dataset: { modelLabel: String(modelIndex) }, text: alias }),
        h('span', { class: 'cfg-model-upstream', text: '→ ' }),
        h('span', { class: 'cfg-model-upstream mono', dataset: { modelUpstreamLabel: String(modelIndex) }, text: upstream }),
      ),
      h('span', { class: 'cfg-model-row-meta' },
        selected ? badgeNode('编辑中', 'teal', { dot: true }) : h('span', { class: 'cfg-row-hint', text: '点击编辑' }),
      ),
      h('span', {
        class: 'cfg-model-row-params',
        dataset: { modelParams: String(modelIndex) },
        attrs: { title: configModelParamsSummary(model, { includeTemperature: true }) },
        text: configModelParamsSummary(model, { compact: true }),
      }),
    );
  });

  const selectedEntry = entries.find((entry) => entry.index === cfg.selectedModelIndex) || null;
  const modelEditor = selectedEntry ? buildConfigModelEditor(selectedEntry.model, selectedEntry.index, index, p) : null;

  return h('div', { class: 'cfg-detail', dataset: { scrollKey: 'providers-detail' } },
    h('div', { class: 'cfg-detail-head' },
      h('div', { class: 'cfg-detail-title-wrap' },
        h('h3', { class: 'cfg-detail-title' },
          h('span', { class: 'mono', dataset: { providerNameMirror: String(index) }, text: configTrim(p.name) || '未命名供应商' }),
        ),
        h('p', { class: 'cfg-detail-sub' },
          h('span', { text: `供应商 · ${entries.length} 个模型 · ` }),
          h('span', { dataset: { providerBaseMirror: String(index) }, text: configTrim(p.base_url) || '未填写 Base URL' }),
        ),
      ),
      h('div', { class: 'cfg-detail-actions' }, testBtn, deleteBtn),
    ),
    h('div', { class: 'cfg-card' },
      h('div', { class: 'cfg-card-head' },
        h('div', { class: 'cfg-card-title' }, svgIcon('cpu'), h('span', { text: '连接设置' })),
        h('div', { class: 'cfg-card-badges' },
          p.api_key_configured ? badgeNode('Key 已配置', 'green', { dot: true }) : badgeNode('Key 未配置', 'amber', { dot: true }),
          badgeNode('openai_compatible', 'gray'),
        ),
      ),
      h('div', { class: 'cfg-form-grid' },
        cfgField({ label: '名称（ID）', hint: '唯一标识，会被模型引用；改名会同步更新其下模型的供应商引用。' }, nameInput),
        cfgField({ label: '接口类型 kind', hint: '当前仅支持 OpenAI 兼容接口。' }, h('div', { class: 'cfg-static-value mono', text: 'openai_compatible' })),
        cfgField({ label: 'Base URL', span: 'span-2', hint: 'OpenAI 兼容接口根地址，通常以 /v1 结尾。' }, baseInput),
        keyField,
        cfgField({ label: 'API Key 环境变量', optional: '可选', hint: '与直接填写的 Key 二选一；环境变量可避免密钥落盘。' }, envInput),
        cfgField({ label: '超时（秒）', hint: '单次上游请求超时，默认 60 秒。' }, timeoutInput),
      ),
    ),
    configTestResultBlock(testResultKey),
    h('div', { class: 'cfg-subhead' },
      h('div', { class: 'cfg-subhead-main' },
        h('h4', { class: 'cfg-subhead-title' }, h('span', { text: '该供应商的模型' }), h('span', { class: 'count-pill', text: String(entries.length) })),
        h('p', { class: 'cfg-subhead-hint', text: '显示模型别名与上游模型 ID；选中后可直接在下方编辑全部参数。' }),
      ),
      h('div', { class: 'cfg-subhead-actions' }, modelFetchBtn, modelAddBtn),
    ),
    fetchError
      ? h('div', { class: `cfg-alert tone-${fetchErrorTone}`, id: 'cfg-model-fetch-error', attrs: { role: 'alert' } },
          svgIcon('alert-triangle'),
          h('span', { text: fetchError }),
        )
      : null,
    h('div', { class: 'cfg-model-list', id: 'config-models' },
      modelRows.length
        ? modelRows
        : h('div', { class: 'cfg-empty-sm' },
            svgIcon('cpu'),
            h('div', null,
              h('strong', { text: '该供应商还没有模型' }),
              h('p', { text: '点击「手动添加」创建一个，或点击「获取模型列表」从上游选择。' }),
            ),
          ),
    ),
    modelEditor,
  );
}

function buildConfigModelEditor(model, index, providerIndex, provider) {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  const m = model;
  const testResultKey = configModelTestKey(index);
  const nameId = `cfg-model-${index}-name`;
  const modelId = `cfg-model-${index}-model`;
  const temperatureId = `cfg-model-${index}-temperature`;
  const contextLengthId = `cfg-model-${index}-context-length`;
  const maxTokensId = `cfg-model-${index}-max-tokens`;
  const reasoningEffortId = `cfg-model-${index}-reasoning-effort`;
  const timeoutId = `cfg-model-${index}-timeout`;
  const inputCostId = `cfg-model-${index}-input-cost`;
  const outputCostId = `cfg-model-${index}-output-cost`;

  const refreshRowSummary = () => {
    updateConfigPanelText('data-model-params', index, configModelParamsSummary(m, { compact: true }));
    const root = byId('config-panel-host');
    if (!root) return;
    const title = configModelParamsSummary(m, { includeTemperature: true });
    for (const el of root.querySelectorAll(`[data-model-params="${String(index)}"]`)) {
      el.setAttribute('title', title);
    }
  };

  const initialModelName = configTrim(m.committedName) || configTrim(m.name);
  const originalModelName = () => configTrim(m.committedName) || initialModelName;
  const refreshModelNameLabels = (rawValue) => {
    updateConfigPanelText('data-model-label', index, rawValue || '未命名模型');
    updateConfigPanelText('data-model-title-label', index, rawValue || `model-${index}`);
  };
  const syncModelNameDraft = (rawValue) => {
    m.name = rawValue;
    refreshModelNameLabels(configTrim(rawValue));
    clearConfigTestResultByKey(testResultKey);
    markConfigDirty();
    clearConfigModalError();
  };
  const revertModelNameInput = () => {
    const original = originalModelName();
    syncModelNameDraft(original);
    if (inputValueDiffers(nameInput, original)) nameInput.value = original;
  };
  const commitModelName = () => {
    const trimmed = configTrim(nameInput.value);
    const original = originalModelName();
    const duplicate = Boolean(trimmed && trimmed !== original && asArray(draft.models).some((other) => other !== m && configTrim(other.name) === trimmed));
    if (!trimmed || duplicate) {
      syncModelNameDraft(original);
      if (inputValueDiffers(nameInput, original)) nameInput.value = original;
      showConfigInlineIssue(duplicate ? `模型名称重复：${trimmed}，已恢复为「${original || '未命名模型'}」。` : '模型本地别名不能为空，已恢复原名。', nameId);
      return;
    }
    if (original && trimmed !== original) {
      for (const pool of asArray(draft.pools)) {
        pool.members = asArray(pool.members).map((member) => (configTrim(member) === original ? trimmed : member));
      }
      if (draft.roles && typeof draft.roles === 'object') {
        for (const def of CONFIG_ROLE_DEFS) {
          if (configTrim(draft.roles[def.key]) === original) draft.roles[def.key] = trimmed;
        }
      }
    }
    m.committedName = trimmed;
    syncModelNameDraft(trimmed);
    if (inputValueDiffers(nameInput, trimmed)) nameInput.value = trimmed;
  };

  const nameInput = cfgInput({ id: nameId, value: m.name, placeholder: '本地别名，如 deepseek-flash', maxlength: 80, focusKey: nameId });
  nameInput.addEventListener('input', () => syncModelNameDraft(nameInput.value));
  nameInput.addEventListener('change', commitModelName);
  nameInput.addEventListener('keydown', (event) => {
    if (event.key !== 'Escape') return;
    if (nameInput.value === originalModelName()) return;
    event.preventDefault();
    event.stopPropagation();
    revertModelNameInput();
  });

  const modelInput = cfgInput({ id: modelId, value: m.model, placeholder: '上游模型 ID，如 deepseek-v4.1-flash', maxlength: 160, focusKey: modelId });
  bindConfigInput(modelInput, (value) => {
    m.model = value;
    updateConfigPanelText('data-model-upstream-label', index, configTrim(value) || '未填写上游模型 ID');
  }, { clearTestKey: testResultKey });

  const temperatureInput = cfgInput({
    id: temperatureId,
    type: 'number',
    min: 0,
    step: 0.01,
    value: m.temperature,
    placeholder: '0.1',
    inputmode: 'decimal',
    focusKey: temperatureId,
  });
  bindConfigInput(temperatureInput, (value) => { m.temperature = value; }, { clearTestKey: testResultKey });

  const contextLengthInput = cfgInput({
    id: contextLengthId,
    type: 'number',
    min: 1,
    max: 10000000,
    step: 1,
    value: m.context_length,
    placeholder: '如 32768 / 128000；留空使用上游默认',
    inputmode: 'numeric',
    focusKey: contextLengthId,
    ariaLabel: '上下文长度 context_length',
  });
  bindConfigInput(contextLengthInput, (value) => { m.context_length = value; refreshRowSummary(); }, { clearTestKey: testResultKey });

  const maxTokensInput = cfgInput({
    id: maxTokensId,
    type: 'number',
    min: 1,
    max: 1000000,
    step: 1,
    value: m.max_tokens,
    placeholder: '留空使用上游默认，例如 4096',
    inputmode: 'numeric',
    focusKey: maxTokensId,
    ariaLabel: '输出 token 上限 max_tokens',
  });
  bindConfigInput(maxTokensInput, (value) => { m.max_tokens = value; refreshRowSummary(); }, { clearTestKey: testResultKey });

  const reasoningEffortSelect = cfgSelect({
    id: reasoningEffortId,
    value: configTrim(m.reasoning_effort).toLowerCase(),
    focusKey: reasoningEffortId,
    ariaLabel: '思考强度 reasoning_effort',
    options: CONFIG_REASONING_EFFORT_OPTIONS.map((item) => ({ value: item.value, label: item.label })),
  });
  bindConfigSelect(reasoningEffortSelect, (value) => { m.reasoning_effort = value; refreshRowSummary(); }, { clearTestKey: testResultKey });

  const timeoutInput = cfgInput({
    id: timeoutId,
    type: 'number',
    min: 1,
    step: 1,
    value: m.timeout_secs,
    placeholder: '60',
    inputmode: 'numeric',
    focusKey: timeoutId,
  });
  bindConfigInput(timeoutInput, (value) => { m.timeout_secs = value; }, { clearTestKey: testResultKey });

  const inputCostInput = cfgInput({
    id: inputCostId,
    type: 'number',
    min: 0,
    step: 0.0001,
    value: m.input_cost_per_1k,
    placeholder: '0',
    inputmode: 'decimal',
    focusKey: inputCostId,
  });
  bindConfigInput(inputCostInput, (value) => { m.input_cost_per_1k = value; }, { clearTestKey: testResultKey });

  const outputCostInput = cfgInput({
    id: outputCostId,
    type: 'number',
    min: 0,
    step: 0.0001,
    value: m.output_cost_per_1k,
    placeholder: '0',
    inputmode: 'decimal',
    focusKey: outputCostId,
  });
  bindConfigInput(outputCostInput, (value) => { m.output_cost_per_1k = value; }, { clearTestKey: testResultKey });

  const testBtn = buildConfigTestButton({
    target: 'model',
    getName: () => m.name,
    resultKey: testResultKey,
    labelName: m.name,
    focusKey: `cfg-model-${index}-test`,
    id: `cfg-model-${index}-test`,
    ariaLabel: `测试模型 ${m.name || index + 1}`,
    missingMessage: '请先填写模型本地别名再测试。',
  });

  const deleteBtn = buildConfigDeleteButton({
    id: `cfg-model-${index}-delete`,
    focusKey: `cfg-model-${index}-delete`,
    ariaLabel: `删除模型 ${m.name || index + 1}`,
    title: '删除模型',
    onClick: () => requestRemoveConfigModel(index),
  });

  const hasCost = Number(configTrim(m.input_cost_per_1k)) > 0 || Number(configTrim(m.output_cost_per_1k)) > 0;

  const makePresetRow = (inputEl, focusBase, label, presets, apply) => {
    const buttons = [];
    const sync = () => {
      const current = configTrim(inputEl.value);
      for (const btn of buttons) {
        const active = (btn.dataset.presetValue || '') === current;
        btn.classList.toggle('is-active', active);
        btn.setAttribute('aria-pressed', active ? 'true' : 'false');
      }
    };
    for (const preset of presets) {
      const value = preset.value === '' ? '' : String(preset.value);
      const btn = h('button', {
        type: 'button',
        class: 'cfg-param-preset',
        dataset: {
          focusKey: `${focusBase}-preset-${value === '' ? 'default' : value}`,
          presetValue: value,
        },
        attrs: {
          'aria-label': value === '' ? `${label}：使用上游默认（清空）` : `${label}：${preset.label}（${value}）`,
          'aria-pressed': 'false',
        },
        on: {
          click: () => {
            inputEl.value = value;
            apply(value);
            clearConfigTestResultByKey(testResultKey);
            markConfigDirty();
            clearConfigModalError();
            sync();
          },
        },
      }, preset.label);
      buttons.push(btn);
    }
    inputEl.addEventListener('input', sync);
    sync();
    return h('div', {
      class: 'cfg-param-presets',
      dataset: { presetGroup: focusBase },
      attrs: { role: 'group', 'aria-label': `${label}快捷预设` },
    }, buttons);
  };

  const contextField = cfgField({
    label: '上下文长度 context_length',
    optional: '可留空',
    hint: 'Baton 会按此预算裁剪发往模型的上下文/历史，防止 prompt 过长导致慢响应或超限；不会发送给上游。',
    forId: contextLengthId,
  }, h('div', { class: 'cfg-input-stack' },
    contextLengthInput,
    makePresetRow(contextLengthInput, contextLengthId, '上下文长度', CONFIG_CONTEXT_LENGTH_PRESETS, (value) => { m.context_length = value; refreshRowSummary(); }),
  ));

  const maxTokensField = cfgField({
    label: '输出 token 上限 max_tokens',
    optional: '可留空',
    hint: '最大输出 token 数（含思考 token）；留空表示由上游决定。推理模型输出上限过低可能导致最终 content 为空。',
    forId: maxTokensId,
  }, h('div', { class: 'cfg-input-stack' },
    maxTokensInput,
    makePresetRow(maxTokensInput, maxTokensId, '输出 token 上限', CONFIG_MAX_TOKENS_PRESETS, (value) => { m.max_tokens = value; refreshRowSummary(); }),
  ));

  const reasoningField = cfgField({
    label: '思考强度 reasoning_effort',
    optional: '可选',
    hint: '通过 OpenAI 兼容顶层字段 reasoning_effort 发送；上游不支持该参数时请保持默认；推理模型强度越高通常越慢、思考 token 越多。',
  }, reasoningEffortSelect);

  return h('section', { class: 'cfg-card cfg-model-editor', dataset: { configModelEditor: String(index) } },
    h('div', { class: 'cfg-card-head' },
      h('div', { class: 'cfg-card-title' },
        svgIcon('edit'),
        h('span', { text: '模型设置' }),
        h('code', { class: 'cfg-tool-name mono', dataset: { modelTitleLabel: String(index) }, text: configTrim(m.name) || `model-${index}` }),
      ),
      h('div', { class: 'cfg-detail-actions' }, testBtn, deleteBtn),
    ),
    h('div', { class: 'cfg-form-grid' },
      cfgField({ label: '本地别名', hint: '唯一名称，可被模型池与默认模型引用；改名会同步更新引用。' }, nameInput),
      cfgField({ label: '上游模型 ID', hint: '发送给上游供应商的真实模型 ID。' }, modelInput),
    ),
    h('div', { class: 'cfg-gen-block' },
      h('div', { class: 'cfg-gen-block-head' },
        h('div', { class: 'cfg-gen-block-title' }, svgIcon('sparkle'), h('span', { text: '生成参数' })),
        h('span', { class: 'cfg-gen-block-hint', text: '控制上下文预算、输出上限与思考强度；直接影响响应速度、成本与成功率。' }),
      ),
      h('div', { class: 'cfg-form-grid' },
        contextField,
        maxTokensField,
        reasoningField,
        cfgField({ label: '温度 temperature', hint: '≥ 0，例如 0.1；越低越稳定。' }, temperatureInput),
      ),
    ),
    h('div', { class: 'cfg-form-grid' },
      cfgField({ label: '超时（秒）', hint: '单次模型调用超时。' }, timeoutInput),
      cfgField({ label: '所属供应商' }, h('div', { class: 'cfg-static-value' },
        h('span', { class: 'mono', dataset: { providerNameMirror: String(providerIndex) }, text: configTrim(provider.name) || '未命名供应商' }),
        h('span', { class: 'cfg-static-hint', text: '模型归属当前供应商' }),
      )),
    ),
    h('details', { class: 'cfg-advanced', open: hasCost },
      h('summary', null, svgIcon('chevron-right', 'icon chev'), h('span', { text: '费用估算（USD / 1K tokens，可折叠高级项）' })),
      h('div', { class: 'cfg-form-grid cfg-advanced-body' },
        cfgField({ label: '输入费用（USD / 1K）', hint: '用于预算估算；未知可填 0。' }, inputCostInput),
        cfgField({ label: '输出费用（USD / 1K）', hint: '用于预算估算；未知可填 0。' }, outputCostInput),
      ),
    ),
    configTestResultBlock(testResultKey),
  );
}

function inputValueDiffers(input, value) {
  return Boolean(input) && input.value !== value;
}

function addConfigModel() {
  if (!guardConfigIdle()) return;
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return;
  const provider = configCurrentProvider();
  if (!provider) {
    showConfigInlineIssue('请先添加并选择一个供应商，再添加模型。', 'cfg-provider-new-btn');
    return;
  }
  const existingNames = new Set(asArray(draft.models).map((m) => configTrim(m.name)).filter(Boolean));
  let candidate = `model-${asArray(draft.models).length + 1}`;
  let n = asArray(draft.models).length + 1;
  while (existingNames.has(candidate)) {
    n += 1;
    candidate = `model-${n}`;
  }
  const index = asArray(draft.models).length;
  draft.models.push({
    name: candidate,
    committedName: candidate,
    provider: configTrim(provider.name),
    model: '',
    temperature: '0.1',
    context_length: '',
    max_tokens: '',
    reasoning_effort: '',
    input_cost_per_1k: '0',
    output_cost_per_1k: '0',
    timeout_secs: '60',
  });
  cfg.selectedModelIndex = index;
  clearConfigModalError();
  clearConfigModelFetchError();
  markConfigDirty();
  renderConfigPanel({ focusKey: `cfg-model-${index}-name` });
}

function requestRemoveConfigProvider(index) {
  if (!guardConfigIdle()) return;
  const draft = app.ui.config.draft;
  if (!draft) return;
  const provider = asArray(draft.providers)[index];
  if (!provider) return;
  const name = configTrim(provider.name) || configTrim(provider.committedName);
  const usedByModels = asArray(draft.models).filter((m) => configTrim(m.provider) === name);
  if (usedByModels.length) {
    const names = usedByModels.map((m) => configTrim(m.name) || '未命名模型');
    showConfigInlineIssue(
      `无法删除供应商「${name || '未命名'}」：仍被模型 ${names.join('、')} 使用。请先删除或迁移这些模型（模型池会间接引用它们）。`,
      `cfg-provider-${index}-delete`,
    );
    return;
  }
  openConfigConfirm({
    title: '删除供应商',
    message: `确定删除供应商「${name || '未命名'}」吗？`,
    detail: '此修改暂存在当前草稿中，点击「保存配置」后写入 TOML 文件。',
    confirmLabel: '删除供应商',
    tone: 'danger',
    errorTitle: '删除供应商失败',
    onConfirm: () => {
      const current = app.ui.config;
      const currentDraft = current.draft;
      if (!currentDraft) return;
      const list = asArray(currentDraft.providers);
      const idx = list.indexOf(provider);
      if (idx < 0) return;
      list.splice(idx, 1);
      if (list.length) {
        current.selectedProviderIndex = Math.max(0, Math.min(idx, list.length - 1));
        configSelectFirstModelForProvider();
      } else {
        current.selectedProviderIndex = -1;
        current.selectedModelIndex = -1;
      }
      resetConfigModelFetch(current.selectedProviderIndex);
      clearAllConfigTestResults();
      clearConfigModalError();
      markConfigDirty();
      renderConfigPanel({ focusKey: list.length ? `cfg-provider-${current.selectedProviderIndex}-name` : 'cfg-provider-new-btn' });
    },
  });
}

function requestRemoveConfigModel(index) {
  if (!guardConfigIdle()) return;
  const draft = app.ui.config.draft;
  if (!draft) return;
  const model = asArray(draft.models)[index];
  if (!model) return;
  const name = configTrim(model.name) || configTrim(model.committedName);
  const usedByPools = asArray(draft.pools)
    .filter((pool) => asArray(pool.members).some((member) => configTrim(member) === name))
    .map((pool) => configTrim(pool.name) || '未命名池');
  if (usedByPools.length) {
    showConfigInlineIssue(
      `无法删除模型「${name || '未命名'}」：仍被模型池 ${usedByPools.join('、')} 引用。请先从这些池移除该模型。`,
      `cfg-model-${index}-delete`,
    );
    return;
  }
  const usedByRoles = CONFIG_ROLE_DEFS
    .filter((def) => draft.roles && configTrim(draft.roles[def.key]) === name)
    .map((def) => def.label);
  if (usedByRoles.length) {
    showConfigInlineIssue(
      `无法删除模型「${name || '未命名'}」：仍被默认模型 ${usedByRoles.join('、')} 直接引用。请先调整默认模型映射。`,
      `cfg-model-${index}-delete`,
    );
    return;
  }
  openConfigConfirm({
    title: '删除模型',
    message: `确定删除模型「${name || '未命名'}」吗？`,
    detail: '此修改暂存在当前草稿中，点击「保存配置」后写入 TOML 文件。',
    confirmLabel: '删除模型',
    tone: 'danger',
    errorTitle: '删除模型失败',
    onConfirm: () => {
      const current = app.ui.config;
      const currentDraft = current.draft;
      if (!currentDraft) return;
      const removeIdx = asArray(currentDraft.models).indexOf(model);
      if (removeIdx < 0) return;
      currentDraft.models.splice(removeIdx, 1);
      if (current.selectedModelIndex === removeIdx) {
        current.selectedModelIndex = -1;
        configSelectFirstModelForProvider();
      } else if (current.selectedModelIndex > removeIdx) {
        current.selectedModelIndex -= 1;
      }
      clearAllConfigTestResults();
      clearConfigModalError();
      markConfigDirty();
      if (current.selectedModelIndex < 0) configSelectFirstModelForProvider();
      renderConfigPanel({
        focusKey: current.selectedModelIndex >= 0 ? `cfg-model-${current.selectedModelIndex}-name` : 'cfg-model-add-btn',
      });
    },
  });
}

function buildConfigProvidersPanel() {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  const side = buildConfigProvidersSide();
  let detail = null;
  if (cfg.newProvider) {
    detail = buildNewConfigProviderEditor();
  } else {
    const provider = configCurrentProvider();
    if (!provider) {
      const addBtn = buttonNode({
        label: '添加第一个供应商',
        icon: 'plus',
        cls: 'btn btn-primary',
        focusKey: 'cfg-provider-empty-add',
        onClick: () => startNewConfigProvider(),
      });
      addBtn.id = 'cfg-provider-empty-add';
      detail = h('div', { class: 'cfg-detail cfg-detail-empty' },
        h('div', { class: 'cfg-empty' },
          h('span', { class: 'cfg-empty-icon' }, svgIcon('cpu')),
          h('h4', { text: '还没有供应商' }),
          h('p', { text: '添加上游 API 供应商（如 DeepSeek、OpenAI、本地 Qwen），再为它添加模型。' }),
          addBtn,
        ),
      );
    } else {
      detail = buildConfigProviderDetail(cfg.selectedProviderIndex, provider);
    }
  }
  return h('div', { class: 'cfg-split cfg-providers-split' }, side, detail);
}

/* ------------------------------ 默认模型（角色） ------------------------------ */

function configRoleTargetInfo(value) {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  const name = configTrim(value);
  if (!name || !draft) return { kind: 'empty', name: '', label: '未设置', tone: 'gray' };
  const pool = asArray(draft.pools).find((p) => configTrim(p.name) === name);
  if (pool) return { kind: 'pool', name, label: name, tone: 'teal', pool };
  const model = asArray(draft.models).find((m) => configTrim(m.name) === name);
  if (model) return { kind: 'model', name, label: name, tone: 'cyan', model };
  return { kind: 'invalid', name, label: name, tone: 'red' };
}

function configJumpToModelEditor(modelIndex) {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return;
  const models = asArray(draft.models);
  const index = Number.isInteger(modelIndex) ? modelIndex : -1;
  if (index < 0 || index >= models.length) return;
  if (cfg.confirm && cfg.confirm.busy) return;
  const model = models[index];
  const providers = asArray(draft.providers);
  let providerIndex = providers.findIndex((p) => configTrim(p.name) === configTrim(model.provider));
  if (providerIndex < 0) providerIndex = providers.length ? 0 : -1;
  if (cfg.confirm) closeConfigConfirm({ silent: true });
  cfg.newProvider = null;
  cfg.selectedProviderIndex = providerIndex;
  cfg.selectedModelIndex = index;
  clearConfigModalError();
  const focusKey = `cfg-model-${index}-name`;
  if (cfg.activeTab === 'providers' && byId('config-panel-providers')) {
    resetConfigModelFetch(providerIndex);
    renderConfigPanel({ reset: true, focusKey });
    return;
  }
  selectConfigTab('providers');
  const host = byId('config-panel-host');
  const target = host ? findByFocusKey(host, focusKey) : null;
  if (target && !target.disabled) {
    try {
      target.focus({ preventScroll: true });
      if (typeof target.scrollIntoView === 'function') target.scrollIntoView({ block: 'nearest' });
    } catch { /* ignore */ }
  }
}

function buildConfigRolesPanel() {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  const roleValues = draft.roles && typeof draft.roles === 'object' ? draft.roles : {};
  const selectedKey = CONFIG_ROLE_DEFS.some((def) => def.key === cfg.selectedRoleKey) ? cfg.selectedRoleKey : CONFIG_ROLE_DEFS[0].key;
  cfg.selectedRoleKey = selectedKey;

  const rows = CONFIG_ROLE_DEFS.map((def) => {
    const current = configTrim(roleValues[def.key]);
    const info = configRoleTargetInfo(current);
    const params = configRoleParamsInfo(info);
    const selected = def.key === selectedKey;
    return h('button', {
      type: 'button',
      class: `cfg-list-item cfg-role-item${selected ? ' is-selected' : ''}`,
      dataset: { roleKey: def.key, focusKey: `cfg-role-item-${def.key}` },
      attrs: { 'aria-pressed': selected ? 'true' : 'false' },
      on: {
        click: () => {
          cfg.selectedRoleKey = def.key;
          clearConfigModalError();
          renderConfigPanel({ focusKey: `cfg-role-${def.key}` });
        },
      },
    },
      h('span', { class: 'cfg-list-main' },
        h('span', { class: 'cfg-list-title', text: def.label }),
        h('code', { class: 'cfg-role-key mono', text: def.key }),
        h('span', { class: 'cfg-list-sub' }, h('span', { text: '当前：' }), h('span', { class: `mono cfg-role-current tone-${info.tone}`, dataset: { roleCurrent: def.key }, text: info.kind === 'empty' ? '未设置' : info.name })),
        params ? h('span', { class: 'cfg-role-params', dataset: { roleParams: def.key }, attrs: { title: params.detail }, text: params.compact }) : null,
      ),
      badgeNode(info.kind === 'pool' ? '池' : info.kind === 'model' ? '模型' : info.kind === 'invalid' ? '无效' : '未设', info.tone, { dot: true }),
    );
  });

  const side = h('aside', { class: 'cfg-side', id: 'config-roles' },
    h('div', { class: 'cfg-side-head' },
      h('div', { class: 'cfg-side-heading' },
        h('span', { class: 'cfg-side-title', text: '用途' }),
        h('span', { class: 'count-pill', text: String(CONFIG_ROLE_DEFS.length), attrs: { 'aria-label': '角色数量' } }),
      ),
    ),
    h('div', { class: 'cfg-side-scroll', dataset: { scrollKey: 'roles-side' } },
      rows,
      h('p', { class: 'cfg-side-hint', text: '每个用途可以指向一个模型池（按顺序故障切换）或单个模型。' }),
    ),
  );

  const def = CONFIG_ROLE_DEFS.find((item) => item.key === selectedKey) || CONFIG_ROLE_DEFS[0];
  const current = configTrim(roleValues[def.key]);
  const info = configRoleTargetInfo(current);
  const poolOptions = asArray(draft.pools)
    .map((p) => configTrim(p.name))
    .filter(Boolean)
    .map((name) => {
      const pool = asArray(draft.pools).find((p) => configTrim(p.name) === name);
      const memberCount = pool ? asArray(pool.members).length : 0;
      return { value: name, label: `${name} · ${memberCount} 个成员` };
    });
  const modelOptions = asArray(draft.models)
    .map((m) => configTrim(m.name))
    .filter(Boolean)
    .map((name) => {
      const model = asArray(draft.models).find((m) => configTrim(m.name) === name);
      return { value: name, label: `${name} · ${model ? (configTrim(model.model) || '未填上游 ID') : ''}` };
    });

  const selectId = `cfg-role-${def.key}`;
  const select = cfgSelect({
    id: selectId,
    value: current,
    focusKey: selectId,
    ariaLabel: `用途 ${def.label} 使用的模型池或模型`,
    groups: [
      { options: [{ value: '', label: '未设置（清除映射）' }] },
      { label: '模型池（按顺序故障切换）', options: poolOptions.length ? poolOptions : [{ value: '', label: '（尚无模型池）' }] },
      { label: '单个模型', options: modelOptions.length ? modelOptions : [{ value: '', label: '（尚无模型）' }] },
    ],
  });
  const testResultKey = `role:${def.key}`;
  select.addEventListener('change', () => {
    if (!draft.roles || typeof draft.roles !== 'object') draft.roles = {};
    draft.roles[def.key] = select.value;
    clearConfigTestResultByKey(testResultKey);
    markConfigDirty();
    clearConfigModalError();
    renderConfigPanel({ focusKey: selectId });
  });

  const testBtn = buildConfigTestButton({
    target: 'role',
    name: def.key,
    resultKey: testResultKey,
    label: '测试此用途',
    labelName: def.label,
    focusKey: `cfg-role-${def.key}-test`,
    id: `cfg-role-${def.key}-test`,
    ariaLabel: `测试用途 ${def.label}`,
  });

  let mappingMeta = null;
  if (info.kind === 'pool') {
    const members = asArray(info.pool.members);
    mappingMeta = h('div', { class: 'cfg-mapping-meta' },
      h('span', { class: 'cfg-mapping-label', text: '成员顺序：' }),
      members.length
        ? members.map((member) => h('code', { class: 'cfg-chip', text: member }))
        : h('span', { class: 'cfg-muted', text: '该模型池暂无成员（保存前请先添加）' }),
    );
  } else if (info.kind === 'model') {
    mappingMeta = h('div', { class: 'cfg-mapping-meta' },
      h('span', { class: 'cfg-mapping-label', text: '供应商 / 上游：' }),
      h('code', { class: 'cfg-chip', text: configTrim(info.model.provider) || '未指定供应商' }),
      h('code', { class: 'cfg-chip', text: configTrim(info.model.model) || '未填写上游 ID' }),
    );
  } else if (info.kind === 'invalid') {
    mappingMeta = h('div', { class: 'cfg-alert tone-red', attrs: { role: 'alert' } },
      svgIcon('alert-triangle'),
      h('span', { text: `当前值「${info.name}」未在模型池或单个模型中定义，请重新选择，否则无法保存。` }),
    );
  }

  const roleParams = configRoleParamsInfo(info);
  let roleParamsBlock = null;
  if (roleParams) {
    const editTarget = configRoleEditTarget(info);
    const editBtn = editTarget
      ? h('button', {
          type: 'button',
          class: 'btn btn-ghost btn-sm cfg-role-edit-btn',
          id: `cfg-role-${def.key}-edit-model`,
          dataset: { focusKey: `cfg-role-${def.key}-edit-model`, editModelIndex: String(editTarget.index) },
          attrs: {
            'aria-label': `去编辑模型 ${editTarget.name || ''}`.trim(),
            title: `切换到「供应商和模型」并选中模型「${editTarget.name || ''}」`,
          },
          on: { click: () => configJumpToModelEditor(editTarget.index) },
        }, h('span', { text: '去编辑模型 →' }))
      : null;
    const paramsChildren = [
      h('div', { class: 'cfg-role-params-head' },
        h('span', { class: 'cfg-mapping-label', text: '生效参数（只读）' }),
        editBtn,
      ),
      h('p', { class: 'cfg-role-params-line', dataset: { roleParamsDetail: def.key }, text: roleParams.detail }),
    ];
    if (roleParams.kind === 'pool' && roleParams.members.length) {
      paramsChildren.push(h('div', { class: 'cfg-pool-param-members' },
        roleParams.members.map((member) => h('div', { class: 'cfg-pool-param-member' },
          h('code', { class: 'cfg-chip', text: member.name }),
          h('span', { class: 'cfg-pool-param-text', text: member.summary }),
        )),
      ));
    }
    roleParamsBlock = h('div', {
      class: 'cfg-role-params-block',
      id: `cfg-role-params-${def.key}`,
      dataset: { roleParamsBlock: def.key },
    }, paramsChildren);
  } else if (info.kind === 'empty') {
    roleParamsBlock = h('p', {
      class: 'cfg-role-params-empty',
      id: `cfg-role-params-${def.key}`,
      text: '尚未设置模型或模型池；设置后可在此查看生效的上下文、输出与思考参数。',
    });
  }

  const detail = h('div', { class: 'cfg-detail', dataset: { scrollKey: 'roles-detail' } },
    h('div', { class: 'cfg-detail-head' },
      h('div', { class: 'cfg-detail-title-wrap' },
        h('h3', { class: 'cfg-detail-title' }, h('span', { text: def.label }), h('code', { class: 'cfg-role-key mono', text: def.key })),
        h('p', { class: 'cfg-detail-sub', text: def.desc }),
      ),
      h('div', { class: 'cfg-detail-actions' }, testBtn),
    ),
    h('div', { class: 'cfg-card' },
      h('div', { class: 'cfg-card-head' },
        h('div', { class: 'cfg-card-title' }, svgIcon('target'), h('span', { text: '当前映射' })),
        badgeNode(info.kind === 'pool' ? '模型池' : info.kind === 'model' ? '单个模型' : info.kind === 'invalid' ? '无效引用' : '未设置', info.tone, { dot: true }),
      ),
      h('div', { class: 'cfg-current-mapping' },
        h('span', { class: 'cfg-mapping-label', text: '当前值' }),
        h('strong', { class: `cfg-mapping-value mono${info.kind === 'empty' ? ' is-empty' : ''}`, text: info.kind === 'empty' ? '未设置' : info.name }),
      ),
      mappingMeta,
      roleParamsBlock,
      h('div', { class: 'field cfg-role-control-field' },
        h('label', { class: 'field-label', attrs: { for: selectId } }, '选择模型池或单个模型'),
        select,
        h('p', { class: 'field-hint', text: '「模型池」会按成员顺序依次尝试并故障切换；「单个模型」直接调用该模型。修改后会立即标记为未保存。' }),
      ),
      h('div', { class: 'cfg-role-tip' },
        svgIcon('info'),
        h('span', { text: '提示：测试使用服务端已保存配置；修改映射后请先「保存配置」，再点击测试验证最新配置。' }),
      ),
    ),
    configTestResultBlock(testResultKey),
  );
  return h('div', { class: 'cfg-split cfg-roles-split' }, side, detail);
}

/* ------------------------------ 模型池 ------------------------------ */

function configCorePoolMeta(name) {
  return CONFIG_CORE_POOLS.find((item) => item.name === name) || null;
}

function configPoolModelInfo(modelName) {
  const draft = app.ui.config.draft;
  if (!draft) return null;
  return asArray(draft.models).find((m) => configTrim(m.name) === modelName) || null;
}

function addConfigPoolFromInput(inputEl) {
  if (!guardConfigIdle()) return;
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return;
  const raw = inputEl ? inputEl.value : '';
  const name = configTrim(raw);
  if (!name) {
    showConfigInlineIssue('请先填写新模型池名称。', 'cfg-pool-new-input');
    if (inputEl) inputEl.focus();
    return;
  }
  if (asArray(draft.pools).some((p) => configTrim(p.name) === name)) {
    showConfigInlineIssue(`模型池「${name}」已存在，请使用唯一名称。`, 'cfg-pool-new-input');
    if (inputEl) inputEl.focus();
    return;
  }
  draft.pools.push({ name, committedName: name, members: [] });
  cfg.selectedPoolIndex = asArray(draft.pools).length - 1;
  if (inputEl) inputEl.value = '';
  clearConfigModalError();
  markConfigDirty();
  renderConfigPanel({ focusKey: `cfg-pool-${cfg.selectedPoolIndex}-name` });
}

function fillDefaultConfigPools() {
  if (!guardConfigIdle()) return;
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return;
  const existing = asArray(draft.pools).slice();
  const missing = CONFIG_CORE_POOLS.filter((core) => !existing.some((p) => configTrim(p.name) === core.name));
  if (!missing.length) return;
  const combined = [];
  let firstNewIndex = -1;
  for (const core of CONFIG_CORE_POOLS) {
    const found = existing.find((p) => configTrim(p.name) === core.name);
    if (found) {
      combined.push(found);
    } else {
      if (firstNewIndex < 0) firstNewIndex = combined.length;
      combined.push({ name: core.name, committedName: core.name, members: [] });
    }
  }
  for (const pool of existing) {
    if (!combined.includes(pool)) combined.push(pool);
  }
  draft.pools = combined;
  if (firstNewIndex >= 0) cfg.selectedPoolIndex = firstNewIndex;
  clearConfigModalError();
  markConfigDirty();
  renderConfigPanel({ focusKey: firstNewIndex >= 0 ? `cfg-pool-${firstNewIndex}-name` : 'cfg-pool-new-input' });
}

function requestRemoveConfigPool(index) {
  if (!guardConfigIdle()) return;
  const draft = app.ui.config.draft;
  if (!draft) return;
  const pool = asArray(draft.pools)[index];
  if (!pool) return;
  const name = configTrim(pool.name);
  const usedByRoles = CONFIG_ROLE_DEFS
    .filter((def) => draft.roles && configTrim(draft.roles[def.key]) === name)
    .map((def) => def.label);
  if (usedByRoles.length) {
    showConfigInlineIssue(
      `无法删除模型池「${name || '未命名'}」：仍被默认模型 ${usedByRoles.join('、')} 使用。请先调整默认模型映射。`,
      `cfg-pool-${index}-delete`,
    );
    return;
  }
  openConfigConfirm({
    title: '删除模型池',
    message: `确定删除模型池「${name || '未命名'}」吗？`,
    detail: '此修改暂存在当前草稿中，点击「保存配置」后写入 TOML 文件。',
    confirmLabel: '删除模型池',
    tone: 'danger',
    errorTitle: '删除模型池失败',
    onConfirm: () => {
      const current = app.ui.config;
      const currentDraft = current.draft;
      if (!currentDraft) return;
      const removeIdx = asArray(currentDraft.pools).indexOf(pool);
      if (removeIdx < 0) return;
      currentDraft.pools.splice(removeIdx, 1);
      if (asArray(currentDraft.pools).length) {
        current.selectedPoolIndex = Math.max(0, Math.min(removeIdx, asArray(currentDraft.pools).length - 1));
      } else {
        current.selectedPoolIndex = -1;
      }
      clearAllConfigTestResults();
      clearConfigModalError();
      markConfigDirty();
      renderConfigPanel({ focusKey: asArray(currentDraft.pools).length ? `cfg-pool-${current.selectedPoolIndex}-name` : 'cfg-pool-new-input' });
    },
  });
}

function moveConfigPoolMember(poolIndex, memberIndex, delta) {
  if (!guardConfigIdle()) return;
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return;
  const pool = asArray(draft.pools)[poolIndex];
  if (!pool) return;
  const members = asArray(pool.members).slice();
  const target = memberIndex + delta;
  if (target < 0 || target >= members.length) return;
  const [item] = members.splice(memberIndex, 1);
  members.splice(target, 0, item);
  pool.members = members;
  clearConfigTestResultByKey(configPoolTestKey(poolIndex));
  clearConfigModalError();
  markConfigDirty();
  const focusKey = target === 0 ? `cfg-pool-${poolIndex}-member-${target}-down` : `cfg-pool-${poolIndex}-member-${target}-up`;
  renderConfigPanel({ focusKey });
}

function removeConfigPoolMember(poolIndex, memberIndex) {
  if (!guardConfigIdle()) return;
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return;
  const pool = asArray(draft.pools)[poolIndex];
  if (!pool) return;
  const members = asArray(pool.members).slice();
  if (memberIndex < 0 || memberIndex >= members.length) return;
  members.splice(memberIndex, 1);
  pool.members = members;
  clearConfigTestResultByKey(configPoolTestKey(poolIndex));
  clearConfigModalError();
  markConfigDirty();
  renderConfigPanel({ focusKey: `cfg-pool-${poolIndex}-add` });
}

function addConfigPoolMember(poolIndex, selectEl) {
  if (!guardConfigIdle()) return;
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return;
  const pool = asArray(draft.pools)[poolIndex];
  if (!pool) return;
  const name = configTrim(selectEl ? selectEl.value : '');
  if (!name) {
    showConfigInlineIssue('请先选择要添加的模型。', `cfg-pool-${poolIndex}-add`);
    if (selectEl) selectEl.focus();
    return;
  }
  const members = asArray(pool.members).slice();
  if (members.includes(name)) {
    showConfigInlineIssue(`模型「${name}」已在模型池中，不能重复添加。`, `cfg-pool-${poolIndex}-add`);
    return;
  }
  if (!asArray(draft.models).some((m) => configTrim(m.name) === name)) {
    showConfigInlineIssue(`模型「${name}」未在当前模型列表中定义。`, `cfg-pool-${poolIndex}-add`);
    return;
  }
  members.push(name);
  pool.members = members;
  clearConfigTestResultByKey(configPoolTestKey(poolIndex));
  clearConfigModalError();
  markConfigDirty();
  const hasMore = asArray(draft.models).some((m) => {
    const n = configTrim(m.name);
    return n && !members.includes(n);
  });
  renderConfigPanel({
    focusKey: hasMore ? `cfg-pool-${poolIndex}-add` : `cfg-pool-${poolIndex}-test`,
  });
}

function buildConfigPoolsPanel() {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  const pools = asArray(draft.pools);
  if (!Number.isInteger(cfg.selectedPoolIndex) || cfg.selectedPoolIndex < 0 || cfg.selectedPoolIndex >= pools.length) {
    cfg.selectedPoolIndex = pools.length ? 0 : -1;
  }
  const missingCore = CONFIG_CORE_POOLS.filter((core) => !pools.some((p) => configTrim(p.name) === core.name));

  const newInput = cfgInput({
    id: 'cfg-pool-new-input',
    value: '',
    placeholder: '新池名称，如 vision',
    maxlength: 64,
    focusKey: 'cfg-pool-new-input',
    ariaLabel: '新模型池名称',
  });
  newInput.addEventListener('keydown', (event) => {
    if (event.key === 'Enter') {
      event.preventDefault();
      addConfigPoolFromInput(newInput);
    }
  });
  const addBtn = buttonNode({
    label: '新建',
    icon: 'plus',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'cfg-pool-add-btn',
    ariaLabel: '新建模型池',
    title: '新建模型池',
    onClick: () => addConfigPoolFromInput(newInput),
  });
  addBtn.id = 'cfg-pool-add-btn';

  const sideList = pools.length
    ? pools.map((pool, index) => {
        const name = configTrim(pool.name);
        const core = configCorePoolMeta(name);
        const selected = index === cfg.selectedPoolIndex;
        return h('button', {
          type: 'button',
          class: `cfg-list-item${selected ? ' is-selected' : ''}`,
          dataset: { configPoolIndex: String(index), focusKey: `cfg-pool-item-${index}` },
          attrs: { 'aria-pressed': selected ? 'true' : 'false' },
          on: {
            click: () => {
              cfg.selectedPoolIndex = index;
              clearConfigModalError();
              renderConfigPanel({ focusKey: `cfg-pool-${index}-name` });
            },
          },
        },
          h('span', { class: 'cfg-list-main' },
            h('span', { class: 'cfg-list-title mono', dataset: { poolLabel: String(index) }, text: name || '未命名池' }),
            h('span', { class: 'cfg-list-sub', text: `${asArray(pool.members).length} 个成员` }),
          ),
          core ? badgeNode(core.label, core.tone, { dot: true }) : badgeNode('自定义', 'cyan', { dot: true }),
        );
      })
    : [h('div', { class: 'cfg-side-empty' },
        svgIcon('layers'),
        h('p', { text: '还没有模型池' }),
        h('span', { text: '新建模型池，或补齐默认 high / daily / low 三池。' }),
      )];

  const fillBtn = missingCore.length
    ? buttonNode({
        label: `补齐默认池（${missingCore.map((c) => c.name).join('/')}）`,
        icon: 'layers',
        cls: 'btn btn-ghost btn-sm cfg-side-fill-btn',
        focusKey: 'cfg-pool-fill-core-btn',
        onClick: fillDefaultConfigPools,
      })
    : null;
  if (fillBtn) fillBtn.id = 'cfg-pool-fill-core-btn';

  const side = h('aside', { class: 'cfg-side', id: 'config-pools' },
    h('div', { class: 'cfg-side-head' },
      h('div', { class: 'cfg-side-heading' },
        h('span', { class: 'cfg-side-title', text: '模型池' }),
        h('span', { class: 'count-pill', text: String(pools.length), attrs: { 'aria-label': '模型池数量' } }),
      ),
    ),
    h('div', { class: 'cfg-side-scroll', dataset: { scrollKey: 'pools-side' } },
      sideList,
      fillBtn,
      h('p', { class: 'cfg-side-hint', text: '成员从上到下按顺序尝试；前面的模型失败、超时或不可用时，自动故障切换到下一个。' }),
    ),
    h('div', { class: 'cfg-side-add' },
      newInput,
      addBtn,
    ),
  );

  let detail = null;
  if (!pools.length) {
    const addCore = buttonNode({
      label: '补齐默认模型池',
      icon: 'layers',
      cls: 'btn btn-primary',
      focusKey: 'cfg-pool-empty-fill',
      onClick: fillDefaultConfigPools,
    });
    detail = h('div', { class: 'cfg-detail cfg-detail-empty' },
      h('div', { class: 'cfg-empty' },
        h('span', { class: 'cfg-empty-icon' }, svgIcon('layers')),
        h('h4', { text: '还没有模型池' }),
        h('p', { text: '模型池用于按顺序尝试多个模型并自动故障切换。可补齐默认 high / daily / low 三池，或自定义新池。' }),
        addCore,
      ),
    );
  } else {
    const index = cfg.selectedPoolIndex;
    const pool = pools[index];
    const poolName = configTrim(pool.name);
    const core = configCorePoolMeta(poolName);
    const testResultKey = configPoolTestKey(index);
    const nameId = `cfg-pool-${index}-name`;
    const initialPoolName = configTrim(pool.committedName) || configTrim(pool.name);
    const originalPoolName = () => configTrim(pool.committedName) || initialPoolName;
    const refreshPoolNameLabels = (rawValue) => {
      updateConfigPanelText('data-pool-label', index, rawValue || '未命名池');
      updateConfigPanelText('data-pool-name-mirror', index, rawValue || '未命名池');
    };
    const syncPoolNameDraft = (rawValue) => {
      pool.name = rawValue;
      refreshPoolNameLabels(configTrim(rawValue));
      clearConfigTestResultByKey(testResultKey);
      markConfigDirty();
      clearConfigModalError();
    };
    const revertPoolNameInput = () => {
      const original = originalPoolName();
      syncPoolNameDraft(original);
      if (inputValueDiffers(nameInput, original)) nameInput.value = original;
    };
    const commitPoolName = () => {
      const trimmed = configTrim(nameInput.value);
      const original = originalPoolName();
      const duplicate = Boolean(trimmed && trimmed !== original && pools.some((other) => other !== pool && configTrim(other.name) === trimmed));
      if (!trimmed || duplicate) {
        syncPoolNameDraft(original);
        if (inputValueDiffers(nameInput, original)) nameInput.value = original;
        showConfigInlineIssue(duplicate ? `模型池名称重复：${trimmed}，已恢复为「${original || '未命名池'}」。` : '模型池名称不能为空，已恢复原名。', nameId);
        return;
      }
      if (original && trimmed !== original) {
        if (draft.roles && typeof draft.roles === 'object') {
          for (const def of CONFIG_ROLE_DEFS) {
            if (configTrim(draft.roles[def.key]) === original) draft.roles[def.key] = trimmed;
          }
        }
      }
      pool.committedName = trimmed;
      syncPoolNameDraft(trimmed);
      if (inputValueDiffers(nameInput, trimmed)) nameInput.value = trimmed;
    };
    const nameInput = cfgInput({ id: nameId, value: pool.name, placeholder: '模型池名称（如 high / daily / low / vision）', maxlength: 64, focusKey: nameId });
    nameInput.addEventListener('input', () => syncPoolNameDraft(nameInput.value));
    nameInput.addEventListener('change', commitPoolName);
    nameInput.addEventListener('keydown', (event) => {
      if (event.key !== 'Escape') return;
      if (nameInput.value === originalPoolName()) return;
      event.preventDefault();
      event.stopPropagation();
      revertPoolNameInput();
    });

    const testBtn = buildConfigTestButton({
      target: 'pool',
      getName: () => pool.name,
      resultKey: testResultKey,
      label: '测试池',
      labelName: pool.name,
      focusKey: `cfg-pool-${index}-test`,
      id: `cfg-pool-${index}-test`,
      ariaLabel: `测试模型池 ${pool.name || index + 1}`,
      missingMessage: '请先填写模型池名称再测试。',
    });
    const deleteBtn = buildConfigDeleteButton({
      id: `cfg-pool-${index}-delete`,
      focusKey: `cfg-pool-${index}-delete`,
      ariaLabel: `删除模型池 ${pool.name || index + 1}`,
      title: '删除模型池',
      onClick: () => requestRemoveConfigPool(index),
    });

    const members = asArray(pool.members);
    const memberRows = members.map((memberName, memberIndex) => {
      const model = configPoolModelInfo(memberName);
      const metaText = model
        ? `${configTrim(model.provider) || '未指定供应商'} · ${configTrim(model.model) || '未填写上游 ID'}`
        : '当前模型中未定义该成员';
      const upBtn = buttonNode({
        icon: 'chevron-right',
        cls: 'icon-btn cfg-member-move cfg-rot-up',
        disabled: memberIndex === 0,
        focusKey: `cfg-pool-${index}-member-${memberIndex}-up`,
        ariaLabel: `上移模型 ${memberName}`,
        title: '上移',
        onClick: () => moveConfigPoolMember(index, memberIndex, -1),
      });
      upBtn.id = `cfg-pool-${index}-member-${memberIndex}-up`;
      const downBtn = buttonNode({
        icon: 'chevron-right',
        cls: 'icon-btn cfg-member-move cfg-rot-down',
        disabled: memberIndex === members.length - 1,
        focusKey: `cfg-pool-${index}-member-${memberIndex}-down`,
        ariaLabel: `下移模型 ${memberName}`,
        title: '下移',
        onClick: () => moveConfigPoolMember(index, memberIndex, 1),
      });
      downBtn.id = `cfg-pool-${index}-member-${memberIndex}-down`;
      const removeBtn = buttonNode({
        icon: 'trash',
        cls: 'icon-btn config-danger-icon',
        focusKey: `cfg-pool-${index}-member-${memberIndex}-remove`,
        ariaLabel: `从模型池移除 ${memberName}`,
        title: '移除成员',
        onClick: () => removeConfigPoolMember(index, memberIndex),
      });
      removeBtn.id = `cfg-pool-${index}-member-${memberIndex}-remove`;
      return h('li', { class: 'cfg-member-row' },
        h('span', { class: 'cfg-member-order mono', text: String(memberIndex + 1) }),
        h('span', { class: 'cfg-member-main' },
          h('span', { class: 'cfg-member-name mono', text: memberName || '（空成员）' }),
          h('span', { class: 'cfg-member-meta', text: metaText }),
        ),
        h('span', { class: 'cfg-member-actions' }, upBtn, downBtn, removeBtn),
      );
    });

    const availableModels = asArray(draft.models)
      .map((m) => configTrim(m.name))
      .filter((n) => n && !members.includes(n));
    const addSelectId = `cfg-pool-${index}-add`;
    const addSelect = cfgSelect({
      id: addSelectId,
      value: '',
      focusKey: addSelectId,
      disabled: !availableModels.length,
      ariaLabel: `为模型池 ${pool.name || index + 1} 选择要添加的模型`,
      options: availableModels.length
        ? [{ value: '', label: '选择要添加的模型…' }, ...availableModels.map((n) => {
            const model = configPoolModelInfo(n);
            const suffix = model ? ` · ${configTrim(model.provider) || '?'} / ${configTrim(model.model) || '未填上游 ID'}` : '';
            return { value: n, label: `${n}${suffix}` };
          })]
        : [{ value: '', label: members.length ? '已包含全部模型或尚无模型' : '尚无可用模型，请先添加模型' }],
    });
    const addMemberBtn = buttonNode({
      label: '添加成员',
      icon: 'plus',
      cls: 'btn btn-ghost btn-sm',
      disabled: !availableModels.length,
      focusKey: `cfg-pool-${index}-add-btn`,
      onClick: () => addConfigPoolMember(index, addSelect),
    });
    addMemberBtn.id = `cfg-pool-${index}-add-btn`;

    detail = h('div', { class: 'cfg-detail', dataset: { scrollKey: 'pools-detail' } },
      h('div', { class: 'cfg-detail-head' },
        h('div', { class: 'cfg-detail-title-wrap' },
          h('h3', { class: 'cfg-detail-title' },
            h('span', { class: 'mono', dataset: { poolNameMirror: String(index) }, text: poolName || '未命名池' }),
            core ? badgeNode(core.label, core.tone, { dot: true }) : badgeNode('自定义', 'cyan', { dot: true }),
          ),
          h('p', { class: 'cfg-detail-sub', text: core ? core.desc : '自定义模型池：按顺序尝试成员模型。' }),
        ),
        h('div', { class: 'cfg-detail-actions' }, testBtn, deleteBtn),
      ),
      h('div', { class: 'cfg-card' },
        h('div', { class: 'cfg-card-head' },
          h('div', { class: 'cfg-card-title' }, svgIcon('layers'), h('span', { text: '池名称' })),
          h('span', { class: 'cfg-card-hint', text: '改名会同步更新引用该池的默认模型' }),
        ),
        h('div', { class: 'field' },
          h('label', { class: 'field-label', attrs: { for: nameId } }, '模型池名称'),
          nameInput,
        ),
      ),
      h('div', { class: 'cfg-card' },
        h('div', { class: 'cfg-card-head' },
          h('div', { class: 'cfg-card-title' }, svgIcon('list'), h('span', { text: '成员顺序' }), h('span', { class: 'count-pill', text: String(members.length) })),
          h('span', { class: 'cfg-card-hint', text: '故障切换顺序：从上到下依次尝试' }),
        ),
        h('div', { class: 'cfg-role-tip' },
          svgIcon('info'),
          h('span', { text: '前面的模型失败、超时或不可用时，自动回退到下一个成员。空模型池不允许保存。' }),
        ),
        memberRows.length
          ? h('ol', { class: 'cfg-member-list' }, memberRows)
          : h('div', { class: 'cfg-alert tone-amber', attrs: { role: 'status' } },
              svgIcon('alert-triangle'),
              h('span', { text: '模型池为空：保存前至少添加一个模型成员。' }),
            ),
        h('div', { class: 'cfg-member-add' }, addSelect, addMemberBtn),
      ),
      configTestResultBlock(testResultKey),
    );
  }
  return h('div', { class: 'cfg-split cfg-pools-split' }, side, detail);
}

/* ------------------------------ 搜索 ------------------------------ */

function buildConfigSearchPanel() {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return fragment();
  const s = draft.search;
  const testKey = `${CONFIG_SEARCH_TEST_NAME}:${CONFIG_SEARCH_TEST_NAME}`;
  const fields = [];

  const providerSelect = cfgSelect({
    id: 'cfg-search-provider',
    value: s.provider,
    focusKey: 'cfg-search-provider',
    ariaLabel: '搜索服务 provider',
    options: [{ value: '', label: '（未配置 / 关闭搜索）' }, ...CONFIG_SEARCH_PROVIDER_OPTIONS],
  });
  bindConfigSelect(providerSelect, (value) => { s.provider = value; }, { clearTestKey: testKey });
  fields.push(cfgField({ label: '搜索 provider', hint: '选择公开搜索服务；未配置时搜索工具会明确报告未配置。' }, providerSelect));

  const baseUrlInput = cfgInput({
    id: 'cfg-search-base-url',
    value: s.base_url,
    placeholder: '如 https://searx.example.com 或供应商 API 地址',
    maxlength: 512,
    inputmode: 'url',
    focusKey: 'cfg-search-base-url',
  });
  bindConfigInput(baseUrlInput, (value) => { s.base_url = value; }, { clearTestKey: testKey });
  fields.push(cfgField({ label: 'Base URL', optional: '可选', hint: 'SearXNG 必填；部分供应商可使用默认端点，留空即可。' }, baseUrlInput));

  const envInput = cfgInput({
    id: 'cfg-search-api-key-env',
    value: s.api_key_env,
    placeholder: '如 TAVILY_API_KEY（可选）',
    maxlength: 128,
    focusKey: 'cfg-search-api-key-env',
  });
  bindConfigInput(envInput, (value) => { s.api_key_env = value; }, { clearTestKey: testKey });
  fields.push(cfgField({ label: 'API Key 环境变量', optional: '可选', hint: '与直接填写的 API Key 二选一。' }, envInput));

  const timeoutInput = cfgInput({
    id: 'cfg-search-timeout',
    type: 'number',
    min: 1,
    step: 1,
    value: s.timeout_secs,
    placeholder: '20',
    inputmode: 'numeric',
    focusKey: 'cfg-search-timeout',
  });
  bindConfigInput(timeoutInput, (value) => { s.timeout_secs = value; }, { clearTestKey: testKey });
  fields.push(cfgField({ label: '超时（秒）' }, timeoutInput));

  const maxResultsInput = cfgInput({
    id: 'cfg-search-max-results',
    type: 'number',
    min: 1,
    max: 20,
    step: 1,
    value: s.max_results,
    placeholder: '6',
    inputmode: 'numeric',
    focusKey: 'cfg-search-max-results',
  });
  bindConfigInput(maxResultsInput, (value) => { s.max_results = value; }, { clearTestKey: testKey });
  fields.push(cfgField({ label: 'max_results', hint: '搜索服务返回结果上限（1–20）。' }, maxResultsInput));

  const countInput = cfgInput({
    id: 'cfg-search-count',
    type: 'number',
    min: 1,
    max: 50,
    step: 1,
    value: s.count,
    placeholder: '6',
    inputmode: 'numeric',
    focusKey: 'cfg-search-count',
  });
  bindConfigInput(countInput, (value) => { s.count = value; }, { clearTestKey: testKey });
  fields.push(cfgField({ label: 'count', hint: '单次任务实际采用的结果数量（1–50）。' }, countInput));

  fields.push(buildConfigSecretField({
    id: 'cfg-search-api-key',
    label: '搜索 API Key',
    ariaLabel: '搜索 API Key',
    configured: s.api_key_configured,
    value: s.api_key_input,
    clear: s.clear_api_key,
    onInput: (value) => { s.api_key_input = value; },
    onClear: (checked) => { s.clear_api_key = checked; },
    clearTestKey: testKey,
    span: 'span-2',
  }));

  const needBox = h('input', {
    type: 'checkbox',
    id: 'cfg-search-need-content',
    checked: Boolean(s.need_content),
  });
  needBox.addEventListener('change', () => {
    s.need_content = needBox.checked;
    clearConfigTestResultByKey(testKey);
    markConfigDirty();
    clearConfigModalError();
  });
  fields.push(h('label', { class: 'check check-card span-2', attrs: { for: 'cfg-search-need-content' } },
    needBox,
    h('span', { class: 'check-text' },
      h('strong', { text: '搜索时请求页面正文（need_content）' }),
      h('small', { text: '可能增加耗时与对来源站点的请求；默认关闭。' }),
    ),
  ));

  const testBtn = buildConfigTestButton({
    target: 'search',
    name: CONFIG_SEARCH_TEST_NAME,
    resultKey: testKey,
    label: '测试搜索连接',
    focusKey: 'cfg-search-test',
    id: 'config-search-test-btn',
    ariaLabel: '测试搜索连接',
  });

  return h('div', { class: 'cfg-single', id: 'config-search-content', dataset: { scrollKey: 'search-scroll' } },
    h('div', { class: 'cfg-detail-head' },
      h('div', { class: 'cfg-detail-title-wrap' },
        h('h3', { class: 'cfg-detail-title' }, h('span', { text: '公开搜索' })),
        h('p', { class: 'cfg-detail-sub', text: '配置公开搜索服务；搜索工具仅在提供可公开查询词且服务已配置时可用。API Key 只写不回显。' }),
      ),
      h('div', { class: 'cfg-detail-actions' }, testBtn),
    ),
    configTestResultBlock(testKey),
    h('div', { class: 'cfg-card' },
      h('div', { class: 'cfg-card-head' },
        h('div', { class: 'cfg-card-title' }, svgIcon('search'), h('span', { text: '搜索服务设置' })),
        badgeNode(s.provider ? `provider: ${s.provider}` : '未配置', s.provider ? 'teal' : 'gray', { dot: true }),
      ),
      h('div', { class: 'cfg-form-grid' }, fields),
    ),
    h('p', { class: 'cfg-tip-line' }, svgIcon('info'), h('span', { text: '测试使用服务端已保存配置；修改字段后请先保存配置再测试。' })),
  );
}

/* ------------------------------ 指纹 ------------------------------ */

function buildConfigFingerprintPanel() {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return fragment();
  const f = draft.fingerprint;
  const testKey = `${CONFIG_FINGERPRINT_TEST_NAME}:${CONFIG_FINGERPRINT_TEST_NAME}`;
  const fields = [];
  const mode = configString(f.mode) || 'local';
  const isUnconfigured = mode === 'unconfigured';
  const usesEmbedding = mode === 'embedding' || mode === 'local_model';
  const usesIndex = mode === 'local_model';
  const modeHint = isUnconfigured
    ? 'unconfigured：关闭指纹匹配，无需配置其他字段。'
    : usesEmbedding
      ? (usesIndex
        ? 'local_model：使用本地嵌入端点与预计算向量索引（index_path），需要 Base URL 与模型（留空可回退到 embedding 默认模型）。'
        : 'embedding：每次请求将知识库文本发送到嵌入服务计算向量，需要 Base URL 与模型（留空可回退到 embedding 默认模型）。')
      : 'local：使用本地知识库 JSONL 做关键词匹配，不需要远程嵌入服务。';

  const modeSelect = cfgSelect({
    id: 'cfg-fingerprint-mode',
    value: mode,
    focusKey: 'cfg-fingerprint-mode',
    ariaLabel: '指纹模式',
    options: CONFIG_FINGERPRINT_MODE_OPTIONS,
  });
  bindConfigSelect(modeSelect, (value) => { f.mode = value; }, {
    clearTestKey: testKey,
    onChange: () => {
      if (app.ui.config.activeTab === 'fingerprint') {
        renderConfigPanel({ focusKey: 'cfg-fingerprint-mode' });
      }
    },
  });
  fields.push(cfgField({ label: '模式 mode', hint: '切换模式后只显示该模式需要的字段；local 使用本地知识库，embedding / local_model 使用嵌入模型。' }, modeSelect));

  if (isUnconfigured) {
    fields.push(h('div', {
      class: 'cfg-alert tone-gray span-2',
      id: 'cfg-fingerprint-disabled-note',
      attrs: { role: 'status' },
    },
      svgIcon('info'),
      h('span', { text: '指纹匹配已关闭（unconfigured）：不会加载知识库、嵌入服务或预计算索引，也不需要填写 Base URL / 模型 / API Key。切换回 local、embedding 或 local_model 后可继续配置。' }),
    ));
  } else {
    const kbInput = cfgInput({
      id: 'cfg-fingerprint-kb-path',
      value: f.kb_path,
      placeholder: 'data/knowledge/ctf_kb.jsonl',
      maxlength: 1024,
      focusKey: 'cfg-fingerprint-kb-path',
    });
    bindConfigInput(kbInput, (value) => { f.kb_path = value; }, { clearTestKey: testKey });
    const kbHint = mode === 'embedding'
      ? '知识库文件路径（JSONL）；embedding 模式每次请求会用嵌入服务计算相似度。'
      : (mode === 'local_model'
        ? '知识库文件路径（JSONL）；与 index_path 中的预计算向量配合使用。'
        : '本地知识库文件路径（JSONL）；local 模式按关键词匹配。');
    fields.push(cfgField({ label: '知识库路径 kb_path', span: 'span-2', hint: kbHint }, kbInput));

    if (usesIndex) {
      const indexInput = cfgInput({
        id: 'cfg-fingerprint-index-path',
        value: f.index_path,
        placeholder: '可选，如 data/knowledge/embeddings.jsonl',
        maxlength: 1024,
        focusKey: 'cfg-fingerprint-index-path',
      });
      bindConfigInput(indexInput, (value) => { f.index_path = value; }, { clearTestKey: testKey });
      fields.push(cfgField({ label: '索引路径 index_path', optional: '可选', span: 'span-2', hint: 'local_model 的预计算向量索引（JSONL）；留空表示不使用预构建索引。' }, indexInput));
    }

    if (usesEmbedding) {
      const baseUrlInput = cfgInput({
        id: 'cfg-fingerprint-base-url',
        value: f.base_url,
        placeholder: '如 http://127.0.0.1:8090/v1（留空回退到 embedding 默认模型）',
        maxlength: 512,
        inputmode: 'url',
        focusKey: 'cfg-fingerprint-base-url',
      });
      bindConfigInput(baseUrlInput, (value) => { f.base_url = value; }, { clearTestKey: testKey });
      fields.push(cfgField({ label: 'Base URL', optional: '可选', span: 'span-2', hint: '嵌入服务根地址（OpenAI 兼容 /v1 接口）；留空时回退到 embedding 角色的默认模型。' }, baseUrlInput));

      const modelInput = cfgInput({
        id: 'cfg-fingerprint-model',
        value: f.model,
        placeholder: '嵌入模型 ID，可选',
        maxlength: 160,
        focusKey: 'cfg-fingerprint-model',
      });
      bindConfigInput(modelInput, (value) => { f.model = value; }, { clearTestKey: testKey });
      fields.push(cfgField({ label: '模型 model', optional: '可选', hint: '嵌入模型 ID；留空时回退到 embedding 角色的默认模型。' }, modelInput));

      const envInput = cfgInput({
        id: 'cfg-fingerprint-api-key-env',
        value: f.api_key_env,
        placeholder: '如 EMBEDDING_API_KEY（可选）',
        maxlength: 128,
        focusKey: 'cfg-fingerprint-api-key-env',
      });
      bindConfigInput(envInput, (value) => { f.api_key_env = value; }, { clearTestKey: testKey });
      fields.push(cfgField({ label: 'API Key 环境变量', optional: '可选', hint: '与直接填写的 API Key 二选一；留空保存会清除已有环境变量名。' }, envInput));

      fields.push(buildConfigSecretField({
        id: 'cfg-fingerprint-api-key',
        label: '指纹 API Key',
        ariaLabel: '指纹 API Key',
        configured: f.api_key_configured,
        value: f.api_key_input,
        clear: f.clear_api_key,
        onInput: (value) => { f.api_key_input = value; },
        onClear: (checked) => { f.clear_api_key = checked; },
        clearTestKey: testKey,
        span: 'span-2',
      }));
    }

    const minScoreInput = cfgInput({
      id: 'cfg-fingerprint-min-score',
      type: 'number',
      min: 0,
      max: 1,
      step: 0.01,
      value: f.min_score,
      placeholder: '0.28',
      inputmode: 'decimal',
      focusKey: 'cfg-fingerprint-min-score',
    });
    bindConfigInput(minScoreInput, (value) => { f.min_score = value; }, { clearTestKey: testKey });
    fields.push(cfgField({ label: '最低分数 min_score', hint: '候选最低相似度分数（0–1）。' }, minScoreInput));

    const maxCandidatesInput = cfgInput({
      id: 'cfg-fingerprint-max-candidates',
      type: 'number',
      min: 1,
      step: 1,
      value: f.max_candidates,
      placeholder: '3',
      inputmode: 'numeric',
      focusKey: 'cfg-fingerprint-max-candidates',
    });
    bindConfigInput(maxCandidatesInput, (value) => { f.max_candidates = value; }, { clearTestKey: testKey });
    fields.push(cfgField({ label: 'max_candidates', hint: '最多返回的候选数量。' }, maxCandidatesInput));

    const timeoutInput = cfgInput({
      id: 'cfg-fingerprint-timeout',
      type: 'number',
      min: 1,
      step: 1,
      value: f.timeout_secs,
      placeholder: '30',
      inputmode: 'numeric',
      focusKey: 'cfg-fingerprint-timeout',
    });
    bindConfigInput(timeoutInput, (value) => { f.timeout_secs = value; }, { clearTestKey: testKey });
    fields.push(cfgField({ label: '超时（秒）', hint: '指纹匹配请求超时时间。' }, timeoutInput));

    if (usesEmbedding) {
      const fusionBox = h('input', {
        type: 'checkbox',
        id: 'cfg-fingerprint-fusion',
        checked: Boolean(f.fusion),
      });
      fusionBox.addEventListener('change', () => {
        f.fusion = fusionBox.checked;
        clearConfigTestResultByKey(testKey);
        markConfigDirty();
        clearConfigModalError();
      });
      fields.push(h('label', { class: 'check check-card span-2', attrs: { for: 'cfg-fingerprint-fusion' } },
        fusionBox,
        h('span', { class: 'check-text' },
          h('strong', { text: '混合检索 fusion（关键词 + 向量融合）' }),
          h('span', { class: 'field-hint', text: 'embedding / local_model 模式下同时运行本地关键词匹配，并用 RRF 合并候选；关闭时保持单后端行为。' }))));
    }
  }

  const testBtn = buildConfigTestButton({
    target: 'fingerprint',
    name: CONFIG_FINGERPRINT_TEST_NAME,
    resultKey: testKey,
    label: '测试指纹连接',
    focusKey: 'cfg-fingerprint-test',
    id: 'config-fingerprint-test-btn',
    ariaLabel: '测试指纹连接',
  });

  const tipText = isUnconfigured
    ? '当前已关闭指纹匹配；如需启用，请在上方切换为 local / embedding / local_model。测试使用服务端已保存配置。'
    : (usesEmbedding
      ? 'local_model 需要预计算索引 index_path；embedding 每次请求发送知识库文本。Base URL / 模型留空时会回退到 embedding 默认模型；测试使用服务端已保存配置。'
      : 'local 模式只需要 kb_path 与阈值参数；测试使用服务端已保存配置。');

  return h('div', { class: 'cfg-single', id: 'config-fingerprint-content', dataset: { scrollKey: 'fingerprint-scroll' } },
    h('div', { class: 'cfg-detail-head' },
      h('div', { class: 'cfg-detail-title-wrap' },
        h('h3', { class: 'cfg-detail-title' }, h('span', { text: '指纹匹配' })),
        h('p', { class: 'cfg-detail-sub', text: '配置本地知识库、远程嵌入或本地小模型指纹匹配参数；测试使用服务端已保存配置。' }),
      ),
      h('div', { class: 'cfg-detail-actions' }, testBtn),
    ),
    configTestResultBlock(testKey),
    h('div', { class: 'cfg-card' },
      h('div', { class: 'cfg-card-head' },
        h('div', { class: 'cfg-card-title' }, svgIcon('fingerprint'), h('span', { text: '指纹服务设置' })),
        badgeNode(`mode: ${mode}`, isUnconfigured ? 'gray' : 'amber', { dot: true }),
      ),
      h('p', { class: 'field-hint', id: 'cfg-fingerprint-mode-hint', text: modeHint }),
      h('div', { class: 'cfg-form-grid', id: 'cfg-fingerprint-fields' }, fields),
    ),
    h('p', { class: 'cfg-tip-line' }, svgIcon('info'), h('span', { text: tipText })),
  );
}

/* ------------------------------ 系统（只读） ------------------------------ */

function buildConfigSystemPanel() {
  const cfg = app.ui.config;
  const draft = cfg.draft;
  if (!draft) return fragment();
  const limits = draft.limits && typeof draft.limits === 'object' ? draft.limits : {};
  const server = draft.server && typeof draft.server === 'object' ? draft.server : {};
  const fmtScalar = (value) => (value === null || value === undefined || value === '' ? '—' : String(value));
  const fmtBytesValue = (value) => {
    if (value === null || value === undefined || value === '') return '—';
    const n = Number(value);
    if (!Number.isFinite(n)) return String(value);
    return `${fmtBytes(n)}（${n} 字节）`;
  };
  const fmtSeconds = (value) => {
    if (value === null || value === undefined || value === '') return '—';
    return `${value} 秒`;
  };
  const rows = [
    ['最大并发 Worker（max_workers）', fmtScalar(limits.max_workers)],
    ['单次上传上限（max_upload_bytes，0 不限）', Number(limits.max_upload_bytes) > 0 ? fmtBytesValue(limits.max_upload_bytes) : '不限制'],
    ['单次上传文件数（max_files）', fmtScalar(limits.max_files)],
    ['每轮最大任务数（max_tasks_per_round）', fmtScalar(limits.max_tasks_per_round)],
    ['每题最大轮数（max_rounds_per_problem）', fmtScalar(limits.max_rounds_per_problem)],
    ['命令超时（shell_timeout_secs）', fmtSeconds(limits.shell_timeout_secs)],
    ['输出截断上限（output_limit_bytes）', fmtBytesValue(limits.output_limit_bytes)],
    ['费用上限（max_cost_usd）', limits.max_cost_usd === null || limits.max_cost_usd === undefined ? '不限' : fmtCost(limits.max_cost_usd)],
    ['时间上限（max_wall_seconds）', limits.max_wall_seconds === null || limits.max_wall_seconds === undefined ? '不限' : fmtSeconds(limits.max_wall_seconds)],
    ['服务监听地址（server.bind）', fmtScalar(server.bind)],
    ['数据目录（server.data_dir）', fmtScalar(server.data_dir)],
  ];
  const grid = h('div', { class: 'cfg-kv-grid' }, rows.map(([label, value]) => h('div', { class: 'cfg-kv' },
    h('span', { class: 'cfg-kv-label', text: label }),
    h('span', { class: 'cfg-kv-value mono', text: value }),
  )));
  return h('div', { class: 'cfg-single', id: 'config-limits-content', dataset: { scrollKey: 'system-scroll' } },
    h('div', { class: 'cfg-detail-head' },
      h('div', { class: 'cfg-detail-title-wrap' },
        h('h3', { class: 'cfg-detail-title' }, h('span', { text: '限制与服务（只读）' })),
        h('p', { class: 'cfg-detail-sub', text: '以下限制与服务信息来自 TOML 配置和启动参数，当前界面只读展示；如需修改请编辑配置文件或启动参数。' }),
      ),
      h('div', { class: 'cfg-card-badges' },
        draft.writable ? badgeNode('配置可写', 'green', { dot: true }) : badgeNode('配置只读', 'red', { dot: true }),
        draft.restart_required ? badgeNode('需要重启', 'amber', { dot: true }) : badgeNode('当前生效', 'green', { dot: true }),
      ),
    ),
    h('div', { class: 'cfg-card' },
      h('div', { class: 'cfg-card-head' },
        h('div', { class: 'cfg-card-title' }, svgIcon('info'), h('span', { text: '运行限制与服务信息' })),
        h('span', { class: 'cfg-card-hint', text: '只读展示' }),
      ),
      grid,
    ),
  );
}

/* ------------------------------ 工具层 ------------------------------ */

const TOOLS_SUBTABS = [
  { key: 'list', label: '工具列表', icon: 'terminal', countKey: 'tools' },
  { key: 'mcp', label: 'MCP 服务', icon: 'layers', countKey: 'mcp' },
  { key: 'ssh', label: 'SSH 主机', icon: 'shield', countKey: 'ssh' },
  { key: 'io', label: '导入 / 导出', icon: 'upload', countKey: null },
];

const MCP_TRANSPORT_META = {
  stdio: { label: '本地 stdio', tone: 'green' },
  http: { label: 'HTTP', tone: 'blue' },
  sse: { label: 'SSE', tone: 'cyan' },
  ssh_stdio: { label: 'SSH 远程 stdio', tone: 'amber' },
};

const SSH_AUTH_META = {
  password: { label: '密码认证', tone: 'amber' },
  key: { label: '私钥认证', tone: 'blue' },
};

const SSH_STRICT_HOST_KEY_OPTIONS = [
  { value: 'accept-new', label: 'accept-new（首次自动接受新主机密钥）' },
  { value: 'yes', label: 'yes（严格校验，仅接受已知主机）' },
  { value: 'no', label: 'no（不校验，不推荐）' },
];

const MCP_TRANSPORT_OPTIONS = [
  { value: 'stdio', label: '本地 stdio（重点支持）' },
  { value: 'http', label: 'HTTP' },
  { value: 'sse', label: 'SSE' },
  { value: 'ssh_stdio', label: 'SSH 远程启动 stdio（次级）' },
];

const TOOL_IMPORT_POLICY_OPTIONS = [
  { value: 'skip', label: 'skip · 跳过已有' },
  { value: 'overwrite', label: 'overwrite · 覆盖已有' },
  { value: 'rename', label: 'rename · 自动重命名' },
];

function configToolText(value) {
  return value === null || value === undefined ? '' : String(value).trim();
}

function configToolJsonText(value) {
  try {
    const text = JSON.stringify(value, null, 2);
    return typeof text === 'string' ? text : '';
  } catch {
    return String(value);
  }
}

function configToolSchemaBits(schema) {
  if (!schema || typeof schema !== 'object' || Array.isArray(schema)) return [];
  const properties = schema.properties && typeof schema.properties === 'object' && !Array.isArray(schema.properties)
    ? schema.properties
    : null;
  const required = asArray(schema.required).map(configToolText).filter(Boolean);
  if (!properties) {
    return required.length ? [`必填字段：${required.join('、')}`] : [];
  }
  const entries = Object.entries(properties);
  if (!entries.length) {
    return required.length ? [`必填字段：${required.join('、')}`] : [];
  }
  return entries.map(([key, prop]) => {
    const bits = [key];
    if (required.includes(key)) bits.push('必填');
    if (prop && typeof prop === 'object' && !Array.isArray(prop)) {
      const type = configToolText(prop.type);
      if (type) bits.push(type);
      if (Array.isArray(prop.enum) && prop.enum.length) {
        bits.push(`枚举: ${prop.enum.map(configToolText).join(' / ')}`);
      }
    }
    return bits.join(' · ');
  });
}

function configToolNetworkMeta(network) {
  const raw = configToolText(network);
  const normalized = raw.toLowerCase();
  if (normalized === 'local') return { label: '本地工具', tone: 'green' };
  if (normalized === 'external') return { label: '外部服务', tone: 'amber' };
  return { label: raw || '未知网络', tone: 'gray' };
}

function toolSourceMeta(tool) {
  if (!tool) return { label: '未知', tone: 'gray' };
  if (tool.source === 'mcp') return { label: 'MCP', tone: 'blue' };
  if (tool.source === 'cli') {
    return tool.scope === 'remote'
      ? { label: '远程 CLI', tone: 'amber' }
      : { label: '本地 CLI', tone: 'cyan' };
  }
  return { label: '内置', tone: 'gray' };
}

function toolScopeMeta(scope) {
  return scope === 'remote'
    ? { label: 'remote 远程', tone: 'amber' }
    : { label: 'local 本地', tone: 'green' };
}

function parseToolCommandPlaceholders(command) {
  const text = configString(command);
  const fields = [];
  const seen = new Set();
  let error = '';
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === '{') {
      const end = text.indexOf('}', i + 1);
      if (end < 0) {
        error = '参数模板中存在未闭合的 {。';
        break;
      }
      const inner = text.slice(i + 1, end);
      if (inner.includes('{')) {
        error = '占位符内不能嵌套 {。';
        break;
      }
      if (!inner) {
        error = '占位符不能为空（不能使用 {}）。';
        break;
      }
      if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(inner)) {
        error = `占位符 {${inner}} 名称非法：仅支持字母、数字、下划线，且不能以数字开头。`;
        break;
      }
      if (inner === '_tool') {
        error = '占位符不能使用保留字段名 _tool。';
        break;
      }
      if (!seen.has(inner)) {
        seen.add(inner);
        fields.push(inner);
      }
      i = end;
    } else if (ch === '}') {
      error = '参数模板中存在未配对的 }。';
      break;
    }
  }
  return { fields, error };
}

function normalizeToolTags(raw) {
  if (Array.isArray(raw)) return raw.map(configToolText).filter(Boolean);
  if (typeof raw === 'string') {
    return raw.split(/[,，\n]+/).map((item) => item.trim()).filter(Boolean);
  }
  return [];
}

function normalizeConfigTool(raw) {
  const tool = raw && typeof raw === 'object' ? raw : {};
  let source = 'builtin';
  if (tool.source === 'cli' || tool.source === 'custom') source = 'cli';
  else if (tool.source === 'mcp') source = 'mcp';
  const scope = tool.scope === 'remote' ? 'remote' : 'local';
  const argsTemplate = configToolText(tool.args_template);
  const commandTemplate = configToolText(tool.command_template);
  const timeoutRaw = tool.timeout_secs;
  return {
    name: configToolText(tool.name),
    title: configToolText(tool.title),
    description: configToolText(tool.description),
    prompt_usage: configToolText(tool.prompt_usage),
    input_schema: tool.input_schema && typeof tool.input_schema === 'object' ? tool.input_schema : { type: 'object', properties: {} },
    requires_materials: tool.requires_materials === true,
    network: configToolText(tool.network) || (scope === 'remote' ? 'external' : 'local'),
    side_effects: asArray(tool.side_effects).map(configToolText).filter(Boolean),
    available: tool.available === true,
    reason: tool.reason === null || tool.reason === undefined ? '' : configToolText(tool.reason),
    enabled: tool.enabled !== false,
    source,
    scope,
    path: configToolText(tool.path),
    args_template: argsTemplate,
    ssh_host: configToolText(tool.ssh_host),
    use_sudo: tool.use_sudo === true,
    mcp_server: configToolText(tool.mcp_server),
    mcp_tool_name: configToolText(tool.mcp_tool_name || tool.mcp_tool),
    tags: normalizeToolTags(tool.tags),
    can_edit: tool.can_edit !== undefined ? tool.can_edit === true : source === 'cli',
    can_delete: tool.can_delete !== undefined ? tool.can_delete === true : source === 'cli',
    command_template: commandTemplate,
    timeout_secs: timeoutRaw === null || timeoutRaw === undefined || timeoutRaw === '' ? null : Number(timeoutRaw),
  };
}

function toolDisplayName(tool) {
  if (!tool) return '未命名工具';
  return configToolText(tool.title) || configToolText(tool.name) || '未命名工具';
}

function toolBusyKey(scope, action, id) {
  return `${scope}:${action}:${id || ''}`;
}

function isToolBusy(key) {
  const set = app.ui.config.toolBusy;
  if (!set || typeof set.has !== 'function') return false;
  return set.has(key);
}

function setToolBusy(key, busy) {
  const cfg = app.ui.config;
  if (!(cfg.toolBusy instanceof Set)) cfg.toolBusy = new Set();
  if (busy) cfg.toolBusy.add(key);
  else cfg.toolBusy.delete(key);
}

function configToolFilters() {
  const cfg = app.ui.config;
  if (!cfg.toolFilters || typeof cfg.toolFilters !== 'object') {
    cfg.toolFilters = { query: '', status: 'all', kind: 'all' };
  }
  if (typeof cfg.toolFilters.query !== 'string') cfg.toolFilters.query = '';
  if (!['all', 'enabled', 'disabled'].includes(cfg.toolFilters.status)) cfg.toolFilters.status = 'all';
  if (!['all', 'builtin', 'cli-local', 'cli-remote', 'mcp'].includes(cfg.toolFilters.kind)) cfg.toolFilters.kind = 'all';
  return cfg.toolFilters;
}

function filterConfigTools() {
  const cfg = app.ui.config;
  const filters = configToolFilters();
  const tools = asArray(cfg.tools);
  const query = configTrim(filters.query).toLowerCase();
  return tools.filter((tool) => {
    if (filters.status === 'enabled' && !tool.enabled) return false;
    if (filters.status === 'disabled' && tool.enabled) return false;
    if (filters.kind === 'builtin' && tool.source !== 'builtin') return false;
    if (filters.kind === 'cli-local' && !(tool.source === 'cli' && tool.scope !== 'remote')) return false;
    if (filters.kind === 'cli-remote' && !(tool.source === 'cli' && tool.scope === 'remote')) return false;
    if (filters.kind === 'mcp' && tool.source !== 'mcp') return false;
    if (!query) return true;
    const haystack = [
      tool.name,
      tool.title,
      tool.description,
      tool.path,
      tool.args_template,
      tool.command_template,
      tool.tags.join(' '),
      tool.mcp_server,
      tool.mcp_tool_name,
      tool.ssh_host,
      tool.source,
      tool.scope,
      tool.network,
    ].map(configToolText).join('\n').toLowerCase();
    return haystack.includes(query);
  });
}

function toolResponseErrorMessage(res, fallback) {
  const fb = fallback || '操作失败，请稍后重试。';
  if (!res) return fb;
  if (typeof res === 'string') return res.trim() || fb;
  if (res.error) {
    if (typeof res.error === 'string' && res.error.trim()) return res.error.trim();
    if (typeof res.error === 'object') {
      const msg = configToolText(res.error.message || res.error.detail || res.error.reason);
      if (msg) return msg;
    }
  }
  const alt = configToolText(res.message || res.detail || res.discovery_error || res.last_error);
  return alt || fb;
}

function toolSecretField(o) {
  const input = cfgInput({
    id: o.id,
    type: 'password',
    value: o.value || '',
    placeholder: o.placeholder || (o.configured ? '已配置，留空保持不变' : '未配置，可填写'),
    autocomplete: 'new-password',
    spellcheck: false,
    disabled: Boolean(o.disabled) || Boolean(o.clear),
    focusKey: o.id,
    ariaLabel: o.ariaLabel || o.label || '密码',
  });
  input.addEventListener('input', () => {
    if (o.onInput) o.onInput(input.value);
  });
  let clearBox = null;
  if (o.configured) {
    const clearId = `${o.id}-clear`;
    clearBox = h('input', { type: 'checkbox', id: clearId, checked: Boolean(o.clear), disabled: Boolean(o.disabled) });
    clearBox.addEventListener('change', () => {
      const checked = clearBox.checked;
      if (checked) {
        input.value = '';
        if (o.onInput) o.onInput('');
      }
      input.disabled = checked || Boolean(o.disabled);
      if (o.onClear) o.onClear(checked);
    });
  }
  const badge = o.configured
    ? badgeNode(o.configuredLabel || '已配置', 'green', { dot: true })
    : badgeNode(o.unconfiguredLabel || '未配置', 'gray', { dot: true });
  return h('div', { class: `field cfg-key-field${o.span ? ' ' + o.span : ''}` },
    h('label', { class: 'field-label', attrs: { for: o.id } }, o.label || '密码', badge),
    input,
    clearBox
      ? h('label', { class: 'check config-key-clear', attrs: { for: `${o.id}-clear` } },
          clearBox,
          h('span', { class: 'check-text' }, h('span', { text: o.clearLabel || '清除已保存的密码（保存后生效）' })),
        )
      : null,
    o.hint ? h('p', { class: 'field-hint', text: o.hint }) : null,
  );
}

function toolCheckCard(id, title, hint, checked, disabled, onChange) {
  const box = h('input', { type: 'checkbox', id, checked: Boolean(checked), disabled: Boolean(disabled) });
  box.addEventListener('change', () => { if (onChange) onChange(box.checked); });
  return h('label', { class: 'check check-card', attrs: { for: id } },
    box,
    h('span', { class: 'check-text' },
      h('strong', { text: title }),
      hint ? h('small', { text: hint }) : null,
    ),
  );
}

function toolTestResultNode(result) {
  if (!result) return null;
  if (result.state === 'running') {
    return h('div', { class: 'config-test-result is-running', attrs: { role: 'status', 'aria-live': 'polite' } },
      h('span', { class: 'config-test-running' },
        h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }),
        h('span', { text: '测试中…' }),
      ),
    );
  }
  if (result.state === 'ok') {
    return h('div', { class: 'config-test-result is-ok', attrs: { role: 'status', 'aria-live': 'polite' } },
      h('span', { class: 'config-test-ok' },
        badgeNode('测试通过', 'green', { dot: true }),
        result.message ? h('span', { class: 'config-test-detail', text: result.message }) : null,
      ),
    );
  }
  return h('div', { class: 'config-test-result is-error', attrs: { role: 'alert' } },
    h('span', { class: 'config-test-error' },
      badgeNode('测试失败', 'red', { dot: true }),
      h('span', { class: 'config-test-detail', text: result.message || '测试失败' }),
    ),
  );
}

/* ------------------------------ 工具列表 ------------------------------ */

function buildConfigToolsListPage() {
  const cfg = app.ui.config;
  const filters = configToolFilters();

  const searchInput = h('input', {
    id: 'config-tools-search',
    class: 'input cfg-tools-search-input',
    type: 'search',
    value: filters.query,
    placeholder: '搜索名称、描述、路径、参数模板、标签、MCP…',
    dataset: { focusKey: 'config-tools-search' },
    attrs: { autocomplete: 'off', 'aria-label': '搜索工具' },
  });
  searchInput.addEventListener('input', () => {
    filters.query = searchInput.value;
    renderConfigToolsList();
  });
  searchInput.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && searchInput.value) {
      event.preventDefault();
      event.stopPropagation();
      searchInput.value = '';
      filters.query = '';
      renderConfigToolsList();
    }
  });

  const statusSelect = cfgSelect({
    id: 'config-tools-status-filter',
    value: filters.status,
    focusKey: 'config-tools-status-filter',
    ariaLabel: '按启用状态筛选工具',
    options: [
      { value: 'all', label: '状态：全部' },
      { value: 'enabled', label: '状态：已启用' },
      { value: 'disabled', label: '状态：已禁用' },
    ],
  });
  statusSelect.classList.add('cfg-tools-filter-select');
  statusSelect.addEventListener('change', () => {
    filters.status = statusSelect.value;
    renderConfigToolsList();
  });

  const kindSelect = cfgSelect({
    id: 'config-tools-kind-filter',
    value: filters.kind,
    focusKey: 'config-tools-kind-filter',
    ariaLabel: '按工具类型筛选',
    options: [
      { value: 'all', label: '类型：全部' },
      { value: 'builtin', label: '类型：内置' },
      { value: 'cli-local', label: '类型：本地 CLI' },
      { value: 'cli-remote', label: '类型：远程 CLI' },
      { value: 'mcp', label: '类型：MCP' },
    ],
  });
  kindSelect.classList.add('cfg-tools-filter-select');
  kindSelect.addEventListener('change', () => {
    filters.kind = kindSelect.value;
    renderConfigToolsList();
  });

  const refreshBtn = buttonNode({
    label: '刷新',
    icon: 'refresh',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-tools-refresh-btn',
    ariaLabel: '刷新工具列表',
    title: '重新读取 /api/tools 并重新检测工具可用性',
    disabled: Boolean(cfg.toolsLoading),
    onClick: () => {
      if (app.ui.config.toolsLoading) return;
      void refreshConfigTools({ manual: true });
    },
  });
  refreshBtn.id = 'config-tools-refresh-btn';

  const addBtn = buttonNode({
    label: '添加 CLI 工具',
    icon: 'plus',
    cls: 'btn btn-primary btn-sm',
    focusKey: 'config-tool-add-btn',
    ariaLabel: '添加 CLI 工具',
    title: cfg.toolEditor ? '请先保存或取消当前工具编辑' : '添加本地或远程 CLI 工具',
    disabled: Boolean(cfg.toolEditor),
    onClick: () => {
      if (app.ui.config.toolEditor) return;
      openConfigToolEditorCreate();
    },
  });
  addBtn.id = 'config-tool-add-btn';

  const toolbar = h('div', { class: 'cfg-tools-toolbar' },
    h('div', { class: 'cfg-tools-search' },
      svgIcon('search', 'icon cfg-tools-search-icon'),
      searchInput,
    ),
    statusSelect,
    kindSelect,
    h('div', { class: 'cfg-tools-toolbar-right' }, refreshBtn, addBtn),
  );

  const listPane = h('div', { class: 'cfg-tools-list-pane', dataset: { scrollKey: 'tools-list' } },
    h('div', { class: 'config-tool-list cfg-tool-list', id: 'config-tools-content' }),
  );
  const editorPane = h('div', {
    class: 'cfg-tools-editor-pane',
    id: 'config-tools-editor',
    dataset: { scrollKey: 'tools-editor' },
    hidden: true,
  });
  const layout = h('div', {
    class: `cfg-tools-layout${cfg.toolEditor ? ' has-editor' : ''}`,
    id: 'config-tools-layout',
  }, listPane, editorPane);

  return h('div', { class: 'cfg-tools-page cfg-tools-list-page', id: 'config-tools-list-page' }, toolbar, layout);
}

function updateConfigToolsToolbar() {
  const cfg = app.ui.config;
  const addBtn = byId('config-tool-add-btn');
  if (addBtn) {
    const disabled = Boolean(cfg.toolEditor);
    setBaseDisabled(addBtn, disabled);
    addBtn.classList.toggle('is-disabled', disabled);
    addBtn.title = disabled ? '请先保存或取消当前工具编辑' : '添加本地或远程 CLI 工具';
  }
  const refreshBtn = byId('config-tools-refresh-btn');
  if (refreshBtn) {
    const loading = Boolean(cfg.toolsLoading);
    setBaseDisabled(refreshBtn, loading);
    refreshBtn.classList.toggle('is-busy', loading);
    refreshBtn.setAttribute('aria-busy', loading ? 'true' : 'false');
    refreshBtn.title = loading ? '正在刷新工具列表…' : '重新读取 /api/tools 并重新检测工具可用性';
  }
}

function buildConfigToolCard(tool) {
  const cfg = app.ui.config;
  const name = configToolText(tool.name);
  const title = toolDisplayName(tool);
  const description = configToolText(tool.description);
  const enabled = tool.enabled !== false;
  const available = enabled && tool.available === true;
  const reasonText = configToolText(tool.reason) || (!enabled ? '工具已禁用，可在右上角重新启用。' : (!tool.available ? '当前配置下不可用。' : ''));
  const isCli = tool.source === 'cli';
  const isMcp = tool.source === 'mcp';
  const sourceMeta = toolSourceMeta(tool);
  const scopeMeta = toolScopeMeta(tool.scope);
  const editorOpen = Boolean(cfg.toolEditor);
  const editingThis = Boolean(cfg.toolEditor && cfg.toolEditor.mode === 'edit' && cfg.toolEditor.originalName === name);
  const toggleBusy = isToolBusy(toolBusyKey('tool', 'toggle', name));
  const deleteBusy = isToolBusy(toolBusyKey('tool', 'delete', name));
  const networkMeta = configToolNetworkMeta(tool.network);
  const effects = asArray(tool.side_effects);
  const schemaBits = configToolSchemaBits(tool.input_schema);
  const argsTemplate = tool.args_template || (isCli ? tool.command_template : '');
  const placeholders = parseToolCommandPlaceholders(argsTemplate || '');
  const openDetails = cfg.toolDetailsOpen instanceof Set && cfg.toolDetailsOpen.has(name);

  const statusBadge = available
    ? badgeNode('可用', 'green', { dot: true })
    : enabled
      ? badgeNode('不可用', 'red', { dot: true })
      : badgeNode('已禁用', 'amber', { dot: true });

  const toggleDisabled = toggleBusy || editingThis;
  const toggleTitle = toggleBusy
    ? '正在更新工具状态…'
    : editingThis
      ? '请先保存或取消当前编辑'
      : (enabled ? '点击禁用该工具' : '点击启用该工具');
  const switchLabel = toggleBusy ? '处理中…' : (enabled ? '已启用' : '已禁用');
  const switchBtn = h('button', {
    type: 'button',
    id: `config-tool-toggle-${name}`,
    class: `cfg-switch${enabled ? ' is-on' : ''}${toggleBusy ? ' is-busy' : ''}`,
    role: 'switch',
    dataset: { focusKey: `config-tool-toggle-${name}` },
    disabled: toggleDisabled,
    attrs: {
      'aria-checked': enabled ? 'true' : 'false',
      'aria-label': `${enabled ? '禁用' : '启用'}工具 ${title}`,
      title: toggleTitle,
    },
  },
    h('span', { class: 'cfg-switch-track', attrs: { 'aria-hidden': 'true' } }, h('span', { class: 'cfg-switch-knob' })),
    h('span', { class: 'cfg-switch-label', text: switchLabel }),
  );
  switchBtn.addEventListener('click', () => {
    if (toggleBusy || editingThis) return;
    void toggleConfigTool(tool, !enabled);
  });

  const actionBits = [switchBtn];
  if (isCli && tool.can_edit) {
    const editBtn = buttonNode({
      label: '编辑',
      icon: 'edit',
      cls: 'btn btn-ghost btn-sm',
      focusKey: `config-tool-edit-${name}`,
      disabled: editorOpen,
      reason: editorOpen ? '请先保存或取消当前工具编辑' : '',
      ariaLabel: `编辑工具 ${title}`,
      title: editorOpen ? '请先保存或取消当前工具编辑' : '编辑 CLI 工具',
      onClick: () => openConfigToolEditorEdit(tool),
    });
    editBtn.id = `config-tool-edit-${name}`;
    actionBits.push(editBtn);
  }
  if (isCli && tool.can_delete) {
    const deleteBtn = buildConfigDeleteButton({
      label: '删除',
      id: `config-tool-delete-${name}`,
      focusKey: `config-tool-delete-${name}`,
      ariaLabel: `删除 CLI 工具 ${title}`,
      title: deleteBusy ? '正在删除…' : (editorOpen ? '请先保存或取消当前工具编辑' : '删除 CLI 工具'),
      disabled: deleteBusy || editorOpen,
      onClick: () => requestDeleteConfigTool(tool),
    });
    actionBits.push(deleteBtn);
  }

  const tags = [
    tool.requires_materials ? badgeNode('依赖附件', 'blue', { dot: true }) : badgeNode('无需附件', 'gray', { dot: true }),
    badgeNode(networkMeta.label, networkMeta.tone, { dot: true }),
  ];
  if (tool.use_sudo) tags.push(badgeNode('sudo 提权', 'amber', { dot: true }));
  if (tool.timeout_secs !== null && Number.isFinite(Number(tool.timeout_secs))) {
    tags.push(badgeNode(`超时 ${Number(tool.timeout_secs)}s`, 'gray'));
  }
  if (tool.ssh_host) tags.push(badgeNode(`SSH ${tool.ssh_host}`, 'amber'));
  if (isMcp && tool.mcp_server) tags.push(badgeNode(`MCP ${tool.mcp_server}`, 'blue'));
  if (effects.length) tags.push(badgeNode(`有副作用 · ${effects.length}`, 'violet', { dot: true, title: effects.join('；') }));
  else tags.push(badgeNode('无副作用', 'gray'));
  for (const tag of asArray(tool.tags)) tags.push(badgeNode(`#${tag}`, 'gray'));

  const detailBlocks = [];
  if (tool.path) {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: '可执行文件路径 path' }),
      h('pre', { class: 'cfg-pre mono', text: tool.path }),
    ));
  }
  if (argsTemplate) {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: tool.args_template ? '参数模板 args_template' : '命令模板 command_template' }),
      h('pre', { class: 'cfg-pre mono', text: argsTemplate }),
      placeholders.error
        ? h('span', { class: 'cfg-placeholder-note', text: placeholders.error })
        : (placeholders.fields.length
          ? h('div', { class: 'cfg-placeholder-preview' },
              h('span', { class: 'cfg-placeholder-label', text: '占位符参数' }),
              placeholders.fields.map((field) => h('code', { class: 'cfg-chip mono', text: `{${field}}` })),
              h('span', { class: 'cfg-placeholder-note', text: '运行时自动注入并做 shell 单引号转义。' }),
            )
          : h('span', { class: 'cfg-placeholder-note', text: '该参数模板没有占位符参数。' })),
    ));
  }
  if (isMcp) {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: 'MCP 来源' }),
      h('div', { class: 'cfg-tool-schema' },
        h('span', { class: 'cfg-tool-schema-item mono', text: `server: ${tool.mcp_server || '（未提供）'}` }),
        h('span', { class: 'cfg-tool-schema-item mono', text: `tool: ${tool.mcp_tool_name || name}` }),
      ),
    ));
  } else if (isCli) {
    const cliBits = [];
    cliBits.push(`scope: ${tool.scope}`);
    if (tool.ssh_host) cliBits.push(`ssh_host: ${tool.ssh_host}`);
    if (tool.use_sudo) cliBits.push('use_sudo: true');
    if (tool.tags.length) cliBits.push(`tags: ${tool.tags.join(', ')}`);
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: 'CLI 执行信息' }),
      h('div', { class: 'cfg-tool-schema' }, cliBits.map((bit) => h('span', { class: 'cfg-tool-schema-item mono', text: bit }))),
    ));
  }
  if (tool.prompt_usage) {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: 'prompt_usage' }),
      h('pre', { class: 'cfg-pre', text: tool.prompt_usage }),
    ));
  }
  detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
    h('span', { class: 'cfg-tool-label', text: '输入参数 input_schema' }),
    schemaBits.length
      ? h('div', { class: 'cfg-tool-schema' }, schemaBits.map((bit) => h('span', { class: 'cfg-tool-schema-item mono', text: bit })))
      : h('span', { class: 'cfg-tool-muted', text: '未声明输入字段' }),
  ));
  const schemaText = tool.input_schema ? configToolJsonText(tool.input_schema) : '';
  if (schemaText) {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: 'JSON Schema' }),
      h('pre', { class: 'cfg-pre mono', text: schemaText }),
    ));
  }
  if (effects.length) {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: '副作用 side_effects' }),
      h('div', { class: 'cfg-tool-effects' }, effects.map((effect) => h('span', { class: 'cfg-tool-effect', text: effect }))),
    ));
  }

  const detailsNode = h('details', {
    class: 'cfg-tool-details',
    open: openDetails,
    dataset: { toolDetails: name },
    on: {
      toggle: (event) => {
        const target = event.currentTarget;
        if (!(app.ui.config.toolDetailsOpen instanceof Set)) app.ui.config.toolDetailsOpen = new Set();
        if (target.open) app.ui.config.toolDetailsOpen.add(name);
        else app.ui.config.toolDetailsOpen.delete(name);
      },
    },
  },
    h('summary', null,
      svgIcon('chevron-right', 'icon chev'),
      h('span', { text: isMcp ? 'MCP 详情 / 输入参数 / Schema' : '路径 / 参数模板 / 输入参数 / Schema' }),
      isMcp
        ? h('span', { class: 'cfg-tool-muted', text: 'MCP 工具仅支持启用 / 禁用' })
        : (isCli ? h('span', { class: 'cfg-tool-muted', text: 'CLI 工具可编辑参数模板' }) : h('span', { class: 'cfg-tool-muted', text: '内置工具仅支持启用 / 禁用' })),
    ),
    h('div', { class: 'cfg-tool-details-body' }, detailBlocks),
  );

  return h('article', {
    class: `cfg-tool-card${enabled ? '' : ' is-disabled'}${available ? '' : ' is-unavailable'}`,
    dataset: { configTool: name || 'tool', toolSource: tool.source },
  },
    h('div', { class: 'cfg-tool-head' },
      h('div', { class: 'cfg-tool-title-wrap' },
        h('span', { class: 'cfg-tool-title', text: title }),
        h('code', { class: 'cfg-tool-name mono', text: name }),
        badgeNode(sourceMeta.label, sourceMeta.tone, { dot: true }),
        badgeNode(scopeMeta.label, scopeMeta.tone),
        statusBadge,
      ),
      h('div', { class: 'cfg-tool-actions' }, actionBits),
    ),
    description ? h('p', { class: 'cfg-tool-desc', text: description }) : null,
    h('div', { class: 'cfg-tool-tags' }, tags),
    !available ? h('p', { class: 'cfg-tool-reason' },
      svgIcon('alert-triangle'),
      h('span', { text: reasonText }),
    ) : null,
    detailsNode,
  );
}

function renderConfigToolsList(opts) {
  const container = byId('config-tools-content');
  if (!container) return;
  const cfg = app.ui.config;
  const options = opts || {};
  let focusKey = options.focusKey || null;
  if (!focusKey && document.activeElement && container.contains(document.activeElement)) {
    focusKey = document.activeElement.getAttribute('data-focus-key');
  }

  const frag = document.createDocumentFragment();
  const filters = configToolFilters();
  const filterActive = Boolean(configTrim(filters.query)) || filters.status !== 'all' || filters.kind !== 'all';

  if (cfg.toolsLoading && !Array.isArray(cfg.tools)) {
    frag.appendChild(h('div', { class: 'cfg-tools-state', attrs: { role: 'status' } },
      h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }),
      h('span', { text: '正在读取工具列表…' }),
    ));
  } else if (cfg.toolsError && !Array.isArray(cfg.tools)) {
    const message = cfg.toolsError && cfg.toolsError.message ? String(cfg.toolsError.message) : '无法读取工具列表，请稍后重试。';
    const retry = buttonNode({
      label: '重新读取',
      icon: 'refresh',
      cls: 'btn btn-ghost btn-sm',
      focusKey: 'config-tools-retry',
      onClick: () => { void loadConfigTools({ reset: true }); },
    });
    retry.id = 'config-tools-retry';
    frag.appendChild(h('div', { class: 'cfg-tools-state cfg-tools-error', attrs: { role: 'alert' } },
      svgIcon('alert-triangle'),
      h('div', { class: 'cfg-tools-error-body' },
        h('p', { class: 'cfg-tools-error-text', text: message }),
        h('p', { class: 'field-hint', text: '工具列表读取失败不影响其他配置的编辑与保存；可重新读取。' }),
        h('div', { class: 'cfg-tools-error-actions' }, retry),
      ),
    ));
  } else if (!Array.isArray(cfg.tools)) {
    frag.appendChild(h('div', { class: 'cfg-tools-state' },
      h('span', { text: '尚未读取工具列表。' }),
    ));
  } else {
    const tools = cfg.tools;
    const filtered = filterConfigTools();
    if (!tools.length) {
      const addBtn = buttonNode({
        label: '添加 CLI 工具',
        icon: 'plus',
        cls: 'btn btn-primary btn-sm',
        focusKey: 'config-tools-empty-add',
        disabled: Boolean(cfg.toolEditor),
        onClick: () => openConfigToolEditorCreate(),
      });
      frag.appendChild(h('div', { class: 'cfg-empty cfg-empty-sm' },
        h('span', { class: 'cfg-empty-icon' }, svgIcon('terminal')),
        h('strong', { text: '暂无工具' }),
        h('p', { text: '还没有注册任何工具。可以添加一个本地 / 远程 CLI 工具，或在 MCP 服务子页连接 MCP 服务。' }),
        addBtn,
      ));
    } else {
      const activeBits = [];
      if (configTrim(filters.query)) activeBits.push(`关键词「${configTrim(filters.query)}」`);
      if (filters.status === 'enabled') activeBits.push('仅已启用');
      if (filters.status === 'disabled') activeBits.push('仅已禁用');
      if (filters.kind !== 'all') {
        const kindLabel = { builtin: '内置', 'cli-local': '本地 CLI', 'cli-remote': '远程 CLI', mcp: 'MCP' }[filters.kind];
        activeBits.push(`类型：${kindLabel}`);
      }
      const clearFilters = () => {
        const cfgNow = app.ui.config;
        cfgNow.toolFilters = { query: '', status: 'all', kind: 'all' };
        renderConfigToolsSubpage({ focusKey: 'config-tools-search', reset: true });
      };
      frag.appendChild(h('div', { class: 'cfg-tools-summary' },
        h('span', {
          text: filterActive
            ? `显示 ${filtered.length} / ${tools.length} 个工具 · ${activeBits.join(' · ')}`
            : `共 ${tools.length} 个工具`,
        }),
        filterActive
          ? buttonNode({
              label: '清除筛选',
              cls: 'btn btn-ghost btn-sm',
              focusKey: 'config-tools-clear-filters',
              onClick: clearFilters,
            })
          : null,
        cfg.toolsLoading ? h('span', { class: 'cfg-tools-refreshing' }, h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), h('span', { text: '刷新中…' })) : null,
      ));
      if (!filtered.length) {
        const clearBtn = buttonNode({
          label: '清除筛选',
          icon: 'x',
          cls: 'btn btn-ghost btn-sm',
          focusKey: 'config-tools-empty-clear',
          onClick: clearFilters,
        });
        frag.appendChild(h('div', { class: 'cfg-empty cfg-empty-sm' },
          h('span', { class: 'cfg-empty-icon' }, svgIcon('search')),
          h('strong', { text: '没有匹配的工具' }),
          h('p', { text: '没有工具符合当前搜索词与筛选条件。可以调整关键词、切换筛选，或清除筛选查看全部工具。' }),
          clearBtn,
        ));
      } else {
        frag.appendChild(h('div', { class: 'cfg-tool-list' }, filtered.map(buildConfigToolCard)));
      }
    }
  }

  container.replaceChildren(frag);
  if (focusKey) {
    const target = findByFocusKey(container, focusKey);
    if (target && !target.disabled) {
      try {
        target.focus({ preventScroll: true });
        if (typeof target.scrollIntoView === 'function') target.scrollIntoView({ block: 'nearest' });
      } catch { /* ignore */ }
    }
  }
  updateConfigToolsToolbar();
}

async function refreshConfigTools(opts) {
  const cfg = app.ui.config;
  const options = opts || {};
  if (cfg.toolsLoading) return;
  try {
    await api.refreshTools();
  } catch (err) {
    // Older or partial backends may not expose a dedicated refresh endpoint.
    if (!err || (err.status !== 404 && err.status !== 405)) {
      toastError('刷新工具列表失败', err && err.message ? String(err.message) : '请稍后重试。');
      return;
    }
  }
  await loadConfigTools({ keep: true, silent: !options.manual, manual: options.manual === true });
  if (Array.isArray(app.ui.config.mcpServers)) {
    void loadMcpServers({ keep: true, silent: true });
  }
}

async function toggleConfigTool(tool, nextEnabled) {
  const cfg = app.ui.config;
  if (!tool || !tool.name) return;
  const name = tool.name;
  const key = toolBusyKey('tool', 'toggle', name);
  if (isToolBusy(key)) return;
  setToolBusy(key, true);
  renderConfigToolsList({ focusKey: `config-tool-toggle-${name}` });
  try {
    const res = await api.updateTool(name, { enabled: nextEnabled });
    if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认工具状态已更新。'));
    const updated = res && res.tool ? normalizeConfigTool(res.tool) : null;
    cfg.tools = asArray(cfg.tools).map((item) => {
      if (item.name !== name) return item;
      if (updated) return updated;
      return {
        ...item,
        enabled: nextEnabled,
        available: nextEnabled ? item.available : false,
        reason: nextEnabled ? item.reason : '工具已禁用',
      };
    });
    setToolBusy(key, false);
    const display = toolDisplayName(updated || tool);
    toastSuccess(nextEnabled ? '工具已启用' : '工具已禁用', `${display} 已${nextEnabled ? '启用' : '禁用'}并立即生效。`);
    renderConfigTabs();
    renderConfigToolsSubpage({ focusKey: `config-tool-toggle-${name}` });
    void loadConfigTools({ keep: true, silent: true });
  } catch (err) {
    setToolBusy(key, false);
    renderConfigToolsList({ focusKey: `config-tool-toggle-${name}` });
    toastError('切换工具状态失败', err && err.message ? String(err.message) : '请稍后重试。');
  }
}

function requestDeleteConfigTool(tool) {
  if (!tool || tool.source !== 'cli' || !tool.can_delete) return;
  const name = tool.name;
  const key = toolBusyKey('tool', 'delete', name);
  if (!name || isToolBusy(key)) return;
  if (app.ui.config.toolEditor) {
    toastWarn('请先结束当前工具编辑', '保存或取消右侧的工具编辑后再删除。');
    return;
  }
  const display = toolDisplayName(tool);
  openConfigConfirm({
    title: '删除 CLI 工具',
    message: `确定删除 CLI 工具「${display}」(${name}) 吗？`,
    detail: '此操作立即生效且不可撤销；之后 Workflow 将不再看到该工具。',
    confirmLabel: '删除工具',
    tone: 'danger',
    errorTitle: '删除工具失败',
    onConfirm: async () => {
      const cfg = app.ui.config;
      setToolBusy(key, true);
      try {
        const res = await api.deleteTool(name);
        if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认工具已删除。'));
        cfg.tools = asArray(cfg.tools).filter((item) => item.name !== name);
        if (cfg.toolDetailsOpen instanceof Set) cfg.toolDetailsOpen.delete(name);
        if (cfg.toolEditor && cfg.toolEditor.originalName === name) {
          cfg.toolEditor = null;
        }
        toastSuccess('工具已删除', `${display} 已从工具层移除。`);
        renderConfigTabs();
        renderConfigToolsSubpage({ focusKey: 'config-tool-add-btn' });
        void loadConfigTools({ keep: true, silent: true });
        void loadSshHosts({ keep: true, silent: true });
      } finally {
        setToolBusy(key, false);
      }
    },
  });
}
/* ------------------------------ CLI 工具编辑器 ------------------------------ */

function buildToolPlaceholderPreview(template) {
  const parsed = parseToolCommandPlaceholders(template);
  if (parsed.error) {
    return h('div', { class: 'cfg-placeholder-preview is-error', attrs: { role: 'status' } },
      svgIcon('alert-triangle'),
      h('span', { text: parsed.error }),
    );
  }
  if (!parsed.fields.length) {
    return h('div', { class: 'cfg-placeholder-preview' },
      h('span', { class: 'cfg-placeholder-note', text: '未检测到 {field} 占位符；命令将按参数模板原样执行。' }),
    );
  }
  return h('div', { class: 'cfg-placeholder-preview' },
    h('span', { class: 'cfg-placeholder-label', text: '检测到占位符' }),
    parsed.fields.map((field) => h('code', { class: 'cfg-chip mono', text: `{${field}}` })),
    h('span', { class: 'cfg-placeholder-note', text: '这些占位符会成为输入参数，并在执行时进行 shell 单引号转义。' }),
  );
}

function updateToolEditorPlaceholderPreview() {
  const cfg = app.ui.config;
  const editor = cfg.toolEditor;
  const container = byId('config-tool-placeholders');
  if (!editor || !container) return;
  container.replaceChildren(buildToolPlaceholderPreview(editor.args_template));
}

function clearToolEditorInlineError() {
  const cfg = app.ui.config;
  const editor = cfg.toolEditor;
  if (!editor) return;
  editor.error = null;
  const errEl = byId('config-tool-editor-error');
  if (errEl) {
    errEl.hidden = true;
    errEl.textContent = '';
  }
}

function ensureSshHostsForEditor() {
  const cfg = app.ui.config;
  if (!cfg.sshLoaded && !cfg.sshLoading) {
    void loadSshHosts({ silent: true, keep: Array.isArray(cfg.sshHosts) });
  }
}

function openConfigToolEditorCreate() {
  const cfg = app.ui.config;
  if (cfg.toolEditor) return;
  cfg.toolEditor = {
    mode: 'create',
    originalName: '',
    name: '',
    title: '',
    description: '',
    scope: 'local',
    path: '',
    args_template: '',
    ssh_host: '',
    use_sudo: false,
    prompt_usage: '',
    timeout_secs: '60',
    requires_materials: true,
    enabled: true,
    tags: '',
    available: false,
    reason: '',
    error: null,
    saving: false,
  };
  clearConfigModalError();
  ensureSshHostsForEditor();
  renderConfigToolsSubpage({ focusKey: 'config-tool-name' });
}

function openConfigToolEditorEdit(tool) {
  const cfg = app.ui.config;
  if (cfg.toolEditor || !tool) return;
  cfg.toolEditor = {
    mode: 'edit',
    originalName: tool.name,
    name: tool.name,
    title: tool.title || '',
    description: tool.description || '',
    scope: tool.scope === 'remote' ? 'remote' : 'local',
    path: tool.path || '',
    args_template: tool.args_template || tool.command_template || '',
    ssh_host: tool.ssh_host || '',
    use_sudo: tool.use_sudo === true,
    prompt_usage: tool.prompt_usage || '',
    timeout_secs: tool.timeout_secs === null || tool.timeout_secs === undefined ? '60' : String(tool.timeout_secs),
    requires_materials: tool.requires_materials === true,
    enabled: tool.enabled !== false,
    tags: asArray(tool.tags).join(', '),
    available: tool.available === true,
    reason: tool.reason || '',
    error: null,
    saving: false,
  };
  clearConfigModalError();
  ensureSshHostsForEditor();
  renderConfigToolsSubpage({ focusKey: 'config-tool-title' });
}

function closeConfigToolEditor() {
  const cfg = app.ui.config;
  if (!cfg.toolEditor || cfg.toolEditor.saving) return;
  cfg.toolEditor = null;
  clearConfigModalError();
  renderConfigToolsSubpage({ focusKey: 'config-tool-add-btn' });
}

function parseToolTags(raw) {
  return Array.from(new Set(
    configString(raw)
      .split(/[,，\n]+/)
      .map((item) => item.trim())
      .filter(Boolean),
  ));
}

function collectConfigToolEditorBody(editor, existingTools) {
  const mode = editor.mode;
  const name = configTrim(editor.name);
  if (mode === 'create') {
    if (!name) configValidationFail('工具 ID（name）不能为空。', 'config-tool-name');
    if (!/^[a-z][a-z0-9_-]{0,47}$/.test(name)) {
      configValidationFail('工具 ID 非法：需以小写字母开头，仅含小写字母、数字、下划线或连字符，最多 48 个字符。', 'config-tool-name');
    }
    if (name.startsWith('mcp__')) {
      configValidationFail('工具 ID 不能以 mcp__ 开头（该前缀保留给 MCP 工具）。', 'config-tool-name');
    }
    if (asArray(existingTools).some((tool) => configToolText(tool.name).toLowerCase() === name.toLowerCase())) {
      configValidationFail(`工具 ID「${name}」已存在，请使用唯一名称。`, 'config-tool-name');
    }
  }
  const title = configTrim(editor.title);
  if (!title) configValidationFail('显示名称 title 不能为空。', 'config-tool-title');
  if (Array.from(title).length > 100) configValidationFail('显示名称 title 过长：最多 100 个字符。', 'config-tool-title');
  const description = configTrim(editor.description);
  if (!description) configValidationFail('描述 description 不能为空。', 'config-tool-description');
  if (Array.from(description).length > 1000) configValidationFail('描述 description 过长：最多 1000 个字符。', 'config-tool-description');

  const scope = editor.scope === 'remote' ? 'remote' : 'local';
  const path = configTrim(editor.path);
  if (!path) configValidationFail('可执行文件路径 path 不能为空。', 'config-tool-path');
  const argsTemplate = configTrim(editor.args_template);
  const parsed = parseToolCommandPlaceholders(argsTemplate);
  if (parsed.error) configValidationFail(parsed.error, 'config-tool-args-template');

  let sshHost = '';
  if (scope === 'remote') {
    sshHost = configTrim(editor.ssh_host);
    if (!sshHost) configValidationFail('远程工具（scope=remote）必须选择 SSH 主机。', 'config-tool-ssh-host');
  }

  const timeoutSecs = configReadNumber(configTrim(editor.timeout_secs), '超时时间 timeout_secs', 'config-tool-timeout', { integer: true, min: 1, max: 600 });
  const promptUsage = configTrim(editor.prompt_usage);
  if (Array.from(promptUsage).length > 4000) configValidationFail('prompt_usage 过长：最多 4000 个字符。', 'config-tool-prompt-usage');
  const tags = parseToolTags(editor.tags);
  if (tags.length > 20) configValidationFail('tags 最多允许 20 个。', 'config-tool-tags');
  for (const tag of tags) {
    if (Array.from(tag).length > 50) configValidationFail(`tag 过长：${tag}（最多 50 个字符）。`, 'config-tool-tags');
  }

  const body = {
    title,
    description,
    scope,
    path,
    args_template: argsTemplate,
    ssh_host: scope === 'remote' ? sshHost : null,
    use_sudo: Boolean(editor.use_sudo),
    prompt_usage: promptUsage || null,
    timeout_secs: timeoutSecs,
    requires_materials: Boolean(editor.requires_materials),
    enabled: Boolean(editor.enabled),
    tags,
  };
  if (mode === 'create') body.name = name;
  return body;
}

async function saveConfigToolEditor() {
  const cfg = app.ui.config;
  const editor = cfg.toolEditor;
  if (!editor || editor.saving) return;
  let body;
  try {
    body = collectConfigToolEditorBody(editor, cfg.tools);
  } catch (err) {
    const message = err && err.message ? String(err.message) : '工具校验失败，请检查输入。';
    editor.error = message;
    renderConfigToolsSubpage({ focusKey: err && err.focusKey ? err.focusKey : 'config-tool-editor-save' });
    toastWarn('工具校验失败', message);
    return;
  }
  editor.error = null;
  editor.saving = true;
  renderConfigToolsSubpage({ focusKey: 'config-tool-editor-save' });
  try {
    const res = editor.mode === 'create'
      ? await api.createTool(body)
      : await api.updateTool(editor.originalName, body);
    if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认 CLI 工具已保存。'));
    const returned = res && res.tool ? normalizeConfigTool(res.tool) : null;
    const savedName = returned ? returned.name : (editor.mode === 'create' ? body.name : editor.originalName);
    if (returned) {
      const list = asArray(cfg.tools).slice();
      const idx = list.findIndex((item) => item.name === savedName);
      if (idx >= 0) list[idx] = returned;
      else list.push(returned);
      cfg.tools = list;
    }
    const wasCreate = editor.mode === 'create';
    cfg.toolEditor = null;
    toastSuccess(wasCreate ? 'CLI 工具已添加' : 'CLI 工具已更新', `${returned ? toolDisplayName(returned) : body.title} 已保存并立即生效。`);
    renderConfigTabs();
    renderConfigToolsSubpage({ focusKey: wasCreate ? `config-tool-toggle-${savedName}` : `config-tool-edit-${savedName}` });
    await Promise.all([
      loadConfigTools({ keep: true, silent: true }),
      loadSshHosts({ keep: true, silent: true }),
    ]);
  } catch (err) {
    editor.saving = false;
    editor.error = err && err.message ? String(err.message) : '工具保存失败，请稍后重试。';
    renderConfigToolsSubpage({ focusKey: 'config-tool-editor-save' });
    toastError('保存 CLI 工具失败', editor.error);
  }
}

function renderConfigToolsEditor() {
  const cfg = app.ui.config;
  const container = byId('config-tools-editor');
  const layout = byId('config-tools-layout');
  if (!container || !layout) return;
  const editor = cfg.toolEditor;
  if (!editor) {
    container.hidden = true;
    layout.classList.remove('has-editor');
    clearNode(container);
    updateConfigToolsToolbar();
    return;
  }
  container.hidden = false;
  layout.classList.add('has-editor');

  const mode = editor.mode;
  const saving = Boolean(editor.saving);
  const isEdit = mode === 'edit';
  const clearError = () => { clearToolEditorInlineError(); };

  const nameInput = cfgInput({
    id: 'config-tool-name',
    value: editor.name,
    placeholder: '如 sqlmap（小写字母、数字、下划线、连字符，≤48 字符）',
    maxlength: 48,
    disabled: saving,
    readOnly: isEdit,
    focusKey: 'config-tool-name',
    ariaLabel: '工具 ID name',
  });
  if (isEdit) nameInput.classList.add('cfg-readonly-input');
  nameInput.addEventListener('input', () => {
    if (isEdit) return;
    editor.name = nameInput.value;
    clearError();
  });

  const titleInput = cfgInput({
    id: 'config-tool-title',
    value: editor.title,
    placeholder: '显示在工具列表与 Workflow 提示中的名称',
    maxlength: 100,
    disabled: saving,
    focusKey: 'config-tool-title',
  });
  titleInput.addEventListener('input', () => { editor.title = titleInput.value; clearError(); });

  const descriptionInput = cfgTextarea({
    id: 'config-tool-description',
    value: editor.description,
    rows: 3,
    maxlength: 1000,
    disabled: saving,
    placeholder: '说明这个工具做什么、何时使用、输出什么…',
    focusKey: 'config-tool-description',
  });
  descriptionInput.addEventListener('input', () => { editor.description = descriptionInput.value; clearError(); });

  const scopeSelect = cfgSelect({
    id: 'config-tool-scope',
    value: editor.scope,
    disabled: saving,
    focusKey: 'config-tool-scope',
    ariaLabel: '工具作用域 scope',
    options: [
      { value: 'local', label: 'local · 本地工具' },
      { value: 'remote', label: 'remote · 远程工具（通过 SSH 驱动）' },
    ],
  });
  scopeSelect.addEventListener('change', () => {
    editor.scope = scopeSelect.value === 'remote' ? 'remote' : 'local';
    if (editor.scope === 'remote') ensureSshHostsForEditor();
    clearError();
    renderConfigToolsSubpage({ focusKey: 'config-tool-scope' });
  });

  const pathInput = cfgInput({
    id: 'config-tool-path',
    value: editor.path,
    placeholder: editor.scope === 'remote' ? '远程主机上的路径，如 /usr/bin/sqlmap' : '如 /usr/bin/sqlmap、/usr/bin/python3',
    className: 'mono',
    maxlength: 2000,
    spellcheck: false,
    disabled: saving,
    focusKey: 'config-tool-path',
  });
  pathInput.addEventListener('input', () => { editor.path = pathInput.value; clearError(); });

  const argsInput = cfgTextarea({
    id: 'config-tool-args-template',
    value: editor.args_template,
    rows: 3,
    maxlength: 4000,
    className: 'mono',
    spellcheck: false,
    disabled: saving,
    placeholder: '可选，如 -u {url} --batch 或 /path/script.py {arg}',
    focusKey: 'config-tool-args-template',
  });
  argsInput.addEventListener('input', () => {
    editor.args_template = argsInput.value;
    updateToolEditorPlaceholderPreview();
    clearError();
  });

  const placeholderPreview = h('div', { id: 'config-tool-placeholders', class: 'cfg-placeholder-host' },
    buildToolPlaceholderPreview(editor.args_template));

  const sshHosts = asArray(cfg.sshHosts);
  const sshOptions = [{ value: '', label: cfg.sshLoading ? '正在读取 SSH 主机…' : '（请选择 SSH 主机）' }]
    .concat(sshHosts.map((host) => ({
      value: host.id,
      label: `${host.title && host.title !== host.id ? `${host.title} · ` : ''}${host.id} (${host.user || '?'}@${host.host || '?'}:${host.port || 22})`,
    })));
  const sshSelect = cfgSelect({
    id: 'config-tool-ssh-host',
    value: editor.ssh_host || '',
    disabled: saving,
    focusKey: 'config-tool-ssh-host',
    ariaLabel: 'SSH 主机',
    options: sshOptions,
  });
  sshSelect.addEventListener('change', () => {
    editor.ssh_host = sshSelect.value;
    clearError();
  });
  const remoteField = h('div', { class: 'field', id: 'config-tool-remote-field', hidden: editor.scope !== 'remote' },
    h('label', { class: 'field-label', attrs: { for: 'config-tool-ssh-host' } }, 'SSH 主机 ssh_host', h('span', { class: 'req', text: '*' })),
    sshSelect,
    !cfg.sshLoaded && !cfg.sshLoading
      ? h('p', { class: 'field-hint', text: '正在读取 SSH 主机列表…' })
      : (sshHosts.length
        ? h('p', { class: 'field-hint', text: '远程 CLI 工具会在所选 SSH 主机上执行。' })
        : h('div', { class: 'cfg-tool-remote-empty' },
            h('p', { class: 'field-hint', text: '尚未配置 SSH 主机，请先到「SSH 主机」子页添加。' }),
            buttonNode({
              label: '前往 SSH 主机',
              cls: 'btn btn-ghost btn-sm',
              focusKey: 'config-tool-goto-ssh',
              onClick: () => selectToolsSubtab('ssh'),
            }),
          )),
  );

  const promptUsageInput = cfgTextarea({
    id: 'config-tool-prompt-usage',
    value: editor.prompt_usage,
    rows: 2,
    maxlength: 4000,
    disabled: saving,
    placeholder: '可选：写入 Workflow 系统提示的用法说明',
    focusKey: 'config-tool-prompt-usage',
  });
  promptUsageInput.addEventListener('input', () => { editor.prompt_usage = promptUsageInput.value; clearError(); });

  const timeoutInput = cfgInput({
    id: 'config-tool-timeout',
    type: 'number',
    min: 1,
    max: 600,
    step: 1,
    value: editor.timeout_secs,
    placeholder: '60',
    inputmode: 'numeric',
    disabled: saving,
    focusKey: 'config-tool-timeout',
  });
  timeoutInput.addEventListener('input', () => { editor.timeout_secs = timeoutInput.value; clearError(); });

  const tagsInput = cfgInput({
    id: 'config-tool-tags',
    value: editor.tags,
    placeholder: '逗号分隔，如 web,sqli,sqlmap',
    disabled: saving,
    focusKey: 'config-tool-tags',
  });
  tagsInput.addEventListener('input', () => { editor.tags = tagsInput.value; clearError(); });

  const errorEl = h('div', {
    class: 'cfg-alert tone-red',
    id: 'config-tool-editor-error',
    role: 'alert',
    hidden: !editor.error,
  }, svgIcon('alert-triangle'), h('span', { text: editor.error || '' }));

  const closeBtn = buttonNode({
    icon: 'x',
    cls: 'icon-btn',
    focusKey: 'config-tool-editor-close',
    ariaLabel: '关闭 CLI 工具编辑器',
    title: '取消编辑',
    disabled: saving,
    onClick: () => closeConfigToolEditor(),
  });
  closeBtn.id = 'config-tool-editor-close';

  const cancelBtn = buttonNode({
    label: '取消',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-tool-editor-cancel',
    disabled: saving,
    onClick: () => closeConfigToolEditor(),
  });
  cancelBtn.id = 'config-tool-editor-cancel';

  const saveBtn = h('button', {
    type: 'button',
    id: 'config-tool-editor-save',
    class: `btn btn-primary btn-sm${saving ? ' is-busy' : ''}`,
    disabled: saving,
    dataset: { focusKey: 'config-tool-editor-save' },
    attrs: { 'aria-label': isEdit ? '保存 CLI 工具修改' : '创建 CLI 工具' },
    on: { click: () => { void saveConfigToolEditor(); } },
  }, svgIcon('check'), h('span', { text: saving ? '保存中…' : (isEdit ? '保存修改' : '创建工具') }));

  const availabilityNote = isEdit
    ? h('div', { class: 'cfg-tool-availability-note' },
        editor.available
          ? badgeNode('当前可用', 'green', { dot: true })
          : badgeNode('当前不可用', 'red', { dot: true }),
        editor.reason ? h('span', { text: editor.reason }) : h('span', { text: editor.available ? '工具在当前配置下可用。' : '可用性由 GET /api/tools 的 available / reason 呈现。' }),
      )
    : null;

  const editorView = h('div', { class: 'cfg-tool-editor-inner' },
    h('div', { class: 'cfg-tool-editor-head' },
      h('div', { class: 'cfg-tool-editor-title-wrap' },
        h('p', { class: 'eyebrow', text: isEdit ? 'Edit CLI Tool' : 'New CLI Tool' }),
        h('h3', { class: 'cfg-tool-editor-title', text: isEdit ? '编辑 CLI 工具' : '添加 CLI 工具' }),
      ),
      closeBtn,
    ),
    h('p', { class: 'cfg-tool-editor-note', text: isEdit ? '工具 ID 创建后不可修改；保存后立即持久化并生效。' : 'CLI 工具保存后立即注册到工具层并持久化，无需点击底部「保存配置」。' }),
    availabilityNote,
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-tool-name' } },
        '工具 ID（name）', h('span', { class: 'req', text: '*' }),
        isEdit ? badgeNode('不可修改', 'gray') : null,
      ),
      nameInput,
      h('p', { class: 'field-hint', text: isEdit ? '编辑时 ID 固定；如需改名请删除后重新创建。' : '小写字母开头，仅支持小写字母、数字、下划线或连字符，最多 48 个字符；不能以 mcp__ 开头，也不能与现有工具重名。' }),
    ),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-tool-title' } }, '显示名称 title', h('span', { class: 'req', text: '*' })),
      titleInput,
    ),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-tool-description' } }, '描述 description', h('span', { class: 'req', text: '*' })),
      descriptionInput,
    ),
    h('div', { class: 'cfg-form-grid cfg-tool-editor-grid' },
      cfgField({ label: '作用域 scope', hint: 'local 在本机执行；remote 通过已保存的 SSH 主机执行。' }, scopeSelect),
      editor.scope === 'remote' ? remoteField : null,
    ),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-tool-path' } }, '可执行文件路径 path', h('span', { class: 'req', text: '*' })),
      pathInput,
      h('p', { class: 'field-hint', text: editor.scope === 'remote' ? '远程为主机上的路径，例如 /usr/bin/sqlmap 或 /usr/bin/python3。' : '本地可执行文件绝对路径或解释器路径，如 /usr/bin/sqlmap、/usr/bin/python3。' }),
    ),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-tool-args-template' } }, '参数模板 args_template', h('span', { class: 'optional', text: '可选' })),
      argsInput,
      h('p', { class: 'field-hint', text: '如 -u {url} --batch 或 /path/script.py {arg}；{field} 会成为输入参数并做 shell 单引号转义，请勿使用其他花括号语法。' }),
      placeholderPreview,
    ),
    h('div', { class: 'cfg-form-grid cfg-tool-editor-grid' },
      cfgField({ label: 'prompt_usage', optional: '可选', span: 'span-2', hint: '告诉 Workflow 何时、如何调用该工具的简短说明。' }, promptUsageInput),
      cfgField({ label: '超时（秒）timeout_secs', hint: '1–600 秒。' }, timeoutInput),
      cfgField({ label: '标签 tags', hint: '逗号分隔，例如 web,sqli,sqlmap。' }, tagsInput),
    ),
    h('div', { class: 'cfg-tool-editor-checks' },
      toolCheckCard('config-tool-use-sudo', '使用 sudo 提权（use_sudo）',
        editor.scope === 'remote' ? '远程执行时使用 SSH 主机保存的 sudo 密码提权。' : '本地执行时使用本机 sudo 密码提权（在 SSH 主机子页配置）。',
        editor.use_sudo, saving, (checked) => { editor.use_sudo = checked; clearError(); }),
      toolCheckCard('config-tool-requires-materials', '依赖附件材料（requires_materials）',
        '勾选后，该工具要求任务提供材料；不勾选表示无需附件也可运行。',
        editor.requires_materials, saving, (checked) => { editor.requires_materials = checked; clearError(); }),
      toolCheckCard('config-tool-enabled', '启用该工具（enabled）',
        '禁用后工具仍保留在列表中，但任务不可执行，Workflow 也会看到不可用状态。',
        editor.enabled, saving, (checked) => { editor.enabled = checked; clearError(); }),
    ),
    errorEl,
    h('div', { class: 'cfg-tool-editor-actions' }, cancelBtn, saveBtn),
  );

  container.replaceChildren(editorView);
  updateConfigToolsToolbar();
}

async function loadConfigTools(opts) {
  const cfg = app.ui.config;
  const options = opts || {};
  const token = (cfg.toolsToken || 0) + 1;
  cfg.toolsToken = token;
  const keep = options.keep === true && Array.isArray(cfg.tools);
  if (options.reset === true && !keep) {
    cfg.tools = null;
    cfg.toolsLoaded = false;
  }
  cfg.toolsLoading = true;
  if (!keep) cfg.toolsError = null;
  if (app.modal.id === 'modal-config') {
    if (cfg.activeTab === 'tools' && cfg.toolSubTab === 'list') renderConfigToolsList();
    renderConfigTabs();
    updateToolsSubtabNav();
    updateConfigToolsToolbar();
  }
  try {
    const data = await api.getTools();
    if (cfg.toolsToken !== token) return;
    cfg.tools = asArray(data && data.tools).map(normalizeConfigTool);
    const toolsSudo = extractLocalSudoConfigured(data);
    if (toolsSudo !== null) cfg.localSudoConfigured = toolsSudo;
    cfg.toolsLoading = false;
    cfg.toolsError = null;
    cfg.toolsLoaded = true;
    if (app.modal.id === 'modal-config') {
      renderConfigTabs();
      updateToolsSubtabNav();
      if (cfg.activeTab === 'tools' && cfg.toolSubTab === 'list' && byId('config-tools-content')) {
        renderConfigToolsList();
        updateConfigToolsToolbar();
      }
      if (options.manual === true) toastInfo('工具列表已刷新', `共 ${cfg.tools.length} 个工具。`);
    }
  } catch (err) {
    if (cfg.toolsToken !== token) return;
    cfg.toolsLoading = false;
    if (keep) {
      cfg.toolsError = null;
      if (options.silent !== true) {
        toastError('刷新工具列表失败', err && err.message ? String(err.message) : '请稍后重试。');
      }
      if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'list') {
        renderConfigToolsList();
        updateConfigToolsToolbar();
      }
    } else {
      cfg.tools = null;
      cfg.toolsError = err || new Error('无法读取工具列表。');
      if (app.modal.id === 'modal-config') {
        renderConfigTabs();
        updateToolsSubtabNav();
        if (cfg.activeTab === 'tools' && cfg.toolSubTab === 'list' && byId('config-tools-content')) {
          renderConfigToolsList();
          updateConfigToolsToolbar();
        }
      }
    }
  }
}
/* ------------------------------ MCP 服务 ------------------------------ */

function toolKeyList(value) {
  if (Array.isArray(value)) {
    return value.map((item) => {
      if (typeof item === 'string') {
        const eq = item.indexOf('=');
        return (eq >= 0 ? item.slice(0, eq) : item).trim();
      }
      if (item && typeof item === 'object') {
        return configToolText(item.key || item.name || item.header || item.env);
      }
      return '';
    }).filter(Boolean);
  }
  if (value && typeof value === 'object') {
    return Object.keys(value).map(configToolText).filter(Boolean);
  }
  return [];
}

function normalizeMcpStatus(server) {
  const raw = configToolText(server.status || server.connection_status || server.state).toLowerCase();
  if (['ok', 'connected', 'ready', 'success', 'healthy'].includes(raw)) return 'ok';
  if (['error', 'failed', 'fail', 'disconnected', 'unhealthy'].includes(raw)) return 'error';
  if (raw === 'unknown' || raw === 'idle' || raw === 'untested') return 'unknown';
  if (server.connected === true) return 'ok';
  if (server.connected === false) return 'error';
  if (configToolText(server.discovery_error || server.last_error)) return 'error';
  return 'unknown';
}

function normalizeMcpServer(raw) {
  const server = raw && typeof raw === 'object' ? raw : {};
  const id = configToolText(server.name || server.id || server.server_id);
  let transport = configToolText(server.transport).toLowerCase();
  if (!transport) {
    if (server.url) transport = 'http';
    else if (server.ssh_host) transport = 'ssh_stdio';
    else transport = 'stdio';
  }
  let args = asArray(server.args).map((item) => configToolText(item));
  if (!args.length && typeof server.args === 'string') {
    args = server.args.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  }
  const toolNames = asArray(server.tools).map((item) => {
    if (typeof item === 'string') return item;
    if (item && typeof item === 'object') return configToolText(item.name || item.tool_name || item.id);
    return '';
  }).filter(Boolean);
  let countRaw = server.tools_count !== undefined ? server.tools_count
    : (server.tool_count !== undefined ? server.tool_count
      : (server.discovered_tools_count !== undefined ? server.discovered_tools_count
        : (server.discovered_count !== undefined ? server.discovered_count : toolNames.length)));
  let toolsCount = Number(countRaw);
  if (!Number.isFinite(toolsCount)) toolsCount = toolNames.length;
  const status = normalizeMcpStatus(server);
  const errorText = configToolText(
    (typeof server.error === 'string' ? server.error : '')
    || (server.error && typeof server.error === 'object' ? toolResponseErrorMessage(server, '') : '')
    || server.error_message
    || server.last_error
    || server.discovery_error,
  );
  const discoveryError = configToolText(server.discovery_error || server.last_error || errorText);
  return {
    id,
    name: id,
    title: configToolText(server.title) || id,
    description: configToolText(server.description),
    transport,
    enabled: server.enabled !== false,
    status,
    statusMessage: configToolText(server.status_message || errorText || discoveryError),
    discoveryError,
    toolsCount: Math.max(0, toolsCount),
    tools: toolNames,
    path: configToolText(server.path),
    args,
    cwd: configToolText(server.cwd),
    url: configToolText(server.url),
    sshHost: configToolText(server.ssh_host),
    envKeys: toolKeyList(server.env_keys !== undefined ? server.env_keys : server.env),
    headerKeys: toolKeyList(server.header_keys !== undefined ? server.header_keys : server.headers),
    timeoutSecs: server.timeout_secs === null || server.timeout_secs === undefined ? 15 : Number(server.timeout_secs),
    canEdit: server.can_edit !== false,
    canDelete: server.can_delete !== false,
  };
}

function extractMcpServers(data) {
  if (Array.isArray(data)) return data;
  if (data && typeof data === 'object') {
    if (Array.isArray(data.servers)) return data.servers;
    if (Array.isArray(data.mcp_servers)) return data.mcp_servers;
    if (Array.isArray(data.mcpServers)) return data.mcpServers;
    if (Array.isArray(data.items)) return data.items;
  }
  return [];
}

function mcpTransportMeta(transport) {
  const key = configToolText(transport).toLowerCase();
  if (MCP_TRANSPORT_META[key]) return MCP_TRANSPORT_META[key];
  return { label: key || '未知传输', tone: 'gray' };
}

function mcpStatusBadge(status) {
  if (status === 'ok') return badgeNode('连接正常', 'green', { dot: true });
  if (status === 'error') return badgeNode('连接失败', 'red', { dot: true });
  return badgeNode('未测试 / 未知', 'gray', { dot: true });
}

function parseToolKeyValueLines(text, label, focusKey) {
  const lines = configString(text).split(/\r?\n/);
  const out = {};
  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i].trim();
    if (!trimmed) continue;
    const eq = trimmed.indexOf('=');
    if (eq <= 0) {
      configValidationFail(`${label} 第 ${i + 1} 行格式错误：应为 key=value。`, focusKey);
    }
    const key = trimmed.slice(0, eq).trim();
    const value = trimmed.slice(eq + 1).trim();
    if (!key || /\s/.test(key)) {
      configValidationFail(`${label} 第 ${i + 1} 行格式错误：key 不能为空且不能包含空白字符。`, focusKey);
    }
    out[key] = value;
  }
  return out;
}

function parseMcpArgs(text) {
  return configString(text).split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
}

function buildMcpPage() {
  const cfg = app.ui.config;
  const searchInput = h('input', {
    id: 'config-mcp-search',
    class: 'input cfg-tools-search-input',
    type: 'search',
    value: cfg.mcpSearch || '',
    placeholder: '搜索 MCP 服务 ID、标题、传输或地址…',
    dataset: { focusKey: 'config-mcp-search' },
    attrs: { autocomplete: 'off', 'aria-label': '搜索 MCP 服务' },
  });
  searchInput.addEventListener('input', () => {
    app.ui.config.mcpSearch = searchInput.value;
    renderMcpList();
  });
  searchInput.addEventListener('keydown', (event) => {
    if (event.key === 'Escape' && searchInput.value) {
      event.preventDefault();
      event.stopPropagation();
      searchInput.value = '';
      app.ui.config.mcpSearch = '';
      renderMcpList();
    }
  });

  const refreshBtn = buttonNode({
    label: '刷新',
    icon: 'refresh',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-mcp-refresh-btn',
    ariaLabel: '刷新 MCP 服务列表',
    title: '重新读取 /api/mcp-servers',
    disabled: Boolean(cfg.mcpLoading),
    onClick: () => {
      if (app.ui.config.mcpLoading) return;
      void loadMcpServers({ keep: true, manual: true, silent: false });
    },
  });
  refreshBtn.id = 'config-mcp-refresh-btn';

  const addBtn = buttonNode({
    label: '添加 MCP 服务',
    icon: 'plus',
    cls: 'btn btn-primary btn-sm',
    focusKey: 'config-mcp-add-btn',
    ariaLabel: '添加 MCP 服务',
    title: cfg.mcpEditor ? '请先保存或取消当前 MCP 编辑' : '添加 MCP 服务',
    disabled: Boolean(cfg.mcpEditor),
    onClick: () => {
      if (app.ui.config.mcpEditor) return;
      openMcpEditorCreate();
    },
  });
  addBtn.id = 'config-mcp-add-btn';

  const toolbar = h('div', { class: 'cfg-tools-toolbar' },
    h('div', { class: 'cfg-tools-search' },
      svgIcon('search', 'icon cfg-tools-search-icon'),
      searchInput,
    ),
    h('div', { class: 'cfg-tools-toolbar-right' }, refreshBtn, addBtn),
  );

  const listPane = h('div', { class: 'cfg-tools-list-pane', dataset: { scrollKey: 'mcp-list' } },
    h('div', { class: 'config-tool-list cfg-tool-list', id: 'config-mcp-list' }),
  );
  const editorPane = h('div', {
    class: 'cfg-tools-editor-pane',
    id: 'config-mcp-editor',
    dataset: { scrollKey: 'mcp-editor' },
    hidden: true,
  });
  const layout = h('div', {
    class: `cfg-tools-layout${cfg.mcpEditor ? ' has-editor' : ''}`,
    id: 'config-mcp-layout',
  }, listPane, editorPane);

  return h('div', { class: 'cfg-tools-page', id: 'config-mcp-page' }, toolbar, layout);
}

function updateMcpToolbar() {
  const cfg = app.ui.config;
  const addBtn = byId('config-mcp-add-btn');
  if (addBtn) {
    const disabled = Boolean(cfg.mcpEditor);
    setBaseDisabled(addBtn, disabled);
    addBtn.title = disabled ? '请先保存或取消当前 MCP 编辑' : '添加 MCP 服务';
  }
  const refreshBtn = byId('config-mcp-refresh-btn');
  if (refreshBtn) {
    const loading = Boolean(cfg.mcpLoading);
    setBaseDisabled(refreshBtn, loading);
    refreshBtn.classList.toggle('is-busy', loading);
    refreshBtn.title = loading ? '正在刷新 MCP 服务列表…' : '重新读取 /api/mcp-servers';
  }
}

function filterMcpServers() {
  const cfg = app.ui.config;
  const servers = asArray(cfg.mcpServers);
  const query = configTrim(cfg.mcpSearch || '').toLowerCase();
  if (!query) return servers;
  return servers.filter((server) => {
    const haystack = [
      server.id,
      server.title,
      server.description,
      server.transport,
      server.url,
      server.path,
      server.sshHost,
      server.cwd,
      server.args.join(' '),
      server.tools.join(' '),
    ].map(configToolText).join('\n').toLowerCase();
    return haystack.includes(query);
  });
}

function buildMcpCard(server) {
  const cfg = app.ui.config;
  const id = server.id;
  const title = server.title || id || '未命名 MCP 服务';
  const enabled = server.enabled !== false;
  const transportMeta = mcpTransportMeta(server.transport);
  const editorOpen = Boolean(cfg.mcpEditor);
  const editingThis = Boolean(cfg.mcpEditor && cfg.mcpEditor.mode === 'edit' && cfg.mcpEditor.originalId === id);
  const toggleKey = toolBusyKey('mcp', 'toggle', id);
  const testKey = toolBusyKey('mcp', 'test', id);
  const deleteKey = toolBusyKey('mcp', 'delete', id);
  const toggleBusy = isToolBusy(toggleKey);
  const testBusy = isToolBusy(testKey);
  const deleteBusy = isToolBusy(deleteKey);
  const testResult = cfg.mcpTestResults instanceof Map ? cfg.mcpTestResults.get(id) : null;
  const openKey = `mcp:${id}`;
  const openDetails = cfg.toolDetailsOpen instanceof Set && cfg.toolDetailsOpen.has(openKey);

  const switchBtn = h('button', {
    type: 'button',
    id: `config-mcp-toggle-${id}`,
    class: `cfg-switch${enabled ? ' is-on' : ''}${toggleBusy ? ' is-busy' : ''}`,
    role: 'switch',
    dataset: { focusKey: `config-mcp-toggle-${id}` },
    disabled: toggleBusy || editingThis,
    attrs: {
      'aria-checked': enabled ? 'true' : 'false',
      'aria-label': `${enabled ? '禁用' : '启用'} MCP 服务 ${title}`,
      title: toggleBusy ? '正在更新 MCP 服务状态…' : (editingThis ? '请先保存或取消当前 MCP 编辑' : (enabled ? '点击禁用该 MCP 服务' : '点击启用该 MCP 服务')),
    },
  },
    h('span', { class: 'cfg-switch-track', attrs: { 'aria-hidden': 'true' } }, h('span', { class: 'cfg-switch-knob' })),
    h('span', { class: 'cfg-switch-label', text: toggleBusy ? '处理中…' : (enabled ? '已启用' : '已禁用') }),
  );
  switchBtn.addEventListener('click', () => {
    if (toggleBusy || editingThis) return;
    void toggleMcpServer(server, !enabled);
  });

  const testBtn = buttonNode({
    label: testBusy ? '测试中…' : '测试 / 刷新',
    icon: 'bolt',
    cls: 'btn btn-ghost btn-sm',
    focusKey: `config-mcp-test-${id}`,
    ariaLabel: `测试并刷新 MCP 服务 ${title}`,
    title: '调用 /api/mcp-servers/{id}/test 重新连接并发现工具',
    disabled: testBusy,
    onClick: () => { void testMcpServer(server); },
  });
  testBtn.id = `config-mcp-test-${id}`;

  const editBtn = buttonNode({
    label: '编辑',
    icon: 'edit',
    cls: 'btn btn-ghost btn-sm',
    focusKey: `config-mcp-edit-${id}`,
    ariaLabel: `编辑 MCP 服务 ${title}`,
    title: editorOpen ? '请先保存或取消当前 MCP 编辑' : '编辑 MCP 服务',
    disabled: editorOpen,
    onClick: () => openMcpEditorEdit(server),
  });
  editBtn.id = `config-mcp-edit-${id}`;

  const deleteBtn = buildConfigDeleteButton({
    label: '删除',
    id: `config-mcp-delete-${id}`,
    focusKey: `config-mcp-delete-${id}`,
    ariaLabel: `删除 MCP 服务 ${title}`,
    title: deleteBusy ? '正在删除…' : (editorOpen ? '请先保存或取消当前 MCP 编辑' : '删除 MCP 服务'),
    disabled: deleteBusy || editorOpen,
    onClick: () => requestDeleteMcpServer(server),
  });

  const tags = [
    badgeNode(`发现 ${server.toolsCount} 个工具`, server.toolsCount > 0 ? 'blue' : 'gray'),
  ];
  if (server.sshHost) tags.push(badgeNode(`SSH ${server.sshHost}`, 'amber'));
  if (server.timeoutSecs && Number.isFinite(Number(server.timeoutSecs))) tags.push(badgeNode(`超时 ${Number(server.timeoutSecs)}s`, 'gray'));
  if (server.envKeys.length) tags.push(badgeNode(`env 已配置 ${server.envKeys.length} 项`, 'violet'));
  if (server.headerKeys.length) tags.push(badgeNode(`headers 已配置 ${server.headerKeys.length} 项`, 'violet'));

  const detailBlocks = [];
  if (server.transport === 'http' || server.transport === 'sse') {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: '服务地址 url' }),
      h('pre', { class: 'cfg-pre mono', text: server.url || '（未设置）' }),
    ));
  } else {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: '启动命令 path' }),
      h('pre', { class: 'cfg-pre mono', text: server.path || '（未设置）' }),
    ));
    if (server.args.length) {
      detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
        h('span', { class: 'cfg-tool-label', text: '启动参数 args' }),
        h('pre', { class: 'cfg-pre mono', text: server.args.join('\n') }),
      ));
    }
    if (server.cwd) {
      detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
        h('span', { class: 'cfg-tool-label', text: '工作目录 cwd' }),
        h('pre', { class: 'cfg-pre mono', text: server.cwd }),
      ));
    }
    if (server.sshHost) {
      detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
        h('span', { class: 'cfg-tool-label', text: 'SSH 主机 ssh_host' }),
        h('div', { class: 'cfg-tool-schema' }, h('span', { class: 'cfg-tool-schema-item mono', text: server.sshHost })),
      ));
    }
  }
  if (server.envKeys.length || server.headerKeys.length) {
    const secretBits = [];
    if (server.envKeys.length) secretBits.push(`env 已配置 ${server.envKeys.length} 项: ${server.envKeys.join(', ')}`);
    if (server.headerKeys.length) secretBits.push(`headers 已配置 ${server.headerKeys.length} 项: ${server.headerKeys.join(', ')}`);
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: '已配置键（值不回显）' }),
      h('div', { class: 'cfg-tool-schema' }, secretBits.map((bit) => h('span', { class: 'cfg-tool-schema-item mono', text: bit }))),
    ));
  }
  if (server.tools.length) {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: `已发现工具（${server.tools.length}）` }),
      h('div', { class: 'cfg-tool-schema' }, server.tools.map((name) => h('span', { class: 'cfg-tool-schema-item mono', text: name }))),
    ));
  }

  const detailsNode = h('details', {
    class: 'cfg-tool-details',
    open: openDetails,
    dataset: { mcpDetails: id },
    on: {
      toggle: (event) => {
        const target = event.currentTarget;
        if (!(app.ui.config.toolDetailsOpen instanceof Set)) app.ui.config.toolDetailsOpen = new Set();
        if (target.open) app.ui.config.toolDetailsOpen.add(openKey);
        else app.ui.config.toolDetailsOpen.delete(openKey);
      },
    },
  },
    h('summary', null,
      svgIcon('chevron-right', 'icon chev'),
      h('span', { text: '传输配置 / 已配置键 / 发现工具' }),
    ),
    h('div', { class: 'cfg-tool-details-body' }, detailBlocks.length ? detailBlocks : h('span', { class: 'cfg-tool-muted', text: '暂无更多详情。' })),
  );

  return h('article', {
    class: `cfg-tool-card cfg-mcp-card${enabled ? '' : ' is-disabled'}`,
    dataset: { mcpServer: id },
  },
    h('div', { class: 'cfg-tool-head' },
      h('div', { class: 'cfg-tool-title-wrap' },
        h('span', { class: 'cfg-tool-title', text: title }),
        h('code', { class: 'cfg-tool-name mono', text: id }),
        badgeNode(transportMeta.label, transportMeta.tone, { dot: true }),
        mcpStatusBadge(server.status),
      ),
      h('div', { class: 'cfg-tool-actions' }, switchBtn, testBtn, editBtn, deleteBtn),
    ),
    server.description ? h('p', { class: 'cfg-tool-desc', text: server.description }) : null,
    h('div', { class: 'cfg-tool-tags' }, tags),
    (server.status === 'error' || server.discoveryError)
      ? h('p', { class: 'cfg-tool-reason' },
          svgIcon('alert-triangle'),
          h('span', { text: server.statusMessage || server.discoveryError || '连接失败，请检查传输配置。' }),
        )
      : null,
    toolTestResultNode(testResult),
    detailsNode,
  );
}

function renderMcpList(opts) {
  const container = byId('config-mcp-list');
  if (!container) return;
  const cfg = app.ui.config;
  const options = opts || {};
  let focusKey = options.focusKey || null;
  if (!focusKey && document.activeElement && container.contains(document.activeElement)) {
    focusKey = document.activeElement.getAttribute('data-focus-key');
  }
  const frag = document.createDocumentFragment();
  if (cfg.mcpLoading && !Array.isArray(cfg.mcpServers)) {
    frag.appendChild(h('div', { class: 'cfg-tools-state', attrs: { role: 'status' } },
      h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }),
      h('span', { text: '正在读取 MCP 服务列表…' }),
    ));
  } else if (cfg.mcpError && !Array.isArray(cfg.mcpServers)) {
    const message = cfg.mcpError && cfg.mcpError.message ? String(cfg.mcpError.message) : '无法读取 MCP 服务列表，请稍后重试。';
    const retry = buttonNode({
      label: '重新读取',
      icon: 'refresh',
      cls: 'btn btn-ghost btn-sm',
      focusKey: 'config-mcp-retry',
      onClick: () => { void loadMcpServers({ reset: true, silent: false }); },
    });
    retry.id = 'config-mcp-retry';
    frag.appendChild(h('div', { class: 'cfg-tools-state cfg-tools-error', attrs: { role: 'alert' } },
      svgIcon('alert-triangle'),
      h('div', { class: 'cfg-tools-error-body' },
        h('p', { class: 'cfg-tools-error-text', text: message }),
        h('div', { class: 'cfg-tools-error-actions' }, retry),
      ),
    ));
  } else if (!Array.isArray(cfg.mcpServers)) {
    frag.appendChild(h('div', { class: 'cfg-tools-state' }, h('span', { text: '尚未读取 MCP 服务列表。' })));
  } else {
    const all = cfg.mcpServers;
    const filtered = filterMcpServers();
    if (!all.length) {
      const addBtn = buttonNode({
        label: '添加 MCP 服务',
        icon: 'plus',
        cls: 'btn btn-primary btn-sm',
        focusKey: 'config-mcp-empty-add',
        disabled: Boolean(cfg.mcpEditor),
        onClick: () => openMcpEditorCreate(),
      });
      frag.appendChild(h('div', { class: 'cfg-empty cfg-empty-sm' },
        h('span', { class: 'cfg-empty-icon' }, svgIcon('layers')),
        h('strong', { text: '暂无 MCP 服务' }),
        h('p', { text: '添加本地 stdio MCP 服务（如 npx 启动的 server），或配置 HTTP / SSE / SSH 远程 MCP 服务。' }),
        addBtn,
      ));
    } else {
      const query = configTrim(cfg.mcpSearch || '');
      frag.appendChild(h('div', { class: 'cfg-tools-summary' },
        h('span', { text: query ? `显示 ${filtered.length} / ${all.length} 个 MCP 服务` : `共 ${all.length} 个 MCP 服务` }),
        query
          ? buttonNode({
              label: '清除搜索',
              cls: 'btn btn-ghost btn-sm',
              focusKey: 'config-mcp-clear-search',
              onClick: () => {
                app.ui.config.mcpSearch = '';
                renderConfigToolsSubpage({ focusKey: 'config-mcp-search' });
              },
            })
          : null,
        cfg.mcpLoading ? h('span', { class: 'cfg-tools-refreshing' }, h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), h('span', { text: '刷新中…' })) : null,
      ));
      if (!filtered.length) {
        frag.appendChild(h('div', { class: 'cfg-empty cfg-empty-sm' },
          h('span', { class: 'cfg-empty-icon' }, svgIcon('search')),
          h('strong', { text: '没有匹配的 MCP 服务' }),
          h('p', { text: '可以调整搜索词或清除搜索查看全部 MCP 服务。' }),
        ));
      } else {
        frag.appendChild(h('div', { class: 'cfg-tool-list' }, filtered.map(buildMcpCard)));
      }
    }
  }
  container.replaceChildren(frag);
  if (focusKey) {
    const target = findByFocusKey(container, focusKey);
    if (target && !target.disabled) {
      try {
        target.focus({ preventScroll: true });
        if (typeof target.scrollIntoView === 'function') target.scrollIntoView({ block: 'nearest' });
      } catch { /* ignore */ }
    }
  }
  updateMcpToolbar();
}

function ensureMcpServerSshHosts() {
  const cfg = app.ui.config;
  if (!cfg.sshLoaded && !cfg.sshLoading) {
    void loadSshHosts({ silent: true, keep: Array.isArray(cfg.sshHosts) });
  }
}

function openMcpEditorCreate() {
  const cfg = app.ui.config;
  if (cfg.mcpEditor) return;
  cfg.mcpEditor = {
    mode: 'create',
    originalId: '',
    id: '',
    title: '',
    description: '',
    transport: 'stdio',
    path: '',
    argsText: '',
    cwd: '',
    url: '',
    headerText: '',
    clearHeaders: false,
    headerKeys: [],
    envText: '',
    clearEnv: false,
    envKeys: [],
    sshHost: '',
    timeoutSecs: '15',
    enabled: true,
    error: null,
    saving: false,
  };
  clearConfigModalError();
  ensureMcpServerSshHosts();
  renderConfigToolsSubpage({ focusKey: 'config-mcp-id' });
}

function openMcpEditorEdit(server) {
  const cfg = app.ui.config;
  if (cfg.mcpEditor || !server) return;
  cfg.mcpEditor = {
    mode: 'edit',
    originalId: server.id,
    id: server.id,
    title: server.title || '',
    description: server.description || '',
    transport: server.transport || 'stdio',
    path: server.path || '',
    argsText: asArray(server.args).join('\n'),
    cwd: server.cwd || '',
    url: server.url || '',
    headerText: '',
    clearHeaders: false,
    headerKeys: asArray(server.headerKeys),
    envText: '',
    clearEnv: false,
    envKeys: asArray(server.envKeys),
    sshHost: server.sshHost || '',
    timeoutSecs: server.timeoutSecs ? String(server.timeoutSecs) : '15',
    enabled: server.enabled !== false,
    error: null,
    saving: false,
  };
  clearConfigModalError();
  ensureMcpServerSshHosts();
  renderConfigToolsSubpage({ focusKey: 'config-mcp-title' });
}

function closeMcpEditor() {
  const cfg = app.ui.config;
  if (!cfg.mcpEditor || cfg.mcpEditor.saving) return;
  cfg.mcpEditor = null;
  clearConfigModalError();
  renderConfigToolsSubpage({ focusKey: 'config-mcp-add-btn' });
}

function collectMcpEditorBody(editor, existingServers) {
  const mode = editor.mode;
  const id = configTrim(editor.id);
  if (mode === 'create') {
    if (!id) configValidationFail('MCP 服务 ID 不能为空。', 'config-mcp-id');
    if (!/^[a-z][a-z0-9_-]{0,47}$/.test(id)) {
      configValidationFail('MCP 服务 ID 非法：需以小写字母开头，仅含小写字母、数字、下划线或连字符，最多 48 个字符。', 'config-mcp-id');
    }
    if (asArray(existingServers).some((server) => configToolText(server.id).toLowerCase() === id.toLowerCase())) {
      configValidationFail(`MCP 服务 ID「${id}」已存在，请使用唯一名称。`, 'config-mcp-id');
    }
  }
  const transport = ['stdio', 'http', 'sse', 'ssh_stdio'].includes(editor.transport) ? editor.transport : 'stdio';
  const title = configTrim(editor.title);
  const description = configTrim(editor.description);
  const timeoutSecs = configReadNumber(configTrim(editor.timeoutSecs), '超时时间 timeout_secs', 'config-mcp-timeout', { integer: true, min: 1, max: 120 });

  const body = {
    title: title || id,
    description,
    transport,
    timeout_secs: timeoutSecs,
    enabled: Boolean(editor.enabled),
    path: null,
    args: [],
    cwd: null,
    url: null,
    ssh_host: null,
  };
  if (mode === 'create') body.id = id;

  if (transport === 'stdio' || transport === 'ssh_stdio') {
    const path = configTrim(editor.path);
    if (!path) configValidationFail('可执行文件路径/命令 path 不能为空。', 'config-mcp-path');
    if (Array.from(path).length > 1024 || /[\r\n\0]/.test(path)) configValidationFail('path 过长或包含控制字符（最多 1024 字符）。', 'config-mcp-path');
    body.path = path;
    body.args = parseMcpArgs(editor.argsText);
    if (body.args.length > 64) configValidationFail('启动参数 args 最多允许 64 项。', 'config-mcp-args');
    for (const arg of body.args) {
      if (Array.from(arg).length > 4000) configValidationFail('args 单项过长：最多 4000 个字符。', 'config-mcp-args');
    }
    if (transport === 'stdio') body.cwd = configTrim(editor.cwd) || null;
    if (transport === 'ssh_stdio') {
      const sshHost = configTrim(editor.sshHost);
      if (!sshHost) configValidationFail('SSH 远程 stdio 必须选择 SSH 主机。', 'config-mcp-ssh-host');
      body.ssh_host = sshHost;
    }
  } else {
    const url = configTrim(editor.url);
    if (!url) configValidationFail('服务地址 url 不能为空。', 'config-mcp-url');
    if (!configIsHttpUrl(url)) configValidationFail('服务地址 url 必须是有效的 http/https URL。', 'config-mcp-url');
    body.url = url;
    if (editor.clearHeaders && configTrim(editor.headerText)) {
      configValidationFail('不能同时勾选清除 headers 并填写新的 headers。', 'config-mcp-headers');
    }
    if (editor.clearHeaders) {
      body.headers = null;
      body.clear_headers = true;
    } else if (configTrim(editor.headerText)) {
      body.headers = parseToolKeyValueLines(editor.headerText, 'headers', 'config-mcp-headers');
      if (Object.keys(body.headers).length > 64) configValidationFail('headers 最多允许 64 项。', 'config-mcp-headers');
    }
  }

  if (editor.clearEnv && configTrim(editor.envText)) {
    configValidationFail('不能同时勾选清除 env 并填写新的 env。', 'config-mcp-env');
  }
  if (editor.clearEnv) {
    body.env = null;
    body.clear_env = true;
  } else if (configTrim(editor.envText)) {
    body.env = parseToolKeyValueLines(editor.envText, 'env', 'config-mcp-env');
    if (Object.keys(body.env).length > 64) configValidationFail('env 最多允许 64 项。', 'config-mcp-env');
  }
  return body;
}

async function saveMcpEditor() {
  const cfg = app.ui.config;
  const editor = cfg.mcpEditor;
  if (!editor || editor.saving) return;
  let body;
  try {
    body = collectMcpEditorBody(editor, cfg.mcpServers);
  } catch (err) {
    const message = err && err.message ? String(err.message) : 'MCP 服务校验失败，请检查输入。';
    editor.error = message;
    renderConfigToolsSubpage({ focusKey: err && err.focusKey ? err.focusKey : 'config-mcp-editor-save' });
    toastWarn('MCP 服务校验失败', message);
    return;
  }
  editor.error = null;
  editor.saving = true;
  renderConfigToolsSubpage({ focusKey: 'config-mcp-editor-save' });
  try {
    const res = editor.mode === 'create'
      ? await api.createMcpServer(body)
      : await api.updateMcpServer(editor.originalId, body);
    if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认 MCP 服务已保存。'));
    const returned = res && res.server ? normalizeMcpServer(res.server) : null;
    const savedId = returned ? returned.id : (editor.mode === 'create' ? body.id : editor.originalId);
    if (returned) {
      const list = asArray(cfg.mcpServers).slice();
      const idx = list.findIndex((item) => item.id === savedId);
      if (idx >= 0) list[idx] = returned;
      else list.push(returned);
      cfg.mcpServers = list;
    }
    const discoveryError = configToolText(
      (res && res.discovery_error)
      || (res && res.server && res.server.discovery_error)
      || (returned && returned.discoveryError)
      || '',
    );
    const wasCreate = editor.mode === 'create';
    cfg.mcpEditor = null;
    if (discoveryError) {
      toastWarn('MCP 服务已保存，但工具发现失败', discoveryError);
    } else {
      toastSuccess(wasCreate ? 'MCP 服务已添加' : 'MCP 服务已更新', `${savedId} 已保存并立即持久化。`);
    }
    renderConfigTabs();
    renderConfigToolsSubpage({ focusKey: `config-mcp-edit-${savedId}` });
    await Promise.all([
      loadMcpServers({ keep: true, silent: true }),
      loadConfigTools({ keep: true, silent: true }),
    ]);
  } catch (err) {
    editor.saving = false;
    editor.error = err && err.message ? String(err.message) : 'MCP 服务保存失败，请稍后重试。';
    renderConfigToolsSubpage({ focusKey: 'config-mcp-editor-save' });
    toastError('保存 MCP 服务失败', editor.error);
  }
}

function renderMcpEditor() {
  const cfg = app.ui.config;
  const container = byId('config-mcp-editor');
  const layout = byId('config-mcp-layout');
  if (!container || !layout) return;
  const editor = cfg.mcpEditor;
  if (!editor) {
    container.hidden = true;
    layout.classList.remove('has-editor');
    clearNode(container);
    updateMcpToolbar();
    return;
  }
  container.hidden = false;
  layout.classList.add('has-editor');

  const mode = editor.mode;
  const isEdit = mode === 'edit';
  const saving = Boolean(editor.saving);
  const clearError = () => {
    editor.error = null;
    const errEl = byId('config-mcp-editor-error');
    if (errEl) {
      errEl.hidden = true;
      errEl.textContent = '';
    }
  };

  const idInput = cfgInput({
    id: 'config-mcp-id',
    value: editor.id,
    placeholder: '如 filesystem（小写字母、数字、下划线、连字符，≤48 字符）',
    maxlength: 48,
    disabled: saving,
    readOnly: isEdit,
    focusKey: 'config-mcp-id',
  });
  if (isEdit) idInput.classList.add('cfg-readonly-input');
  idInput.addEventListener('input', () => {
    if (isEdit) return;
    editor.id = idInput.value;
    clearError();
  });

  const titleInput = cfgInput({
    id: 'config-mcp-title',
    value: editor.title,
    placeholder: '显示名称，留空则使用 ID',
    maxlength: 100,
    disabled: saving,
    focusKey: 'config-mcp-title',
  });
  titleInput.addEventListener('input', () => { editor.title = titleInput.value; clearError(); });

  const descInput = cfgTextarea({
    id: 'config-mcp-description',
    value: editor.description,
    rows: 2,
    maxlength: 1000,
    placeholder: '可选：说明该 MCP 服务提供的能力',
    focusKey: 'config-mcp-description',
  });
  descInput.addEventListener('input', () => { editor.description = descInput.value; clearError(); });

  const transportSelect = cfgSelect({
    id: 'config-mcp-transport',
    value: editor.transport,
    disabled: saving,
    focusKey: 'config-mcp-transport',
    ariaLabel: 'MCP 传输方式 transport',
    options: MCP_TRANSPORT_OPTIONS,
  });
  transportSelect.addEventListener('change', () => {
    editor.transport = transportSelect.value;
    if (editor.transport === 'ssh_stdio') ensureMcpServerSshHosts();
    clearError();
    renderConfigToolsSubpage({ focusKey: 'config-mcp-transport' });
  });

  const fields = [];

  if (editor.transport === 'stdio' || editor.transport === 'ssh_stdio') {
    const pathInput = cfgInput({
      id: 'config-mcp-path',
      value: editor.path,
      placeholder: '如 /usr/bin/npx 或 /usr/bin/python3',
      className: 'mono',
      maxlength: 1024,
      spellcheck: false,
      disabled: saving,
      focusKey: 'config-mcp-path',
    });
    pathInput.addEventListener('input', () => { editor.path = pathInput.value; clearError(); });
    fields.push(h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-mcp-path' } }, '可执行文件路径 / 命令 path', h('span', { class: 'req', text: '*' })),
      pathInput,
      h('p', { class: 'field-hint', text: '本地 stdio 可执行文件路径，如 /usr/bin/npx、/usr/bin/python3；远程为主机上的命令或路径。' }),
    ));

    if (editor.transport === 'ssh_stdio') {
      const hosts = asArray(cfg.sshHosts);
      const sshSelect = cfgSelect({
        id: 'config-mcp-ssh-host',
        value: editor.sshHost || '',
        disabled: saving,
        focusKey: 'config-mcp-ssh-host',
        ariaLabel: 'SSH 主机',
        options: [{ value: '', label: cfg.sshLoading ? '正在读取 SSH 主机…' : '（请选择 SSH 主机）' }]
          .concat(hosts.map((host) => ({
            value: host.id,
            label: `${host.title && host.title !== host.id ? `${host.title} · ` : ''}${host.id} (${host.user || '?'}@${host.host || '?'}:${host.port || 22})`,
          }))),
      });
      sshSelect.addEventListener('change', () => { editor.sshHost = sshSelect.value; clearError(); });
      fields.push(h('div', { class: 'field' },
        h('label', { class: 'field-label', attrs: { for: 'config-mcp-ssh-host' } }, 'SSH 主机 ssh_host', h('span', { class: 'req', text: '*' })),
        sshSelect,
        hosts.length
          ? h('p', { class: 'field-hint', text: '通过所选 SSH 主机远程启动 stdio MCP 服务。' })
          : h('div', { class: 'cfg-tool-remote-empty' },
              h('p', { class: 'field-hint', text: '尚未配置 SSH 主机，请先到「SSH 主机」子页添加。' }),
              buttonNode({
                label: '前往 SSH 主机',
                cls: 'btn btn-ghost btn-sm',
                focusKey: 'config-mcp-goto-ssh',
                onClick: () => selectToolsSubtab('ssh'),
              }),
            ),
      ));
    }

    const argsInput = cfgTextarea({
      id: 'config-mcp-args',
      value: editor.argsText,
      rows: 3,
      maxlength: 4000,
      className: 'mono',
      spellcheck: false,
      disabled: saving,
      placeholder: '每行一个参数，例如：\\n-y\\n@modelcontextprotocol/server-filesystem\\n/workspace',
      focusKey: 'config-mcp-args',
    });
    argsInput.addEventListener('input', () => { editor.argsText = argsInput.value; clearError(); });
    fields.push(h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-mcp-args' } }, '启动参数 args', h('span', { class: 'optional', text: '可选' })),
      argsInput,
      h('p', { class: 'field-hint', text: '每行一个参数，空行忽略；保存为字符串数组。' }),
    ));

    if (editor.transport === 'stdio') {
      const cwdInput = cfgInput({
        id: 'config-mcp-cwd',
        value: editor.cwd,
        placeholder: '可选，如 /workspace',
        className: 'mono',
        maxlength: 2000,
        spellcheck: false,
        disabled: saving,
        focusKey: 'config-mcp-cwd',
      });
      cwdInput.addEventListener('input', () => { editor.cwd = cwdInput.value; clearError(); });
      fields.push(h('div', { class: 'field' },
        h('label', { class: 'field-label', attrs: { for: 'config-mcp-cwd' } }, '工作目录 cwd', h('span', { class: 'optional', text: '可选' })),
        cwdInput,
      ));
    }
  } else {
    const urlInput = cfgInput({
      id: 'config-mcp-url',
      value: editor.url,
      placeholder: '如 https://example.com/mcp 或 http://127.0.0.1:8080/sse',
      className: 'mono',
      maxlength: 2000,
      spellcheck: false,
      disabled: saving,
      focusKey: 'config-mcp-url',
    });
    urlInput.addEventListener('input', () => { editor.url = urlInput.value; clearError(); });
    fields.push(h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-mcp-url' } }, '服务地址 url', h('span', { class: 'req', text: '*' })),
      urlInput,
    ));

    const headerInput = cfgTextarea({
      id: 'config-mcp-headers',
      value: editor.headerText,
      rows: 3,
      maxlength: 8000,
      className: 'mono',
      spellcheck: false,
      disabled: saving || editor.clearHeaders,
      placeholder: editor.headerKeys.length ? '留空保持已有 headers；填写则整体替换（每行一个 key=value）' : '可选，每行一个 key=value，如 Authorization=Bearer xxx',
      focusKey: 'config-mcp-headers',
    });
    headerInput.addEventListener('input', () => { editor.headerText = headerInput.value; clearError(); });
    const headerClear = editor.headerKeys.length
      ? h('input', { type: 'checkbox', id: 'config-mcp-clear-headers', checked: Boolean(editor.clearHeaders), disabled: saving })
      : null;
    if (headerClear) {
      headerClear.addEventListener('change', () => {
        editor.clearHeaders = headerClear.checked;
        if (editor.clearHeaders) {
          editor.headerText = '';
          headerInput.value = '';
        }
        headerInput.disabled = editor.clearHeaders || saving;
        clearError();
      });
    }
    fields.push(h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-mcp-headers' } },
        '请求头 headers',
        h('span', { class: 'optional', text: '可选 · write-only' }),
        editor.headerKeys.length ? badgeNode(`已配置 ${editor.headerKeys.length} 项`, 'green', { dot: true }) : null,
      ),
      headerInput,
      headerClear
        ? h('label', { class: 'check config-key-clear', attrs: { for: 'config-mcp-clear-headers' } },
            headerClear,
            h('span', { class: 'check-text' }, h('span', { text: `清除已保存的 headers（${editor.headerKeys.length} 项，保存后生效）` })),
          )
        : null,
      h('p', { class: 'field-hint', text: '每行一个 key=value；值不会回显。编辑时留空保持原值，填写新内容表示整体替换，也可以勾选清除。' }),
    ));
  }

  if (editor.envKeys.length || editor.envText || editor.transport) {
    const envInput = cfgTextarea({
      id: 'config-mcp-env',
      value: editor.envText,
      rows: 3,
      maxlength: 8000,
      className: 'mono',
      spellcheck: false,
      disabled: saving || editor.clearEnv,
      placeholder: editor.envKeys.length ? '留空保持已有 env；填写则整体替换（每行一个 KEY=value）' : '可选，每行一个 KEY=value',
      focusKey: 'config-mcp-env',
    });
    envInput.addEventListener('input', () => { editor.envText = envInput.value; clearError(); });
    const envClear = editor.envKeys.length
      ? h('input', { type: 'checkbox', id: 'config-mcp-clear-env', checked: Boolean(editor.clearEnv), disabled: saving })
      : null;
    if (envClear) {
      envClear.addEventListener('change', () => {
        editor.clearEnv = envClear.checked;
        if (editor.clearEnv) {
          editor.envText = '';
          envInput.value = '';
        }
        envInput.disabled = editor.clearEnv || saving;
        clearError();
      });
    }
    fields.push(h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-mcp-env' } },
        '环境变量 env',
        h('span', { class: 'optional', text: '可选 · write-only' }),
        editor.envKeys.length ? badgeNode(`已配置 ${editor.envKeys.length} 项`, 'green', { dot: true }) : null,
      ),
      envInput,
      envClear
        ? h('label', { class: 'check config-key-clear', attrs: { for: 'config-mcp-clear-env' } },
            envClear,
            h('span', { class: 'check-text' }, h('span', { text: `清除已保存的 env（${editor.envKeys.length} 项，保存后生效）` })),
          )
        : null,
      h('p', { class: 'field-hint', text: '每行一个 KEY=value；值不会回显。编辑时留空保持原值，填写新内容表示整体替换，也可以勾选清除。' }),
    ));
  }

  const timeoutInput = cfgInput({
    id: 'config-mcp-timeout',
    type: 'number',
    min: 1,
    max: 120,
    step: 1,
    value: editor.timeoutSecs,
    inputmode: 'numeric',
    disabled: saving,
    focusKey: 'config-mcp-timeout',
  });
  timeoutInput.addEventListener('input', () => { editor.timeoutSecs = timeoutInput.value; clearError(); });

  const errorEl = h('div', {
    class: 'cfg-alert tone-red',
    id: 'config-mcp-editor-error',
    role: 'alert',
    hidden: !editor.error,
  }, svgIcon('alert-triangle'), h('span', { text: editor.error || '' }));

  const closeBtn = buttonNode({
    icon: 'x',
    cls: 'icon-btn',
    focusKey: 'config-mcp-editor-close',
    ariaLabel: '关闭 MCP 服务编辑器',
    title: '取消编辑',
    disabled: saving,
    onClick: () => closeMcpEditor(),
  });
  closeBtn.id = 'config-mcp-editor-close';

  const cancelBtn = buttonNode({
    label: '取消',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-mcp-editor-cancel',
    disabled: saving,
    onClick: () => closeMcpEditor(),
  });
  cancelBtn.id = 'config-mcp-editor-cancel';

  const saveBtn = h('button', {
    type: 'button',
    id: 'config-mcp-editor-save',
    class: `btn btn-primary btn-sm${saving ? ' is-busy' : ''}`,
    disabled: saving,
    dataset: { focusKey: 'config-mcp-editor-save' },
    attrs: { 'aria-label': isEdit ? '保存 MCP 服务修改' : '创建 MCP 服务' },
    on: { click: () => { void saveMcpEditor(); } },
  }, svgIcon('check'), h('span', { text: saving ? '保存并发现中…' : (isEdit ? '保存修改' : '创建并发现工具') }));

  const editorView = h('div', { class: 'cfg-tool-editor-inner' },
    h('div', { class: 'cfg-tool-editor-head' },
      h('div', { class: 'cfg-tool-editor-title-wrap' },
        h('p', { class: 'eyebrow', text: isEdit ? 'Edit MCP Server' : 'New MCP Server' }),
        h('h3', { class: 'cfg-tool-editor-title', text: isEdit ? '编辑 MCP 服务' : '添加 MCP 服务' }),
      ),
      closeBtn,
    ),
    h('p', { class: 'cfg-tool-editor-note', text: isEdit ? 'ID 创建后不可修改；保存后立即持久化，并通过服务端重新发现该 MCP 服务提供的工具。env / headers 的值只写不回显。' : '保存后立即持久化并尝试连接发现工具；发现的工具会出现在「工具列表」中。env / headers 的值不会回显。' }),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-mcp-id' } },
        'MCP 服务 ID（id）', h('span', { class: 'req', text: '*' }),
        isEdit ? badgeNode('不可修改', 'gray') : null,
      ),
      idInput,
    ),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-mcp-title' } }, '显示名称 title', h('span', { class: 'optional', text: '可选' })),
      titleInput,
    ),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-mcp-description' } }, '描述 description', h('span', { class: 'optional', text: '可选' })),
      descInput,
    ),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-mcp-transport' } }, '传输方式 transport', h('span', { class: 'req', text: '*' })),
      transportSelect,
      h('p', { class: 'field-hint', text: '推荐本地 stdio；HTTP / SSE 直连；SSH 远程启动 stdio 为次级选项。' }),
    ),
    fields,
    h('div', { class: 'cfg-form-grid cfg-tool-editor-grid' },
      cfgField({ label: '超时（秒）timeout_secs', hint: '1–120 秒。' }, timeoutInput),
    ),
    h('div', { class: 'cfg-tool-editor-checks' },
      toolCheckCard('config-mcp-enabled', '启用该 MCP 服务（enabled）',
        '禁用后其工具保留但不可用，Workflow 也会看到不可用状态。',
        editor.enabled, saving, (checked) => { editor.enabled = checked; clearError(); }),
    ),
    errorEl,
    h('div', { class: 'cfg-tool-editor-actions' }, cancelBtn, saveBtn),
  );

  container.replaceChildren(editorView);
  updateMcpToolbar();
}

async function loadMcpServers(opts) {
  const cfg = app.ui.config;
  const options = opts || {};
  const token = (cfg.mcpToken || 0) + 1;
  cfg.mcpToken = token;
  const keep = options.keep === true && Array.isArray(cfg.mcpServers);
  if (options.reset === true && !keep) {
    cfg.mcpServers = null;
    cfg.mcpLoaded = false;
  }
  cfg.mcpLoading = true;
  if (!keep) cfg.mcpError = null;
  if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'mcp') {
    renderMcpList();
    updateMcpToolbar();
  }
  updateToolsSubtabNav();
  try {
    const data = await api.getMcpServers();
    if (cfg.mcpToken !== token) return;
    cfg.mcpServers = extractMcpServers(data).map(normalizeMcpServer);
    cfg.mcpLoading = false;
    cfg.mcpError = null;
    cfg.mcpLoaded = true;
    if (app.modal.id === 'modal-config') {
      updateToolsSubtabNav();
      renderConfigTabs();
      if (cfg.activeTab === 'tools' && cfg.toolSubTab === 'mcp' && byId('config-mcp-list')) {
        renderMcpList();
        if (cfg.mcpEditor) rerenderOpenToolEditor('mcp');
        else renderMcpEditor();
        updateMcpToolbar();
      }
      if (options.manual === true) toastInfo('MCP 服务列表已刷新', `共 ${cfg.mcpServers.length} 个 MCP 服务。`);
    }
  } catch (err) {
    if (cfg.mcpToken !== token) return;
    cfg.mcpLoading = false;
    if (keep) {
      cfg.mcpError = null;
      if (options.silent !== true) toastError('刷新 MCP 服务列表失败', err && err.message ? String(err.message) : '请稍后重试。');
      if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'mcp') renderMcpList();
    } else {
      cfg.mcpServers = null;
      cfg.mcpError = err || new Error('无法读取 MCP 服务列表。');
      if (app.modal.id === 'modal-config') {
        updateToolsSubtabNav();
        if (cfg.activeTab === 'tools' && cfg.toolSubTab === 'mcp' && byId('config-mcp-list')) renderMcpList();
      }
    }
  }
}

async function toggleMcpServer(server, nextEnabled) {
  if (!server || !server.id) return;
  const cfg = app.ui.config;
  const id = server.id;
  const key = toolBusyKey('mcp', 'toggle', id);
  if (isToolBusy(key)) return;
  setToolBusy(key, true);
  renderMcpList({ focusKey: `config-mcp-toggle-${id}` });
  try {
    const res = await api.updateMcpServer(id, { enabled: nextEnabled });
    if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认 MCP 服务状态已更新。'));
    cfg.mcpServers = asArray(cfg.mcpServers).map((item) => (item.id === id ? { ...item, enabled: nextEnabled } : item));
    setToolBusy(key, false);
    toastSuccess(nextEnabled ? 'MCP 服务已启用' : 'MCP 服务已禁用', `${server.title || id} 已${nextEnabled ? '启用' : '禁用'}并立即生效。`);
    renderConfigToolsSubpage({ focusKey: `config-mcp-toggle-${id}` });
    await Promise.all([
      loadMcpServers({ keep: true, silent: true }),
      loadConfigTools({ keep: true, silent: true }),
    ]);
  } catch (err) {
    setToolBusy(key, false);
    renderMcpList({ focusKey: `config-mcp-toggle-${id}` });
    toastError('切换 MCP 服务状态失败', err && err.message ? String(err.message) : '请稍后重试。');
  }
}

function extractMcpTestResult(res, server) {
  const okFlag = !(res && (res.ok === false || res.success === false || res.status === 'error' || res.connected === false))
    && !(res && (typeof res.error === 'string' && res.error.trim()))
    && !(res && res.error && typeof res.error === 'object');
  const rawCount = res && (res.tools_count !== undefined ? res.tools_count
    : (res.discovered_tools_count !== undefined ? res.discovered_tools_count
      : (res.tool_count !== undefined ? res.tool_count
        : (Array.isArray(res.tools) ? res.tools.length
          : (Array.isArray(res.discovered_tools) ? res.discovered_tools.length : undefined)))));
  let count = rawCount === undefined ? null : Number(rawCount);
  if (!Number.isFinite(count)) count = null;
  if (okFlag) {
    const countText = count === null ? (server && Number.isFinite(Number(server.toolsCount)) ? `发现 ${server.toolsCount} 个工具` : '连接成功') : `发现 ${count} 个工具`;
    const extra = configToolText(res && (res.detail || res.message || res.status_message));
    return { state: 'ok', message: extra && !extra.includes('发现') ? `${countText} · ${extra}` : countText };
  }
  return { state: 'error', message: toolResponseErrorMessage(res, 'MCP 连接测试失败') };
}

async function testMcpServer(server) {
  if (!server || !server.id) return;
  const cfg = app.ui.config;
  const id = server.id;
  const key = toolBusyKey('mcp', 'test', id);
  if (isToolBusy(key)) return;
  setToolBusy(key, true);
  if (!(cfg.mcpTestResults instanceof Map)) cfg.mcpTestResults = new Map();
  cfg.mcpTestResults.set(id, { state: 'running' });
  renderMcpList({ focusKey: `config-mcp-test-${id}` });
  try {
    const res = await api.testMcpServer(id);
    const result = extractMcpTestResult(res, server);
    cfg.mcpTestResults.set(id, result);
    if (result.state === 'ok') toastSuccess('MCP 测试成功', `${server.title || id}：${result.message}`);
    else toastError('MCP 测试失败', `${server.title || id}：${result.message}`);
    setToolBusy(key, false);
    renderConfigToolsSubpage({ focusKey: `config-mcp-test-${id}` });
    await Promise.all([
      loadMcpServers({ keep: true, silent: true }),
      loadConfigTools({ keep: true, silent: true }),
    ]);
  } catch (err) {
    const message = err && err.message ? String(err.message) : 'MCP 连接测试失败';
    cfg.mcpTestResults.set(id, { state: 'error', message });
    setToolBusy(key, false);
    renderConfigToolsSubpage({ focusKey: `config-mcp-test-${id}` });
    toastError('MCP 测试失败', `${server.title || id}：${message}`);
  }
}

function requestDeleteMcpServer(server) {
  if (!server || !server.id) return;
  const id = server.id;
  const key = toolBusyKey('mcp', 'delete', id);
  if (isToolBusy(key)) return;
  if (app.ui.config.mcpEditor) {
    toastWarn('请先结束当前 MCP 编辑', '保存或取消右侧 MCP 编辑后再删除。');
    return;
  }
  openConfigConfirm({
    title: '删除 MCP 服务',
    message: `确定删除 MCP 服务「${server.title || id}」(${id}) 吗？`,
    detail: '此操作立即生效且不可撤销；其发现的 MCP 工具也会从工具列表中移除。',
    confirmLabel: '删除 MCP 服务',
    tone: 'danger',
    errorTitle: '删除 MCP 服务失败',
    onConfirm: async () => {
      const cfg = app.ui.config;
      setToolBusy(key, true);
      try {
        const res = await api.deleteMcpServer(id);
        if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认 MCP 服务已删除。'));
        cfg.mcpServers = asArray(cfg.mcpServers).filter((item) => item.id !== id);
        if (cfg.mcpTestResults instanceof Map) cfg.mcpTestResults.delete(id);
        if (cfg.toolDetailsOpen instanceof Set) cfg.toolDetailsOpen.delete(`mcp:${id}`);
        if (cfg.mcpEditor && cfg.mcpEditor.originalId === id) cfg.mcpEditor = null;
        toastSuccess('MCP 服务已删除', `${server.title || id} 已从 MCP 服务列表移除。`);
        renderConfigTabs();
        renderConfigToolsSubpage({ focusKey: 'config-mcp-add-btn' });
        await Promise.all([
          loadMcpServers({ keep: true, silent: true }),
          loadConfigTools({ keep: true, silent: true }),
        ]);
      } finally {
        setToolBusy(key, false);
      }
    },
  });
}
/* ------------------------------ SSH 主机 ------------------------------ */

function normalizeSshHost(raw) {
  const host = raw && typeof raw === 'object' ? raw : {};
  const id = configToolText(host.name || host.id || host.host_id);
  const privateKeyPath = configToolText(host.private_key_path);
  let auth = configToolText(host.auth || host.auth_method).toLowerCase();
  if (auth !== 'password' && auth !== 'key') auth = privateKeyPath && host.password_configured !== true ? 'key' : 'password';
  let portRaw = host.port !== undefined && host.port !== null && host.port !== '' ? host.port : 22;
  let port = Number(portRaw);
  if (!Number.isFinite(port)) port = 22;
  return {
    id,
    name: id,
    title: configToolText(host.title) || id,
    host: configToolText(host.host || host.hostname),
    port,
    user: configToolText(host.user || host.username),
    auth,
    passwordConfigured: host.password_configured === true || host.has_password === true || host.password_set === true,
    privateKeyPath,
    keyPassphraseConfigured: host.key_passphrase_configured === true || host.has_key_passphrase === true,
    sudoPasswordConfigured: host.sudo_password_configured === true || host.has_sudo_password === true,
    workdir: configToolText(host.workdir) || '/tmp/baton-work',
    strictHostKeyChecking: configToolText(host.strict_host_key_checking) || 'accept-new',
    enabled: host.enabled !== false,
  };
}

function extractSshHosts(data) {
  if (Array.isArray(data)) return data;
  if (data && typeof data === 'object') {
    const raw = data.hosts !== undefined ? data.hosts
      : (data.ssh_hosts !== undefined ? data.ssh_hosts
        : (data.sshHosts !== undefined ? data.sshHosts
          : (data.items !== undefined ? data.items : [])));
    if (Array.isArray(raw)) return raw;
    if (raw && typeof raw === 'object') {
      return Object.entries(raw).map(([name, value]) => ({
        ...(value && typeof value === 'object' ? value : {}),
        name: (value && (value.name || value.id)) || name,
      }));
    }
  }
  return [];
}

function extractLocalSudoConfigured(data) {
  if (!data || typeof data !== 'object' || Array.isArray(data)) return null;
  if (typeof data.local_sudo_password_configured === 'boolean') return data.local_sudo_password_configured;
  if (data.local && typeof data.local === 'object' && typeof data.local.sudo_password_configured === 'boolean') return data.local.sudo_password_configured;
  if (typeof data.local_sudo_configured === 'boolean') return data.local_sudo_configured;
  if (data.settings && typeof data.settings === 'object' && typeof data.settings.local_sudo_password_configured === 'boolean') {
    return data.settings.local_sudo_password_configured;
  }
  return null;
}

function sshAuthMeta(auth) {
  return auth === 'key' ? SSH_AUTH_META.key : SSH_AUTH_META.password;
}

function buildLocalSudoPayload(password, clear) {
  if (clear) return { clear_sudo_password: true };
  return { sudo_password: password };
}

function buildSshPage() {
  const cfg = app.ui.config;
  const refreshBtn = buttonNode({
    label: '刷新',
    icon: 'refresh',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-ssh-refresh-btn',
    ariaLabel: '刷新 SSH 主机列表',
    title: '重新读取 /api/ssh-hosts',
    disabled: Boolean(cfg.sshLoading),
    onClick: () => {
      if (app.ui.config.sshLoading) return;
      void loadSshHosts({ keep: true, manual: true, silent: false });
    },
  });
  refreshBtn.id = 'config-ssh-refresh-btn';

  const addBtn = buttonNode({
    label: '添加 SSH 主机',
    icon: 'plus',
    cls: 'btn btn-primary btn-sm',
    focusKey: 'config-ssh-add-btn',
    ariaLabel: '添加 SSH 主机',
    title: cfg.sshEditor ? '请先保存或取消当前 SSH 主机编辑' : '添加 SSH 主机',
    disabled: Boolean(cfg.sshEditor),
    onClick: () => {
      if (app.ui.config.sshEditor) return;
      openSshEditorCreate();
    },
  });
  addBtn.id = 'config-ssh-add-btn';

  const toolbar = h('div', { class: 'cfg-tools-toolbar' },
    h('div', { class: 'cfg-ssh-toolbar-title' },
      svgIcon('shield'),
      h('span', { text: '远程 SSH 主机与提权凭据' }),
    ),
    h('div', { class: 'cfg-tools-toolbar-right' }, refreshBtn, addBtn),
  );

  const sudoBusy = isToolBusy(toolBusyKey('ssh', 'local-sudo', 'save')) || isToolBusy(toolBusyKey('ssh', 'local-sudo', 'clear'));
  const localSudoConfigured = cfg.localSudoConfigured === true;
  const localInput = cfgInput({
    id: 'config-ssh-local-sudo-input',
    type: 'password',
    value: cfg.localSudoInput || '',
    placeholder: localSudoConfigured ? '已配置本机 sudo 密码；留空保持不变，填写以更新' : '输入本机 sudo 密码（write-only，不回显）',
    autocomplete: 'new-password',
    spellcheck: false,
    maxlength: 512,
    disabled: sudoBusy,
    focusKey: 'config-ssh-local-sudo-input',
    ariaLabel: '本机 sudo 密码',
  });
  localInput.addEventListener('input', () => {
    app.ui.config.localSudoInput = localInput.value;
    updateSshToolbar();
  });
  const localSaveBtn = buttonNode({
    label: '保存本机 sudo 密码',
    icon: 'check',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-ssh-local-sudo-save',
    disabled: sudoBusy || !configTrim(cfg.localSudoInput || ''),
    title: '保存本机 sudo 密码（PUT /api/ssh-hosts/local）',
    onClick: () => { void saveLocalSudoPassword(); },
  });
  localSaveBtn.id = 'config-ssh-local-sudo-save';
  const localClearBtn = buildConfigDeleteButton({
    label: '清除本机 sudo 密码',
    id: 'config-ssh-local-sudo-clear',
    focusKey: 'config-ssh-local-sudo-clear',
    disabled: sudoBusy || !localSudoConfigured,
    title: localSudoConfigured ? '清除已保存的本机 sudo 密码' : '当前未配置本机 sudo 密码',
    onClick: () => requestClearLocalSudoPassword(),
  });
  const localSudoCard = h('div', { class: 'cfg-local-sudo-card', id: 'config-ssh-local-sudo' },
    h('div', { class: 'cfg-local-sudo-head' },
      h('div', { class: 'cfg-card-title' }, svgIcon('shield'), h('span', { text: '本机 sudo 密码' })),
      localSudoConfigured
        ? badgeNode('已配置', 'green', { dot: true })
        : badgeNode('未配置', 'amber', { dot: true }),
      h('span', { class: 'cfg-card-hint', text: '用于本地 CLI 工具 use_sudo 提权，只写不回显。' }),
    ),
    h('div', { class: 'cfg-local-sudo-row' }, localInput, localSaveBtn, localClearBtn),
  );

  const listPane = h('div', { class: 'cfg-tools-list-pane', dataset: { scrollKey: 'ssh-list' } },
    h('div', { class: 'config-tool-list cfg-tool-list', id: 'config-ssh-list' }),
  );
  const editorPane = h('div', {
    class: 'cfg-tools-editor-pane',
    id: 'config-ssh-editor',
    dataset: { scrollKey: 'ssh-editor' },
    hidden: true,
  });
  const layout = h('div', {
    class: `cfg-tools-layout${cfg.sshEditor ? ' has-editor' : ''}`,
    id: 'config-ssh-layout',
  }, listPane, editorPane);

  return h('div', { class: 'cfg-tools-page', id: 'config-ssh-page' }, toolbar, localSudoCard, layout);
}

function updateSshToolbar() {
  const cfg = app.ui.config;
  const addBtn = byId('config-ssh-add-btn');
  if (addBtn) {
    const disabled = Boolean(cfg.sshEditor);
    setBaseDisabled(addBtn, disabled);
    addBtn.title = disabled ? '请先保存或取消当前 SSH 主机编辑' : '添加 SSH 主机';
  }
  const refreshBtn = byId('config-ssh-refresh-btn');
  if (refreshBtn) {
    const loading = Boolean(cfg.sshLoading);
    setBaseDisabled(refreshBtn, loading);
    refreshBtn.classList.toggle('is-busy', loading);
    refreshBtn.title = loading ? '正在刷新 SSH 主机列表…' : '重新读取 /api/ssh-hosts';
  }
  const saveBtn = byId('config-ssh-local-sudo-save');
  if (saveBtn) {
    const busy = isToolBusy(toolBusyKey('ssh', 'local-sudo', 'save')) || isToolBusy(toolBusyKey('ssh', 'local-sudo', 'clear'));
    setBaseDisabled(saveBtn, busy || !configTrim(cfg.localSudoInput || ''));
    saveBtn.classList.toggle('is-busy', busy);
  }
  const clearBtn = byId('config-ssh-local-sudo-clear');
  if (clearBtn) {
    const busy = isToolBusy(toolBusyKey('ssh', 'local-sudo', 'save')) || isToolBusy(toolBusyKey('ssh', 'local-sudo', 'clear'));
    setBaseDisabled(clearBtn, busy || cfg.localSudoConfigured !== true);
  }
}

function buildSshHostCard(host) {
  const cfg = app.ui.config;
  const id = host.id;
  const title = host.title || id || '未命名 SSH 主机';
  const authMeta = sshAuthMeta(host.auth);
  const editorOpen = Boolean(cfg.sshEditor);
  const editingThis = Boolean(cfg.sshEditor && cfg.sshEditor.mode === 'edit' && cfg.sshEditor.originalId === id);
  const testKey = toolBusyKey('ssh', 'test', id);
  const deleteKey = toolBusyKey('ssh', 'delete', id);
  const testBusy = isToolBusy(testKey);
  const deleteBusy = isToolBusy(deleteKey);
  const testResult = cfg.sshTestResults instanceof Map ? cfg.sshTestResults.get(id) : null;
  const openKey = `ssh:${id}`;
  const openDetails = cfg.toolDetailsOpen instanceof Set && cfg.toolDetailsOpen.has(openKey);

  const testBtn = buttonNode({
    label: testBusy ? '测试中…' : '测试',
    icon: 'bolt',
    cls: 'btn btn-ghost btn-sm',
    focusKey: `config-ssh-test-${id}`,
    ariaLabel: `测试 SSH 主机 ${title}`,
    title: '调用 /api/ssh-hosts/{id}/test 测试连接',
    disabled: testBusy,
    onClick: () => { void testSshHost(host); },
  });
  testBtn.id = `config-ssh-test-${id}`;

  const editBtn = buttonNode({
    label: '编辑',
    icon: 'edit',
    cls: 'btn btn-ghost btn-sm',
    focusKey: `config-ssh-edit-${id}`,
    ariaLabel: `编辑 SSH 主机 ${title}`,
    title: editorOpen ? '请先保存或取消当前 SSH 主机编辑' : '编辑 SSH 主机',
    disabled: editorOpen,
    onClick: () => openSshEditorEdit(host),
  });
  editBtn.id = `config-ssh-edit-${id}`;

  const deleteBtn = buildConfigDeleteButton({
    label: '删除',
    id: `config-ssh-delete-${id}`,
    focusKey: `config-ssh-delete-${id}`,
    ariaLabel: `删除 SSH 主机 ${title}`,
    title: deleteBusy ? '正在删除…' : (editorOpen ? '请先保存或取消当前 SSH 主机编辑' : '删除 SSH 主机'),
    disabled: deleteBusy || editorOpen,
    onClick: () => requestDeleteSshHost(host),
  });

  const tags = [
    badgeNode(`${host.user || '?'}@${host.host || '?'}:${host.port || 22}`, 'cyan'),
    host.sudoPasswordConfigured
      ? badgeNode('sudo 密码已配置', 'green', { dot: true })
      : badgeNode('sudo 密码未配置', 'gray'),
  ];
  if (host.auth === 'password') {
    if (host.passwordConfigured) tags.push(badgeNode('登录密码已配置', 'green'));
  } else if (host.privateKeyPath) {
    tags.push(badgeNode(`私钥 ${host.privateKeyPath}`, 'blue'));
    if (host.keyPassphraseConfigured) tags.push(badgeNode('私钥口令已配置', 'green'));
  }

  const detailBlocks = [
    h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: '连接信息' }),
      h('div', { class: 'cfg-tool-schema' },
        h('span', { class: 'cfg-tool-schema-item mono', text: `host: ${host.host || '?'}` }),
        h('span', { class: 'cfg-tool-schema-item mono', text: `port: ${host.port || 22}` }),
        h('span', { class: 'cfg-tool-schema-item mono', text: `user: ${host.user || '?'}` }),
        h('span', { class: 'cfg-tool-schema-item mono', text: `workdir: ${host.workdir || '/tmp/baton-work'}` }),
        h('span', { class: 'cfg-tool-schema-item mono', text: `strict_host_key_checking: ${host.strictHostKeyChecking || 'accept-new'}` }),
      ),
    ),
  ];
  if (host.auth === 'key') {
    detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
      h('span', { class: 'cfg-tool-label', text: '私钥配置' }),
      h('div', { class: 'cfg-tool-schema' },
        h('span', { class: 'cfg-tool-schema-item mono', text: host.privateKeyPath || '（未设置私钥路径）' }),
        h('span', { class: 'cfg-tool-schema-item mono', text: host.keyPassphraseConfigured ? '口令已配置（不回显）' : '口令未配置' }),
      ),
    ));
  }
  detailBlocks.push(h('div', { class: 'cfg-tool-detail-block' },
    h('span', { class: 'cfg-tool-label', text: '凭据状态（值不回显）' }),
    h('div', { class: 'cfg-tool-schema' },
      h('span', { class: 'cfg-tool-schema-item mono', text: `password: ${host.passwordConfigured ? '已配置' : '未配置'}` }),
      h('span', { class: 'cfg-tool-schema-item mono', text: `key_passphrase: ${host.keyPassphraseConfigured ? '已配置' : '未配置'}` }),
      h('span', { class: 'cfg-tool-schema-item mono', text: `sudo_password: ${host.sudoPasswordConfigured ? '已配置' : '未配置'}` }),
    ),
  ));

  const detailsNode = h('details', {
    class: 'cfg-tool-details',
    open: openDetails,
    dataset: { sshDetails: id },
    on: {
      toggle: (event) => {
        const target = event.currentTarget;
        if (!(app.ui.config.toolDetailsOpen instanceof Set)) app.ui.config.toolDetailsOpen = new Set();
        if (target.open) app.ui.config.toolDetailsOpen.add(openKey);
        else app.ui.config.toolDetailsOpen.delete(openKey);
      },
    },
  },
    h('summary', null,
      svgIcon('chevron-right', 'icon chev'),
      h('span', { text: '连接参数 / 凭据状态' }),
    ),
    h('div', { class: 'cfg-tool-details-body' }, detailBlocks),
  );

  return h('article', {
    class: `cfg-tool-card cfg-ssh-card${host.enabled === false ? ' is-disabled' : ''}`,
    dataset: { sshHost: id },
  },
    h('div', { class: 'cfg-tool-head' },
      h('div', { class: 'cfg-tool-title-wrap' },
        h('span', { class: 'cfg-tool-title', text: title }),
        h('code', { class: 'cfg-tool-name mono', text: id }),
        badgeNode(authMeta.label, authMeta.tone, { dot: true }),
        badgeNode(host.enabled === false ? '已禁用' : '已启用', host.enabled === false ? 'amber' : 'green', { dot: true }),
      ),
      h('div', { class: 'cfg-tool-actions' }, testBtn, editBtn, deleteBtn),
    ),
    h('div', { class: 'cfg-tool-tags' }, tags),
    toolTestResultNode(testResult),
    detailsNode,
  );
}

function renderSshList(opts) {
  const container = byId('config-ssh-list');
  if (!container) return;
  const cfg = app.ui.config;
  const options = opts || {};
  let focusKey = options.focusKey || null;
  if (!focusKey && document.activeElement && container.contains(document.activeElement)) {
    focusKey = document.activeElement.getAttribute('data-focus-key');
  }
  const frag = document.createDocumentFragment();
  if (cfg.sshLoading && !Array.isArray(cfg.sshHosts)) {
    frag.appendChild(h('div', { class: 'cfg-tools-state', attrs: { role: 'status' } },
      h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }),
      h('span', { text: '正在读取 SSH 主机列表…' }),
    ));
  } else if (cfg.sshError && !Array.isArray(cfg.sshHosts)) {
    const message = cfg.sshError && cfg.sshError.message ? String(cfg.sshError.message) : '无法读取 SSH 主机列表，请稍后重试。';
    const retry = buttonNode({
      label: '重新读取',
      icon: 'refresh',
      cls: 'btn btn-ghost btn-sm',
      focusKey: 'config-ssh-retry',
      onClick: () => { void loadSshHosts({ reset: true, silent: false }); },
    });
    retry.id = 'config-ssh-retry';
    frag.appendChild(h('div', { class: 'cfg-tools-state cfg-tools-error', attrs: { role: 'alert' } },
      svgIcon('alert-triangle'),
      h('div', { class: 'cfg-tools-error-body' },
        h('p', { class: 'cfg-tools-error-text', text: message }),
        h('div', { class: 'cfg-tools-error-actions' }, retry),
      ),
    ));
  } else if (!Array.isArray(cfg.sshHosts)) {
    frag.appendChild(h('div', { class: 'cfg-tools-state' }, h('span', { text: '尚未读取 SSH 主机列表。' })));
  } else {
    const hosts = cfg.sshHosts;
    if (!hosts.length) {
      const addBtn = buttonNode({
        label: '添加 SSH 主机',
        icon: 'plus',
        cls: 'btn btn-primary btn-sm',
        focusKey: 'config-ssh-empty-add',
        disabled: Boolean(cfg.sshEditor),
        onClick: () => openSshEditorCreate(),
      });
      frag.appendChild(h('div', { class: 'cfg-empty cfg-empty-sm' },
        h('span', { class: 'cfg-empty-icon' }, svgIcon('shield')),
        h('strong', { text: '暂无 SSH 主机' }),
        h('p', { text: '添加 SSH 主机后，可用于远程 CLI 工具（scope=remote）或 SSH 远程启动 stdio MCP 服务。' }),
        addBtn,
      ));
    } else {
      frag.appendChild(h('div', { class: 'cfg-tools-summary' },
        h('span', { text: `共 ${hosts.length} 个 SSH 主机` }),
        cfg.sshLoading ? h('span', { class: 'cfg-tools-refreshing' }, h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), h('span', { text: '刷新中…' })) : null,
      ));
      frag.appendChild(h('div', { class: 'cfg-tool-list' }, hosts.map(buildSshHostCard)));
    }
  }
  container.replaceChildren(frag);
  if (focusKey) {
    const target = findByFocusKey(container, focusKey);
    if (target && !target.disabled) {
      try {
        target.focus({ preventScroll: true });
        if (typeof target.scrollIntoView === 'function') target.scrollIntoView({ block: 'nearest' });
      } catch { /* ignore */ }
    }
  }
  updateSshToolbar();
}

function openSshEditorCreate() {
  const cfg = app.ui.config;
  if (cfg.sshEditor) return;
  cfg.sshEditor = {
    mode: 'create',
    originalId: '',
    id: '',
    title: '',
    host: '',
    port: '22',
    user: '',
    auth: 'password',
    password: '',
    clearPassword: false,
    passwordConfigured: false,
    privateKeyPath: '',
    keyPassphrase: '',
    clearKeyPassphrase: false,
    keyPassphraseConfigured: false,
    sudoPassword: '',
    clearSudoPassword: false,
    sudoPasswordConfigured: false,
    workdir: '/tmp/baton-work',
    strictHostKeyChecking: 'accept-new',
    enabled: true,
    error: null,
    saving: false,
  };
  clearConfigModalError();
  renderConfigToolsSubpage({ focusKey: 'config-ssh-id' });
}

function openSshEditorEdit(host) {
  const cfg = app.ui.config;
  if (cfg.sshEditor || !host) return;
  cfg.sshEditor = {
    mode: 'edit',
    originalId: host.id,
    id: host.id,
    title: host.title || '',
    host: host.host || '',
    port: String(host.port || 22),
    user: host.user || '',
    auth: host.auth === 'key' ? 'key' : 'password',
    password: '',
    clearPassword: false,
    passwordConfigured: host.passwordConfigured === true,
    privateKeyPath: host.privateKeyPath || '',
    keyPassphrase: '',
    clearKeyPassphrase: false,
    keyPassphraseConfigured: host.keyPassphraseConfigured === true,
    sudoPassword: '',
    clearSudoPassword: false,
    sudoPasswordConfigured: host.sudoPasswordConfigured === true,
    workdir: host.workdir || '/tmp/baton-work',
    strictHostKeyChecking: host.strictHostKeyChecking || 'accept-new',
    enabled: host.enabled !== false,
    error: null,
    saving: false,
  };
  clearConfigModalError();
  renderConfigToolsSubpage({ focusKey: 'config-ssh-title' });
}

function closeSshEditor() {
  const cfg = app.ui.config;
  if (!cfg.sshEditor || cfg.sshEditor.saving) return;
  cfg.sshEditor = null;
  clearConfigModalError();
  renderConfigToolsSubpage({ focusKey: 'config-ssh-add-btn' });
}

function collectSshEditorBody(editor, existingHosts) {
  const mode = editor.mode;
  const id = configTrim(editor.id);
  if (mode === 'create') {
    if (!id) configValidationFail('SSH 主机 ID 不能为空。', 'config-ssh-id');
    if (!/^[a-z][a-z0-9_-]{0,47}$/.test(id)) {
      configValidationFail('SSH 主机 ID 非法：需以小写字母开头，仅含小写字母、数字、下划线或连字符，最多 48 个字符。', 'config-ssh-id');
    }
    if (id === 'local') {
      configValidationFail('SSH 主机 ID 不能使用保留名 local。', 'config-ssh-id');
    }
    if (asArray(existingHosts).some((host) => configToolText(host.id).toLowerCase() === id.toLowerCase())) {
      configValidationFail(`SSH 主机 ID「${id}」已存在，请使用唯一名称。`, 'config-ssh-id');
    }
  }
  const title = configTrim(editor.title);
  const host = configTrim(editor.host);
  if (!host) configValidationFail('主机地址 host 不能为空。', 'config-ssh-host');
  if (Array.from(host).length > 255 || /[\s/\\]/.test(host)) configValidationFail('主机地址 host 非法：不能包含空白、斜杠或反斜杠，且不超过 255 个字符。', 'config-ssh-host');
  const port = configReadNumber(configTrim(editor.port), '端口 port', 'config-ssh-port', { integer: true, min: 1, max: 65535 });
  const user = configTrim(editor.user);
  if (!user) configValidationFail('登录用户 user 不能为空。', 'config-ssh-user');
  if (Array.from(user).length > 128 || /[\s@/]/.test(user)) configValidationFail('登录用户 user 非法：不能包含空白、@ 或 /，且不超过 128 个字符。', 'config-ssh-user');
  const auth = editor.auth === 'key' ? 'key' : 'password';
  const privateKeyPath = configTrim(editor.privateKeyPath);
  if (auth === 'key' && !privateKeyPath) {
    configValidationFail('私钥认证（auth=key）必须填写私钥路径 private_key_path。', 'config-ssh-private-key-path');
  }
  if (editor.clearPassword && configTrim(editor.password)) {
    configValidationFail('不能同时勾选清除登录密码并填写新密码。', 'config-ssh-password');
  }
  if (editor.clearKeyPassphrase && configTrim(editor.keyPassphrase)) {
    configValidationFail('不能同时勾选清除私钥口令并填写新口令。', 'config-ssh-key-passphrase');
  }
  if (editor.clearSudoPassword && configTrim(editor.sudoPassword)) {
    configValidationFail('不能同时勾选清除 sudo 密码并填写新密码。', 'config-ssh-sudo-password');
  }
  const workdir = configTrim(editor.workdir) || '/tmp/baton-work';
  if (Array.from(workdir).length > 1024 || /[\r\n\0]/.test(workdir)) configValidationFail('远程工作目录 workdir 非法。', 'config-ssh-workdir');
  const strict = ['accept-new', 'yes', 'no'].includes(editor.strictHostKeyChecking) ? editor.strictHostKeyChecking : 'accept-new';
  const body = {
    title: title || id,
    host,
    port,
    user,
    auth,
    private_key_path: auth === 'key' ? privateKeyPath : null,
    workdir,
    strict_host_key_checking: strict,
    enabled: Boolean(editor.enabled),
  };
  if (mode === 'create') {
    body.id = id;
  }
  if (auth === 'password') {
    if (editor.clearPassword) {
      body.password = null;
      body.clear_password = true;
    } else if (configTrim(editor.password)) {
      body.password = editor.password;
    }
  }
  if (auth === 'key') {
    if (editor.clearKeyPassphrase) {
      body.key_passphrase = null;
      body.clear_key_passphrase = true;
    } else if (configTrim(editor.keyPassphrase)) {
      body.key_passphrase = editor.keyPassphrase;
    }
  }
  if (editor.clearSudoPassword) {
    body.sudo_password = null;
    body.clear_sudo_password = true;
  } else if (configTrim(editor.sudoPassword)) {
    body.sudo_password = editor.sudoPassword;
  }
  return body;
}

async function saveSshEditor() {
  const cfg = app.ui.config;
  const editor = cfg.sshEditor;
  if (!editor || editor.saving) return;
  let body;
  try {
    body = collectSshEditorBody(editor, cfg.sshHosts);
  } catch (err) {
    const message = err && err.message ? String(err.message) : 'SSH 主机校验失败，请检查输入。';
    editor.error = message;
    renderConfigToolsSubpage({ focusKey: err && err.focusKey ? err.focusKey : 'config-ssh-editor-save' });
    toastWarn('SSH 主机校验失败', message);
    return;
  }
  editor.error = null;
  editor.saving = true;
  renderConfigToolsSubpage({ focusKey: 'config-ssh-editor-save' });
  try {
    const res = editor.mode === 'create'
      ? await api.createSshHost(body)
      : await api.updateSshHost(editor.originalId, body);
    if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认 SSH 主机已保存。'));
    const returned = res && res.host ? normalizeSshHost(res.host) : (res && res.ssh_host ? normalizeSshHost(res.ssh_host) : null);
    const savedId = returned ? returned.id : (editor.mode === 'create' ? body.id : editor.originalId);
    if (returned) {
      const list = asArray(cfg.sshHosts).slice();
      const idx = list.findIndex((item) => item.id === savedId);
      if (idx >= 0) list[idx] = returned;
      else list.push(returned);
      cfg.sshHosts = list;
    }
    const wasCreate = editor.mode === 'create';
    cfg.sshEditor = null;
    toastSuccess(wasCreate ? 'SSH 主机已添加' : 'SSH 主机已更新', `${savedId} 已保存并立即持久化。`);
    renderConfigToolsSubpage({ focusKey: wasCreate ? `config-ssh-test-${savedId}` : `config-ssh-edit-${savedId}` });
    await Promise.all([
      loadSshHosts({ keep: true, silent: true }),
      loadConfigTools({ keep: true, silent: true }),
    ]);
  } catch (err) {
    editor.saving = false;
    editor.error = err && err.message ? String(err.message) : 'SSH 主机保存失败，请稍后重试。';
    renderConfigToolsSubpage({ focusKey: 'config-ssh-editor-save' });
    toastError('保存 SSH 主机失败', editor.error);
  }
}

function renderSshEditor() {
  const cfg = app.ui.config;
  const container = byId('config-ssh-editor');
  const layout = byId('config-ssh-layout');
  if (!container || !layout) return;
  const editor = cfg.sshEditor;
  if (!editor) {
    container.hidden = true;
    layout.classList.remove('has-editor');
    clearNode(container);
    updateSshToolbar();
    return;
  }
  container.hidden = false;
  layout.classList.add('has-editor');

  const mode = editor.mode;
  const isEdit = mode === 'edit';
  const saving = Boolean(editor.saving);
  const clearError = () => {
    editor.error = null;
    const errEl = byId('config-ssh-editor-error');
    if (errEl) {
      errEl.hidden = true;
      errEl.textContent = '';
    }
  };

  const idInput = cfgInput({
    id: 'config-ssh-id',
    value: editor.id,
    placeholder: '如 target-ssh（小写字母、数字、下划线、连字符，≤48 字符）',
    maxlength: 48,
    disabled: saving,
    readOnly: isEdit,
    focusKey: 'config-ssh-id',
  });
  if (isEdit) idInput.classList.add('cfg-readonly-input');
  idInput.addEventListener('input', () => {
    if (isEdit) return;
    editor.id = idInput.value;
    clearError();
  });

  const titleInput = cfgInput({
    id: 'config-ssh-title',
    value: editor.title,
    placeholder: '显示名称，留空则使用 ID',
    maxlength: 100,
    disabled: saving,
    focusKey: 'config-ssh-title',
  });
  titleInput.addEventListener('input', () => { editor.title = titleInput.value; clearError(); });

  const hostInput = cfgInput({
    id: 'config-ssh-host',
    value: editor.host,
    placeholder: '主机名或 IP，如 10.0.0.5 或 ctf.example.com',
    className: 'mono',
    maxlength: 255,
    spellcheck: false,
    disabled: saving,
    focusKey: 'config-ssh-host',
  });
  hostInput.addEventListener('input', () => { editor.host = hostInput.value; clearError(); });

  const portInput = cfgInput({
    id: 'config-ssh-port',
    type: 'number',
    min: 1,
    max: 65535,
    step: 1,
    value: editor.port,
    inputmode: 'numeric',
    disabled: saving,
    focusKey: 'config-ssh-port',
  });
  portInput.addEventListener('input', () => { editor.port = portInput.value; clearError(); });

  const userInput = cfgInput({
    id: 'config-ssh-user',
    value: editor.user,
    placeholder: '如 root 或 ubuntu',
    maxlength: 128,
    spellcheck: false,
    disabled: saving,
    focusKey: 'config-ssh-user',
  });
  userInput.addEventListener('input', () => { editor.user = userInput.value; clearError(); });

  const authSelect = cfgSelect({
    id: 'config-ssh-auth',
    value: editor.auth,
    disabled: saving,
    focusKey: 'config-ssh-auth',
    ariaLabel: 'SSH 认证方式 auth',
    options: [
      { value: 'password', label: 'password · 密码认证' },
      { value: 'key', label: 'key · 私钥认证' },
    ],
  });
  authSelect.addEventListener('change', () => {
    editor.auth = authSelect.value === 'key' ? 'key' : 'password';
    clearError();
    renderConfigToolsSubpage({ focusKey: 'config-ssh-auth' });
  });

  const authFields = [];
  if (editor.auth === 'password') {
    authFields.push(toolSecretField({
      id: 'config-ssh-password',
      label: '登录密码 password',
      configured: Boolean(editor.passwordConfigured),
      configuredLabel: '密码已配置',
      unconfiguredLabel: '密码未配置',
      value: editor.password,
      clear: editor.clearPassword,
      disabled: saving,
      clearLabel: '清除已保存的登录密码（保存后生效）',
      hint: '只写不回显：已保存的密码不会显示；留空保持不变，填写以更新，也可以勾选清除。',
      onInput: (value) => { editor.password = value; clearError(); },
      onClear: (checked) => {
        editor.clearPassword = checked;
        if (checked) editor.password = '';
        clearError();
      },
    }));
  } else {
    const keyPathInput = cfgInput({
      id: 'config-ssh-private-key-path',
      value: editor.privateKeyPath,
      placeholder: '如 /home/user/.ssh/id_ed25519',
      className: 'mono',
      maxlength: 2000,
      spellcheck: false,
      disabled: saving,
      focusKey: 'config-ssh-private-key-path',
    });
    keyPathInput.addEventListener('input', () => { editor.privateKeyPath = keyPathInput.value; clearError(); });
    authFields.push(h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-ssh-private-key-path' } }, '私钥路径 private_key_path', h('span', { class: 'req', text: '*' })),
      keyPathInput,
      h('p', { class: 'field-hint', text: '运行 Baton 服务的主机可访问的私钥文件路径。' }),
    ));
    authFields.push(toolSecretField({
      id: 'config-ssh-key-passphrase',
      label: '私钥口令 key_passphrase',
      configured: Boolean(editor.keyPassphraseConfigured),
      configuredLabel: '口令已配置',
      unconfiguredLabel: '口令未配置',
      value: editor.keyPassphrase,
      clear: editor.clearKeyPassphrase,
      disabled: saving,
      clearLabel: '清除已保存的私钥口令（保存后生效）',
      hint: '只写不回显：留空保持不变，填写以更新，也可以勾选清除。',
      onInput: (value) => { editor.keyPassphrase = value; clearError(); },
      onClear: (checked) => {
        editor.clearKeyPassphrase = checked;
        if (checked) editor.keyPassphrase = '';
        clearError();
      },
    }));
  }

  const workdirInput = cfgInput({
    id: 'config-ssh-workdir',
    value: editor.workdir,
    placeholder: '/tmp/baton-work',
    className: 'mono',
    maxlength: 2000,
    spellcheck: false,
    disabled: saving,
    focusKey: 'config-ssh-workdir',
  });
  workdirInput.addEventListener('input', () => { editor.workdir = workdirInput.value; clearError(); });

  const strictSelect = cfgSelect({
    id: 'config-ssh-strict-host-key-checking',
    value: editor.strictHostKeyChecking,
    disabled: saving,
    focusKey: 'config-ssh-strict-host-key-checking',
    ariaLabel: '严格主机密钥检查',
    options: SSH_STRICT_HOST_KEY_OPTIONS,
  });
  strictSelect.addEventListener('change', () => { editor.strictHostKeyChecking = strictSelect.value; clearError(); });

  const errorEl = h('div', {
    class: 'cfg-alert tone-red',
    id: 'config-ssh-editor-error',
    role: 'alert',
    hidden: !editor.error,
  }, svgIcon('alert-triangle'), h('span', { text: editor.error || '' }));

  const closeBtn = buttonNode({
    icon: 'x',
    cls: 'icon-btn',
    focusKey: 'config-ssh-editor-close',
    ariaLabel: '关闭 SSH 主机编辑器',
    title: '取消编辑',
    disabled: saving,
    onClick: () => closeSshEditor(),
  });
  closeBtn.id = 'config-ssh-editor-close';

  const cancelBtn = buttonNode({
    label: '取消',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-ssh-editor-cancel',
    disabled: saving,
    onClick: () => closeSshEditor(),
  });
  cancelBtn.id = 'config-ssh-editor-cancel';

  const saveBtn = h('button', {
    type: 'button',
    id: 'config-ssh-editor-save',
    class: `btn btn-primary btn-sm${saving ? ' is-busy' : ''}`,
    disabled: saving,
    dataset: { focusKey: 'config-ssh-editor-save' },
    attrs: { 'aria-label': isEdit ? '保存 SSH 主机修改' : '创建 SSH 主机' },
    on: { click: () => { void saveSshEditor(); } },
  }, svgIcon('check'), h('span', { text: saving ? '保存中…' : (isEdit ? '保存修改' : '创建主机') }));

  const editorView = h('div', { class: 'cfg-tool-editor-inner' },
    h('div', { class: 'cfg-tool-editor-head' },
      h('div', { class: 'cfg-tool-editor-title-wrap' },
        h('p', { class: 'eyebrow', text: isEdit ? 'Edit SSH Host' : 'New SSH Host' }),
        h('h3', { class: 'cfg-tool-editor-title', text: isEdit ? '编辑 SSH 主机' : '添加 SSH 主机' }),
      ),
      closeBtn,
    ),
    h('p', { class: 'cfg-tool-editor-note', text: isEdit ? 'ID 创建后不可修改；密码 / 口令 / sudo 密码只写不回显。保存后立即持久化。' : 'SSH 主机用于远程 CLI 工具与 SSH 远程 stdio MCP 服务；保存后立即持久化，无需点击底部「保存配置」。' }),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-ssh-id' } },
        'SSH 主机 ID', h('span', { class: 'req', text: '*' }),
        isEdit ? badgeNode('不可修改', 'gray') : null,
      ),
      idInput,
    ),
    h('div', { class: 'field' },
      h('label', { class: 'field-label', attrs: { for: 'config-ssh-title' } }, '显示名称 title', h('span', { class: 'optional', text: '可选' })),
      titleInput,
    ),
    h('div', { class: 'cfg-form-grid cfg-tool-editor-grid' },
      cfgField({ label: '主机 host', required: true }, hostInput),
      cfgField({ label: '端口 port', hint: '默认 22。' }, portInput),
      cfgField({ label: '登录用户 user', required: true }, userInput),
      cfgField({ label: '认证方式 auth' }, authSelect),
    ),
    authFields,
    toolSecretField({
      id: 'config-ssh-sudo-password',
      label: 'sudo 提权密码 sudo_password',
      configured: Boolean(editor.sudoPasswordConfigured),
      configuredLabel: 'sudo 密码已配置',
      unconfiguredLabel: 'sudo 密码未配置',
      value: editor.sudoPassword,
      clear: editor.clearSudoPassword,
      disabled: saving,
      clearLabel: '清除已保存的 sudo 密码（保存后生效）',
      hint: '只写不回显。留空时远程 sudo 回退使用登录密码；填写可单独指定提权密码。',
      onInput: (value) => { editor.sudoPassword = value; clearError(); },
      onClear: (checked) => {
        editor.clearSudoPassword = checked;
        if (checked) editor.sudoPassword = '';
        clearError();
      },
    }),
    h('div', { class: 'cfg-form-grid cfg-tool-editor-grid' },
      cfgField({ label: '远程工作目录 workdir', hint: '默认 /tmp/baton-work。' }, workdirInput),
      cfgField({ label: '主机密钥校验 strict_host_key_checking' }, strictSelect),
    ),
    h('div', { class: 'cfg-tool-editor-checks' },
      toolCheckCard('config-ssh-enabled', '启用该 SSH 主机（enabled）',
        '禁用后依赖它的远程工具与 MCP 服务将不可用。',
        editor.enabled, saving, (checked) => { editor.enabled = checked; clearError(); }),
    ),
    errorEl,
    h('div', { class: 'cfg-tool-editor-actions' }, cancelBtn, saveBtn),
  );

  container.replaceChildren(editorView);
  updateSshToolbar();
}

function rerenderOpenToolEditor(kind) {
  const host = byId('config-tools-subpage');
  let focusKey = null;
  let selection = null;
  const active = document.activeElement;
  if (host && active && host.contains(active)) {
    focusKey = active.getAttribute('data-focus-key');
    selection = { start: safeSelection(active, 'selectionStart'), end: safeSelection(active, 'selectionEnd') };
  }
  if (kind === 'mcp') renderMcpEditor();
  else if (kind === 'ssh') renderSshEditor();
  else renderConfigToolsEditor();
  if (focusKey && host) {
    const target = findByFocusKey(host, focusKey);
    if (target && !target.disabled) {
      try {
        target.focus({ preventScroll: true });
        if (selection && selection.start !== null && selection.end !== null && typeof target.setSelectionRange === 'function') {
          target.setSelectionRange(selection.start, selection.end);
        }
      } catch { /* ignore */ }
    }
  }
}

async function loadSshHosts(opts) {
  const cfg = app.ui.config;
  const options = opts || {};
  const token = (cfg.sshToken || 0) + 1;
  cfg.sshToken = token;
  const keep = options.keep === true && Array.isArray(cfg.sshHosts);
  if (options.reset === true && !keep) {
    cfg.sshHosts = null;
    cfg.sshLoaded = false;
  }
  cfg.sshLoading = true;
  if (!keep) cfg.sshError = null;
  if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'ssh') {
    renderSshList();
    updateSshToolbar();
  }
  updateToolsSubtabNav();
  try {
    const data = await api.getSshHosts();
    if (cfg.sshToken !== token) return;
    cfg.sshHosts = extractSshHosts(data).map(normalizeSshHost);
    const sudoConfigured = extractLocalSudoConfigured(data);
    if (sudoConfigured !== null) cfg.localSudoConfigured = sudoConfigured;
    cfg.sshLoading = false;
    cfg.sshError = null;
    cfg.sshLoaded = true;
    if (app.modal.id === 'modal-config') {
      updateToolsSubtabNav();
      renderConfigTabs();
      if (cfg.activeTab === 'tools') {
        if (cfg.toolSubTab === 'ssh' && byId('config-ssh-list')) {
          renderConfigToolsSubpage();
        } else if (cfg.toolSubTab === 'list' && cfg.toolEditor) {
          rerenderOpenToolEditor('tool');
        } else if (cfg.toolSubTab === 'mcp' && cfg.mcpEditor && cfg.mcpEditor.transport === 'ssh_stdio') {
          rerenderOpenToolEditor('mcp');
        }
      }
      if (options.manual === true) toastInfo('SSH 主机列表已刷新', `共 ${cfg.sshHosts.length} 个 SSH 主机。`);
    }
  } catch (err) {
    if (cfg.sshToken !== token) return;
    cfg.sshLoading = false;
    if (keep) {
      cfg.sshError = null;
      if (options.silent !== true) toastError('刷新 SSH 主机列表失败', err && err.message ? String(err.message) : '请稍后重试。');
      if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'ssh') renderSshList();
    } else {
      cfg.sshHosts = null;
      cfg.sshError = err || new Error('无法读取 SSH 主机列表。');
      if (app.modal.id === 'modal-config') {
        updateToolsSubtabNav();
        if (cfg.activeTab === 'tools' && cfg.toolSubTab === 'ssh' && byId('config-ssh-list')) renderSshList();
      }
    }
  }
}

function extractSshTestResult(res) {
  const failed = Boolean(res && (res.ok === false || res.success === false || res.connected === false || res.status === 'error'
    || (typeof res.error === 'string' && res.error.trim()) || (res.error && typeof res.error === 'object')));
  if (failed) return { state: 'error', message: toolResponseErrorMessage(res, 'SSH 连接测试失败') };
  const bits = [];
  const detail = configToolText(res && (res.detail || res.message || res.output || res.status_message));
  if (detail) bits.push(detail);
  const latency = res && (res.latency_ms !== undefined ? res.latency_ms : res.elapsed_ms);
  if (latency !== undefined && latency !== null && Number.isFinite(Number(latency))) bits.push(`${Number(latency)} ms`);
  return { state: 'ok', message: bits.length ? bits.join(' · ') : '连接成功' };
}

async function testSshHost(host) {
  if (!host || !host.id) return;
  const cfg = app.ui.config;
  const id = host.id;
  const key = toolBusyKey('ssh', 'test', id);
  if (isToolBusy(key)) return;
  setToolBusy(key, true);
  if (!(cfg.sshTestResults instanceof Map)) cfg.sshTestResults = new Map();
  cfg.sshTestResults.set(id, { state: 'running' });
  renderSshList({ focusKey: `config-ssh-test-${id}` });
  try {
    const res = await api.testSshHost(id);
    const result = extractSshTestResult(res);
    cfg.sshTestResults.set(id, result);
    if (result.state === 'ok') toastSuccess('SSH 测试成功', `${host.title || id}：${result.message}`);
    else toastError('SSH 测试失败', `${host.title || id}：${result.message}`);
    setToolBusy(key, false);
    renderConfigToolsSubpage({ focusKey: `config-ssh-test-${id}` });
    void loadSshHosts({ keep: true, silent: true });
  } catch (err) {
    const message = err && err.message ? String(err.message) : 'SSH 连接测试失败';
    cfg.sshTestResults.set(id, { state: 'error', message });
    setToolBusy(key, false);
    renderConfigToolsSubpage({ focusKey: `config-ssh-test-${id}` });
    toastError('SSH 测试失败', `${host.title || id}：${message}`);
  }
}

function requestDeleteSshHost(host) {
  if (!host || !host.id) return;
  const cfg = app.ui.config;
  const id = host.id;
  const key = toolBusyKey('ssh', 'delete', id);
  if (isToolBusy(key)) return;
  if (cfg.sshEditor) {
    toastWarn('请先结束当前 SSH 主机编辑', '保存或取消右侧 SSH 主机编辑后再删除。');
    return;
  }
  openConfigConfirm({
    title: '删除 SSH 主机',
    message: `确定删除 SSH 主机「${host.title || id}」(${id}) 吗？`,
    detail: '此操作立即生效且不可撤销；若仍有远程工具或 MCP 服务引用该主机，服务端会拒绝删除。',
    confirmLabel: '删除 SSH 主机',
    tone: 'danger',
    errorTitle: '删除 SSH 主机失败',
    onConfirm: async () => {
      const cur = app.ui.config;
      setToolBusy(key, true);
      try {
        const res = await api.deleteSshHost(id);
        if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认 SSH 主机已删除。'));
        cur.sshHosts = asArray(cur.sshHosts).filter((item) => item.id !== id);
        if (cur.sshTestResults instanceof Map) cur.sshTestResults.delete(id);
        if (cur.toolDetailsOpen instanceof Set) cur.toolDetailsOpen.delete(`ssh:${id}`);
        if (cur.sshEditor && cur.sshEditor.originalId === id) cur.sshEditor = null;
        toastSuccess('SSH 主机已删除', `${host.title || id} 已从 SSH 主机列表移除。`);
        renderConfigTabs();
        renderConfigToolsSubpage({ focusKey: 'config-ssh-add-btn' });
        void loadSshHosts({ keep: true, silent: true });
        void loadConfigTools({ keep: true, silent: true });
      } finally {
        setToolBusy(key, false);
      }
    },
  });
}

async function saveLocalSudoPassword() {
  const cfg = app.ui.config;
  const key = toolBusyKey('ssh', 'local-sudo', 'save');
  if (isToolBusy(key)) return;
  const value = configString(cfg.localSudoInput || '');
  if (!value) {
    toastWarn('请输入本机 sudo 密码', '密码为 write-only，不会回显。');
    return;
  }
  setToolBusy(key, true);
  renderConfigToolsSubpage({ focusKey: 'config-ssh-local-sudo-input' });
  try {
    const res = await api.setLocalSudoPassword(buildLocalSudoPayload(value, false));
    if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认本机 sudo 密码已保存。'));
    cfg.localSudoInput = '';
    cfg.localSudoConfigured = true;
    setToolBusy(key, false);
    toastSuccess('本机 sudo 密码已保存', '密码只写不回显，本地 CLI 工具使用 sudo 时将使用该凭据。');
    renderConfigToolsSubpage({ focusKey: 'config-ssh-local-sudo-input' });
    void loadSshHosts({ keep: true, silent: true });
  } catch (err) {
    setToolBusy(key, false);
    renderConfigToolsSubpage({ focusKey: 'config-ssh-local-sudo-input' });
    toastError('保存本机 sudo 密码失败', err && err.message ? String(err.message) : '请稍后重试。');
  }
}

function requestClearLocalSudoPassword() {
  const cfg = app.ui.config;
  const key = toolBusyKey('ssh', 'local-sudo', 'clear');
  if (isToolBusy(key) || isToolBusy(toolBusyKey('ssh', 'local-sudo', 'save'))) return;
  if (!cfg.localSudoConfigured) return;
  openConfigConfirm({
    title: '清除本机 sudo 密码',
    message: '确定清除已保存的本机 sudo 密码吗？',
    detail: '清除后本地 CLI 工具使用 use_sudo 时将无法自动提供 sudo 密码。',
    confirmLabel: '清除密码',
    tone: 'danger',
    errorTitle: '清除本机 sudo 密码失败',
    onConfirm: async () => {
      const cur = app.ui.config;
      setToolBusy(key, true);
      try {
        const res = await api.setLocalSudoPassword(buildLocalSudoPayload('', true));
        if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '服务未确认本机 sudo 密码已清除。'));
        cur.localSudoInput = '';
        cur.localSudoConfigured = false;
        setToolBusy(key, false);
        toastSuccess('本机 sudo 密码已清除', '已移除本机保存的 sudo 密码。');
        renderConfigToolsSubpage({ focusKey: 'config-ssh-local-sudo-input' });
        void loadSshHosts({ keep: true, silent: true });
      } finally {
        setToolBusy(key, false);
      }
    },
  });
}
/* ------------------------------ 导入 / 导出 ------------------------------ */

function toolsIoVisible() {
  const cfg = app.ui.config;
  return app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'io';
}

function toolsAgentGuideUrl() {
  return '/api/tools/agent-guide';
}

function buildToolsAgentPrompt(host) {
  const hostValue = configTrim(host);
  const target = hostValue ? `远程主机 ${hostValue}（如需要请向我询问登录凭据）` : '本机';
  return `阅读 ${window.location.origin}${toolsAgentGuideUrl()} 文档，获取${target}上所有可用的安全/CTF CLI 工具与 MCP 配置，并直接添加到 Baton 中。`;
}

async function copyToolsAgentPrompt() {
  const cfg = app.ui.config;
  const prompt = buildToolsAgentPrompt(cfg.ioAgentHost);
  cfg.ioAgentCopyFallback = '';
  const ok = await copyToClipboard(prompt, 'Agent 配置提示词');
  if (ok) {
    const fallbackWrap = byId('config-io-agent-fallback');
    if (fallbackWrap) fallbackWrap.remove();
    return;
  }
  cfg.ioAgentCopyFallback = prompt;
  if (toolsIoVisible()) {
    renderConfigToolsSubpage({});
    const ta = byId('config-io-agent-prompt-fallback');
    if (ta) {
      try {
        ta.focus();
        ta.select();
        if (typeof ta.scrollIntoView === 'function') ta.scrollIntoView({ block: 'nearest' });
      } catch { /* ignore */ }
    }
  }
  toastWarn('请手动复制', '浏览器未允许写入剪贴板，已展示并选中提示词文本，请按 Ctrl/Cmd+C 复制。');
}

async function loadToolsAgentGuide() {
  const cfg = app.ui.config;
  if (cfg.ioAgentPreviewLoading) return;
  const token = (cfg.ioAgentPreviewToken || 0) + 1;
  cfg.ioAgentPreviewToken = token;
  cfg.ioAgentPreviewLoading = true;
  cfg.ioAgentPreviewError = '';
  if (toolsIoVisible()) renderConfigToolsSubpage({ focusKey: 'config-io-agent-preview-btn' });
  try {
    const init = { headers: { Accept: 'text/markdown' } };
    if (typeof AbortSignal !== 'undefined' && typeof AbortSignal.timeout === 'function') {
      try { init.signal = AbortSignal.timeout(20000); } catch { /* ignore */ }
    }
    const res = await fetch(toolsAgentGuideUrl(), init);
    if (cfg.ioAgentPreviewToken !== token) return;
    if (!res.ok) throw new Error(`请求 Agent 指南失败（HTTP ${res.status}）`);
    const text = await res.text();
    if (cfg.ioAgentPreviewToken !== token) return;
    if (!text.trim()) throw new Error('Agent 指南内容为空。');
    cfg.ioAgentPreview = text;
    cfg.ioAgentPreviewOpen = true;
    cfg.ioAgentPreviewLoading = false;
    cfg.ioAgentPreviewError = '';
    if (toolsIoVisible()) renderConfigToolsSubpage({ focusKey: 'config-io-agent-preview-btn' });
  } catch (err) {
    if (cfg.ioAgentPreviewToken !== token) return;
    cfg.ioAgentPreviewLoading = false;
    let message = err && err.message ? String(err.message) : '无法读取 Agent 指南，请稍后重试。';
    if (err && (err.name === 'TimeoutError' || err.name === 'AbortError')) message = '读取 Agent 指南超时，请确认本地 Baton 服务正常后重试。';
    cfg.ioAgentPreviewError = message;
    if (toolsIoVisible()) renderConfigToolsSubpage({ focusKey: 'config-io-agent-preview-btn' });
    toastError('读取 Agent 指南失败', message);
  }
}

function buildToolsIoPage() {
  const cfg = app.ui.config;
  const promptText = cfg.ioPrompt || '';
  const exportText = cfg.ioExportText || '';

  const promptInput = cfgTextarea({
    id: 'config-io-prompt',
    value: promptText,
    rows: 8,
    maxlength: 50000,
    className: 'mono cfg-io-mono',
    spellcheck: false,
    focusKey: 'config-io-prompt',
    placeholder: cfg.ioPromptLoading ? '正在获取 AI 采集提示词…' : '点击「获取提示词」读取 /api/tools/import-prompt',
    ariaLabel: 'AI 采集提示词（只读）',
  });
  promptInput.setAttribute('readonly', '');

  const promptRefreshBtn = buttonNode({
    label: cfg.ioPromptLoading ? '读取中…' : '获取提示词',
    icon: 'refresh',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-io-prompt-refresh-btn',
    disabled: Boolean(cfg.ioPromptLoading),
    title: '调用 GET /api/tools/import-prompt',
    onClick: () => { void loadToolsImportPrompt({ manual: true }); },
  });
  promptRefreshBtn.id = 'config-io-prompt-refresh-btn';

  const promptCopyBtn = buttonNode({
    label: '复制提示词',
    icon: 'copy',
    cls: 'btn btn-primary btn-sm',
    focusKey: 'config-io-copy-prompt',
    disabled: Boolean(cfg.ioPromptLoading) || !promptText,
    title: promptText ? '复制 AI 采集提示词' : '请先获取提示词',
    onClick: () => { void copyIoPrompt(); },
  });
  promptCopyBtn.id = 'config-io-copy-prompt';

  const guideUrl = toolsAgentGuideUrl();
  const agentHostInput = h('input', {
    type: 'text',
    id: 'config-io-agent-host',
    class: 'input',
    value: cfg.ioAgentHost || '',
    placeholder: '本机（留空）或 远程主机，如 user@192.168.1.10 / devbox',
    maxlength: 160,
    dataset: { focusKey: 'config-io-agent-host' },
    attrs: { autocomplete: 'off', spellcheck: 'false', 'aria-label': 'Agent 目标主机（可选）' },
  });
  agentHostInput.addEventListener('input', () => {
    const current = app.ui.config;
    current.ioAgentHost = agentHostInput.value;
    const fallback = byId('config-io-agent-prompt-fallback');
    if (fallback) fallback.value = buildToolsAgentPrompt(current.ioAgentHost);
  });

  const agentCopyBtn = buttonNode({
    label: '复制 Agent 提示词',
    icon: 'copy',
    cls: 'btn btn-primary btn-sm',
    focusKey: 'config-io-agent-copy',
    title: '复制提示词给另一个 AI Agent，让其读取指南并直接配置 Baton',
    onClick: () => { void copyToolsAgentPrompt(); },
  });
  agentCopyBtn.id = 'config-io-agent-copy';

  const agentPreviewBtn = buttonNode({
    label: cfg.ioAgentPreviewLoading ? '加载中…' : '预览指南',
    icon: cfg.ioAgentPreviewLoading ? null : 'eye',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-io-agent-preview-btn',
    disabled: Boolean(cfg.ioAgentPreviewLoading),
    title: '调用 GET /api/tools/agent-guide 读取 Markdown 指南',
    onClick: () => { void loadToolsAgentGuide(); },
  });
  agentPreviewBtn.id = 'config-io-agent-preview-btn';
  if (cfg.ioAgentPreviewLoading) {
    agentPreviewBtn.insertBefore(h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), agentPreviewBtn.firstChild);
  }

  let agentPreviewDetails = null;
  if (cfg.ioAgentPreview) {
    agentPreviewDetails = h('details', {
      class: 'cfg-agent-preview',
      id: 'config-io-agent-preview-details',
      open: Boolean(cfg.ioAgentPreviewOpen),
    },
      h('summary', null, h('span', { text: 'Agent 指南内容（Markdown，只读）' })),
      h('pre', {
        class: 'cfg-agent-preview-pre mono',
        id: 'config-io-agent-preview',
        text: cfg.ioAgentPreview,
      }),
    );
    agentPreviewDetails.addEventListener('toggle', () => {
      const current = app.ui.config;
      if (current.ioAgentPreview) current.ioAgentPreviewOpen = agentPreviewDetails.open;
    });
  }

  const agentCard = h('section', { class: 'cfg-card cfg-io-card cfg-agent-card', id: 'config-io-agent-card' },
    h('div', { class: 'cfg-card-head' },
      h('div', { class: 'cfg-card-title' }, svgIcon('sparkle'), h('span', { text: '让 AI Agent 直接配置 Baton' })),
      h('span', { class: 'cfg-card-hint', text: '推荐 · 无需手工复制 JSON' }),
    ),
    h('p', {
      class: 'field-hint',
      text: '把这个提示词复制给另一个 AI Agent（本机或远程编码 Agent）。它会读取 Baton 的 Agent 指南，并直接通过本地 HTTP API 检查、添加 CLI 工具、MCP 服务与 SSH 主机，无需手工复制 JSON。',
    }),
    h('div', { class: 'cfg-agent-guide-row' },
      h('span', { class: 'cfg-agent-guide-label', text: 'Agent 指南' }),
      h('code', { class: 'cfg-chip mono cfg-agent-guide-url', id: 'config-io-agent-guide-url', text: `${window.location.origin}${guideUrl}` }),
      h('a', {
        class: 'cfg-agent-guide-link',
        href: guideUrl,
        attrs: { target: '_blank', rel: 'noopener noreferrer' },
      }, svgIcon('external'), h('span', { text: '在新标签打开' })),
    ),
    h('div', { class: 'cfg-agent-host-field' },
      h('label', { class: 'field-label', attrs: { for: 'config-io-agent-host' } },
        '目标主机', h('span', { class: 'optional', text: '可选' }),
      ),
      agentHostInput,
      h('p', { class: 'field-hint', text: '留空表示本机；填写远程主机后，提示词会要求 Agent 获取该主机上的工具（需要登录凭据时会向你询问）。' }),
    ),
    h('div', { class: 'cfg-io-actions' },
      agentCopyBtn,
      agentPreviewBtn,
      cfg.ioAgentPreviewLoading
        ? h('span', { class: 'cfg-tools-refreshing', attrs: { role: 'status' } },
            h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }),
            h('span', { text: '正在读取 Agent 指南…' }),
          )
        : null,
    ),
    cfg.ioAgentCopyFallback
      ? h('div', { class: 'cfg-agent-fallback', id: 'config-io-agent-fallback' },
          h('p', { class: 'field-hint', text: '浏览器未允许自动写入剪贴板，请手动复制以下提示词：' }),
          h('textarea', {
            id: 'config-io-agent-prompt-fallback',
            class: 'textarea mono cfg-io-mono cfg-agent-prompt-fallback',
            value: cfg.ioAgentCopyFallback,
            rows: 4,
            dataset: { focusKey: 'config-io-agent-prompt-fallback' },
            attrs: { readonly: true, spellcheck: 'false', 'aria-label': 'Agent 提示词（手动复制回退）' },
          }),
        )
      : null,
    cfg.ioAgentPreviewError
      ? h('div', { class: 'cfg-alert tone-red', id: 'config-io-agent-preview-error', attrs: { role: 'alert' } },
          svgIcon('alert-triangle'),
          h('span', { text: cfg.ioAgentPreviewError }),
        )
      : null,
    agentPreviewDetails,
  );

  const promptCard = h('section', { class: 'cfg-card cfg-io-card', id: 'config-io-prompt-card' },
    h('div', { class: 'cfg-card-head' },
      h('div', { class: 'cfg-card-title' }, svgIcon('sparkle'), h('span', { text: '1 · 复制 AI 采集提示词（备用方式）' })),
      h('div', { class: 'cfg-card-badges' }, promptRefreshBtn),
    ),
    h('p', { class: 'field-hint', text: '备用方式：如果另一个 AI 无法直接访问本地 Baton API，可复制提示词让它检查机器上的 CLI 工具、MCP 服务与 SSH 主机，并按约定格式输出 JSON；再把 JSON 粘贴到下方「一键导入」。' }),
    cfg.ioPromptError ? h('div', { class: 'cfg-alert tone-red', attrs: { role: 'alert' } }, svgIcon('alert-triangle'), h('span', { text: cfg.ioPromptError })) : null,
    promptInput,
    h('div', { class: 'cfg-io-actions' },
      promptCopyBtn,
      cfg.ioPromptLoading ? h('span', { class: 'cfg-tools-refreshing' }, h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), h('span', { text: '正在读取提示词…' })) : null,
    ),
  );

  const jsonInput = cfgTextarea({
    id: 'config-io-json',
    value: cfg.ioText || '',
    rows: 10,
    maxlength: 200000,
    className: 'mono cfg-io-mono',
    spellcheck: false,
    disabled: Boolean(cfg.ioPreviewLoading || cfg.ioImporting),
    focusKey: 'config-io-json',
    placeholder: '在此粘贴 baton-tools/v1 JSON，或包含 mcpServers 的 JSON…',
    ariaLabel: '导入 JSON',
  });
  jsonInput.addEventListener('input', () => {
    app.ui.config.ioText = jsonInput.value;
    if (app.ui.config.ioError) {
      app.ui.config.ioError = '';
      const errEl = byId('config-io-error');
      if (errEl) errEl.hidden = true;
    }
  });

  const fileInput = h('input', {
    type: 'file',
    id: 'config-io-file',
    class: 'cfg-io-file-input',
    accept: '.json,application/json,text/plain',
    disabled: Boolean(cfg.ioPreviewLoading || cfg.ioImporting),
    dataset: { focusKey: 'config-io-file' },
    attrs: { 'aria-label': '上传 JSON 文件' },
  });
  fileInput.addEventListener('change', () => { void loadIoJsonFile(fileInput); });

  const policySelect = cfgSelect({
    id: 'config-io-policy',
    value: cfg.ioPolicy || 'skip',
    disabled: Boolean(cfg.ioPreviewLoading || cfg.ioImporting),
    focusKey: 'config-io-policy',
    ariaLabel: '导入冲突策略',
    options: TOOL_IMPORT_POLICY_OPTIONS,
  });
  policySelect.addEventListener('change', () => { app.ui.config.ioPolicy = policySelect.value; });

  const busyIo = Boolean(cfg.ioPreviewLoading || cfg.ioImporting);
  const previewBtn = buttonNode({
    label: cfg.ioPreviewLoading ? '校验中…' : '预览校验',
    icon: 'search',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-io-preview-btn',
    disabled: busyIo,
    title: 'POST /api/tools/import（dry_run: true）只校验不写入',
    onClick: () => { void submitToolsImport(true); },
  });
  previewBtn.id = 'config-io-preview-btn';

  const importBtn = buttonNode({
    label: cfg.ioImporting ? '导入中…' : '导入',
    icon: 'upload',
    cls: 'btn btn-primary btn-sm',
    focusKey: 'config-io-import-btn',
    disabled: busyIo,
    title: 'POST /api/tools/import（dry_run: false）执行导入',
    onClick: () => { void submitToolsImport(false); },
  });
  importBtn.id = 'config-io-import-btn';

  const resultNode = buildImportResultNode(cfg.ioPreview);

  const importCard = h('section', { class: 'cfg-card cfg-io-card', id: 'config-io-import-card' },
    h('div', { class: 'cfg-card-head' },
      h('div', { class: 'cfg-card-title' }, svgIcon('upload'), h('span', { text: '2 · 一键导入工具配置' })),
      h('span', { class: 'cfg-card-hint', text: '支持 baton-tools/v1 或顶层 mcpServers 别名' }),
    ),
    h('p', { class: 'field-hint', text: '粘贴 JSON 后先「预览校验」查看将创建 / 更新 / 跳过 / 重命名多少项及错误，再执行「导入」。导入结果会立即持久化并刷新工具、MCP 与 SSH 列表。' }),
    jsonInput,
    h('div', { class: 'cfg-io-import-controls' },
      h('label', { class: 'cfg-io-file-label', attrs: { for: 'config-io-file' } },
        svgIcon('file'),
        h('span', { text: '或选择 .json 文件' }),
        fileInput,
      ),
      h('div', { class: 'cfg-io-policy-field' },
        h('label', { class: 'field-label', attrs: { for: 'config-io-policy' } }, '冲突策略'),
        policySelect,
      ),
    ),
    h('div', { class: 'cfg-io-actions' },
      previewBtn,
      importBtn,
      busyIo ? h('span', { class: 'cfg-tools-refreshing' }, h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), h('span', { text: cfg.ioImporting ? '正在导入…' : '正在校验…' })) : null,
    ),
    cfg.ioError ? h('div', { class: 'cfg-alert tone-red', id: 'config-io-error', attrs: { role: 'alert' } }, svgIcon('alert-triangle'), h('span', { text: cfg.ioError })) : null,
    h('div', { class: 'cfg-io-result-host', id: 'config-io-result' }, resultNode),
  );

  const exportInput = cfgTextarea({
    id: 'config-io-export',
    value: exportText,
    rows: 9,
    maxlength: 200000,
    className: 'mono cfg-io-mono',
    spellcheck: false,
    focusKey: 'config-io-export',
    placeholder: cfg.ioExportLoading ? '正在导出当前工具配置…' : '点击「导出当前工具配置」生成 JSON',
    ariaLabel: '导出结果（只读）',
  });
  exportInput.setAttribute('readonly', '');

  const exportBtn = buttonNode({
    label: cfg.ioExportLoading ? '导出中…' : '导出当前工具配置',
    icon: 'file',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-io-export-btn',
    disabled: Boolean(cfg.ioExportLoading),
    title: '调用 GET /api/tools/export',
    onClick: () => { void loadToolsExport(); },
  });
  exportBtn.id = 'config-io-export-btn';

  const exportCopyBtn = buttonNode({
    label: '复制导出 JSON',
    icon: 'copy',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-io-export-copy',
    disabled: Boolean(cfg.ioExportLoading) || !exportText,
    title: exportText ? '复制导出 JSON' : '请先导出',
    onClick: () => { void copyIoExport(); },
  });
  exportCopyBtn.id = 'config-io-export-copy';

  const exportDownloadBtn = buttonNode({
    label: '下载 .json',
    icon: 'upload',
    cls: 'btn btn-ghost btn-sm',
    focusKey: 'config-io-export-download',
    disabled: Boolean(cfg.ioExportLoading) || !exportText,
    title: exportText ? '下载导出 JSON 文件' : '请先导出',
    onClick: () => downloadIoExport(),
  });
  exportDownloadBtn.id = 'config-io-export-download';

  const exportCard = h('section', { class: 'cfg-card cfg-io-card', id: 'config-io-export-card' },
    h('div', { class: 'cfg-card-head' },
      h('div', { class: 'cfg-card-title' }, svgIcon('file'), h('span', { text: '3 · 导出当前工具配置' })),
      h('div', { class: 'cfg-card-badges' }, exportBtn),
    ),
    h('p', { class: 'field-hint', text: '导出内容不包含任何密码、私钥、token、env 或 header 的值，可安全交给 AI 做整理、迁移或备份。' }),
    cfg.ioExportError ? h('div', { class: 'cfg-alert tone-red', attrs: { role: 'alert' } }, svgIcon('alert-triangle'), h('span', { text: cfg.ioExportError })) : null,
    exportInput,
    h('div', { class: 'cfg-io-actions' },
      exportCopyBtn,
      exportDownloadBtn,
      cfg.ioExportLoading ? h('span', { class: 'cfg-tools-refreshing' }, h('span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }), h('span', { text: '正在导出…' })) : null,
    ),
  );

  return h('div', { class: 'cfg-tools-page cfg-tools-io-page', id: 'config-io-page' },
    agentCard,
    promptCard,
    importCard,
    exportCard,
  );
}

function toImportCount(value) {
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  if (Array.isArray(value)) return value.length;
  if (typeof value === 'string' && /^\d+$/.test(value.trim())) return Number(value);
  if (value && typeof value === 'object') {
    if (Array.isArray(value.items)) return value.items.length;
    if (typeof value.count === 'number') return value.count;
  }
  return 0;
}

function normalizeImportErrorItem(item, fallbackIndex) {
  if (item === null || item === undefined) return null;
  if (typeof item === 'string') {
    const message = item.trim();
    return message ? { index: fallbackIndex, id: '', message } : null;
  }
  if (typeof item === 'object') {
    const indexVal = item.index !== undefined ? item.index : (item.i !== undefined ? item.i : fallbackIndex);
    const id = configToolText(item.id || item.name || item.key || item.server || item.host || item.tool);
    let message = '';
    if (typeof item.message === 'string') message = item.message.trim();
    else if (typeof item.error === 'string') message = item.error.trim();
    else if (item.error && typeof item.error === 'object') message = toolResponseErrorMessage(item, '');
    if (!message) message = configToolText(item.reason || item.detail) || '未知错误';
    return { index: indexVal, id, message };
  }
  return { index: fallbackIndex, id: '', message: String(item) };
}

function normalizeImportErrors(value) {
  const out = [];
  if (!value) return out;
  if (Array.isArray(value)) {
    value.forEach((item, index) => {
      const formatted = normalizeImportErrorItem(item, index);
      if (formatted) out.push(formatted);
    });
  } else if (typeof value === 'object') {
    Object.entries(value).forEach(([key, item]) => {
      const formatted = normalizeImportErrorItem(item, key);
      if (formatted) out.push(formatted);
    });
  } else {
    const formatted = normalizeImportErrorItem(value, 0);
    if (formatted) out.push(formatted);
  }
  return out;
}

function normalizeImportCategory(value) {
  if (!value || typeof value !== 'object') return null;
  const created = toImportCount(value.created !== undefined ? value.created : value.created_count);
  const updated = toImportCount(value.updated !== undefined ? value.updated : value.updated_count);
  const skipped = toImportCount(value.skipped !== undefined ? value.skipped : value.skipped_count);
  const renamedRaw = value.renamed !== undefined ? value.renamed : value.renamed_count;
  const renamed = toImportCount(renamedRaw);
  const renamedNames = Array.isArray(renamedRaw)
    ? renamedRaw.map((item) => (item && typeof item === 'object' ? configToolText(item.name || item.id || item.new_id || item.new_name) : configToolText(item))).filter(Boolean)
    : [];
  const errors = normalizeImportErrors(value.errors !== undefined ? value.errors : value.error);
  return { created, updated, skipped, renamed, renamedNames, errors };
}

function normalizeImportSummary(raw) {
  const root = raw && typeof raw === 'object' ? raw : {};
  const summary = root.summary && typeof root.summary === 'object' ? root.summary : root;
  const defs = [
    { key: 'tools', label: 'CLI / 工具', aliases: ['tools', 'cli_tools', 'cliTools'] },
    { key: 'mcp', label: 'MCP 服务', aliases: ['mcp_servers', 'mcpServers', 'mcp'] },
    { key: 'ssh', label: 'SSH 主机', aliases: ['ssh_hosts', 'sshHosts', 'ssh'] },
  ];
  const sections = [];
  for (const def of defs) {
    let found = null;
    for (const alias of def.aliases) {
      if (Object.prototype.hasOwnProperty.call(summary, alias)) {
        found = summary[alias];
        break;
      }
    }
    const category = normalizeImportCategory(found);
    if (category) sections.push({ key: def.key, label: def.label, ...category });
  }
  if (!sections.length) {
    const single = normalizeImportCategory(summary);
    if (single && (single.created || single.updated || single.skipped || single.renamed || single.errors.length)) {
      sections.push({ key: 'all', label: '全部', ...single, renamedNames: single.renamedNames });
    }
  }
  const topErrors = normalizeImportErrors(root.errors && root.errors !== summary.errors ? root.errors : null);
  if (topErrors.length && !sections.some((section) => section.errors.length)) {
    sections.push({ key: 'errors', label: '错误', created: 0, updated: 0, skipped: 0, renamed: 0, errors: topErrors });
  }
  const total = sections.reduce((acc, section) => {
    acc.created += section.created;
    acc.updated += section.updated;
    acc.skipped += section.skipped;
    acc.renamed += section.renamed;
    acc.errors += section.errors.length;
    return acc;
  }, { created: 0, updated: 0, skipped: 0, renamed: 0, errors: 0 });
  return { sections, total };
}

function buildImportResultNode(result) {
  if (!result) return null;
  const modeLabel = result.dryRun ? '预览校验结果（不会写入）' : '导入结果';
  const summary = result.summary;
  const children = [];
  children.push(h('div', { class: 'cfg-import-result-head' },
    h('strong', { class: 'cfg-import-result-title', text: modeLabel }),
    result.raw && result.raw.dry_run !== undefined ? badgeNode(result.raw.dry_run ? 'dry_run: true' : 'dry_run: false', 'gray', { dot: true }) : null,
    summary.total.errors > 0
      ? badgeNode(`${summary.total.errors} 个错误`, 'red', { dot: true })
      : badgeNode('无错误', 'green', { dot: true }),
  ));
  if (summary.sections.length) {
    for (const section of summary.sections) {
      const counts = [
        ['created', '新建', section.created, 'green'],
        ['updated', '更新', section.updated, 'blue'],
        ['skipped', '跳过', section.skipped, 'gray'],
        ['renamed', '重命名', section.renamed, 'amber'],
      ];
      children.push(h('div', { class: 'cfg-import-section', dataset: { importSection: section.key } },
        h('div', { class: 'cfg-import-section-head' },
          h('span', { class: 'cfg-import-section-title', text: section.label }),
          section.errors.length ? badgeNode(`${section.errors.length} 个错误`, 'red', { dot: true }) : badgeNode('无错误', 'green'),
        ),
        h('div', { class: 'cfg-import-counts' }, counts.map(([key, label, value, tone]) =>
          h('div', { class: `cfg-import-count tone-${tone}`, dataset: { importCount: key } },
            h('span', { class: 'cfg-import-count-value mono', text: String(value) }),
            h('span', { class: 'cfg-import-count-label', text: label }),
          ),
        )),
        section.renamedNames && section.renamedNames.length
          ? h('div', { class: 'cfg-import-renamed' },
              h('span', { class: 'cfg-tool-label', text: '重命名结果' }),
              h('div', { class: 'cfg-tool-schema' }, section.renamedNames.map((name) => h('code', { class: 'cfg-chip mono', text: name }))),
            )
          : null,
        section.errors.length
          ? h('div', { class: 'cfg-import-errors', attrs: { role: 'alert' } },
              h('span', { class: 'cfg-tool-label', text: '错误明细' }),
              h('ul', { class: 'cfg-import-error-list' }, section.errors.map((err) => {
                const bits = [];
                if (err.index !== undefined && err.index !== null && err.index !== '') bits.push(`#${err.index}`);
                if (err.id) bits.push(err.id);
                const prefix = bits.join(' ');
                return h('li', { class: 'cfg-import-error-item' },
                  prefix ? h('span', { class: 'cfg-import-error-id mono', text: prefix }) : null,
                  h('span', { class: 'cfg-import-error-msg', text: err.message }),
                );
              })),
            )
          : null,
      ));
    }
  } else {
    children.push(h('p', { class: 'field-hint', text: '服务未返回可识别的导入摘要。' }));
  }
  if (result.raw && result.raw.discovery_error) {
    children.push(h('div', { class: 'cfg-alert tone-amber' }, svgIcon('alert-triangle'), h('span', { text: String(result.raw.discovery_error) })));
  }
  const warnings = asArray(result.raw && result.raw.warnings).map((item) => configToolText(item)).filter(Boolean);
  if (warnings.length) {
    children.push(h('div', { class: 'cfg-import-warnings' },
      h('span', { class: 'cfg-tool-label', text: `警告（${warnings.length}）` }),
      h('ul', { class: 'cfg-import-error-list' }, warnings.map((warning) => h('li', { class: 'cfg-import-warning-item', text: warning }))),
    ));
  }
  return h('div', { class: 'cfg-import-result' }, children);
}

function setIoError(message) {
  const cfg = app.ui.config;
  cfg.ioError = message ? String(message) : '';
  if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'io') {
    renderConfigToolsSubpage({ focusKey: 'config-io-json' });
  }
}

function parseIoJsonInput() {
  const cfg = app.ui.config;
  const rawText = configString(cfg.ioText || '').trim();
  if (!rawText) {
    throw new Error('请先粘贴 JSON 内容或上传 .json 文件。');
  }
  let parsed;
  try {
    parsed = JSON.parse(rawText);
  } catch (err) {
    const detail = err && err.message ? `：${err.message}` : '';
    throw new Error(`JSON 格式错误${detail}`);
  }
  if (parsed === null || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new Error('JSON 格式错误：顶层必须是对象（支持 baton-tools/v1 或 mcpServers）。');
  }
  return parsed;
}

function buildToolsImportPayload(parsed, dryRun) {
  const cfg = app.ui.config;
  return {
    ...parsed,
    dry_run: Boolean(dryRun),
    conflict: cfg.ioPolicy || 'skip',
  };
}

async function submitToolsImport(dryRun) {
  const cfg = app.ui.config;
  if (cfg.ioPreviewLoading || cfg.ioImporting) return;
  let parsed;
  try {
    parsed = parseIoJsonInput();
  } catch (err) {
    const message = err && err.message ? String(err.message) : 'JSON 格式错误。';
    setIoError(message);
    toastError('JSON 格式错误', message);
    return;
  }
  cfg.ioError = '';
  if (dryRun) cfg.ioPreviewLoading = true;
  else cfg.ioImporting = true;
  renderConfigToolsSubpage({ focusKey: dryRun ? 'config-io-preview-btn' : 'config-io-import-btn' });
  try {
    const res = await api.importTools(buildToolsImportPayload(parsed, dryRun));
    if (res && res.ok === false) {
      throw new Error(toolResponseErrorMessage(res, '导入失败，请检查 JSON 内容。'));
    }
    const summary = normalizeImportSummary(res);
    const warnings = asArray(res && res.warnings).map((item) => configToolText(item)).filter(Boolean);
    cfg.ioPreview = { dryRun: Boolean(dryRun), summary, raw: res && typeof res === 'object' ? res : null };
    cfg.ioPreviewLoading = false;
    cfg.ioImporting = false;
    if (dryRun) {
      if (summary.total.errors > 0) toastWarn('导入预览完成（存在错误）', `共 ${summary.total.errors} 个错误，请查看错误明细。`);
      else if (warnings.length) toastWarn('导入预览完成（有警告）', `预览通过；${warnings.length} 条警告。`);
      else toastSuccess('预览校验通过', `新建 ${summary.total.created} · 更新 ${summary.total.updated} · 跳过 ${summary.total.skipped} · 重命名 ${summary.total.renamed}`);
      if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'io') {
        renderConfigToolsSubpage({ focusKey: 'config-io-preview-btn' });
      }
    } else {
      if (summary.total.errors > 0) {
        toastWarn('导入完成，但存在错误', `新建 ${summary.total.created} · 更新 ${summary.total.updated} · 跳过 ${summary.total.skipped} · 重命名 ${summary.total.renamed} · ${summary.total.errors} 个错误`);
      } else if (warnings.length) {
        toastWarn('导入完成（有警告）', `新建 ${summary.total.created} · 更新 ${summary.total.updated} · 跳过 ${summary.total.skipped} · 重命名 ${summary.total.renamed}；${warnings.length} 条警告。`);
      } else {
        toastSuccess('导入完成', `新建 ${summary.total.created} · 更新 ${summary.total.updated} · 跳过 ${summary.total.skipped} · 重命名 ${summary.total.renamed}`);
      }
      if (summary.total.errors === 0) cfg.ioText = '';
      renderConfigToolsSubpage({ focusKey: 'config-io-json' });
      await Promise.all([
        loadConfigTools({ keep: true, silent: true }),
        loadMcpServers({ keep: true, silent: true }),
        loadSshHosts({ keep: true, silent: true }),
      ]);
      if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'io') {
        renderConfigToolsSubpage({ focusKey: 'config-io-json' });
      }
    }
  } catch (err) {
    cfg.ioPreviewLoading = false;
    cfg.ioImporting = false;
    const message = err && err.message ? String(err.message) : '导入请求失败，请稍后重试。';
    cfg.ioError = message;
    renderConfigToolsSubpage({ focusKey: dryRun ? 'config-io-preview-btn' : 'config-io-import-btn' });
    toastError(dryRun ? '预览校验失败' : '导入失败', message);
  }
}

async function loadIoJsonFile(input) {
  const file = input && input.files && input.files[0];
  if (!file) return;
  try {
    const text = await file.text();
    app.ui.config.ioText = text;
    app.ui.config.ioError = '';
    app.ui.config.ioPreview = null;
    renderConfigToolsSubpage({ focusKey: 'config-io-json' });
    toastInfo('已载入 JSON 文件', `${file.name}（${fmtBytes(file.size)}）`);
  } catch (err) {
    toastError('读取文件失败', err && err.message ? String(err.message) : '无法读取所选文件。');
  }
}

async function copyIoPrompt() {
  const cfg = app.ui.config;
  if (!cfg.ioPrompt) {
    toastWarn('暂无提示词', '请先获取 AI 采集提示词。');
    return;
  }
  const ok = await copyToClipboard(cfg.ioPrompt, 'AI 采集提示词');
  if (!ok) {
    const ta = byId('config-io-prompt');
    if (ta) {
      try {
        ta.focus();
        ta.select();
        ta.scrollIntoView({ block: 'nearest' });
      } catch { /* ignore */ }
      toastWarn('请手动复制', '浏览器未允许写入剪贴板，已选中提示词文本，请按 Ctrl/Cmd+C 复制。');
    }
  }
}

async function copyIoExport() {
  const cfg = app.ui.config;
  if (!cfg.ioExportText) {
    toastWarn('暂无导出内容', '请先点击「导出当前工具配置」。');
    return;
  }
  const ok = await copyToClipboard(cfg.ioExportText, '工具配置导出 JSON');
  if (!ok) {
    const ta = byId('config-io-export');
    if (ta) {
      try {
        ta.focus();
        ta.select();
      } catch { /* ignore */ }
      toastWarn('请手动复制', '浏览器未允许写入剪贴板，已选中导出内容，请按 Ctrl/Cmd+C 复制。');
    }
  }
}

function downloadIoExport() {
  const cfg = app.ui.config;
  if (!cfg.ioExportText) {
    toastWarn('暂无导出内容', '请先点击「导出当前工具配置」。');
    return;
  }
  try {
    const blob = new Blob([cfg.ioExportText], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = h('a', { href: url, attrs: { download: 'baton-tools-export.json' } });
    a.style.display = 'none';
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => { try { URL.revokeObjectURL(url); } catch { /* ignore */ } }, 1500);
    toastSuccess('已开始下载', 'baton-tools-export.json');
  } catch {
    toastError('下载失败', '当前浏览器不支持文件下载，请手动复制导出内容。');
  }
}

async function loadToolsImportPrompt(opts) {
  const cfg = app.ui.config;
  const options = opts || {};
  if (cfg.ioPromptLoading) return;
  cfg.ioPromptLoading = true;
  cfg.ioPromptError = null;
  if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'io') {
    renderConfigToolsSubpage({ reset: true });
  }
  try {
    const res = await api.getImportPrompt();
    const prompt = res && typeof res.prompt === 'string' ? res.prompt : '';
    if (!prompt.trim()) throw new Error('服务未返回提示词内容。');
    cfg.ioPrompt = prompt;
    cfg.ioPromptLoaded = true;
    cfg.ioPromptLoading = false;
    cfg.ioPromptError = null;
    if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'io') {
      renderConfigToolsSubpage({ focusKey: 'config-io-copy-prompt' });
      if (options.manual === true) toastSuccess('提示词已更新', '已从 /api/tools/import-prompt 读取最新 AI 采集提示词。');
    }
  } catch (err) {
    cfg.ioPromptLoading = false;
    cfg.ioPromptError = err && err.message ? String(err.message) : '无法读取 AI 采集提示词。';
    if (app.modal.id === 'modal-config' && cfg.activeTab === 'tools' && cfg.toolSubTab === 'io') {
      renderConfigToolsSubpage({ focusKey: 'config-io-prompt-refresh-btn' });
    }
    if (options.silent !== true) toastError('获取提示词失败', cfg.ioPromptError);
  }
}

function extractExportDocument(res) {
  if (res === null || res === undefined) return null;
  if (typeof res === 'string') return res;
  if (typeof res !== 'object') return String(res);
  if (typeof res.json === 'string' && res.json.trim()) return res.json;
  if (res.export && typeof res.export === 'object') return res.export;
  if (res.document && typeof res.document === 'object') return res.document;
  if (res.data && typeof res.data === 'object') return res.data;
  return res;
}

async function loadToolsExport() {
  const cfg = app.ui.config;
  if (cfg.ioExportLoading) return;
  cfg.ioExportLoading = true;
  cfg.ioExportError = null;
  renderConfigToolsSubpage({ focusKey: 'config-io-export-btn' });
  try {
    const res = await api.exportTools();
    if (res && res.ok === false) throw new Error(toolResponseErrorMessage(res, '导出工具配置失败。'));
    const doc = extractExportDocument(res);
    const text = typeof doc === 'string' ? doc : configToolJsonText(doc);
    if (!text) throw new Error('服务未返回导出内容。');
    cfg.ioExportText = text;
    cfg.ioExportLoading = false;
    toastSuccess('导出完成', '已生成当前工具配置 JSON（不含密码与密钥）。');
    renderConfigToolsSubpage({ focusKey: 'config-io-export-copy' });
  } catch (err) {
    cfg.ioExportLoading = false;
    cfg.ioExportError = err && err.message ? String(err.message) : '导出工具配置失败，请稍后重试。';
    renderConfigToolsSubpage({ focusKey: 'config-io-export-btn' });
    toastError('导出工具配置失败', cfg.ioExportError);
  }
}

/* ------------------------------ 面板框架与加载 ------------------------------ */

function buildConfigToolsPanel() {
  const nav = h('div', {
    class: 'cfg-tools-subtabs',
    id: 'config-tools-subtabs',
    attrs: { role: 'tablist', 'aria-label': '工具层分区' },
  });
  for (const def of TOOLS_SUBTABS) {
    const btn = h('button', {
      type: 'button',
      class: 'cfg-tools-subtab',
      id: `config-tools-subtab-${def.key}`,
      dataset: { toolsSubtab: def.key, focusKey: `config-tools-subtab-${def.key}` },
      attrs: { role: 'tab', 'aria-selected': 'false', 'aria-controls': 'config-tools-subpage' },
    },
      svgIcon(def.icon),
      h('span', { text: def.label }),
      def.countKey ? h('span', { class: 'cfg-subtab-count', id: `config-tools-subtab-${def.key}-count`, hidden: true }) : null,
    );
    btn.addEventListener('click', () => selectToolsSubtab(def.key));
    nav.appendChild(btn);
  }
  nav.addEventListener('keydown', (event) => {
    const target = event.target;
    if (!target || typeof target.closest !== 'function') return;
    const btn = target.closest('[data-tools-subtab]');
    if (!btn) return;
    if (!['ArrowRight', 'ArrowLeft', 'Home', 'End'].includes(event.key)) return;
    event.preventDefault();
    const buttons = $$('[data-tools-subtab]', nav);
    const idx = buttons.indexOf(btn);
    let next = idx;
    if (event.key === 'ArrowRight') next = (idx + 1) % buttons.length;
    else if (event.key === 'ArrowLeft') next = (idx - 1 + buttons.length) % buttons.length;
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = buttons.length - 1;
    const nextBtn = buttons[next];
    if (nextBtn) {
      nextBtn.focus();
      selectToolsSubtab(nextBtn.dataset.toolsSubtab);
    }
  });

  const host = h('div', {
    class: 'cfg-tools-subpage',
    id: 'config-tools-subpage',
    attrs: { role: 'tabpanel' },
  });

  return h('div', { class: 'cfg-tools-panel', id: 'config-tools-section' }, nav, host);
}

function updateToolsSubtabNav() {
  const cfg = app.ui.config;
  const nav = byId('config-tools-subtabs');
  if (nav) {
    for (const btn of $$('[data-tools-subtab]', nav)) {
      const key = btn.dataset.toolsSubtab;
      const active = key === cfg.toolSubTab;
      btn.classList.toggle('is-active', active);
      btn.setAttribute('aria-selected', active ? 'true' : 'false');
      btn.tabIndex = active ? 0 : -1;
    }
  }
  const countMap = {
    tools: Array.isArray(cfg.tools) ? cfg.tools.length : null,
    mcp: Array.isArray(cfg.mcpServers) ? cfg.mcpServers.length : null,
    ssh: Array.isArray(cfg.sshHosts) ? cfg.sshHosts.length : null,
  };
  for (const [key, count] of Object.entries(countMap)) {
    const el = byId(`config-tools-subtab-${key}-count`);
    if (!el) continue;
    if (count === null) {
      el.hidden = true;
      el.textContent = '';
    } else {
      el.hidden = false;
      el.textContent = String(count);
    }
  }
}

function selectToolsSubtab(key) {
  if (!TOOLS_SUBTABS.some((def) => def.key === key)) return;
  const cfg = app.ui.config;
  if (cfg.toolSubTab === key) return;
  if (cfg.confirm && cfg.confirm.busy) return;
  if (cfg.confirm) closeConfigConfirm({ silent: true });
  cfg.toolSubTab = key;
  renderConfigToolsSubpage({ reset: true, focusKey: `config-tools-subtab-${key}` });
  ensureToolsSubpageLoaded();
}

function ensureToolsSubpageLoaded() {
  const cfg = app.ui.config;
  if (cfg.toolSubTab === 'list') {
    if (!cfg.toolsLoaded && !cfg.toolsLoading) void loadConfigTools({ silent: true });
  } else if (cfg.toolSubTab === 'mcp') {
    if (!cfg.mcpLoaded && !cfg.mcpLoading) void loadMcpServers({ reset: true, silent: true });
  } else if (cfg.toolSubTab === 'ssh') {
    if (!cfg.sshLoaded && !cfg.sshLoading) void loadSshHosts({ reset: true, silent: true });
  } else if (cfg.toolSubTab === 'io') {
    if (!cfg.ioPromptLoaded && !cfg.ioPromptLoading) void loadToolsImportPrompt({ silent: true });
  }
}

function renderConfigToolsSubpage(opts) {
  const cfg = app.ui.config;
  const host = byId('config-tools-subpage');
  if (!host) {
    updateToolsSubtabNav();
    return;
  }
  const options = opts || {};
  let focusKey = options.focusKey || null;
  const scrolls = {};
  if (!options.reset) {
    const active = document.activeElement;
    if (!focusKey && active && host.contains(active)) {
      focusKey = active.getAttribute('data-focus-key');
    }
    for (const el of host.querySelectorAll('[data-scroll-key]')) {
      scrolls[el.dataset.scrollKey] = el.scrollTop;
    }
  }
  let page;
  switch (cfg.toolSubTab) {
    case 'mcp': page = buildMcpPage(); break;
    case 'ssh': page = buildSshPage(); break;
    case 'io': page = buildToolsIoPage(); break;
    case 'list':
    default: page = buildConfigToolsListPage(); break;
  }
  host.replaceChildren(page);
  if (cfg.toolSubTab === 'list') {
    renderConfigToolsList();
    renderConfigToolsEditor();
    updateConfigToolsToolbar();
  } else if (cfg.toolSubTab === 'mcp') {
    renderMcpList();
    renderMcpEditor();
    updateMcpToolbar();
  } else if (cfg.toolSubTab === 'ssh') {
    renderSshList();
    renderSshEditor();
    updateSshToolbar();
  }
  updateToolsSubtabNav();
  if (!options.reset) {
    for (const el of host.querySelectorAll('[data-scroll-key]')) {
      const value = scrolls[el.dataset.scrollKey];
      if (typeof value === 'number' && value > 0) el.scrollTop = value;
    }
  }
  if (focusKey) {
    const target = findByFocusKey(host, focusKey);
    if (target && !target.disabled) {
      try {
        target.focus({ preventScroll: true });
        if (typeof target.scrollIntoView === 'function') target.scrollIntoView({ block: 'nearest' });
      } catch { /* ignore */ }
    }
  }
}

function mountConfigToolsPanel() {
  renderConfigToolsSubpage({ reset: true });
  ensureToolsSubpageLoaded();
}

function resetToolsLayerState() {
  const cfg = app.ui.config;
  cfg.toolSubTab = 'list';
  cfg.toolFilters = { query: '', status: 'all', kind: 'all' };
  cfg.toolEditor = null;
  cfg.toolBusy = new Set();
  cfg.toolDetailsOpen = new Set();
  cfg.toolsToken = (cfg.toolsToken || 0) + 1;
  cfg.tools = null;
  cfg.toolsLoading = false;
  cfg.toolsError = null;
  cfg.toolsLoaded = false;
  cfg.mcpServers = null;
  cfg.mcpLoading = false;
  cfg.mcpError = null;
  cfg.mcpToken = (cfg.mcpToken || 0) + 1;
  cfg.mcpLoaded = false;
  cfg.mcpSearch = '';
  cfg.mcpEditor = null;
  cfg.mcpTestResults = new Map();
  cfg.sshHosts = null;
  cfg.sshLoading = false;
  cfg.sshError = null;
  cfg.sshToken = (cfg.sshToken || 0) + 1;
  cfg.sshLoaded = false;
  cfg.localSudoConfigured = false;
  cfg.localSudoInput = '';
  cfg.sshEditor = null;
  cfg.sshTestResults = new Map();
  cfg.ioPrompt = '';
  cfg.ioPromptLoaded = false;
  cfg.ioPromptLoading = false;
  cfg.ioPromptError = null;
  cfg.ioText = '';
  cfg.ioPolicy = 'skip';
  cfg.ioPreview = null;
  cfg.ioPreviewLoading = false;
  cfg.ioImporting = false;
  cfg.ioError = '';
  cfg.ioExportText = '';
  cfg.ioExportLoading = false;
  cfg.ioExportError = '';
  cfg.ioAgentHost = '';
  cfg.ioAgentPreview = '';
  cfg.ioAgentPreviewOpen = false;
  cfg.ioAgentPreviewLoading = false;
  cfg.ioAgentPreviewError = '';
  cfg.ioAgentCopyFallback = '';
  cfg.ioAgentPreviewToken = (cfg.ioAgentPreviewToken || 0) + 1;
}
/* ------------------------------ 模型配置方案 ------------------------------ */

const CONFIG_PROFILE_MAX_NAME = 64;
const CONFIG_PROFILE_MAX_DESC = 500;

function validateConfigProfileName(raw) {
  const name = configTrim(raw);
  if (!name) return { name: '', error: '请填写方案名称。' };
  if (name.length > CONFIG_PROFILE_MAX_NAME) return { name, error: `方案名称不能超过 ${CONFIG_PROFILE_MAX_NAME} 个字符。` };
  if (/[\/\\]/.test(name)) return { name, error: '方案名称不能包含 / 或 \\。' };
  if (/[\u0000-\u001f\u007f]/.test(name)) return { name, error: '方案名称不能包含控制字符。' };
  if (name.includes('..')) return { name, error: '方案名称不能包含 ..。' };
  return { name, error: '' };
}

function resetConfigProfilesState() {
  const cfg = app.ui.config;
  cfg.profiles = null;
  cfg.profilesLoading = false;
  cfg.profilesError = '';
  cfg.profilesToken = (cfg.profilesToken || 0) + 1;
  cfg.profilesSignature = '';
  cfg.selectedProfile = '';
  if (cfg.profileDialog) closeConfigProfileDialog({ silent: true, force: true });
  const layer = byId('config-profile-dialog-layer');
  if (layer) layer.hidden = true;
  renderConfigProfilesBar();
}

function configProfileStatusInfo() {
  const cfg = app.ui.config;
  const profiles = asArray(cfg.profiles);
  if (cfg.profilesLoading && !profiles.length) {
    return { text: '正在读取方案…', tone: 'muted', title: '正在读取已保存的模型方案。' };
  }
  if (cfg.dirty) {
    return { text: '已修改未保存', tone: 'dirty', title: '当前配置草稿有未保存修改；切换方案前会先确认是否放弃。' };
  }
  const active = profiles.find((profile) => profile && profile.active === true);
  if (active) return { text: `当前：${active.name}`, tone: 'active', title: `当前生效方案：${active.name}` };
  if (!profiles.length && cfg.profilesError) {
    return { text: '方案读取失败', tone: 'muted', title: cfg.profilesError };
  }
  return { text: '未保存为方案', tone: 'muted', title: '当前生效配置尚未保存为模型方案。' };
}

function configProfilesListSignature(profiles) {
  return JSON.stringify(asArray(profiles).map((profile) => [
    profile && profile.name,
    profile && profile.active === true,
    profile && profile.description ? String(profile.description) : '',
  ]));
}

function updateConfigProfilesBarAvailability() {
  const cfg = app.ui.config;
  const profiles = asArray(cfg.profiles);
  const hasProfiles = profiles.length > 0;
  const selected = hasProfiles && profiles.some((profile) => profile && profile.name === cfg.selectedProfile);
  const anyBusy = configHasBusyAction();
  const dialogOpen = Boolean(cfg.profileDialog);
  const select = byId('config-profile-select');
  if (select) {
    setBaseDisabled(select, !hasProfiles || cfg.profilesLoading || anyBusy || dialogOpen);
  }
  const applyBtn = byId('config-profile-apply-btn');
  if (applyBtn) {
    const disabled = !selected || cfg.profilesLoading || cfg.loading || anyBusy || dialogOpen;
    setBaseDisabled(applyBtn, disabled);
    applyBtn.title = disabled
      ? (cfg.loading ? '正在读取配置，请稍候…' : (!hasProfiles ? '尚无保存的模型方案。' : '请选择要应用的模型方案。'))
      : `切换应用到方案「${cfg.selectedProfile}」`;
  }
  const saveBtn = byId('config-profile-save-btn');
  if (saveBtn) {
    const disabled = !cfg.draft || cfg.loading || anyBusy || dialogOpen;
    setBaseDisabled(saveBtn, disabled);
    saveBtn.title = disabled
      ? (!cfg.draft ? '配置尚未载入，无法保存方案。' : '请稍候…')
      : '把当前配置草稿保存为模型方案（不会修改或切换当前主配置）';
  }
  const deleteBtn = byId('config-profile-delete-btn');
  if (deleteBtn) {
    const disabled = !selected || cfg.profilesLoading || anyBusy || dialogOpen;
    setBaseDisabled(deleteBtn, disabled);
    deleteBtn.title = disabled
      ? '选择要删除的模型方案'
      : `删除方案「${cfg.selectedProfile}」（不会改变当前配置）`;
  }
}

function renderConfigProfilesBar() {
  const cfg = app.ui.config;
  const bar = byId('config-profiles-bar');
  if (!bar) return;
  const profiles = asArray(cfg.profiles);
  const statusInfo = configProfileStatusInfo();
  const statusEl = byId('config-profile-current');
  if (statusEl) {
    statusEl.textContent = statusInfo.text;
    statusEl.className = `config-profiles-current tone-${statusInfo.tone}`;
    if (statusInfo.title) statusEl.title = statusInfo.title;
    else statusEl.removeAttribute('title');
  }
  const select = byId('config-profile-select');
  if (select) {
    const sig = `${cfg.profilesLoading ? 'loading' : ''}|${cfg.profilesError ? 'error' : ''}|${cfg.profilesSignature}|${configProfilesListSignature(profiles)}`;
    if (select.dataset.renderSig !== sig) {
      select.dataset.renderSig = sig;
      clearNode(select);
      if (!profiles.length) {
        const label = cfg.profilesLoading ? '正在读取方案…' : (cfg.profilesError ? '方案读取失败' : '尚未保存方案');
        select.appendChild(h('option', { value: '', text: label }));
      } else {
        for (const profile of profiles) {
          if (!profile || !profile.name) continue;
          const desc = configTrim(profile.description || '');
          const label = `${profile.name}${profile.active === true ? '（当前生效）' : ''}${desc ? ` — ${clipText(desc, 28)}` : ''}`;
          select.appendChild(h('option', { value: profile.name, text: label }));
        }
      }
    }
    if (profiles.some((profile) => profile && profile.name === cfg.selectedProfile)) {
      select.value = cfg.selectedProfile;
    } else {
      const fallback = profiles.find((profile) => profile && profile.active === true) || profiles[0] || null;
      cfg.selectedProfile = fallback && fallback.name ? fallback.name : '';
      select.value = cfg.selectedProfile;
    }
  }
  const selected = profiles.find((profile) => profile && profile.name === cfg.selectedProfile) || null;
  const descEl = byId('config-profile-desc');
  if (descEl) {
    if (selected) {
      const parts = [];
      const desc = configTrim(selected.description || '');
      if (desc) parts.push(desc);
      const pCount = selected.provider_count !== undefined ? selected.provider_count : (Array.isArray(selected.provider_names) ? selected.provider_names.length : null);
      const mCount = selected.model_count !== undefined ? selected.model_count : (Array.isArray(selected.model_names) ? selected.model_names.length : null);
      const poolCount = selected.pool_count !== undefined ? selected.pool_count : (Array.isArray(selected.pool_names) ? selected.pool_names.length : null);
      const counts = [];
      if (pCount !== null && pCount !== undefined) counts.push(`供应商 ${pCount}`);
      if (mCount !== null && mCount !== undefined) counts.push(`模型 ${mCount}`);
      if (poolCount !== null && poolCount !== undefined) counts.push(`模型池 ${poolCount}`);
      if (selected.updated_at) counts.push(`更新于 ${fmtDateTime(selected.updated_at)}`);
      if (counts.length) parts.push(counts.join(' · '));
      const text = parts.join(' · ');
      descEl.textContent = text;
      descEl.hidden = !text;
    } else {
      descEl.textContent = '';
      descEl.hidden = true;
    }
  }
  const errEl = byId('config-profiles-error');
  if (errEl) {
    const message = cfg.profilesError || '';
    errEl.textContent = message;
    errEl.hidden = !message;
  }
  updateConfigProfilesBarAvailability();
}

async function loadConfigProfiles(opts) {
  const cfg = app.ui.config;
  const options = opts || {};
  const token = (cfg.profilesToken || 0) + 1;
  cfg.profilesToken = token;
  cfg.profilesLoading = true;
  cfg.profilesError = '';
  renderConfigProfilesBar();
  try {
    const data = await api.getConfigProfiles();
    if (cfg.profilesToken !== token) return false;
    const profiles = asArray(data && data.profiles)
      .filter((profile) => profile && typeof profile === 'object' && typeof profile.name === 'string' && profile.name.trim())
      .map((profile) => ({ ...profile, name: profile.name.trim() }));
    cfg.profiles = profiles;
    cfg.profilesLoading = false;
    cfg.profilesError = '';
    if (options.select && profiles.some((profile) => profile.name === options.select)) {
      cfg.selectedProfile = options.select;
    } else if (!profiles.some((profile) => profile.name === cfg.selectedProfile)) {
      const active = profiles.find((profile) => profile.active === true);
      cfg.selectedProfile = active ? active.name : (profiles[0] ? profiles[0].name : '');
    }
    renderConfigProfilesBar();
    return true;
  } catch (err) {
    if (cfg.profilesToken !== token) return false;
    cfg.profilesLoading = false;
    cfg.profilesError = err && err.message ? String(err.message) : '读取模型方案失败，请稍后重试。';
    if (!Array.isArray(cfg.profiles)) cfg.profiles = [];
    renderConfigProfilesBar();
    if (options.toastOnError) toastError('读取模型方案失败', cfg.profilesError);
    return false;
  }
}

async function applyConfigProfile(name, opts) {
  const cfg = app.ui.config;
  const options = opts || {};
  const target = configTrim(name);
  if (!target) return false;
  if (app.busy.has('config:profile-apply')) return false;
  if (configHasBusyAction(options.fromConfirm ? 'config:confirm' : undefined)) {
    toastWarn('配置操作进行中', '请等待当前配置操作完成后再切换方案。');
    return false;
  }
  if (cfg.loading) {
    cfg.profilesError = '配置正在读取中，请稍候再切换方案。';
    renderConfigProfilesBar();
    return false;
  }
  app.busy.add('config:profile-apply');
  cfg.profilesError = '';
  renderConfigProfilesBar();
  syncBusyState();
  try {
    const res = await api.applyConfigProfile(target);
    if (res && res.ok === false) {
      const msg = res.error && res.error.message
        ? String(res.error.message)
        : (typeof res.error === 'string' && res.error ? res.error : '服务未确认已切换方案。');
      throw new Error(msg);
    }
    let configData = res && res.config && typeof res.config === 'object' ? res.config : null;
    if (!configData) configData = await api.getConfig();
    if (configData) {
      cfg.token += 1;
      cfg.loading = false;
      applyConfigData(configData, { clearTests: true, preserveSelection: true });
      cfg.saveStatus = {
        tone: 'success',
        title: `已切换模型方案：${target}`,
        message: '方案配置已写入并热更新；当前配置与配置草稿已切换，未保存修改已重置。',
      };
      if (app.modal.id === 'modal-config') {
        syncConfigChrome();
        if (cfg.activeTab !== 'tools') renderConfigPanel({ reset: false });
        renderConfigSaveStatus();
        void loadConfigTools({ keep: true, silent: true });
      }
    } else {
      cfg.dirty = false;
      cfg.newProvider = null;
      if (app.modal.id === 'modal-config') syncConfigChrome();
    }
    cfg.selectedProfile = target;
    await loadConfigProfiles({ select: target });
    await loadCapabilities({ toastOnError: false });
    renderCapBadges();
    updateConnectionUi();
    toastSuccess('已切换模型方案', `当前配置已切换为「${target}」。`);
    return true;
  } catch (err) {
    const msg = err && err.message ? String(err.message) : '切换模型方案失败，请稍后重试。';
    cfg.profilesError = msg;
    renderConfigProfilesBar();
    toastError('切换模型方案失败', msg);
    return false;
  } finally {
    app.busy.delete('config:profile-apply');
    syncBusyState();
    renderConfigProfilesBar();
  }
}

function requestApplySelectedConfigProfile() {
  const cfg = app.ui.config;
  const name = cfg.selectedProfile;
  if (!name || cfg.profilesLoading) return;
  if (configHasBusyAction()) {
    toastWarn('配置操作进行中', '请等待当前配置操作完成后再切换方案。');
    return;
  }
  if (cfg.loading) {
    cfg.profilesError = '配置正在读取中，请稍候再切换方案。';
    renderConfigProfilesBar();
    return;
  }
  if ((cfg.draft && cfg.dirty) || cfg.newProvider) {
    openConfigConfirm({
      title: '切换模型方案将放弃未保存修改',
      message: `切换将放弃当前未保存的配置修改，并应用方案「${name}」。`,
      detail: '未保存的草稿不会自动另存；如需保留，请先取消并点击「保存当前为方案」。',
      confirmLabel: '放弃并切换',
      tone: 'warn',
      errorTitle: '切换模型方案失败',
      onConfirm: async () => { await applyConfigProfile(name, { fromConfirm: true }); },
    });
    return;
  }
  void applyConfigProfile(name);
}

function requestDeleteSelectedConfigProfile() {
  const cfg = app.ui.config;
  const name = cfg.selectedProfile;
  if (!name || cfg.profilesLoading) return;
  if (configHasBusyAction()) {
    toastWarn('配置操作进行中', '请等待当前配置操作完成后再删除方案。');
    return;
  }
  openConfigConfirm({
    title: '删除模型方案',
    message: `确定删除模型方案「${name}」吗？`,
    detail: '删除方案不会修改当前生效配置；如果该方案当前正在生效，当前配置保持不变，只是不再与任何已保存方案对应。',
    confirmLabel: '删除方案',
    tone: 'danger',
    errorTitle: '删除模型方案失败',
    onConfirm: async () => {
      try {
        const res = await api.deleteConfigProfile(name);
        if (res && res.ok === false) {
          const msg = res.error && res.error.message
            ? String(res.error.message)
            : (typeof res.error === 'string' && res.error ? res.error : '服务未确认删除方案。');
          throw new Error(msg);
        }
        cfg.profilesError = '';
        if (cfg.selectedProfile === name) cfg.selectedProfile = '';
        await loadConfigProfiles();
        toastSuccess('已删除模型方案', `方案「${name}」已删除；当前配置未改变。`);
      } catch (err) {
        const msg = err && err.message ? String(err.message) : '删除模型方案失败，请稍后重试。';
        cfg.profilesError = msg;
        renderConfigProfilesBar();
        throw err;
      }
    },
  });
}

function setConfigProfileDialogError(message) {
  const el = byId('config-profile-dialog-error');
  if (!el) return;
  const text = message === null || message === undefined ? '' : String(message);
  el.textContent = text;
  el.hidden = !text;
}

function setConfigProfileDialogConflict(message) {
  const box = byId('config-profile-conflict');
  const textEl = byId('config-profile-conflict-text');
  const btn = byId('config-profile-overwrite-btn');
  const text = message === null || message === undefined ? '' : String(message);
  if (textEl) textEl.textContent = text;
  if (box) box.hidden = !text;
  if (btn) btn.hidden = !text;
}

function configProfileDialogBusy() {
  const cfg = app.ui.config;
  const dlg = cfg.profileDialog;
  return Boolean(dlg && (dlg.busy || app.busy.has('config:profile-dialog-save')));
}

function syncConfigProfileDialogBusy() {
  const layer = byId('config-profile-dialog-layer');
  if (!layer || layer.hidden) return;
  const busy = configProfileDialogBusy();
  for (const id of ['config-profile-name', 'config-profile-desc-input', 'config-profile-overwrite']) {
    const input = byId(id);
    if (input) input.disabled = busy;
  }
  const submit = byId('config-profile-dialog-submit');
  if (submit) {
    submit.disabled = busy;
    submit.classList.toggle('is-busy', busy);
    submit.setAttribute('aria-busy', busy ? 'true' : 'false');
  }
  const cancel = byId('config-profile-dialog-cancel');
  if (cancel) cancel.disabled = busy;
  const overwriteBtn = byId('config-profile-overwrite-btn');
  if (overwriteBtn) overwriteBtn.disabled = busy;
  $$('[data-profile-dialog-close]', layer).forEach((el) => {
    if (el.tagName === 'BUTTON') el.disabled = busy;
  });
}

function openConfigProfileDialog() {
  const cfg = app.ui.config;
  if (cfg.profileDialog) return;
  if (configHasBusyAction()) {
    toastWarn('配置操作进行中', '请等待当前配置操作完成后再保存方案。');
    return;
  }
  if (!cfg.draft) {
    cfg.profilesError = '配置尚未载入，无法保存为方案，请先重试读取配置。';
    renderConfigProfilesBar();
    toastWarn('无法保存方案', cfg.profilesError);
    return;
  }
  cfg.profileDialog = {
    name: '',
    description: '',
    overwrite: false,
    conflict: false,
    conflictName: '',
    busy: false,
    opener: document.activeElement,
  };
  const nameInput = byId('config-profile-name');
  if (nameInput) nameInput.value = '';
  const descInput = byId('config-profile-desc-input');
  if (descInput) descInput.value = '';
  const overwrite = byId('config-profile-overwrite');
  if (overwrite) overwrite.checked = false;
  setConfigProfileDialogError('');
  setConfigProfileDialogConflict('');
  const layer = byId('config-profile-dialog-layer');
  const dialog = byId('modal-config-profile');
  if (layer) layer.hidden = false;
  if (dialog) dialog.hidden = false;
  syncConfigOverlayInert();
  syncConfigProfileDialogBusy();
  renderConfigProfilesBar();
  requestAnimationFrame(() => {
    const target = nameInput && nameInput.isConnected ? nameInput : dialog;
    if (target && typeof target.focus === 'function') {
      try { target.focus({ preventScroll: true }); } catch { /* ignore */ }
    }
  });
}

function closeConfigProfileDialog(opts) {
  const options = opts || {};
  const cfg = app.ui.config;
  const dlg = cfg.profileDialog;
  const layer = byId('config-profile-dialog-layer');
  if (!dlg) {
    if (layer) layer.hidden = true;
    return;
  }
  if (dlg.busy && options.force !== true) return;
  const opener = dlg.opener;
  cfg.profileDialog = null;
  if (layer) layer.hidden = true;
  const dialog = byId('modal-config-profile');
  if (dialog) dialog.hidden = true;
  syncConfigOverlayInert();
  setConfigProfileDialogError('');
  setConfigProfileDialogConflict('');
  const overwrite = byId('config-profile-overwrite');
  if (overwrite) overwrite.checked = false;
  syncConfigProfileDialogBusy();
  renderConfigProfilesBar();
  if (!options.silent && opener && opener.isConnected && typeof opener.focus === 'function' && !opener.disabled) {
    requestAnimationFrame(() => {
      try { opener.focus({ preventScroll: true }); } catch { /* ignore */ }
    });
  }
}

function onConfigProfileDialogFieldInput() {
  const cfg = app.ui.config;
  const dlg = cfg.profileDialog;
  if (!dlg || dlg.busy) return;
  const nameInput = byId('config-profile-name');
  const descInput = byId('config-profile-desc-input');
  const rawName = nameInput ? nameInput.value : dlg.name;
  dlg.name = rawName;
  dlg.description = descInput ? descInput.value : dlg.description;
  setConfigProfileDialogError('');
  if (dlg.conflict && rawName.trim() !== dlg.conflictName) {
    dlg.conflict = false;
    dlg.conflictName = '';
    dlg.overwrite = false;
    const overwrite = byId('config-profile-overwrite');
    if (overwrite) overwrite.checked = false;
    setConfigProfileDialogConflict('');
  }
}

async function submitConfigProfileDialog(forceOverwrite) {
  const cfg = app.ui.config;
  const dlg = cfg.profileDialog;
  if (!dlg || dlg.busy || app.busy.has('config:profile-dialog-save')) return;
  const nameInput = byId('config-profile-name');
  const descInput = byId('config-profile-desc-input');
  const overwriteBox = byId('config-profile-overwrite');
  const rawName = nameInput ? nameInput.value : dlg.name;
  const rawDesc = descInput ? descInput.value : dlg.description;
  dlg.name = rawName;
  dlg.description = rawDesc;
  dlg.overwrite = forceOverwrite === true ? true : Boolean(overwriteBox && overwriteBox.checked);
  if (forceOverwrite === true && overwriteBox) overwriteBox.checked = true;
  const checked = validateConfigProfileName(rawName);
  if (checked.error) {
    setConfigProfileDialogError(checked.error);
    if (nameInput) { try { nameInput.focus(); } catch { /* ignore */ } }
    return;
  }
  dlg.name = checked.name;
  const description = configTrim(rawDesc);
  if (description.length > CONFIG_PROFILE_MAX_DESC) {
    setConfigProfileDialogError(`方案说明不能超过 ${CONFIG_PROFILE_MAX_DESC} 个字符。`);
    if (descInput) { try { descInput.focus(); } catch { /* ignore */ } }
    return;
  }
  if (!cfg.draft) {
    setConfigProfileDialogError('配置尚未载入，无法保存方案。');
    return;
  }
  if (cfg.newProvider) {
    closeConfigProfileDialog({ silent: true, force: true });
    if (cfg.activeTab !== 'providers') {
      cfg.activeTab = 'providers';
      syncConfigChrome();
      renderConfigPanel({ reset: false, focusKey: 'cfg-new-provider-name' });
    }
    showConfigError('还有未完成的供应商表单，请先完成或取消后再保存方案。', 'cfg-new-provider-name', '请先完成添加供应商');
    return;
  }
  let payload;
  try {
    payload = buildConfigPayload(cfg.draft);
  } catch (err) {
    closeConfigProfileDialog({ silent: true, force: true });
    if (err instanceof ConfigValidationError) {
      showConfigError(err.message, err.focusKey, '配置校验失败');
    } else {
      showConfigError(err && err.message ? String(err.message) : '配置校验失败。', null, '配置校验失败');
    }
    return;
  }
  setConfigProfileDialogError('');
  dlg.busy = true;
  app.busy.add('config:profile-dialog-save');
  syncBusyState();
  syncConfigProfileDialogBusy();
  let saved = false;
  try {
    const res = await api.createConfigProfile({
      name: dlg.name,
      description,
      overwrite: dlg.overwrite === true,
      config: payload,
    });
    if (res && res.ok === false) {
      const msg = res.error && res.error.message
        ? String(res.error.message)
        : (typeof res.error === 'string' && res.error ? res.error : '服务未确认保存方案。');
      throw new Error(msg);
    }
    saved = true;
    const savedName = dlg.name;
    closeConfigProfileDialog({ silent: true, force: true });
    cfg.profilesError = '';
    await loadConfigProfiles({ select: savedName });
    cfg.selectedProfile = savedName;
    renderConfigProfilesBar();
    toastSuccess('模型方案已保存', `方案「${savedName}」已保存；当前主配置未更改，点击「切换应用」可启用。`);
  } catch (err) {
    if (err && (err.code === 'profile_exists' || err.status === 409 || (err.code && String(err.code).includes('profile_exists')))) {
      dlg.conflict = true;
      dlg.conflictName = dlg.name;
      dlg.overwrite = false;
      if (overwriteBox) overwriteBox.checked = false;
      setConfigProfileDialogError('');
      setConfigProfileDialogConflict(`已存在同名方案「${dlg.name}」。请勾选“覆盖已有同名方案”或点击“覆盖已有方案”后再保存。`);
      toastWarn('方案名称已存在', `已存在同名方案「${dlg.name}」，请确认是否覆盖。`);
      const overwriteBtn = byId('config-profile-overwrite-btn');
      if (overwriteBtn && !overwriteBtn.hidden) {
        try { overwriteBtn.focus(); } catch { /* ignore */ }
      }
    } else {
      const msg = err && err.message ? String(err.message) : '保存模型方案失败，请稍后重试。';
      setConfigProfileDialogError(msg);
      toastError('保存模型方案失败', msg);
    }
  } finally {
    dlg.busy = false;
    app.busy.delete('config:profile-dialog-save');
    syncBusyState();
    syncConfigProfileDialogBusy();
    if (!saved && cfg.profileDialog === dlg) renderConfigProfilesBar();
    if (saved && app.modal.id === 'modal-config') {
      const saveBtn = byId('config-profile-save-btn');
      const active = document.activeElement;
      const activeOutside = !active || active === document.body || !active.isConnected
        || (typeof active.closest === 'function' && active.closest('#config-profile-dialog-layer'));
      if (saveBtn && saveBtn.isConnected && !saveBtn.disabled && activeOutside) {
        requestAnimationFrame(() => {
          try { saveBtn.focus({ preventScroll: true }); } catch { /* ignore */ }
        });
      }
    }
  }
}

/* ------------------------------ 配置打开 / 保存 / 测试 ------------------------------ */

function applyConfigData(raw, opts) {
  const cfg = app.ui.config;
  const options = opts || {};
  if (cfg.modelPicker) closeModelPicker({ silent: true });
  if (cfg.confirm) closeConfigConfirm({ silent: true });
  cfg.draft = buildConfigDraft(raw);
  cfg.loaded = true;
  cfg.dirty = false;
  cfg.error = null;
  cfg.newProvider = null;
  if (options.clearTests) cfg.testResults.clear();
  if (!options.keepSaveStatus) cfg.saveStatus = null;
  configEnsureSelections(options.preserveSelection === true);
  resetConfigModelFetch(cfg.selectedProviderIndex);
}

function openConfigModal() {
  closeSidebar();
  const cfg = app.ui.config;
  cfg.token += 1;
  cfg.loaded = false;
  cfg.loading = false;
  cfg.draft = null;
  cfg.dirty = false;
  cfg.error = null;
  cfg.saveStatus = null;
  cfg.testResults.clear();
  cfg.activeTab = 'providers';
  cfg.selectedProviderIndex = 0;
  cfg.selectedModelIndex = -1;
  cfg.selectedPoolIndex = 0;
  cfg.selectedRoleKey = 'workflow_main';
  cfg.newProvider = null;
  cfg.confirm = null;
  if (cfg.modelPicker) closeModelPicker({ silent: true });
  resetConfigModelFetch(-1);
  resetToolsLayerState();
  resetConfigProfilesState();
  setModalError('config-error', '');
  renderConfigConfirm();
  renderConfigTabs();
  renderConfigSaveStatus();
  const host = byId('config-panel-host');
  if (host) host.replaceChildren();
  syncConfigChrome();
  openModal('modal-config', { opener: document.activeElement, focusSelector: '#config-refresh-btn' });
  void loadConfig({ initial: true });
  void loadConfigProfiles({ initial: true });
}

async function loadConfig(opts) {
  const cfg = app.ui.config;
  const options = opts || {};
  const manual = options.manual === true;
  if (cfg.loading) return;
  if (manual && configHasBusyAction(options.fromConfirm ? 'config:confirm' : undefined)) {
    toastWarn('配置操作进行中', '请等待当前配置测试或保存完成后再刷新。');
    return;
  }
  const hadDraft = Boolean(cfg.draft);
  const isInitial = options.initial === true || !hadDraft;
  const wasDirty = cfg.dirty;
  const token = cfg.token + 1;
  cfg.token = token;
  cfg.loading = true;
  cfg.error = null;
  if (manual) {
    app.busy.add('config:refresh');
    syncBusyState();
  }
  syncConfigChrome();
  if (!options.skipTools) {
    void loadConfigTools({ reset: isInitial, keep: !isInitial, silent: true });
    if (manual) {
      void loadMcpServers({ keep: true, silent: true });
      void loadSshHosts({ keep: true, silent: true });
    } else if (cfg.activeTab === 'tools') {
      if (cfg.toolSubTab === 'mcp' && !cfg.mcpLoading) {
        void loadMcpServers({ keep: !!cfg.mcpServers, silent: true });
      } else if (cfg.toolSubTab === 'ssh' && !cfg.sshLoading) {
        void loadSshHosts({ keep: !!cfg.sshHosts, silent: true });
      }
    }
  }
  try {
    const data = await api.getConfig();
    if (cfg.token !== token || app.modal.id !== 'modal-config') return;
    applyConfigData(data, { clearTests: true, preserveSelection: !isInitial || options.preserveSelection === true });
    cfg.loading = false;
    syncConfigChrome();
    renderConfigSaveStatus();
    if (cfg.activeTab !== 'tools') {
      renderConfigPanel({ reset: isInitial && options.preserveSelection !== true, focusKey: options.focusKey });
    }
    if (manual) {
      toastInfo('已重新读取配置', wasDirty ? '已从磁盘重新载入配置，未保存的修改已丢弃。' : '配置已从磁盘重新载入。');
    }
  } catch (err) {
    if (cfg.token !== token || app.modal.id !== 'modal-config') return;
    cfg.loading = false;
    cfg.error = err;
    if (isInitial) {
      setConfigLoadError(err);
      syncConfigChrome();
      if (cfg.activeTab === 'tools') {
        toastError('读取配置失败', err && err.message ? String(err.message) : '请稍后重试。');
      }
    } else {
      const msg = err && err.message ? String(err.message) : '无法读取配置，请稍后重试。';
      cfg.saveStatus = { tone: 'error', title: '重新读取配置失败', message: msg };
      syncConfigChrome();
      renderConfigSaveStatus();
      toastError('重新读取配置失败', msg);
    }
  } finally {
    if (cfg.token === token) cfg.loading = false;
    if (manual) app.busy.delete('config:refresh');
    syncBusyState();
    syncConfigChrome();
  }
}

function requestRefreshConfig() {
  const cfg = app.ui.config;
  if (cfg.loading) return;
  if (configHasBusyAction()) {
    toastWarn('配置操作进行中', '请等待当前配置测试或保存完成后再刷新。');
    return;
  }
  if ((cfg.draft && cfg.dirty) || cfg.newProvider) {
    openConfigConfirm({
      title: '重新读取配置并丢弃修改',
      message: '当前有未保存的配置修改，刷新会从磁盘重新读取并丢弃这些修改。',
      detail: '工具层的 CLI 工具、MCP 服务、SSH 主机等修改已即时持久化，不受影响。',
      confirmLabel: '刷新并丢弃',
      tone: 'warn',
      errorTitle: '刷新配置失败',
      onConfirm: async () => {
        const current = app.ui.config;
        current.dirty = false;
        current.newProvider = null;
        await loadConfig({ manual: true, fromConfirm: true });
      },
    });
    return;
  }
  void loadConfig({ manual: true });
}

function discardConfigChanges() {
  const cfg = app.ui.config;
  if (!cfg.draft || !cfg.dirty || cfg.loading) return;
  if (configHasBusyAction()) {
    toastWarn('配置操作进行中', '请等待当前配置测试、保存或确认操作完成后再放弃修改。');
    return;
  }
  openConfigConfirm({
    title: '放弃未保存的配置修改',
    message: '放弃当前所有未保存的模型、默认模型、模型池、搜索、指纹修改？',
    detail: '将重新从磁盘读取配置；工具层的 CLI 工具、MCP 服务、SSH 主机等修改已即时持久化，不受影响。',
    confirmLabel: '放弃修改',
    tone: 'warn',
    errorTitle: '放弃修改失败',
    onConfirm: async () => {
      const current = app.ui.config;
      const token = current.token + 1;
      current.token = token;
      current.loading = true;
      syncConfigChrome();
      try {
        const data = await api.getConfig();
        if (current.token !== token) return;
        applyConfigData(data, { clearTests: true, preserveSelection: true });
        current.loading = false;
        syncConfigChrome();
        renderConfigSaveStatus();
        if (current.activeTab !== 'tools') renderConfigPanel({ reset: false });
        toastInfo('已放弃未保存的修改', '已从磁盘重新载入配置；工具层的修改保持不变。');
      } catch (err) {
        current.loading = false;
        syncConfigChrome();
        throw err;
      }
    },
  });
}

async function handleConfigSubmit(event) {
  if (event) event.preventDefault();
  const cfg = app.ui.config;
  if (app.busy.has('config:save')) return;
  if (cfg.loading) {
    setModalError('config-error', '配置正在读取中，请稍候。');
    return;
  }
  if (configHasBusyAction()) {
    toastWarn('配置操作进行中', '请等待当前配置测试或确认操作完成后再保存。');
    return;
  }
  if (!cfg.draft) {
    setModalError('config-error', '配置尚未载入，请先点击「刷新」。');
    return;
  }
  if (cfg.newProvider) {
    if (cfg.activeTab !== 'providers') {
      cfg.activeTab = 'providers';
      syncConfigChrome();
      renderConfigPanel({ reset: false, focusKey: 'cfg-new-provider-name' });
    }
    showConfigError('还有未完成的供应商表单，请先点击「创建供应商」或「取消」。', 'cfg-new-provider-name', '请先完成添加供应商');
    return;
  }
  if (cfg.draft.writable === false) {
    showConfigError('配置文件当前不可写，无法保存。请检查文件权限后点击「刷新」。', null, '无法保存配置');
    return;
  }
  let payload;
  try {
    payload = buildConfigPayload(cfg.draft);
  } catch (err) {
    if (err instanceof ConfigValidationError) {
      showConfigError(err.message, err.focusKey, '配置校验失败');
      return;
    }
    showConfigError(err && err.message ? String(err.message) : '配置校验失败。', null, '配置校验失败');
    return;
  }
  clearConfigModalError();
  app.busy.add('config:save');
  syncBusyState();
  updateConfigSaveAvailability();
  try {
    const res = await api.putConfig(payload);
    if (!res || res.ok !== true) {
      const msg = res && res.error && res.error.message
        ? String(res.error.message)
        : (res && typeof res.error === 'string' && res.error ? res.error : '服务未确认配置已保存。');
      throw new Error(msg);
    }
    let configData = res.config && typeof res.config === 'object' ? res.config : null;
    if (!configData) {
      try {
        configData = await api.getConfig();
      } catch {
        configData = null;
      }
    }
    if (configData) {
      applyConfigData(configData, { clearTests: true, preserveSelection: true });
      if (cfg.draft && typeof res.restart_required === 'boolean') cfg.draft.restart_required = res.restart_required;
    } else if (cfg.draft) {
      cfg.dirty = false;
      cfg.error = null;
      cfg.newProvider = null;
      if (typeof res.restart_required === 'boolean') cfg.draft.restart_required = res.restart_required;
      configEnsureSelections(true);
    }
    const warnings = asArray(res.warnings)
      .map((item) => (item === null || item === undefined ? '' : String(item).trim()))
      .filter(Boolean);
    let status;
    if (res.restart_required === true) {
      status = {
        tone: 'warn',
        title: '配置已保存，需要重启服务生效',
        message: '已写入 TOML 配置文件；部分配置变更将在重启 Baton 服务后生效。',
        warnings,
      };
    } else if (res.applied === false) {
      status = {
        tone: 'warn',
        title: '配置已写入，但尚未应用',
        message: '配置文件已更新，但服务未应用新配置；请检查服务日志或重启 Baton。',
        warnings,
      };
    } else {
      status = {
        tone: 'success',
        title: '配置已保存并生效',
        message: '已写入 TOML 配置并刷新能力状态。',
        warnings,
      };
    }
    cfg.saveStatus = status;
    syncConfigChrome();
    if (cfg.activeTab !== 'tools') renderConfigPanel({ reset: false });
    renderConfigSaveStatus();
    void loadConfigTools({ keep: true, silent: true });
    await loadConfigProfiles();
    if (status.tone === 'warn') {
      toastWarn(status.title, [status.message, ...warnings].filter(Boolean).join(' '));
    } else {
      toastSuccess(
        '配置已保存',
        warnings.length ? `已写入配置并生效；${warnings.join('；')}` : '已写入配置文件并立即生效；能力徽章已刷新。',
      );
    }
    await loadCapabilities({ toastOnError: false });
    renderCapBadges();
    updateConnectionUi();
  } catch (err) {
    const message = err && err.message ? String(err.message) : '配置保存失败，请重试。';
    setModalError('config-error', message);
    const errEl = byId('config-error');
    if (errEl && typeof errEl.scrollIntoView === 'function') {
      try { errEl.scrollIntoView({ block: 'nearest' }); } catch { /* ignore */ }
    }
    toastError('配置保存失败', message);
  } finally {
    app.busy.delete('config:save');
    const saveLabel = byId('config-save-label');
    if (saveLabel) saveLabel.textContent = '保存配置';
    syncBusyState();
    updateConfigSaveAvailability();
  }
}

async function runConfigTest(target, name, button, opts) {
  const options = opts || {};
  const cleanTarget = configTrim(target);
  const cleanName = configTrim(name);
  if (!cleanTarget) return;
  if (configHasBusyAction()) {
    toastWarn('配置操作进行中', '请等待当前配置测试或保存完成后再测试。');
    return;
  }
  const cfg = app.ui.config;
  const key = `config:test:${cleanTarget}:${cleanName}`;
  if (app.busy.has(key)) return;
  if (button && button.dataset) button.dataset.actionKey = key;
  const resultKey = options.resultKey || `${cleanTarget}:${cleanName}`;
  app.busy.add(key);
  syncBusyState();
  cfg.testResults.set(resultKey, { state: 'running' });
  renderConfigTestResult(resultKey);
  try {
    const res = await api.testConfig({ target: cleanTarget, name: cleanName });
    if (!res || res.ok !== true) {
      const errObj = res && res.error && typeof res.error === 'object' ? res.error : null;
      let msg = errObj && typeof errObj.message === 'string' && errObj.message.trim()
        ? errObj.message
        : (res && typeof res.error === 'string' && res.error.trim()
          ? res.error
          : '测试失败，服务未返回成功结果。');
      if (cleanTarget === 'fingerprint' && /未知.*测试目标|unsupported|not\s*supported|not\s*implemented/i.test(msg)) {
        msg = `当前服务尚未支持指纹测试：${msg}`;
      }
      cfg.testResults.set(resultKey, { state: 'error', error: msg });
      renderConfigTestResult(resultKey);
      return;
    }
    const detail = res.detail === null || res.detail === undefined ? '' : String(res.detail);
    const latency = res.latency_ms === null || res.latency_ms === undefined ? null : res.latency_ms;
    const model = res.model === null || res.model === undefined ? '' : String(res.model);
    const provider = res.provider === null || res.provider === undefined ? '' : String(res.provider);
    cfg.testResults.set(resultKey, { state: 'ok', detail, latency_ms: latency, model, provider });
    renderConfigTestResult(resultKey);
  } catch (err) {
    let msg = err && err.message ? String(err.message) : '测试请求失败，请稍后重试。';
    if (
      cleanTarget === 'fingerprint'
      && err
      && (
        err.status === 404
        || err.status === 405
        || err.code === 'not_found'
        || err.code === 'method_not_allowed'
        || err.code === 'unsupported_target'
        || err.code === 'invalid_target'
      )
    ) {
      msg = `当前服务尚未支持指纹测试，或测试失败：${msg}`;
    }
    cfg.testResults.set(resultKey, { state: 'error', error: msg });
    renderConfigTestResult(resultKey);
  } finally {
    app.busy.delete(key);
    syncBusyState();
    updateConfigSaveAvailability();
  }
}

/* ------------------------------ 配置事件绑定 ------------------------------ */

function setupConfigEvents() {
  const tabs = byId('config-tabs');
  if (tabs) {
    tabs.addEventListener('click', (event) => {
      const target = event.target;
      if (!target || typeof target.closest !== 'function') return;
      const tabBtn = target.closest('[data-config-tab]');
      if (!tabBtn) return;
      selectConfigTab(tabBtn.dataset.configTab);
    });
    tabs.addEventListener('keydown', (event) => {
      const target = event.target;
      if (!target || typeof target.closest !== 'function') return;
      const tabBtn = target.closest('[data-config-tab]');
      if (!tabBtn) return;
      const keys = ['ArrowRight', 'ArrowLeft', 'Home', 'End'];
      if (!keys.includes(event.key)) return;
      event.preventDefault();
      const buttons = $$('[data-config-tab]', tabs);
      const currentIndex = buttons.indexOf(tabBtn);
      let nextIndex = currentIndex;
      if (event.key === 'ArrowRight') nextIndex = (currentIndex + 1) % buttons.length;
      else if (event.key === 'ArrowLeft') nextIndex = (currentIndex - 1 + buttons.length) % buttons.length;
      else if (event.key === 'Home') nextIndex = 0;
      else if (event.key === 'End') nextIndex = buttons.length - 1;
      const nextBtn = buttons[nextIndex];
      if (nextBtn) {
        nextBtn.focus();
        selectConfigTab(nextBtn.dataset.configTab);
      }
    });
  }

  const discardBtn = byId('config-discard-btn');
  if (discardBtn) discardBtn.addEventListener('click', () => discardConfigChanges());

  const confirmCancel = byId('config-confirm-cancel');
  if (confirmCancel) {
    confirmCancel.addEventListener('click', () => {
      const cfg = app.ui.config;
      if (cfg.confirm && cfg.confirm.busy) return;
      closeConfigConfirm();
    });
  }
  const confirmOk = byId('config-confirm-ok');
  if (confirmOk) confirmOk.addEventListener('click', () => { void runConfigConfirm(); });

  const form = byId('config-form');
  if (form) {
    form.addEventListener('keydown', (event) => {
      if (event.key !== 'Enter') return;
      const target = event.target;
      if (!target || target.tagName !== 'INPUT') return;
      if (target.type === 'checkbox' || target.type === 'radio') return;
      if (target.closest('[data-allow-enter]')) return;
      event.preventDefault();
    });
  }

  const profileSelect = byId('config-profile-select');
  if (profileSelect) {
    profileSelect.addEventListener('change', () => {
      const cfg = app.ui.config;
      cfg.selectedProfile = profileSelect.value || '';
      renderConfigProfilesBar();
    });
  }
  const profileApplyBtn = byId('config-profile-apply-btn');
  if (profileApplyBtn) profileApplyBtn.addEventListener('click', () => { requestApplySelectedConfigProfile(); });
  const profileSaveBtn = byId('config-profile-save-btn');
  if (profileSaveBtn) profileSaveBtn.addEventListener('click', () => { openConfigProfileDialog(); });
  const profileDeleteBtn = byId('config-profile-delete-btn');
  if (profileDeleteBtn) profileDeleteBtn.addEventListener('click', () => { requestDeleteSelectedConfigProfile(); });

  const profileDialogLayer = byId('config-profile-dialog-layer');
  if (profileDialogLayer) {
    profileDialogLayer.addEventListener('click', (event) => {
      const target = event.target;
      if (!target || typeof target.closest !== 'function') return;
      if (!target.closest('[data-profile-dialog-close]')) return;
      const cfg = app.ui.config;
      if (cfg.profileDialog && cfg.profileDialog.busy) return;
      closeConfigProfileDialog();
    });
  }
  const profileForm = byId('config-profile-form');
  if (profileForm) {
    profileForm.addEventListener('submit', (event) => {
      event.preventDefault();
      void submitConfigProfileDialog(false);
    });
  }
  const profileNameInput = byId('config-profile-name');
  if (profileNameInput) profileNameInput.addEventListener('input', onConfigProfileDialogFieldInput);
  const profileDescInput = byId('config-profile-desc-input');
  if (profileDescInput) profileDescInput.addEventListener('input', onConfigProfileDialogFieldInput);
  const profileOverwrite = byId('config-profile-overwrite');
  if (profileOverwrite) {
    profileOverwrite.addEventListener('change', () => {
      const cfg = app.ui.config;
      if (cfg.profileDialog) cfg.profileDialog.overwrite = Boolean(profileOverwrite.checked);
    });
  }
  const profileOverwriteBtn = byId('config-profile-overwrite-btn');
  if (profileOverwriteBtn) {
    profileOverwriteBtn.addEventListener('click', () => {
      const box = byId('config-profile-overwrite');
      if (box) box.checked = true;
      void submitConfigProfileDialog(true);
    });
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

  const configBtn = byId('config-btn');
  if (configBtn) configBtn.addEventListener('click', openConfigModal);
  const configForm = byId('config-form');
  if (configForm) configForm.addEventListener('submit', (event) => { void handleConfigSubmit(event); });
  const configRefreshBtn = byId('config-refresh-btn');
  if (configRefreshBtn) configRefreshBtn.addEventListener('click', () => { requestRefreshConfig(); });
  const configRetryBtn = byId('config-retry-btn');
  if (configRetryBtn) configRetryBtn.addEventListener('click', () => { void loadConfig({ initial: true }); });
  setupConfigEvents();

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

  const inspectorTabs = byId('inspector-tabs');
  if (inspectorTabs) {
    inspectorTabs.addEventListener('click', (event) => {
      const target = event.target;
      if (!target || typeof target.closest !== 'function') return;
      const tabBtn = target.closest('[data-inspector-tab]');
      if (!tabBtn) return;
      selectInspectorTab(tabBtn.dataset.inspectorTab);
    });
    inspectorTabs.addEventListener('keydown', (event) => {
      const target = event.target;
      if (!target || typeof target.closest !== 'function') return;
      const tabBtn = target.closest('[data-inspector-tab]');
      if (!tabBtn) return;
      const keys = ['ArrowRight', 'ArrowLeft', 'Home', 'End'];
      if (!keys.includes(event.key)) return;
      event.preventDefault();
      const buttons = inspectorTabButtons();
      const currentIndex = buttons.indexOf(tabBtn);
      let nextIndex = currentIndex;
      if (event.key === 'ArrowRight') nextIndex = (currentIndex + 1) % buttons.length;
      else if (event.key === 'ArrowLeft') nextIndex = (currentIndex - 1 + buttons.length) % buttons.length;
      else if (event.key === 'Home') nextIndex = 0;
      else if (event.key === 'End') nextIndex = buttons.length - 1;
      const nextBtn = buttons[nextIndex];
      if (nextBtn) selectInspectorTab(nextBtn.dataset.inspectorTab, { focus: true });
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
        if (app.modal.id === 'modal-config') {
          const cfg = app.ui.config;
          if (cfg.profileDialog) {
            if (!cfg.profileDialog.busy) closeConfigProfileDialog();
            return;
          }
          if (cfg.modelPicker) {
            closeModelPicker();
            return;
          }
          if (cfg.confirm) {
            if (!cfg.confirm.busy) closeConfigConfirm();
            return;
          }
          if (cfg.activeTab === 'tools') {
            if (cfg.toolEditor) {
              if (!cfg.toolEditor.saving) closeConfigToolEditor();
              return;
            }
            if (cfg.mcpEditor) {
              if (!cfg.mcpEditor.saving) closeMcpEditor();
              return;
            }
            if (cfg.sshEditor) {
              if (!cfg.sshEditor.saving) closeSshEditor();
              return;
            }
          }
        }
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
    if (!document.hidden) {
      if (app.problem) ensureLiveTicker();
      updateLiveTimers();
      void onPageResume();
    }
  });
  window.addEventListener('pagehide', () => { stopLiveTicker(); });
  window.addEventListener('pageshow', (event) => {
    if (event && event.persisted && app.problem) {
      ensureLiveTicker();
      updateLiveTimers();
    }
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
  ensureLiveTicker();
  void boot();
}

if (document.readyState === 'loading') {
  document.addEventListener('DOMContentLoaded', startApp, { once: true });
} else {
  startApp();
}
