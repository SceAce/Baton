
window.__ModuleLoader__.load({id:`dsh-baton-layers`,factory:require=>{var module={exports:{}};var exports=module.exports;Object.defineProperty(exports,Symbol.toStringTag,{value:`Module`});
const React = require('react')
const h = React.createElement
const { useState, useEffect, useCallback, useRef } = React

const CSS = `
.bl-root {
  --bl-paper: #f3eee3;
  --bl-paper-2: #ebe3d3;
  --bl-surface: #fffdf8;
  --bl-surface-2: #f8f3e8;
  --bl-ink: #241f19;
  --bl-ink-2: #51463a;
  --bl-muted: #7d6f5e;
  --bl-line: #d8ccb8;
  --bl-line-soft: #e8dfce;
  --bl-terracotta: #c35a3a;
  --bl-terracotta-deep: #9c3f27;
  --bl-amber: #cf9638;
  --bl-olive: #70784f;
  --bl-plum: #7b5064;
  --bl-rose: #c27a6b;
  --bl-danger: #a43d2d;
  --bl-ok: #5d7145;
  --bl-radius-lg: 18px;
  --bl-radius-md: 12px;
  --bl-radius-sm: 8px;
  --bl-shadow: 0 10px 30px rgba(70, 48, 22, .09), inset 0 1px 0 rgba(255,255,255,.75);
  --bl-serif: "Iowan Old Style", "Palatino Linotype", "Book Antiqua", "Songti SC", "Noto Serif SC", Georgia, serif;
  --bl-sans: Inter, ui-sans-serif, system-ui, -apple-system, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif;
  --bl-mono: ui-monospace, "JetBrains Mono", SFMono-Regular, Menlo, Consolas, monospace;
  position: relative;
  display: flex;
  flex-direction: column;
  gap: 14px;
  width: 100%;
  min-width: 0;
  color: var(--bl-ink);
  font-family: var(--bl-sans);
  font-size: 13px;
  line-height: 1.55;
  padding: 2px 0 24px;
  color-scheme: light;
}
.bl-main-shell {
  height: 100%;
  min-height: 0;
  overflow-y: auto;
  overflow-x: hidden;
  background:
    radial-gradient(circle at 88% 0%, rgba(207,150,56,.10), transparent 30%),
    linear-gradient(180deg, #f7f2e8 0%, #f1eadc 100%);
  box-sizing: border-box;
}
.bl-main-inner {
  width: 100%;
  max-width: 1080px;
  margin: 0 auto;
  padding: 28px clamp(18px, 4vw, 44px) 48px;
  box-sizing: border-box;
}
.bl-root * { box-sizing: border-box; }
.bl-hero {
  position: relative;
  overflow: hidden;
  border: 1px solid var(--bl-line);
  border-radius: var(--bl-radius-lg);
  padding: 20px 22px;
  background:
    radial-gradient(circle at 92% 8%, rgba(207,150,56,.20), transparent 34%),
    radial-gradient(circle at 4% 96%, rgba(195,90,58,.12), transparent 38%),
    linear-gradient(135deg, #fbf7ee 0%, #f1e7d5 60%, #eadcc4 100%);
  box-shadow: var(--bl-shadow);
}
.bl-hero::after {
  content: "";
  position: absolute;
  inset: 0;
  pointer-events: none;
  background-image: radial-gradient(rgba(36,31,25,.08) .5px, transparent .5px);
  background-size: 6px 6px;
  opacity: .28;
}
.bl-hero.compact { padding: 12px 18px; }
.bl-hero.compact .bl-title { font-size: 19px; }
.bl-hero.compact .bl-subtitle, .bl-hero.compact .bl-kicker { display: none; }
.bl-hero.compact .bl-pills { margin-top: 8px; }
.bl-hero.compact .bl-hero-top { align-items: center; }
.bl-hero-top { position: relative; z-index: 1; display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; flex-wrap: wrap; }
.bl-kicker { display: flex; align-items: center; gap: 8px; font-size: 10.5px; font-weight: 700; letter-spacing: .14em; text-transform: uppercase; color: var(--bl-terracotta-deep); margin-bottom: 6px; }
.bl-kicker-dot { width: 7px; height: 7px; border-radius: 50%; background: var(--bl-terracotta); box-shadow: 0 0 0 3px rgba(195,90,58,.16); }
.bl-title { margin: 0; font-family: var(--bl-serif); font-weight: 600; font-size: 27px; line-height: 1.15; letter-spacing: -.01em; color: var(--bl-ink); }
.bl-subtitle { margin: 7px 0 0; max-width: 560px; color: var(--bl-ink-2); font-size: 12.5px; }
.bl-hero-actions { display: flex; gap: 8px; align-items: center; flex-wrap: wrap; position: relative; z-index: 1; }
.bl-pills { position: relative; z-index: 1; display: flex; flex-wrap: wrap; gap: 7px; margin-top: 14px; }
.bl-pill {
  display: inline-flex; align-items: center; gap: 6px;
  padding: 4px 10px; border-radius: 999px; border: 1px solid var(--bl-line);
  background: rgba(255,253,248,.72); color: var(--bl-ink-2);
  font-size: 11px; font-weight: 600; letter-spacing: .01em; white-space: nowrap;
}
.bl-pill-dot { width: 6px; height: 6px; border-radius: 50%; background: var(--bl-muted); flex: none; }
.bl-pill.ok .bl-pill-dot { background: var(--bl-ok); }
.bl-pill.warn .bl-pill-dot { background: var(--bl-amber); }
.bl-pill.err .bl-pill-dot { background: var(--bl-danger); }
.bl-pill.accent { border-color: rgba(195,90,58,.35); color: var(--bl-terracotta-deep); background: rgba(195,90,58,.08); }
.bl-path {
  display: inline-flex; align-items: center; gap: 6px; max-width: 100%;
  padding: 3px 8px; border-radius: var(--bl-radius-sm);
  background: rgba(36,31,25,.06); color: var(--bl-ink-2);
  font-family: var(--bl-mono); font-size: 10.5px; word-break: break-all;
}
.bl-btn {
  display: inline-flex; align-items: center; justify-content: center; gap: 6px;
  border: 1px solid var(--bl-line); border-radius: 999px;
  padding: 6px 12px; min-height: 30px;
  background: var(--bl-surface); color: var(--bl-ink);
  font: inherit; font-size: 12px; font-weight: 600; cursor: pointer;
  transition: transform .12s ease, background .15s ease, border-color .15s ease, box-shadow .15s ease;
}
.bl-btn:hover:not(:disabled) { background: #fff9ef; border-color: #cbbba2; box-shadow: 0 2px 8px rgba(70,48,22,.08); }
.bl-btn:active:not(:disabled) { transform: translateY(1px); }
.bl-btn:focus-visible { outline: 2px solid var(--bl-terracotta); outline-offset: 2px; }
.bl-btn:disabled { opacity: .5; cursor: default; }
.bl-btn.primary { background: linear-gradient(135deg, var(--bl-terracotta), var(--bl-terracotta-deep)); border-color: transparent; color: #fffaf3; box-shadow: 0 4px 12px rgba(156,63,39,.24); }
.bl-btn.primary:hover:not(:disabled) { background: linear-gradient(135deg, #cc6543, #a8442b); border-color: transparent; }
.bl-btn.ghost { background: transparent; }
.bl-btn.small { padding: 4px 9px; min-height: 25px; font-size: 11px; }
.bl-btn.danger { color: var(--bl-danger); border-color: rgba(164,61,45,.3); background: rgba(164,61,45,.05); }
.bl-tabs {
  display: flex; gap: 5px; padding: 5px; border-radius: 999px;
  border: 1px solid var(--bl-line); background: rgba(255,253,248,.65);
  overflow-x: auto; scrollbar-width: none;
}
.bl-tabs::-webkit-scrollbar { display: none; }
.bl-tab {
  border: 0; border-radius: 999px; padding: 7px 13px; background: transparent;
  color: var(--bl-muted); font: inherit; font-size: 12px; font-weight: 600; white-space: nowrap; cursor: pointer;
  display: inline-flex; align-items: center; gap: 6px;
}
.bl-tab:hover { color: var(--bl-ink); background: rgba(36,31,25,.045); }
.bl-tab.active { color: #fffaf3; background: var(--bl-ink); box-shadow: 0 4px 12px rgba(36,31,25,.18); }
.bl-tab-count { font-size: 10px; opacity: .7; font-family: var(--bl-mono); }
.bl-card {
  border: 1px solid var(--bl-line); border-radius: var(--bl-radius-md);
  background: var(--bl-surface); box-shadow: var(--bl-shadow); padding: 15px 16px;
  min-width: 0;
}
.bl-card-tint { background: linear-gradient(160deg, var(--bl-surface), var(--bl-surface-2)); }
.bl-card-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 12px; margin-bottom: 11px; flex-wrap: wrap; }
.bl-card-title { margin: 0; font-family: var(--bl-serif); font-size: 17px; font-weight: 600; letter-spacing: -.01em; display: flex; align-items: center; gap: 8px; }
.bl-card-sub { margin: 3px 0 0; color: var(--bl-muted); font-size: 11.5px; }
.bl-section-label { margin: 0 0 8px; font-size: 10.5px; font-weight: 700; letter-spacing: .11em; text-transform: uppercase; color: var(--bl-muted); }
.bl-layer-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 10px; }
.bl-layer {
  position: relative; text-align: left; cursor: pointer; overflow: hidden;
  border: 1px solid var(--bl-line); border-radius: var(--bl-radius-md);
  background: var(--bl-surface); padding: 12px 12px 11px;
  transition: transform .14s ease, box-shadow .14s ease, border-color .14s ease;
  font: inherit; color: inherit;
}
.bl-layer:hover { transform: translateY(-2px); border-color: #c8b79d; box-shadow: 0 8px 18px rgba(70,48,22,.10); }
.bl-layer::before { content: ""; position: absolute; inset: 0 0 auto 0; height: 3px; background: var(--bl-accent, var(--bl-terracotta)); opacity: .85; }
.bl-layer-top { display: flex; align-items: center; justify-content: space-between; gap: 8px; margin-bottom: 8px; }
.bl-layer-icon { width: 28px; height: 28px; border-radius: 9px; display: grid; place-items: center; background: rgba(36,31,25,.055); color: var(--bl-accent, var(--bl-terracotta)); }
.bl-layer-num { font-family: var(--bl-mono); font-size: 10px; color: var(--bl-muted); }
.bl-layer-name { font-family: var(--bl-serif); font-size: 15px; font-weight: 600; margin: 0 0 2px; }
.bl-layer-desc { margin: 0; color: var(--bl-muted); font-size: 11px; }
.bl-layer-meta { margin-top: 9px; display: flex; flex-wrap: wrap; gap: 5px; }
.bl-tag { display: inline-flex; align-items: center; padding: 2px 7px; border-radius: 999px; border: 1px solid var(--bl-line-soft); background: var(--bl-surface-2); color: var(--bl-ink-2); font-size: 10.5px; font-family: var(--bl-mono); }
.bl-tag.ok { color: var(--bl-ok); border-color: rgba(93,113,69,.25); background: rgba(93,113,69,.07); }
.bl-tag.warn { color: #8a5c12; border-color: rgba(207,150,56,.35); background: rgba(207,150,56,.1); }
.bl-tag.err { color: var(--bl-danger); border-color: rgba(164,61,45,.25); background: rgba(164,61,45,.07); }
.bl-grid { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 11px 13px; }
.bl-grid-3 { grid-template-columns: repeat(3, minmax(0, 1fr)); }
.bl-grid > .span-2 { grid-column: 1 / -1; }
@media (max-width: 560px) { .bl-grid, .bl-grid-3 { grid-template-columns: 1fr; } }
.bl-field { display: flex; flex-direction: column; gap: 5px; min-width: 0; }
.bl-field-label { display: flex; align-items: center; justify-content: space-between; gap: 8px; font-size: 11.5px; font-weight: 600; color: var(--bl-ink-2); }
.bl-field-hint { font-size: 10.5px; color: var(--bl-muted); line-height: 1.45; }
.bl-input, .bl-select, .bl-textarea {
  width: 100%; border: 1px solid var(--bl-line); border-radius: var(--bl-radius-sm);
  background: #fffefb; color: var(--bl-ink); font: inherit; font-size: 12px;
  padding: 7px 9px; min-height: 32px; transition: border-color .15s ease, box-shadow .15s ease;
}
.bl-textarea { min-height: 70px; resize: vertical; font-family: var(--bl-mono); font-size: 11px; line-height: 1.5; }
.bl-input:focus, .bl-select:focus, .bl-textarea:focus { outline: none; border-color: var(--bl-terracotta); box-shadow: 0 0 0 3px rgba(195,90,58,.13); }
.bl-input.mono, .bl-select.mono { font-family: var(--bl-mono); font-size: 11px; }
.bl-toggle { display: inline-flex; align-items: center; gap: 8px; cursor: pointer; user-select: none; font-size: 12px; color: var(--bl-ink-2); }
.bl-toggle input { position: absolute; opacity: 0; pointer-events: none; }
.bl-switch { position: relative; width: 32px; height: 18px; border-radius: 999px; background: #d9cebb; transition: background .15s ease; flex: none; }
.bl-switch::after { content: ""; position: absolute; top: 2px; left: 2px; width: 14px; height: 14px; border-radius: 50%; background: #fffdf8; box-shadow: 0 1px 3px rgba(0,0,0,.2); transition: transform .15s ease; }
.bl-toggle input:checked + .bl-switch { background: var(--bl-terracotta); }
.bl-toggle input:checked + .bl-switch::after { transform: translateX(14px); }
.bl-toggle input:focus-visible + .bl-switch { outline: 2px solid var(--bl-terracotta); outline-offset: 2px; }
.bl-actions { display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap; margin-top: 13px; }
.bl-note { border-left: 3px solid var(--bl-amber); background: rgba(207,150,56,.08); padding: 8px 10px; border-radius: 0 var(--bl-radius-sm) var(--bl-radius-sm) 0; font-size: 11.5px; color: #6e4d17; }
.bl-note.err { border-left-color: var(--bl-danger); background: rgba(164,61,45,.07); color: var(--bl-danger); }
.bl-note.ok { border-left-color: var(--bl-olive); background: rgba(112,120,79,.08); color: #4f5b35; }
.bl-kv { display: grid; grid-template-columns: minmax(110px, 160px) minmax(0, 1fr); gap: 6px 12px; align-items: baseline; }
.bl-kv dt { color: var(--bl-muted); font-size: 11.5px; }
.bl-kv dd { margin: 0; font-family: var(--bl-mono); font-size: 11.5px; color: var(--bl-ink); word-break: break-word; }
.bl-kv dd.plain { font-family: var(--bl-sans); }
.bl-filter-bar { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.bl-chip-list { display: flex; flex-wrap: wrap; gap: 5px; }
.bl-score-track { height: 5px; border-radius: 999px; background: #e9dfcd; overflow: hidden; margin-top: 5px; }
.bl-score-fill { height: 100%; border-radius: inherit; background: linear-gradient(90deg, var(--bl-amber), var(--bl-terracotta)); }
.bl-result-list { display: flex; flex-direction: column; gap: 9px; margin-top: 10px; }
.bl-result {
  border: 1px solid var(--bl-line-soft); border-radius: var(--bl-radius-sm); padding: 10px 11px; background: var(--bl-surface-2);
}
.bl-result a { color: var(--bl-terracotta-deep); text-decoration: none; font-weight: 600; }
.bl-result a:hover { text-decoration: underline; }
.bl-result-title { font-family: var(--bl-serif); font-size: 14px; font-weight: 600; }
.bl-result-url { font-family: var(--bl-mono); font-size: 10.5px; color: var(--bl-muted); word-break: break-all; margin-top: 2px; }
.bl-result-summary { margin-top: 5px; color: var(--bl-ink-2); font-size: 12px; white-space: pre-wrap; }
.bl-step { display: flex; gap: 10px; padding: 9px 0; border-top: 1px solid var(--bl-line-soft); }
.bl-step:first-child { border-top: 0; }
.bl-step-dot { width: 8px; height: 8px; border-radius: 50%; margin-top: 5px; flex: none; background: var(--bl-muted); }
.bl-step-dot.ok { background: var(--bl-ok); }
.bl-step-dot.error { background: var(--bl-danger); }
.bl-step-dot.unconfigured, .bl-step-dot.timeout { background: var(--bl-amber); }
.bl-step-name { font-weight: 700; font-size: 12px; }
.bl-step-meta { color: var(--bl-muted); font-size: 10.5px; font-family: var(--bl-mono); margin-top: 1px; }
.bl-tool-card { border: 1px solid var(--bl-line-soft); border-radius: var(--bl-radius-md); padding: 12px; background: var(--bl-surface-2); display: flex; flex-direction: column; gap: 10px; }
.bl-tool-head { display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap; }
.bl-tool-id { font-family: var(--bl-mono); font-size: 12px; font-weight: 700; color: var(--bl-ink); }
.bl-empty { padding: 22px 12px; text-align: center; color: var(--bl-muted); border: 1px dashed var(--bl-line); border-radius: var(--bl-radius-md); background: rgba(255,253,248,.5); font-size: 12px; }
.bl-toast {
  position: sticky; bottom: 8px; z-index: 5; align-self: flex-end;
  border: 1px solid rgba(36,31,25,.18); border-radius: 999px;
  padding: 7px 13px; background: var(--bl-ink); color: #fffaf3;
  font-size: 12px; font-weight: 600; box-shadow: 0 8px 22px rgba(36,31,25,.24);
}
.bl-toast.error { background: var(--bl-danger); }
.bl-toast.ok { background: #465735; }
.bl-loading { display: flex; align-items: center; justify-content: center; gap: 10px; padding: 40px 12px; color: var(--bl-muted); }
.bl-spinner { width: 16px; height: 16px; border-radius: 50%; border: 2px solid var(--bl-line); border-top-color: var(--bl-terracotta); animation: bl-spin .8s linear infinite; }
@keyframes bl-spin { to { transform: rotate(360deg); } }
.bl-models-role { display: grid; grid-template-columns: repeat(auto-fit, minmax(160px, 1fr)); gap: 9px; }
.bl-role-card { border: 1px solid var(--bl-line-soft); border-radius: var(--bl-radius-sm); padding: 10px; background: var(--bl-surface-2); display: flex; flex-direction: column; gap: 6px; }
.bl-role-name { font-family: var(--bl-mono); font-size: 10.5px; color: var(--bl-muted); }
.bl-role-target { font-size: 12px; font-weight: 700; word-break: break-word; }
.bl-muted { color: var(--bl-muted); }
.bl-mono { font-family: var(--bl-mono); }
.bl-row { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.bl-sep { height: 1px; background: var(--bl-line-soft); margin: 13px 0; }
.bl-secret-status { font-size: 10.5px; padding: 2px 7px; border-radius: 999px; font-weight: 700; }
.bl-secret-status.set { color: var(--bl-ok); background: rgba(93,113,69,.1); }
.bl-secret-status.unset { color: var(--bl-muted); background: rgba(125,111,94,.1); }
.bl-session-chip {
  display: inline-flex; align-items: center; gap: 6px; max-width: 320px;
  padding: 4px 9px;
}
.bl-session-chip .bl-session-title {
  font-family: var(--bl-sans); font-weight: 700; font-size: 11px;
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 175px;
}
.bl-session-chip .bl-session-short {
  font-family: var(--bl-mono); font-size: 9.5px; color: var(--bl-muted);
}
.bl-session-chip .bl-session-count {
  font-family: var(--bl-mono); font-size: 9.5px; color: var(--bl-muted);
}
.bl-session-chip.primary .bl-session-short,
.bl-session-chip.primary .bl-session-count { color: rgba(255,253,248,.8); }
.bl-session-id {
  display: inline-flex; align-items: center; gap: 4px; max-width: 250px;
  padding: 1px 6px; border-radius: 999px; border: 1px solid var(--bl-line-soft);
  background: rgba(255,253,248,.72); color: var(--bl-ink-2);
  font-family: var(--bl-mono); font-size: 9.5px; line-height: 17px; cursor: help;
}
.bl-session-id .bl-session-id-title {
  font-family: var(--bl-sans); font-size: 10px; font-weight: 600;
  overflow: hidden; text-overflow: ellipsis; white-space: nowrap; max-width: 150px;
}
.bl-session-id.global { color: var(--bl-muted); }
`

function cx(...parts) { return parts.filter(Boolean).join(' ') }

function Icon({ name, size = 16 }) {
  const common = { width: size, height: size, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', strokeWidth: 1.7, strokeLinecap: 'round', strokeLinejoin: 'round' }
  if (name === 'fingerprint') return h('svg', common,
    h('path', { d: 'M12 11a2 2 0 0 1 2 2c0 2.2-.6 4.4-1.6 6.2' }),
    h('path', { d: 'M8.6 19.4c.8-1.8 1.2-3.7 1.2-5.4a2.2 2.2 0 0 1 4.4 0' }),
    h('path', { d: 'M5 15.5c.4-1 .6-2.2.6-3.5a6.4 6.4 0 0 1 12.6-1.4' }),
    h('path', { d: 'M5.6 8.7A7.5 7.5 0 0 1 19.4 10' }),
    h('path', { d: 'M18.7 14.7c.2-1 .3-1.9.3-2.7' }))
  if (name === 'search') return h('svg', common, h('circle', { cx: 11, cy: 11, r: 6.2 }), h('path', { d: 'm15.7 15.7 4 4' }))
  if (name === 'dialogue') return h('svg', common,
    h('path', { d: 'M4.5 6.5h15v9.2h-8.7l-4 3.3v-3.3H4.5z' }),
    h('path', { d: 'M8 10h8M8 12.6h5' }))
  if (name === 'tools') return h('svg', common,
    h('path', { d: 'M5 19l7.2-7.2' }),
    h('path', { d: 'M14.2 4.2a4.3 4.3 0 0 0 5.3 5.3l-2.8 2.8-5.3-5.3z' }),
    h('path', { d: 'm4.5 19.5 2.2-.4-.4-2.2z' }))
  if (name === 'models') return h('svg', common,
    h('circle', { cx: 6, cy: 6, r: 2.2 }), h('circle', { cx: 18, cy: 6, r: 2.2 }),
    h('circle', { cx: 12, cy: 18, r: 2.2 }),
    h('path', { d: 'M8.2 6h7.6M7.2 8l3.7 8M16.8 8l-3.7 8' }))
  if (name === 'layers') return h('svg', common,
    h('path', { d: 'm12 3.8 8 4.1-8 4.1-8-4.1z' }),
    h('path', { d: 'm4 12 8 4.1 8-4.1' }),
    h('path', { d: 'm4 16 8 4.1 8-4.1' }))
  if (name === 'refresh') return h('svg', common,
    h('path', { d: 'M20 11a8 8 0 0 0-14.7-3' }),
    h('path', { d: 'M4 4v4h4' }),
    h('path', { d: 'M4 13a8 8 0 0 0 14.7 3' }),
    h('path', { d: 'M20 20v-4h-4' }))
  if (name === 'copy') return h('svg', common,
    h('rect', { x: 8, y: 8, width: 11, height: 11, rx: 2 }),
    h('path', { d: 'M5 15V6a1 2 0 0 1 2-2h9' }))
  if (name === 'plus') return h('svg', common, h('path', { d: 'M12 5v14M5 12h14' }))
  return h('svg', common, h('circle', { cx: 12, cy: 12, r: 7 }))
}

// Current DSH session id, kept in sync by apply() from ctx.uiSession.adapter.
// Every observer read/write is addressed by this bucket; null means "all".
let activeSessionId = null
const sessionListeners = new Set()
function setActiveSessionId(id) {
  const next = typeof id === 'string' && id ? id : null
  if (next === activeSessionId) return
  activeSessionId = next
  for (const fn of sessionListeners) { try { fn(activeSessionId) } catch (e) { /* ignore */ } }
}
function useActiveSessionId() {
  const [value, setValue] = React.useState(activeSessionId)
  React.useEffect(() => {
    const fn = id => setValue(id)
    sessionListeners.add(fn)
    setValue(activeSessionId)
    return () => { sessionListeners.delete(fn) }
  }, [])
  return value
}

// DSH session catalog (id -> display title / updatedAt), mirrored from the
// host `sessions` service. Observer buckets only store session ids; this is
// what turns them into the same titles shown in the normal DSH sidebar.
let sessionListState = null
const sessionListListeners = new Set()
function setSessionListState(next) {
  sessionListState = next || null
  for (const fn of sessionListListeners) { try { fn(sessionListState) } catch (e) { /* ignore */ } }
}
function useSessionListState() {
  const [value, setValue] = React.useState(sessionListState)
  React.useEffect(() => {
    const fn = next => setValue(next)
    sessionListListeners.add(fn)
    setValue(sessionListState)
    return () => { sessionListListeners.delete(fn) }
  }, [])
  return value
}

// Observer summaries polled independently of the Baton panel, so sidebar
// rows and the native session hover card can show pending flags without the
// user opening the observer tab first.
let flagSummaryState = { sessions: {}, counts: { total: 0, pending: 0, confirmed: 0, excluded: 0 }, session_meta: {}, loadedAt: 0 }
const flagSummaryListeners = new Set()
let flagSummaryTimer = null
let flagSummaryInFlight = false
function setFlagSummary(next) {
  flagSummaryState = Object.assign({}, flagSummaryState, next)
  for (const fn of flagSummaryListeners) { try { fn(flagSummaryState) } catch (e) { /* ignore */ } }
}
function useFlagSummary() {
  const [value, setValue] = React.useState(flagSummaryState)
  React.useEffect(() => {
    const fn = next => setValue(next)
    flagSummaryListeners.add(fn)
    setValue(flagSummaryState)
    return () => { flagSummaryListeners.delete(fn) }
  }, [])
  return value
}
async function refreshFlagSummary() {
  if (flagSummaryInFlight) return
  flagSummaryInFlight = true
  try {
    const payload = await api('/observer/summary', { session: null })
    const sessions = {}
    for (const item of (payload.sessions || [])) {
      if (item && item.session_id) sessions[sessionKeyOf(item.session_id)] = item
    }
    setFlagSummary({
      sessions,
      counts: payload.counts || { total: 0, pending: 0, confirmed: 0, excluded: 0 },
      session_meta: payload.session_meta || {},
      loadedAt: Date.now(),
    })
  } catch (e) {
    // Keep the last good summary; sidebar chrome must never break the host UI.
  } finally {
    flagSummaryInFlight = false
  }
}

// "Open this session's flags in the observer tab" request, set by sidebar
// hover-card buttons and consumed by BatonPanel.
let observerFocusRequest = null
const observerFocusListeners = new Set()
let layoutService = null
let clientCtx = null
function setObserverFocusRequest(value) {
  observerFocusRequest = value || null
  for (const fn of observerFocusListeners) { try { fn(observerFocusRequest) } catch (e) { /* ignore */ } }
}
function consumeObserverFocusRequest() {
  const value = observerFocusRequest
  if (value) setObserverFocusRequest(null)
  else observerFocusRequest = null
  return value
}
function useObserverFocusRequest() {
  const [value, setValue] = React.useState(observerFocusRequest)
  React.useEffect(() => {
    const fn = next => setValue(next)
    observerFocusListeners.add(fn)
    setValue(observerFocusRequest)
    return () => { observerFocusListeners.delete(fn) }
  }, [])
  return value
}
function openObserverForSession(sessionId) {
  if (sessionId && sessionId !== '_global') setObserverFocusRequest(sessionId)
  try {
    const layout = layoutService || (clientCtx && clientCtx.get ? clientCtx.get('layout') : undefined) || (clientCtx && clientCtx.layout)
    if (layout && typeof layout.selectPanel === 'function') layout.selectPanel('baton-layers')
  } catch (e) { /* the panel may still be reachable from the sidebar */ }
}

// Paths whose response depends on the session bucket we are looking at.
function sessionScopedPath(path) {
  return path.startsWith('/state') || path.startsWith('/observer') ||
    path.startsWith('/config') || path.startsWith('/tools') || path.startsWith('/reload') ||
    path.startsWith('/service/')
}
function withSessionQuery(path, sessionId) {
  if (!sessionId || !sessionScopedPath(path)) return path
  const sep = path.includes('?') ? '&' : '?'
  return path + sep + 'session=' + encodeURIComponent(sessionId)
}
async function api(path, options) {
  const opts = options || {}
  const headers = Object.assign({}, opts.body ? { 'content-type': 'application/json' } : {})
  // Explicit session in opts wins (a panel view may inspect an older session).
  const sessionId = opts.session === undefined ? activeSessionId : (opts.session || null)
  const url = '/baton-layers/api' + withSessionQuery(path, sessionId)
  const response = await fetch(url, {
    method: opts.method || 'GET',
    credentials: 'same-origin',
    headers,
    body: opts.body ? JSON.stringify(opts.body) : undefined,
  })
  let data = {}
  try { data = await response.json() } catch (e) { data = {} }
  if (!response.ok || data.ok === false) {
    throw new Error(data.error || ('请求失败（HTTP ' + response.status + '）'))
  }
  return data
}

function statusClass(status) {
  if (status === 'ok') return 'ok'
  if (status === 'no_match') return 'ok'
  if (status === 'unconfigured') return 'warn'
  if (status === 'timeout') return 'warn'
  return 'err'
}

function fmtTime(value) {
  if (!value) return '—'
  const d = new Date(value)
  if (Number.isNaN(d.getTime())) return String(value)
  return d.toLocaleString()
}

function maskHash(value) {
  if (!value) return '—'
  return value.length > 16 ? value.slice(0, 12) + '…' + value.slice(-4) : value
}

function Card({ title, subtitle, icon, accent, right, children, tint, className }) {
  return h('section', { className: cx('bl-card', tint && 'bl-card-tint', className) },
    (title || right) && h('div', { className: 'bl-card-head' },
      h('div', { style: { minWidth: 0 } },
        title && h('h3', { className: 'bl-card-title' },
          icon && h('span', { style: { color: accent || 'var(--bl-terracotta)', display: 'inline-flex' } }, h(Icon, { name: icon, size: 16 })),
          title),
        subtitle && h('p', { className: 'bl-card-sub' }, subtitle)),
      right),
    children)
}

function Field({ label, hint, right, children, className }) {
  return h('label', { className: cx('bl-field', className) },
    h('span', { className: 'bl-field-label' },
      h('span', null, label),
      right),
    children,
    hint && h('span', { className: 'bl-field-hint' }, hint))
}

function TextInput({ value, onChange, placeholder, mono, type, className, ...rest }) {
  return h('input', {
    className: cx('bl-input', mono && 'mono', className),
    type: type || 'text',
    value: value == null ? '' : value,
    placeholder,
    onChange: e => onChange(e.target.value),
    ...rest,
  })
}

function NumberInput({ value, onChange, step, min, max, placeholder }) {
  return h('input', {
    className: 'bl-input mono',
    type: 'number',
    value: value == null ? '' : value,
    step: step == null ? 'any' : step,
    min,
    max,
    placeholder,
    onChange: e => {
      const raw = e.target.value
      if (raw === '') onChange('')
      else onChange(Number(raw))
    },
  })
}

function TextArea({ value, onChange, placeholder, rows }) {
  return h('textarea', {
    className: 'bl-textarea',
    rows: rows || 3,
    value: value == null ? '' : value,
    placeholder,
    onChange: e => onChange(e.target.value),
  })
}

function Select({ value, onChange, options }) {
  return h('select', { className: 'bl-select', value: value == null ? '' : value, onChange: e => onChange(e.target.value) },
    options.map(opt => h('option', { key: opt.value, value: opt.value }, opt.label)))
}

function Toggle({ checked, onChange, label }) {
  return h('label', { className: 'bl-toggle' },
    h('input', { type: 'checkbox', checked: !!checked, onChange: e => onChange(e.target.checked) }),
    h('span', { className: 'bl-switch' }),
    h('span', null, label))
}

function Pill({ tone, children }) {
  return h('span', { className: cx('bl-pill', tone) },
    h('span', { className: 'bl-pill-dot' }),
    children)
}

function Tag({ tone, children }) {
  return h('span', { className: cx('bl-tag', tone) }, children)
}

function SecretField({ configured, value, onChange, clear, onClearChange, envName }) {
  return h('div', { className: 'bl-field', style: { gridColumn: 'span 1' } },
    h('div', { className: 'bl-field-label' },
      h('span', null, 'API Key（只写）'),
      h('span', { className: cx('bl-secret-status', configured && !clear ? 'set' : 'unset') },
        clear ? '保存后清除' : configured ? '已配置' : '未配置')),
    h(TextInput, {
      value,
      onChange,
      type: 'password',
      placeholder: configured ? '留空保持不变；输入新密钥可覆盖' : '输入密钥，或以 api_key_env 引用环境变量',
      autoComplete: 'off',
    }),
    h('div', { className: 'bl-row' },
      h('label', { className: 'bl-toggle' },
        h('input', { type: 'checkbox', checked: !!clear, onChange: e => onClearChange(e.target.checked) }),
        h('span', { className: 'bl-switch' }),
        h('span', null, '清除已保存的密钥')),
      envName && h('span', { className: 'bl-field-hint' }, '当前引用：' + envName))
  )
}

function Splash({ error, onRetry }) {
  return h('div', { className: 'bl-root' },
    h('style', null, CSS),
    h('div', { className: 'bl-card bl-card-tint' },
      error
        ? h('div', null,
            h('h3', { className: 'bl-card-title' }, 'Baton Layers 暂时不可用'),
            h('div', { className: 'bl-note err', style: { marginTop: 10 } }, error),
            h('div', { style: { marginTop: 12 } }, h('button', { className: 'bl-btn primary', onClick: onRetry }, '重试')))
        : h('div', { className: 'bl-loading' }, h('span', { className: 'bl-spinner' }), '正在读取 Baton 配置…')))
}

function Overview({ data, onTab, onReload, onCopy, reloading, test, onGuidance, onGuidanceSave, guidanceDraft, guidanceSaved, saving }) {
  const fp = data.fingerprint
  const st = fp.status || {}
  const svc = fp.service || {}
  // Render the editable draft, not the last loaded payload: a controlled
  // input bound to data.guidance would snap back on every keystroke.
  const guidance = guidanceDraft || data.guidance || { enabled: true, extra: '' }
  const tools = data.tools
  const counts = data.counts
  const observerCounts = (data.observer && data.observer.counts) || { total: 0, pending: 0, confirmed: 0, excluded: 0 }
  const layers = [
    { id: 'fingerprint', num: '01', title: '指纹层', desc: 'KB V2 校验 / 关键词 / embedding / local_model', icon: 'fingerprint', accent: 'var(--bl-terracotta)', tone: statusClass(st.state === 'error' ? 'error' : fp.configured ? 'ok' : 'unconfigured'), meta: [fp.backend || '—', (st.entries != null ? st.entries + ' 条' : st.state || '未加载'), svc.healthy ? '服务运行中' : '服务未运行'], tab: 'fingerprint' },
    { id: 'search', num: '02', title: '搜索层', desc: 'SearXNG / Tavily / Brave / DuckDuckGo / DeepSeek', icon: 'search', accent: 'var(--bl-amber)', tone: data.search.configured ? 'ok' : 'warn', meta: [data.search.provider || '—', data.search.configured ? '已配置' : '未配置'], tab: 'search' },
    { id: 'dialogue', num: '03', title: '对话层', desc: '背景整理 → 推理建议，逐环节保留失败诊断', icon: 'dialogue', accent: 'var(--bl-plum)', tone: data.dialogue.configured ? 'ok' : 'warn', meta: [data.dialogue.configured ? '已配置' : '未配置', (data.models.providers || []).length + ' 个 provider'], tab: 'dialogue' },
    { id: 'tools', num: '04', title: '工具层', desc: '本地 CLI 工具目录、模板渲染与受控执行', icon: 'tools', accent: 'var(--bl-olive)', tone: tools.cli_tools.length ? 'ok' : 'warn', meta: [tools.cli_tools.length + ' 个 CLI', tools.views.filter(v => v.enabled).length + ' 个启用'], tab: 'tools' },
    { id: 'models', num: '05', title: '模型路由', desc: 'providers / models / pools / roles 与角色解析', icon: 'models', accent: 'var(--bl-rose)', tone: counts.providers ? 'ok' : 'warn', meta: [(counts.providers || 0) + ' providers', (counts.models || 0) + ' models'], tab: 'models' },
    { id: 'observer', num: '06', title: '观察层', desc: '独立扫描工具结果 / 日志中的疑似 Flag，人工确认或排除', icon: 'layers', accent: 'var(--bl-terracotta-deep)', tone: observerCounts.pending ? 'warn' : 'ok', meta: [observerCounts.total + ' 条候选', observerCounts.pending + ' 待确认', data.observer && data.observer.session_id ? '会话 ' + shortSession(data.observer.session_id) : '全部会话'], tab: 'observer' },
  ]
  return h(React.Fragment, null,
    h('div', { className: 'bl-card bl-card-tint' },
      h('div', { className: 'bl-card-head' },
        h('div', null,
          h('div', { className: 'bl-section-label' }, '路径与文件'),
          h('div', { className: 'bl-path' }, data.configDir),
          h('div', { className: 'bl-row', style: { marginTop: 8 } },
            h('button', { className: 'bl-btn small ghost', onClick: onCopy }, h(Icon, { name: 'copy', size: 13 }), '复制配置路径'),
            h('button', { className: 'bl-btn small', onClick: onReload, disabled: reloading }, h(Icon, { name: 'refresh', size: 13 }), reloading ? '重新加载中…' : '重新加载配置'))),
        h('span', { className: 'bl-tag' }, 'DSH settings · Baton Layers'))),
    h('div', { className: 'bl-card-head', style: { marginBottom: 0 } },
      h('div', null,
        h('p', { className: 'bl-section-label' }, 'Layer Map'),
        h('p', { className: 'bl-card-sub' }, '点击任一能力卡片进入配置与调试'))),
    h('div', { className: 'bl-layer-grid' },
      layers.map(layer => h('button', { key: layer.id, type: 'button', className: 'bl-layer', style: { '--bl-accent': layer.accent }, onClick: () => onTab(layer.tab) },
        h('div', { className: 'bl-layer-top' },
          h('span', { className: 'bl-layer-icon' }, h(Icon, { name: layer.icon, size: 16 })),
          h('span', { className: 'bl-layer-num' }, layer.num)),
        h('div', { className: 'bl-layer-name' }, layer.title),
        h('p', { className: 'bl-layer-desc' }, layer.desc),
        h('div', { className: 'bl-layer-meta' },
          layer.meta.map((m, i) => h('span', { key: i, className: cx('bl-pill', i === 0 ? layer.tone : '') },
            h('span', { className: 'bl-pill-dot' }), m)))))),
    h('div', { className: 'bl-grid' },
      h(Card, { title: '知识库状态', icon: 'fingerprint', accent: 'var(--bl-terracotta)', subtitle: '当前加载来源与校验结果（本地文件只读校验）',
        right: h(Tag, { tone: statusClass(fp.ok ? 'ok' : 'error') }, fp.ok ? '可用' : '异常') },
        h('dl', { className: 'bl-kv' },
          h('dt', null, 'state'), h('dd', null, String(st.state || '—')),
          h('dt', null, 'backend'), h('dd', null, String(fp.backend || '—')),
          h('dt', null, 'entries'), h('dd', null, st.entries == null ? '—' : String(st.entries)),
          h('dt', null, 'release_id'), h('dd', null, st.release_id || '—'),
          h('dt', null, 'catalog_id'), h('dd', null, st.catalog_id || '—'),
          h('dt', null, 'policy_version'), h('dd', null, st.policy_version || '—'),
          h('dt', null, 'revoked_count'), h('dd', null, String(st.revoked_count == null ? 0 : st.revoked_count)),
          h('dt', null, 'external_share_allowed'), h('dd', null, String(!!st.external_share_allowed)),
          h('dt', null, 'kb_sha256'), h('dd', { title: st.kb_sha256 || '' }, maskHash(st.kb_sha256)),
          h('dt', null, 'loaded_at'), h('dd', { className: 'plain' }, fmtTime(st.loaded_at)),
          st.error && h('dt', null, 'error'),
          st.error && h('dd', null, h('span', { style: { color: 'var(--bl-danger)' } }, st.error))),
        st.actual_path && h('div', { className: 'bl-path', style: { marginTop: 10 } }, st.actual_path)),
      h(Card, { title: '文件与计数', icon: 'layers', accent: 'var(--bl-olive)', subtitle: '插件配置目录 `$DSH_HOME/config/baton-layers`' },
        h('dl', { className: 'bl-kv' },
          h('dt', null, 'config.toml'), h('dd', { className: 'plain' }, data.files.config.exists ? '存在 · ' + data.files.config.size + ' B' : '不存在'),
          h('dt', null, 'tools.toml'), h('dd', { className: 'plain' }, data.files.tools.exists ? '存在 · ' + data.files.tools.size + ' B' : '不存在'),
          h('dt', null, 'KB 文件'), h('dd', { className: 'plain' }, data.files.kb.exists ? '存在 · ' + data.files.kb.size + ' B' : '回退内嵌 KB 或不存在'),
          h('dt', null, 'providers / models'), h('dd', null, (counts.providers || 0) + ' / ' + (counts.models || 0)),
          h('dt', null, 'pools / tools'), h('dd', null, (counts.pools || 0) + ' / ' + (counts.tools || 0)),
          h('dt', null, '最近更新'), h('dd', { className: 'plain' }, fmtTime(data.files.config.updated_at)))),
      h(Card, { title: '模型路由引导', icon: 'dialogue', accent: 'var(--bl-plum)', subtitle: '向 DSH 系统提示词注入 Baton 分层调用规则，让模型优先使用 baton_* 工具；保存后下一请求生效。',
        right: h(Tag, { tone: guidance.enabled ? 'ok' : 'warn' }, guidance.enabled ? '已注入' : '已关闭') },
        h('div', { className: 'bl-field' },
          h(Toggle, { checked: !!guidance.enabled, onChange: v => onGuidance(Object.assign({}, guidance, { enabled: v })), label: '向系统提示词注入 Baton 分层引导' })),
        h(Field, { label: '附加说明（可选）', hint: '追加在默认规则后的额外指引；留空只用内置规则。', className: 'span-2' },
          h(TextArea, { value: guidance.extra || '', onChange: v => onGuidance(Object.assign({}, guidance, { extra: v })), rows: 2, placeholder: '例如：本项目优先使用 angr MCP 做静态分析，baton_fingerprint_match 仅用于题目初判。' })),
        h('div', { className: 'bl-actions' },
          h('span', { className: 'bl-field-hint' }, guidanceSaved ? '已保存，下一请求生效。' : '内置规则涵盖：附件初判、卡住求助、公开检索、配置化本地 CLI、固定版本 KB 引用。'),
          h('button', { className: 'bl-btn primary', onClick: onGuidanceSave, disabled: saving }, '保存引导设置'))),
      tools.warnings && tools.warnings.length > 0 && h(Card, { title: '配置提示', icon: 'tools', accent: 'var(--bl-amber)', className: 'span-2' },
        tools.warnings.map((w, i) => h('div', { key: i, className: 'bl-note', style: { marginBottom: 6 } }, w))),
      test && test.lastResult && h(Card, { title: '最近一次调试结果', icon: 'search', accent: 'var(--bl-plum)', className: 'span-2' },
        h('pre', { className: 'bl-textarea', style: { whiteSpace: 'pre-wrap', minHeight: 50, overflowX: 'auto' } }, JSON.stringify(test.lastResult, null, 2))))
  )
}

function FingerprintTab({ data, draft, onChange, onSave, onReset, saving, secret, onSecret, clear, onClear, testText, onTestText, onTest, testing, result, markers, onMarkers, servicePhase, onService, onServiceRefresh, serviceDraft, onServiceDraftChange, onServiceSave, serviceSaving }) {
  if (!draft) return null
  const set = (key, value) => onChange(Object.assign({}, draft, { [key]: value }))
  const st = data.fingerprint.status || {}
  const svcCfg = data.fingerprint.service_config || {}
  const svc = data.fingerprint.service || {}
  const svcDraft = serviceDraft || svcCfg
  const setSvc = (key, value) => onServiceDraftChange(Object.assign({}, svcDraft, { [key]: value }))
  const busy = servicePhase === 'starting' || servicePhase === 'stopping'
  const tone = svc.healthy ? 'ok' : (svc.state === 'error' ? 'err' : 'warn')
  const stateLabel = svc.healthy ? '运行中' : svc.state === 'starting' ? '启动中' : svc.state === 'stopping' ? '停止中' : svc.state === 'error' ? '错误' : '未运行'
  return h(React.Fragment, null,
    h(Card, {
      title: '本地嵌入服务', icon: 'layers', tint: true,
      subtitle: 'local_model 指纹依赖本地 OpenAI 兼容嵌入端点（serve_embeddings.py）。面板可托管启停；停止时只终止本面板启动的进程。',
      right: h('div', { className: 'bl-row' }, h(Pill, { tone }, stateLabel), h(Tag, null, svc.base_url || ('http://' + (svcCfg.host || '127.0.0.1') + ':' + (svcCfg.port || 8090)))),
    },
      h('dl', { className: 'bl-kv' },
        h('dt', null, '状态'), h('dd', null, (svc.state || 'stopped') + (svc.managed ? '（本面板托管）' : svc.healthy ? '（外部进程）' : '')),
        h('dt', null, 'health'), h('dd', null, svc.healthy ? '通过' : '不可达'),
        h('dt', null, 'PID'), h('dd', null, svc.pid == null ? '—' : String(svc.pid)),
        h('dt', null, 'started_at'), h('dd', null, svc.started_at || '—'),
        h('dt', null, 'error'), h('dd', { style: { color: svc.error ? 'var(--bl-danger)' : 'var(--bl-muted)' } }, svc.error || '—')),
      svc.log_tail && h('pre', { className: 'bl-textarea', style: { whiteSpace: 'pre-wrap', maxHeight: 160, overflow: 'auto', marginTop: 10, fontSize: 11 } }, svc.log_tail),
      h('div', { className: 'bl-grid', style: { marginTop: 12 } },
        h(Field, { label: 'script_path', hint: svc.script_exists ? '已找到 serve_embeddings.py。' : '当前路径不存在；留空会尝试环境变量与 fp-venv 默认位置。', className: 'span-2' },
          h(TextInput, { mono: true, value: svcDraft.script_path || '', onChange: v => setSvc('script_path', v) })),
        h(Field, { label: 'python_path', hint: svc.python_exists ? '解释器存在（需已安装 torch/transformers）。' : '当前解释器不存在；留空会尝试环境变量与 fp-venv 默认位置。', className: 'span-2' },
          h(TextInput, { mono: true, value: svcDraft.python_path || '', onChange: v => setSvc('python_path', v) })),
        h(Field, { label: 'host', hint: '只允许 loopback：127.0.0.1 / localhost / ::1。' },
          h(Select, { value: svcDraft.host || '127.0.0.1', onChange: v => setSvc('host', v), options: [
            { value: '127.0.0.1', label: '127.0.0.1' },
            { value: 'localhost', label: 'localhost' },
            { value: '::1', label: '::1' },
          ] })),
        h(Field, { label: 'port', hint: '默认 8090；需与指纹 base_url 一致。' },
          h(NumberInput, { value: svcDraft.port, step: 1, min: 1, max: 65535, onChange: v => setSvc('port', v) })),
        h(Field, { label: 'start_timeout_secs', hint: '首次加载模型可能需要数十秒。' },
          h(NumberInput, { value: svcDraft.start_timeout_secs, step: 5, min: 1, max: 600, onChange: v => setSvc('start_timeout_secs', v) })),
        h(Field, { label: 'auto_start', hint: 'Web profile 启动时若 8090 不健康则后台拉起；已有外部健康服务时不会接管。', className: 'span-2' },
          h(Toggle, { checked: svcDraft.auto_start !== false, onChange: v => setSvc('auto_start', v), label: svcDraft.auto_start !== false ? '开启自动启动' : '关闭自动启动' }))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '启动会加载本地模型，CPU 上可能需要数十秒；停止仅作用于面板启动的进程。'),
        h('div', { className: 'bl-row' },
          h('button', { className: 'bl-btn ghost', onClick: onServiceRefresh, disabled: busy }, '刷新状态'),
          h('button', { className: 'bl-btn ghost', onClick: onServiceSave, disabled: serviceSaving }, serviceSaving ? '保存中…' : '保存服务配置'),
          h('button', { className: 'bl-btn primary', onClick: () => onService('start'), disabled: busy || svc.managed }, busy ? '启动中…' : '启动服务'),
          h('button', { className: 'bl-btn ghost', onClick: () => onService('stop'), disabled: busy || !svc.managed }, servicePhase === 'stopping' ? '停止中…' : '停止服务')))),
    h(Card, { title: '指纹层配置', icon: 'fingerprint', subtitle: '对应 Baton `[fingerprint]` 段与 model 配置；支持 local / embedding / local_model。', right: h(Tag, null, data.fingerprint.backend) },
      h('div', { className: 'bl-grid' },
        h(Field, { label: 'mode', hint: 'local 完全离线；embedding 需允许外发 KB；local_model 需索引文件。' },
          h(Select, { value: draft.mode, onChange: v => set('mode', v), options: [
            { value: 'local', label: 'local（关键词匹配）' },
            { value: 'embedding', label: 'embedding（远程嵌入）' },
            { value: 'local_model', label: 'local_model（本地模型 + 索引）' },
            { value: 'unconfigured', label: 'unconfigured' },
          ] })),
        h(Field, { label: 'kb_path', hint: '相对路径相对配置目录解析；缺失默认路径会回退内嵌 KB。' },
          h(TextInput, { className: 'mono', mono: true, value: draft.kb_path, onChange: v => set('kb_path', v) })),
        h(Field, { label: 'index_path', hint: 'local_model 模式的预计算 JSONL 索引路径。' },
          h(TextInput, { mono: true, value: draft.index_path || '', onChange: v => set('index_path', v) })),
        h(Field, { label: 'model', hint: 'embedding / local_model 使用的模型名。' },
          h(TextInput, { mono: true, value: draft.model || '', onChange: v => set('model', v) })),
        h(Field, { label: 'base_url', hint: 'OpenAI-compatible 嵌入端点，可留空复用 roles.embedding。' },
          h(TextInput, { mono: true, value: draft.base_url || '', onChange: v => set('base_url', v) })),
        h(Field, { label: 'api_key_env', hint: '环境变量名，避免把密钥写入配置文件。' },
          h(TextInput, { mono: true, value: draft.api_key_env || '', onChange: v => set('api_key_env', v) })),
        h(SecretField, { configured: draft.api_key_configured, value: secret, onChange: onSecret, clear, onClearChange: onClear, envName: draft.api_key_env }),
        h(Field, { label: 'min_score', hint: '0–1，候选最低分。' },
          h(NumberInput, { value: draft.min_score, step: 0.001, min: 0, max: 1, onChange: v => set('min_score', v) })),
        h(Field, { label: 'max_candidates', hint: '返回候选上限。' },
          h(NumberInput, { value: draft.max_candidates, step: 1, min: 1, onChange: v => set('max_candidates', v) })),
        h(Field, { label: 'timeout_secs', hint: '单次嵌入匹配超时秒数。' },
          h(NumberInput, { value: draft.timeout_secs, step: 1, min: 1, onChange: v => set('timeout_secs', v) })),
        h('div', { className: 'bl-field' },
          h('span', { className: 'bl-field-label' }, '行为开关'),
          h('div', { className: 'bl-row' },
            h(Toggle, { checked: draft.fusion, onChange: v => set('fusion', v), label: 'fusion（RRF 混合检索）' }),
            h(Toggle, { checked: draft.kb_share_allowed, onChange: v => set('kb_share_allowed', v), label: 'kb_share_allowed（允许外发 KB）' })))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '修改只会写入 config.toml；保存后立即热重建服务。'),
        h('div', { className: 'bl-row' },
          h('button', { className: 'bl-btn ghost', onClick: onReset, disabled: saving }, '还原'),
          h('button', { className: 'bl-btn primary', onClick: onSave, disabled: saving }, saving ? '保存中…' : '保存指纹配置')))),
    h(Card, { title: '加载状态', icon: 'layers', subtitle: '详细字段与当前 KB 状态', right: h(Tag, { tone: statusClass(data.fingerprint.ok ? 'ok' : 'error') }, st.state || '—') },
      h('dl', { className: 'bl-kv' },
        h('dt', null, 'configured'), h('dd', null, String(data.fingerprint.configured)),
        h('dt', null, 'configured_path'), h('dd', null, st.configured_path || '—'),
        h('dt', null, 'actual_path'), h('dd', null, st.actual_path || '—'),
        h('dt', null, 'entries'), h('dd', null, st.entries == null ? '—' : String(st.entries)),
        h('dt', null, 'expected'), h('dd', null, JSON.stringify(st.expected || {})),
        h('dt', null, 'release / catalog'), h('dd', null, (st.release_id || '—') + ' / ' + (st.catalog_id || '—')),
        h('dt', null, 'policy_version'), h('dd', null, st.policy_version || '—'),
        h('dt', null, 'revoked_count'), h('dd', null, String(st.revoked_count || 0)),
        h('dt', null, 'kb_sha256'), h('dd', { title: st.kb_sha256 || '' }, st.kb_sha256 || '—'),
        h('dt', null, 'error'), h('dd', { style: { color: st.error ? 'var(--bl-danger)' : 'var(--bl-muted)' } }, st.error || '—')),
      !data.fingerprint.ok && st.error && h('div', { className: 'bl-note err', style: { marginTop: 10 } }, st.error)),
    h(Card, { title: '检索调试', icon: 'search', subtitle: '直接调用当前指纹服务，不会修改状态。' },
      h('div', { className: 'bl-grid' },
        h(Field, { label: '测试文本', hint: '按自由文本匹配（等价于 baton_fingerprint_match 的 text 参数）', className: 'span-2' },
          h(TextArea, { value: testText, onChange: onTestText, rows: 2, placeholder: '例如：ELF64 x86-64 逆向 stripped 二进制' })),
        h(Field, { label: 'private_markers', hint: '逗号分隔，发送/展示前脱敏。' },
          h(TextInput, { value: markers, onChange: onMarkers, placeholder: '可选，如 flag 前缀或私有标记' }))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, data.fingerprint.backend),
        h('button', { className: 'bl-btn primary', onClick: onTest, disabled: testing }, testing ? '匹配中…' : '测试匹配')),
      result && h(FingerprintResultView, { result, emptyText: '未返回匹配（可能为 no_match 或尚未测试）' }))
  )
}

function FingerprintResultView({ result, emptyText }) {
  const status = result.status
  const candidates = result.candidates || []
  return h('div', { style: { marginTop: 12 } },
    h('div', { className: 'bl-row' },
      h(Pill, { tone: statusClass(status) }, status || '—'),
      h(Tag, null, result.backend || '—'),
      h(Tag, null, (result.duration_ms || 0) + ' ms'),
      h(Tag, null, 'external_calls ' + (result.external_calls || 0)),
      result.usage && h(Tag, null, 'tokens ' + (result.usage.prompt_tokens || 0) + '/' + (result.usage.completion_tokens || 0))),
    result.error && h('div', { className: 'bl-note err', style: { marginTop: 8 } }, result.error),
    candidates.length > 0
      ? h('div', { className: 'bl-result-list' },
          candidates.map((c, i) => h('div', { key: c.kb_id || i, className: 'bl-result' },
            h('div', { className: 'bl-row', style: { justifyContent: 'space-between' } },
              h('div', { className: 'bl-result-title' }, c.title),
              h('span', { className: 'bl-tag' }, Number(c.score || 0).toFixed(3))),
            h('div', { className: 'bl-score-track' }, h('div', { className: 'bl-score-fill', style: { width: Math.max(0, Math.min(100, (c.score || 0) * 100)) + '%' } })),
            h('div', { className: 'bl-row', style: { marginTop: 6 } },
              h('span', { className: 'bl-mono bl-muted' }, c.kb_id),
              (c.matched_fields || []).map(f => h(Tag, { key: f }, f)),
              c.material_version_id && h(Tag, null, c.material_version_id)),
            h('div', { className: 'bl-result-url' }, c.source),
            h('div', { className: 'bl-result-summary' }, c.excerpt),
            c.kb_ref && h('div', { className: 'bl-row', style: { marginTop: 6 } },
              h(Tag, null, 'release ' + c.kb_ref.release_id),
              h(Tag, null, 'rev ' + c.kb_ref.revision),
              h(Tag, null, 'catalog ' + c.kb_ref.catalog_id)))))
      : h('div', { className: 'bl-empty', style: { marginTop: 8 } }, result.error || emptyText))
}

function SearchTab({ data, draft, onChange, onSave, onReset, saving, secret, onSecret, clear, onClear, testQuery, onTestQuery, onTest, testing, result, markers, onMarkers }) {
  if (!draft) return null
  const set = (key, value) => onChange(Object.assign({}, draft, { [key]: value }))
  const providers = [
    { value: '', label: '未配置' },
    { value: 'searxng', label: 'SearXNG（JSON）' },
    { value: 'tavily', label: 'Tavily' },
    { value: 'brave', label: 'Brave Search' },
    { value: 'duckduckgo', label: 'DuckDuckGo HTML' },
    { value: 'deepseek', label: 'DeepSeek Search API' },
  ]
  const hints = {
    searxng: '需要 base_url；GET {base}/search?q=...&format=json',
    tavily: '需要 API key；默认 https://api.tavily.com，POST /search',
    brave: '需要 API key；默认 https://api.search.brave.com，GET /res/v1/web/search',
    duckduckgo: '无需 key；默认 https://html.duckduckgo.com，解析 HTML 结果',
    deepseek: '需要 API key 或 api_key_env；默认 https://api.deepseek.com/v1，POST /tools/search',
  }
  return h(React.Fragment, null,
    h(Card, { title: '搜索层配置', icon: 'search', accent: 'var(--bl-amber)', subtitle: '对应 Baton `[search]` 段；查询会先按 SharePolicy 脱敏。', right: h(Tag, { tone: data.search.configured ? 'ok' : 'warn' }, data.search.provider) },
      h('div', { className: 'bl-grid' },
        h(Field, { label: 'provider', hint: hints[draft.provider] || '选择公开搜索提供方；未配置时不会发起请求。' },
          h(Select, { value: draft.provider || '', onChange: v => set('provider', v || null), options: providers })),
        h(Field, { label: 'base_url', hint: '留空使用提供方默认地址；自定义路径会自动补全端点。' },
          h(TextInput, { mono: true, value: draft.base_url || '', onChange: v => set('base_url', v) })),
        h(Field, { label: 'api_key_env', hint: '环境变量名（如 DEEPSEEK_API_KEY）；留空使用直接密钥。' },
          h(TextInput, { mono: true, value: draft.api_key_env || '', onChange: v => set('api_key_env', v) })),
        h(SecretField, { configured: draft.api_key_configured, value: secret, onChange: onSecret, clear, onClearChange: onClear, envName: draft.api_key_env }),
        h(Field, { label: 'timeout_secs', hint: '单次搜索请求超时秒数。' },
          h(NumberInput, { value: draft.timeout_secs, step: 1, min: 1, onChange: v => set('timeout_secs', v) })),
        h(Field, { label: 'max_results', hint: '合并去重后返回的结果上限。' },
          h(NumberInput, { value: draft.max_results, step: 1, min: 0, onChange: v => set('max_results', v) })),
        h(Field, { label: 'count', hint: '发送给 provider 的候选数量（DeepSeek 1–50）。' },
          h(NumberInput, { value: draft.count, step: 1, min: 0, onChange: v => set('count', v) })),
        h('div', { className: 'bl-field' },
          h('span', { className: 'bl-field-label' }, '选项'),
          h(Toggle, { checked: draft.need_content, onChange: v => set('need_content', v), label: 'need_content（请求完整内容）' }),
          h(Toggle, { checked: draft.rewrite_query !== false, onChange: v => set('rewrite_query', v), label: 'rewrite_query（剥离当前赛事/赛季噪声与填充词，保留版本/CVE/引号/标识符）' })),
        h(Field, { label: 'event_terms', hint: '逗号分隔的当前赛事品牌名（如 DASCTF）；只剥离这些赛事名及邻接年份/赛季，历史年份保留。' },
          h(TextInput, { mono: true, value: (draft.event_terms || []).join(', '), onChange: v => set('event_terms', v.split(/[,，]/).map(s => s.trim()).filter(Boolean)) })),
        h(Field, { label: 'ori_question', hint: '原问题（DeepSeek 可选，发送前脱敏）。' },
          h(TextInput, { value: draft.ori_question || '', onChange: v => set('ori_question', v) })),
        h(Field, { label: 'localization', hint: '本地化 IP 地址（DeepSeek 可选，非语言/地区；发送前脱敏）。' },
          h(TextInput, { value: draft.localization || '', onChange: v => set('localization', v) }))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '当前 provider：' + (data.search.provider || '未配置') + ' · ' + (data.search.configured ? '已配置' : '未配置')),
        h('div', { className: 'bl-row' },
          h('button', { className: 'bl-btn ghost', onClick: onReset, disabled: saving }, '还原'),
          h('button', { className: 'bl-btn primary', onClick: onSave, disabled: saving }, saving ? '保存中…' : '保存搜索配置')))),
    h(Card, { title: '搜索调试', icon: 'search', accent: 'var(--bl-amber)', subtitle: '用当前配置发起一次真实搜索（会产生网络请求/可能计费）。' },
      h('div', { className: 'bl-grid' },
        h(Field, { label: 'query', hint: '查询会经过脱敏；不含私有信息、候选或未授权附件内容。', className: 'span-2' },
          h(TextInput, { value: testQuery, onChange: onTestQuery, placeholder: '例如：CTF zip pseudo encryption CRC32' })),
        h(Field, { label: 'private_markers', hint: '逗号分隔；测试时用于脱敏。' },
          h(TextInput, { value: markers, onChange: onMarkers, placeholder: '可选' }))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '结果按 canonical URL 合并并保留来源链'),
        h('button', { className: 'bl-btn primary', onClick: onTest, disabled: testing }, testing ? '搜索中…' : '执行测试搜索')),
      result && h(SearchResultView, { result }))
  )
}

function SearchResultView({ result }) {
  const outcome = result.outcome || result
  const results = outcome.results || []
  return h('div', { style: { marginTop: 12 } },
    h('div', { className: 'bl-row' },
      h(Pill, { tone: statusClass(outcome.status) }, outcome.status || '—'),
      h(Tag, null, outcome.provider || '—'),
      h(Tag, null, (outcome.duration_ms || 0) + ' ms'),
      h(Tag, null, 'external_calls ' + (outcome.external_calls || 0)),
      outcome.usage && h(Tag, null, '$' + Number(outcome.usage.cost_usd || 0).toFixed(5))),
    outcome.query && h('div', { className: 'bl-note', style: { marginTop: 8 } },
      '实际发送 query：', h('span', { className: 'bl-mono' }, outcome.query),
      outcome.query_changed ? '（已改写：' + (outcome.query_notes || []).join(', ') + '）' : ''),
    outcome.error && h('div', { className: 'bl-note err', style: { marginTop: 8 } }, outcome.error),
    results.length > 0
      ? h('div', { className: 'bl-result-list' },
          results.map((item, i) => h('div', { key: item.url + i, className: 'bl-result' },
            h('div', { className: 'bl-row', style: { justifyContent: 'space-between' } },
              h('a', { href: item.url, target: '_blank', rel: 'noopener noreferrer', className: 'bl-result-title' }, item.title),
              h('div', { className: 'bl-row' },
                item.site_name && h(Tag, null, item.site_name),
                item.date && h(Tag, null, item.date),
                item.score != null && h(Tag, null, 'score ' + Number(item.score).toFixed(3)))),
            h('div', { className: 'bl-result-url' }, item.url),
            item.summary && h('div', { className: 'bl-result-summary' }, item.summary),
            h('div', { className: 'bl-row', style: { marginTop: 6 } },
              h(Tag, null, '来源 ' + (item.sources || []).length),
              (item.sources || []).slice(0, 3).map((src, j) => h('span', { key: j, className: 'bl-mono bl-muted', style: { fontSize: 10 } }, src.title || src.url)))))
        )
      : h('div', { className: 'bl-empty', style: { marginTop: 8 } }, outcome.error || '没有搜索结果（no_match）'))
}

function DialogueTab({ data, draft, onChange, onSave, onReset, saving, secret, onSecret, clear, onClear, question, onQuestion, context, onContext, onTest, testing, result, markers, onMarkers }) {
  if (!draft) return null
  const set = (key, value) => onChange(Object.assign({}, draft, { [key]: value }))
  const roleStatus = data.models.role_status || {}
  const roleKeys = ['dialogue_organizer', 'dialogue_reasoning']
  return h(React.Fragment, null,
    h(Card, { title: '对话层配置', icon: 'dialogue', accent: 'var(--bl-plum)', subtitle: '对应 Baton `[dialogue]` 段；两阶段 organizer → reasoning。', right: h(Tag, { tone: data.dialogue.configured ? 'ok' : 'warn' }, data.dialogue.configured ? '已配置' : '未配置') },
      h('div', { className: 'bl-grid' },
        h(Field, { label: 'base_url', hint: 'legacy OpenAI-compatible 端点；若在模型页配置了对话角色则优先使用角色路由。' },
          h(TextInput, { mono: true, value: draft.base_url || '', onChange: v => set('base_url', v) })),
        h(Field, { label: 'small_model', hint: 'organizer 小模型名称（legacy）。' },
          h(TextInput, { mono: true, value: draft.small_model || '', onChange: v => set('small_model', v) })),
        h(Field, { label: 'reasoning_model', hint: 'reasoning 推理模型名称（legacy）。' },
          h(TextInput, { mono: true, value: draft.reasoning_model || '', onChange: v => set('reasoning_model', v) })),
        h(Field, { label: 'api_key_env', hint: '环境变量名（如 BATON_DIALOGUE_API_KEY）。' },
          h(TextInput, { mono: true, value: draft.api_key_env || '', onChange: v => set('api_key_env', v) })),
        h(SecretField, { configured: draft.api_key_configured, value: secret, onChange: onSecret, clear, onClearChange: onClear, envName: draft.api_key_env }),
        h(Field, { label: 'timeout_secs', hint: '单阶段模型调用超时秒数。' },
          h(NumberInput, { value: draft.timeout_secs, step: 1, min: 1, onChange: v => set('timeout_secs', v) })),
        h('div', { className: 'bl-field span-2' },
          h('span', { className: 'bl-field-label' }, '角色路由解析'),
          h('div', { className: 'bl-models-role' },
            roleKeys.map(role => {
              const info = roleStatus[role] || {}
              return h('div', { key: role, className: 'bl-role-card' },
                h('span', { className: 'bl-role-name' }, role),
                h('span', { className: 'bl-role-target' }, info.target || '未映射'),
                h('span', { className: 'bl-field-hint' }, info.ok ? (info.models || []).map(m => m.name + ' / ' + m.model).join(', ') : (info.error || '角色未解析')))
            })))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '输入/输出均经过 SharePolicy 脱敏；建议仅作参考。'),
        h('div', { className: 'bl-row' },
          h('button', { className: 'bl-btn ghost', onClick: onReset, disabled: saving }, '还原'),
          h('button', { className: 'bl-btn primary', onClick: onSave, disabled: saving }, saving ? '保存中…' : '保存对话配置')))),
    h(Card, { title: '对话调试', icon: 'dialogue', accent: 'var(--bl-plum)', subtitle: '调用当前对话服务；建议不会自动写入事实或创建任务。' },
      h('div', { className: 'bl-grid' },
        h(Field, { label: 'question', className: 'span-2' },
          h(TextInput, { value: question, onChange: onQuestion, placeholder: '你想咨询的问题' })),
        h(Field, { label: 'context', hint: '可分享背景资料，会先脱敏。', className: 'span-2' },
          h(TextArea, { value: context, onChange: onContext, rows: 4, placeholder: '粘贴线索、报告摘要或笔记…' })),
        h(Field, { label: 'private_markers', hint: '逗号分隔，用于脱敏。' },
          h(TextInput, { value: markers, onChange: onMarkers, placeholder: '可选' }))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '会向对话模型发送脱敏后的内容'),
        h('button', { className: 'bl-btn primary', onClick: onTest, disabled: testing }, testing ? '思考中…' : '咨询对话层')),
      result && h(DialogueOutcomeView, { outcome: result.outcome || result }))
  )
}

function DialogueOutcomeView({ outcome }) {
  return h('div', { style: { marginTop: 12 } },
    h('div', { className: 'bl-row' },
      h(Pill, { tone: statusClass(outcome.status) }, outcome.status || '—'),
      h(Tag, null, (outcome.duration_ms || 0) + ' ms')),
    outcome.error && h('div', { className: 'bl-note err', style: { marginTop: 8 } }, outcome.error),
    outcome.summary && h('div', { className: 'bl-note ok', style: { marginTop: 8 } }, outcome.summary),
    h('div', { style: { marginTop: 9 } },
      (outcome.steps || []).map((step, i) => h('div', { key: step.name + i, className: 'bl-step' },
        h('span', { className: 'bl-step-dot ' + step.status }),
        h('div', { style: { minWidth: 0, flex: 1 } },
          h('div', { className: 'bl-row', style: { justifyContent: 'space-between' } },
            h('span', { className: 'bl-step-name' }, step.name),
            h(Tag, { tone: statusClass(step.status) }, step.status)),
          h('div', { className: 'bl-step-meta' },
            [step.model && ('model ' + step.model), (step.duration_ms || 0) + ' ms', step.output_chars != null && (step.output_chars + ' chars'), step.usage && step.usage.prompt_tokens != null && ('tokens ' + step.usage.prompt_tokens + '/' + step.usage.completion_tokens)].filter(Boolean).join(' · ')),
          step.error && h('div', { className: 'bl-field-hint', style: { color: 'var(--bl-danger)', marginTop: 4 } }, step.error))))),
    (outcome.suggestions || []).length > 0 && h('div', { style: { marginTop: 10 } },
      h('p', { className: 'bl-section-label' }, '建议与依据'),
      outcome.suggestions.map((s, i) => h('div', { key: i, className: 'bl-result' },
        h('div', { className: 'bl-result-title' }, s.text),
        h('div', { className: 'bl-result-summary' }, s.rationale),
        (s.evidence_refs || []).length > 0 && h('div', { className: 'bl-row', style: { marginTop: 6 } },
          s.evidence_refs.map(ref => h(Tag, { key: ref }, ref))))))
  )
}

function sessionKeyOf(id) {
  const s = String(id || '').trim().toLowerCase()
  return s.startsWith('session-') ? s.slice(8) : s
}

function shortBucket(id) {
  const s = String(id || '')
  if (!s) return '—'
  if (s === '_global') return '全局'
  const key = sessionKeyOf(s)
  return key.length > 8 ? key.slice(0, 8) : key
}

function shortSession(id) {
  if (!id) return '—'
  const s = String(id)
  return s === '_global' ? '全局' : (s.length > 12 ? s.slice(0, 8) + '…' : s)
}

function truncateTitle(text, max) {
  const s = String(text || '').trim()
  const limit = max || 22
  if (!s) return ''
  return s.length > limit ? s.slice(0, limit - 1) + '…' : s
}

/** Merge DSH's session catalog (titles) with observer creation timestamps. */
function buildSessionCatalog(observerMeta, listState) {
  const catalog = new Map()
  const state = listState || sessionListState
  const rows = state && state.byId
    ? Object.values(state.byId)
    : (state && Array.isArray(state.items) ? state.items : [])
  for (const row of rows) {
    if (!row) continue
    const fullId = row.id || row.sessionId
    if (!fullId) continue
    const key = sessionKeyOf(fullId)
    catalog.set(key, {
      id: fullId,
      title: row.displayTitle || row.title || '',
      updatedAt: typeof row.updatedAt === 'number' ? row.updatedAt : 0,
      cwd: row.cwd || '',
      createdAt: 0,
    })
  }
  for (const [sid, info] of Object.entries(observerMeta || {})) {
    const key = sessionKeyOf(sid)
    const existing = catalog.get(key)
    const createdAt = info && typeof info.created_at === 'number' ? info.created_at : 0
    if (existing) {
      if (createdAt) existing.createdAt = createdAt
    } else if (key !== '_global') {
      catalog.set(key, { id: sid, title: '', updatedAt: 0, cwd: '', createdAt })
    }
  }
  return catalog
}

function sessionMetaForBucket(bucket, catalog) {
  if (!bucket || bucket === '_global') {
    return { bucket: '_global', key: '_global', id: '', title: '全局 / 无会话', short: '全局', createdAt: 0, updatedAt: 0, isGlobal: true }
  }
  const key = sessionKeyOf(bucket)
  const row = catalog ? catalog.get(key) : undefined
  return {
    bucket,
    key,
    id: (row && row.id) || (String(bucket).startsWith('session-') ? bucket : 'session-' + bucket),
    title: (row && row.title) || '',
    short: shortBucket(bucket),
    createdAt: (row && row.createdAt) || 0,
    updatedAt: (row && row.updatedAt) || 0,
    isGlobal: false,
  }
}

function sessionDisplayTitle(meta) {
  if (!meta) return '未命名会话'
  if (meta.isGlobal) return '全局 / 无会话'
  return meta.title || ('未命名会话 #' + meta.short)
}

function sessionTooltip(meta, extra) {
  if (!meta) return extra || ''
  const lines = [sessionDisplayTitle(meta)]
  if (!meta.isGlobal) {
    lines.push('会话 ID：' + (meta.id || meta.bucket))
    if (meta.createdAt) lines.push('创建时间：' + fmtTime(meta.createdAt))
    else if (meta.updatedAt) lines.push('最近更新：' + fmtTime(meta.updatedAt))
  }
  if (extra) lines.push(extra)
  return lines.join('\n')
}

/** Candidate value → the session bucket(s) it came from (per-session or aggregate view). */
function candidateSessionIds(candidate, bucketId) {
  const out = []
  const add = id => {
    if (!id) return
    const key = sessionKeyOf(id)
    if (!out.some(item => sessionKeyOf(item) === key)) out.push(id)
  }
  if (bucketId) {
    add(bucketId)
  } else {
    for (const id of (candidate.session_ids || [])) add(id)
    for (const source of (candidate.sources || [])) if (source && source.session_id) add(source.session_id)
  }
  if (out.length === 0) add('_global')
  return out
}

function SessionIdBadge({ bucket, catalog, compact }) {
  const meta = sessionMetaForBucket(bucket, catalog)
  const title = sessionDisplayTitle(meta)
  const label = meta.isGlobal ? '全局' : ('#' + meta.short)
  const withTitle = !compact && !meta.isGlobal && meta.title
  return h('span', {
    className: cx('bl-session-id', meta.isGlobal && 'global'),
    title: sessionTooltip(meta),
  },
    h('span', null, label),
    withTitle && h('span', { className: 'bl-session-id-title' }, truncateTitle(title, 20)))
}

function ObserverTab({ data, filter, onFilter, onDecide, onClear, onIngest, ingestText, onIngestText, busy, sessionView, onSessionView }) {
  const candidates = (data.observer && data.observer.candidates) || []
  const counts = (data.observer && data.observer.counts) || { total: 0, pending: 0, confirmed: 0, excluded: 0 }
  const buckets = (data.observer && data.observer.buckets) || []
  const currentSession = data.observer && data.observer.session_id
  const observerMeta = data.observer && data.observer.session_meta
  const sessionList = useSessionListState()
  const catalog = React.useMemo(() => buildSessionCatalog(observerMeta, sessionList), [observerMeta, sessionList])
  const [sessionQuery, setSessionQuery] = useState('')
  const [showAll, setShowAll] = useState(false)
  const activeBucket = sessionView === 'all' ? null : (sessionView === 'current' ? currentSession : sessionView)
  const currentKey = currentSession ? sessionKeyOf(currentSession) : null
  const sorted = buckets.map(b => Object.assign({}, b, { meta: sessionMetaForBucket(b.session_id, catalog) })).sort((a, b) => {
    const aCur = currentKey && sessionKeyOf(a.session_id) === currentKey
    const bCur = currentKey && sessionKeyOf(b.session_id) === currentKey
    if (aCur !== bCur) return aCur ? -1 : 1
    if (a.meta.isGlobal !== b.meta.isGlobal) return a.meta.isGlobal ? 1 : -1
    const at = a.meta.createdAt || a.meta.updatedAt || 0
    const bt = b.meta.createdAt || b.meta.updatedAt || 0
    if (at !== bt) return bt - at
    return String(b.session_id).localeCompare(String(a.session_id))
  })
  const query = sessionQuery.trim().toLowerCase()
  const matches = sorted.filter(b => {
    if (!query) return true
    return sessionDisplayTitle(b.meta).toLowerCase().includes(query) ||
      String(b.session_id).toLowerCase().includes(query) ||
      String(b.meta.short).toLowerCase().includes(query)
  })
  const withFlags = sorted.filter(b => b.counts.total > 0 || (currentKey && sessionKeyOf(b.session_id) === currentKey))
  let shown = (showAll || query) ? matches : withFlags
  if (!query && !showAll && shown.length === 0) shown = sorted.slice(0, 8)
  const hidden = sorted.length - shown.length
  const currentBucket = sorted.find(b => currentKey && sessionKeyOf(b.session_id) === currentKey)
  const currentMeta = currentSession ? sessionMetaForBucket(currentSession, catalog) : null
  const currentLabel = currentMeta ? sessionDisplayTitle(currentMeta) : ''
  const visible = candidates.filter(c => filter === 'all' || c.status === filter)
    .sort((a, b) => (b.updated_at || '').localeCompare(a.updated_at || ''))
  const scopeLabel = sessionView === 'all'
    ? ('全部会话聚合（' + sorted.length + ' 个会话）')
    : sessionView === 'current'
      ? ('跟随当前会话' + (currentLabel ? '「' + currentLabel + '」' : '') + (currentSession ? ' · ' + currentSession : ''))
      : ('会话「' + sessionDisplayTitle(sessionMetaForBucket(sessionView, catalog)) + '」· ' + sessionView)
  return h(React.Fragment, null,
    h(Card, { title: '会话范围', icon: 'layers', accent: 'var(--bl-olive)', subtitle: '按会话创建时间倒序排队；默认只显示当前会话和有候选的会话，其余无候选会话折叠，避免被大量空会话淹没。' },
      h('div', { className: 'bl-row', style: { flexWrap: 'wrap', gap: 6 } },
        h('button', {
          type: 'button',
          className: cx('bl-btn small', sessionView === 'current' && 'primary'),
          title: currentMeta ? sessionTooltip(currentMeta) : '跟随 DSH 当前选中的会话',
          onClick: () => onSessionView('current'),
        }, '跟随当前会话' + (currentLabel ? ' · ' + truncateTitle(currentLabel, 16) : '') + (currentBucket ? ' · 待 ' + currentBucket.counts.pending : '')),
        h('button', { type: 'button', className: cx('bl-btn small', sessionView === 'all' && 'primary'), onClick: () => onSessionView('all') }, '聚合全部（' + sorted.length + ' 会话）'),
        h('span', { style: { flex: 1 } }),
        h('input', {
          className: 'bl-input', style: { maxWidth: 250, minWidth: 170, minHeight: 28, padding: '4px 10px', fontSize: 11.5 },
          value: sessionQuery, placeholder: '筛选会话标题 / ID…',
          onChange: e => setSessionQuery(e.target.value),
        }),
        h('button', { type: 'button', className: 'bl-btn small', onClick: () => setShowAll(v => !v) }, showAll ? '只看有候选' : '显示全部（' + sorted.length + '）')),
      hidden > 0 && h('div', { className: 'bl-field-hint', style: { marginTop: 6 } },
        '已折叠 ' + hidden + ' 个无候选会话' + (query ? '（当前筛选：' + query + '）' : '；点“显示全部”或输入筛选可展开') + '。'),
      shown.length > 0
        ? h('div', { className: 'bl-chip-list', style: { marginTop: 8 } },
            shown.map(b => h('button', {
              key: b.session_id, type: 'button',
              className: cx('bl-btn small bl-session-chip', sessionView === b.session_id && 'primary'),
              title: sessionTooltip(b.meta, b.counts.total + ' 条候选 · 待确认 ' + b.counts.pending + ' · 已确认 ' + b.counts.confirmed),
              onClick: () => onSessionView(b.session_id),
            },
              h('span', { className: 'bl-session-title' }, truncateTitle(sessionDisplayTitle(b.meta), 20)),
              h('span', { className: 'bl-session-short' }, b.meta.isGlobal ? '全局' : ('#' + b.meta.short)),
              h('span', { className: 'bl-session-count' }, b.counts.pending ? ('待 ' + b.counts.pending) : ('共 ' + b.counts.total)))))
        : h('div', { className: 'bl-empty', style: { marginTop: 8, padding: '14px 10px' } }, query ? '没有匹配的会话。' : '还没有任何带候选的会话。'),
      h('div', { className: 'bl-field-hint', style: { marginTop: 8 } }, '当前查看：' + scopeLabel)),
    h(Card, { title: '观察层 · 候选 Flag', icon: 'layers', accent: 'var(--bl-terracotta-deep)', subtitle: '独立读取每次工具结果（含 MCP / bash / 写入参数），只展示疑似 flag，由人工确认或排除；不会自动提交。',
      right: h('div', { className: 'bl-row' },
        h(Tag, { tone: counts.pending ? 'warn' : 'ok' }, '待确认 ' + counts.pending),
        h(Tag, { tone: 'ok' }, '已确认 ' + counts.confirmed),
        h(Tag, null, '已排除 ' + counts.excluded),
        h(Tag, null, '合计 ' + counts.total)) },
      h('div', { className: 'bl-filter-bar', style: { marginBottom: 10 } },
        ['all', 'pending', 'confirmed', 'excluded'].map(key => h('button', {
          key, type: 'button', className: cx('bl-btn small', filter === key && 'primary'),
          onClick: () => onFilter(key),
        }, key === 'all' ? '全部' : key === 'pending' ? '待确认' : key === 'confirmed' ? '已确认' : '已排除')),
        h('span', { style: { flex: 1 } }),
        h('button', { type: 'button', className: 'bl-btn small ghost', disabled: busy, onClick: () => onClear('excluded') }, '清除已排除'),
        h('button', { type: 'button', className: 'bl-btn small danger', disabled: busy || candidates.length === 0, onClick: () => onClear() }, '清空全部')),
      visible.length === 0
        ? h('div', { className: 'bl-empty' }, candidates.length === 0 ? '还没有候选。工具输出中出现 flag{...} / CTF{...} 等形态时会自动出现在这里。' : '当前筛选下没有候选。')
        : h('div', { className: 'bl-result-list' },
            visible.map(c => {
              const ids = candidateSessionIds(c, activeBucket)
              const shownIds = ids.slice(0, 3)
              const moreIds = ids.length - shownIds.length
              return h('div', { key: c.id, className: 'bl-result', style: { borderLeft: '3px solid ' + (c.status === 'confirmed' ? 'var(--bl-ok)' : c.status === 'excluded' ? 'var(--bl-muted)' : 'var(--bl-amber)') } },
                h('div', { className: 'bl-row', style: { justifyContent: 'space-between', alignItems: 'flex-start', gap: 8 } },
                  h('div', { className: 'bl-row', style: { gap: 6, minWidth: 0, flex: 1 } },
                    h('div', { className: 'bl-result-title bl-mono', style: { wordBreak: 'break-all' } }, c.value),
                    shownIds.map(id => h(SessionIdBadge, { key: id, bucket: id, catalog, compact: true })),
                    moreIds > 0 && h('span', { className: 'bl-field-hint', title: ids.slice(3).map(id => sessionDisplayTitle(sessionMetaForBucket(id, catalog))).join('\n') }, '+' + moreIds)),
                  h(Tag, { tone: c.status === 'confirmed' ? 'ok' : c.status === 'excluded' ? '' : 'warn' }, c.status === 'confirmed' ? '已确认' : c.status === 'excluded' ? '已排除' : '待确认')),
                h('div', { className: 'bl-row', style: { marginTop: 6 } },
                  h(Tag, null, (c.sources || []).length + ' 个来源'),
                  h(Tag, null, '首次 ' + fmtTime(c.first_seen_at)),
                  c.decided_at && h(Tag, null, '决定 ' + fmtTime(c.decided_at))),
                (c.sources || []).slice(0, 6).map((s, i) => h('div', { key: i, className: 'bl-field-hint', style: { marginTop: 4 } },
                  h('span', { className: 'bl-mono' }, '[' + (s.kind || 'tool') + ']'),
                  s.tool_name ? ' ' + s.tool_name : '',
                  s.call_id ? ' · ' + s.call_id : '',
                  s.line != null ? ' · L' + s.line : '',
                  s.excerpt ? h('div', { className: 'bl-result-summary', style: { marginTop: 2, fontSize: 11 } }, s.excerpt) : null)),
                c.decision_note && h('div', { className: 'bl-field-hint', style: { marginTop: 4 } }, '备注：' + c.decision_note),
                h('div', { className: 'bl-row', style: { marginTop: 8 } },
                  c.status !== 'confirmed' && h('button', { className: 'bl-btn small primary', disabled: busy, onClick: () => onDecide(c.id, 'confirmed') }, '确认为 Flag'),
                  c.status !== 'excluded' && h('button', { className: 'bl-btn small', disabled: busy, onClick: () => onDecide(c.id, 'excluded') }, '排除（非 Flag）'),
                  c.status !== 'pending' && h('button', { className: 'bl-btn small ghost', disabled: busy, onClick: () => onDecide(c.id, 'pending') }, '恢复待确认')))
            }))),
    h(Card, { title: '手动扫描', icon: 'search', accent: 'var(--bl-terracotta)', subtitle: '粘贴任意文本（日志、报告片段、工具输出）做一次扫描；结果进入同一候选池并去重。' },
      h('div', { className: 'bl-grid' },
        h(Field, { label: '待扫描文本', className: 'span-2' },
          h(TextArea, { value: ingestText, onChange: onIngestText, rows: 4, placeholder: '粘贴文本；识别 flag{...} / CTF{...} 等形态，并自动跳过代码构造与 C 类型初始化…' }))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '重复扫描相同文本不会产生重复候选'),
        h('button', { className: 'bl-btn primary', disabled: busy || !ingestText.trim(), onClick: onIngest }, busy ? '扫描中…' : '扫描并加入候选')))
  )
}

function newCliTool() {
  return { id: 'new_tool', title: 'New tool', description: '', scope: 'local', path: '/usr/bin/', args_template: '{input}', prompt_usage: '', timeout_secs: 60, requires_materials: true, use_sudo: false, enabled: true, tags: [] }
}

function ToolsTab({ data, draft, onChange, onSave, onReset, saving, previewName, onPreviewName, previewInput, onPreviewInput, onPreview, previewing, previewResult }) {
  const [filter, setFilter] = useState('')
  if (!draft) return null
  const builtins = data.tools.builtin_names || []
  const views = data.tools.views || []
  const disabled = new Set(draft.disabled_builtins || [])
  const toggleBuiltin = (name, enabled) => {
    const next = new Set(disabled)
    if (enabled) next.delete(name)
    else next.add(name)
    onChange(Object.assign({}, draft, { disabled_builtins: Array.from(next) }))
  }
  const updateTool = (index, patch) => {
    onChange(Object.assign({}, draft, {
      cli_tools: draft.cli_tools.map((tool, i) => i === index ? Object.assign({}, tool, patch) : tool),
    }))
  }
  const removeTool = index => onChange(Object.assign({}, draft, { cli_tools: draft.cli_tools.filter((_, i) => i !== index) }))
  const addTool = () => onChange(Object.assign({}, draft, { cli_tools: draft.cli_tools.concat([newCliTool()]) }))
  const q = filter.trim().toLowerCase()
  const filteredTools = draft.cli_tools
    .map((tool, index) => ({ tool, index }))
    .filter(({ tool }) => !q || [tool.id, tool.title, tool.description, tool.path, (tool.tags || []).join(' ')]
      .some(value => String(value || '').toLowerCase().includes(q)))
  return h(React.Fragment, null,
    data.tools.warnings && data.tools.warnings.length > 0 && h('div', { className: 'bl-card bl-card-tint' },
      data.tools.warnings.map((w, i) => h('div', { key: i, className: 'bl-note', style: { marginBottom: i === data.tools.warnings.length - 1 ? 0 : 6 } }, w))),
    h(Card, { title: '工具层 · 内置工具目录', icon: 'tools', accent: 'var(--bl-olive)', subtitle: '内置任务类型以元数据形式提供；实际执行走对应专用工具或 DSH 原生工具。' },
      h('div', { className: 'bl-grid' },
        builtins.map(name => {
          const view = views.find(v => v.name === name) || {}
          const enabled = !disabled.has(name)
          return h('div', { key: name, className: 'bl-tool-card' },
            h('div', { className: 'bl-tool-head' },
              h('div', null,
                h('div', { className: 'bl-tool-id' }, name),
                h('div', { className: 'bl-field-hint' }, view.title || view.description || '')),
              h(Toggle, { checked: enabled, onChange: v => toggleBuiltin(name, v), label: enabled ? '启用' : '禁用' })),
            h('div', { className: 'bl-row' },
              h(Tag, null, view.source || 'builtin'),
              h(Tag, null, view.network || 'local'),
              h(Tag, { tone: view.available === false ? 'warn' : 'ok' }, view.available === false ? (view.unavailable_reason || '不可用') : '可用'),
              (view.side_effects || []).length > 0 && h('span', { className: 'bl-field-hint' }, (view.side_effects || []).join('；'))))
        })),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '禁用内置工具只影响 baton_tools_list 的目录可用性。'),
        h('div', { className: 'bl-row' },
          h('button', { className: 'bl-btn ghost', onClick: onReset, disabled: saving }, '还原'),
          h('button', { className: 'bl-btn primary', onClick: onSave, disabled: saving }, saving ? '保存中…' : '保存工具配置')))),
    h(Card, { title: '本地 CLI 工具', icon: 'tools', accent: 'var(--bl-terracotta)', subtitle: '仅支持 Linux 本地工具（scope=local）；SSH/MCP 不在此插件生效。',
      right: h('button', { className: 'bl-btn small', onClick: addTool }, h(Icon, { name: 'plus', size: 12 }), '新增工具') },
      (draft.cli_tools || []).length === 0
        ? h('div', { className: 'bl-empty' }, '还没有本地 CLI 工具，点击右上角「新增工具」开始配置。')
        : h(React.Fragment, null,
            h('div', { className: 'bl-filter-bar', style: { marginBottom: 10 } },
              h('input', { className: 'bl-input', style: { flex: 1, minWidth: 200 }, placeholder: '筛选本地工具（id / 名称 / 路径 / 标签）', value: filter, onChange: e => setFilter(e.target.value) }),
              h('span', { className: 'bl-field-hint' }, filteredTools.length + ' / ' + draft.cli_tools.length)),
            h('div', { style: { display: 'flex', flexDirection: 'column', gap: 11 } },
            filteredTools.map(({ tool, index }) => h('div', { key: tool.id + '-' + index, className: 'bl-tool-card' },
              h('div', { className: 'bl-tool-head' },
                h('div', { className: 'bl-row' },
                  h('span', { className: 'bl-tool-id' }, tool.id || '（未命名）'),
                  h(Tag, { tone: tool.enabled ? 'ok' : 'warn' }, tool.enabled ? '启用' : '禁用'),
                  h(Tag, null, tool.scope || 'local'),
                  tool.use_sudo && h(Tag, { tone: 'warn' }, 'use_sudo 不支持')),
                h('div', { className: 'bl-row' },
                  h(Toggle, { checked: tool.enabled, onChange: v => updateTool(index, { enabled: v }), label: '启用' }),
                  h('button', { className: 'bl-btn small danger', onClick: () => removeTool(index) }, '删除'))),
              h('div', { className: 'bl-grid' },
                h(Field, { label: 'id', hint: '^[a-z][a-z0-9_-]{0,47}$，不能与内置工具重名。' },
                  h(TextInput, { mono: true, value: tool.id, onChange: v => updateTool(index, { id: v }) })),
                h(Field, { label: 'title', hint: '显示名称（≤100 字符）。' },
                  h(TextInput, { value: tool.title, onChange: v => updateTool(index, { title: v }) })),
                h(Field, { label: 'description', hint: '给模型/用户看的用途说明。', className: 'span-2' },
                  h(TextInput, { value: tool.description, onChange: v => updateTool(index, { description: v }) })),
                h(Field, { label: 'path', hint: '可执行文件绝对路径（如 /usr/bin/checksec）。' },
                  h(TextInput, { mono: true, value: tool.path, onChange: v => updateTool(index, { path: v }) })),
                h(Field, { label: 'timeout_secs', hint: '1–600 秒。' },
                  h(NumberInput, { value: tool.timeout_secs, step: 1, min: 1, max: 600, onChange: v => updateTool(index, { timeout_secs: v }) })),
                h(Field, { label: 'args_template', hint: '使用 {field} 占位符；值会做 POSIX shell 转义。', className: 'span-2' },
                  h(TextArea, { value: tool.args_template, onChange: v => updateTool(index, { args_template: v }), rows: 2 })),
                h(Field, { label: 'prompt_usage', hint: '可选；留空按占位符自动生成。', className: 'span-2' },
                  h(TextInput, { value: tool.prompt_usage || '', onChange: v => updateTool(index, { prompt_usage: v }) })),
                h(Field, { label: 'tags', hint: '逗号分隔，最多 20 个。' },
                  h(TextInput, { value: (tool.tags || []).join(', '), onChange: v => updateTool(index, { tags: v.split(',') }) })),
                h('div', { className: 'bl-field' },
                  h('span', { className: 'bl-field-label' }, '开关'),
                  h('div', { className: 'bl-row' },
                    h(Toggle, { checked: tool.requires_materials, onChange: v => updateTool(index, { requires_materials: v }), label: 'requires_materials' }),
                    h(Toggle, { checked: tool.use_sudo, onChange: v => updateTool(index, { use_sudo: v }), label: 'use_sudo（执行时拒绝）' })))))))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '保存后写入 tools.toml（0600）并热重建工具目录。'),
        h('button', { className: 'bl-btn primary', onClick: onSave, disabled: saving }, saving ? '保存中…' : '保存工具配置'))),
    h(Card, { title: '命令预览', icon: 'layers', accent: 'var(--bl-amber)', subtitle: '只渲染并校验参数，不执行命令。' },
      h('div', { className: 'bl-grid' },
        h(Field, { label: '工具', hint: '选择要预览的本地 CLI 工具。' },
          h(Select, { value: previewName, onChange: onPreviewName, options: [{ value: '', label: '请选择工具' }].concat((draft.cli_tools || []).map(t => ({ value: t.id, label: t.id }))) })),
        h(Field, { label: 'input（JSON）', hint: '字段必须与 args_template 占位符一致。', className: 'span-2' },
          h(TextArea, { value: previewInput, onChange: onPreviewInput, rows: 3, placeholder: '{"filename":"chall"}' }))),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '仅做模板渲染与 shell 转义'),
        h('button', { className: 'bl-btn primary', onClick: onPreview, disabled: previewing }, previewing ? '渲染中…' : '预览命令')),
      previewResult && h('div', { className: resultStyle(previewResult) },
        previewResult.ok ? previewResult.command : previewResult.error))
  )
}

function resultStyle(res) {
  return { marginTop: 10, padding: '9px 11px', borderRadius: '8px', fontFamily: 'var(--bl-mono)', fontSize: '11px', whiteSpace: 'pre-wrap', wordBreak: 'break-all', border: '1px solid ' + (res.ok ? 'var(--bl-line)' : 'rgba(164,61,45,.3)'), background: res.ok ? 'var(--bl-surface-2)' : 'rgba(164,61,45,.06)', color: res.ok ? 'var(--bl-ink)' : 'var(--bl-danger)' }
}

function ModelsTab({ data, providers, models, pools, roles, setProviders, setModels, setPools, setRoles, secrets, setSecrets, clears, setClears, onSave, onReset, saving, onAddProvider, onAddModel, onAddPool, removeProvider, removeModel, removePool }) {
  const views = data.models.role_status || {}
  const roleKeys = ['workflow_main', 'exploration', 'dialogue_organizer', 'dialogue_reasoning', 'embedding']
  const modelOptions = models.map(m => m.id).filter(x => x && x.trim())
  const poolOptions = pools.map(p => p.id).filter(x => x && x.trim())
  const targetOptions = [{ value: '', label: '未配置' }].concat(
    poolOptions.map(id => ({ value: id, label: id + '（pool）' })),
    modelOptions.map(id => ({ value: id, label: id + '（model）' })))
  const updateProvider = (i, patch) => setProviders(providers.map((p, idx) => idx === i ? Object.assign({}, p, patch) : p))
  const updateModel = (i, patch) => setModels(models.map((m, idx) => idx === i ? Object.assign({}, m, patch) : m))
  const updatePool = (i, patch) => setPools(pools.map((p, idx) => idx === i ? Object.assign({}, p, patch) : p))
  return h(React.Fragment, null,
    h(Card, { title: '模型角色路由', icon: 'models', accent: 'var(--bl-rose)', subtitle: 'roles → model / pool → provider；与 Baton 的模型方案一致。' },
      h('div', { className: 'bl-models-role' },
        roleKeys.map(role => {
          const info = views[role] || {}
          return h('div', { key: role, className: 'bl-role-card' },
            h('span', { className: 'bl-role-name' }, role),
            h(Select, { value: roles[role] || '', onChange: v => setRoles(Object.assign({}, roles, { [role]: v })), options: targetOptions }),
            h('span', { className: 'bl-field-hint' }, info.ok ? (info.models || []).map(m => m.provider + '/' + m.model).join(', ') : (info.target ? (info.error || '解析失败') : '未映射')))
        })),
      h('div', { className: 'bl-actions' },
        h('span', { className: 'bl-field-hint' }, '角色目标可引用 models 或 pools；留空表示未配置。'),
        h('div', { className: 'bl-row' },
          h('button', { className: 'bl-btn ghost', onClick: onReset, disabled: saving }, '还原'),
          h('button', { className: 'bl-btn primary', onClick: onSave, disabled: saving }, saving ? '保存中…' : '保存模型配置')))),
    h(Card, { title: 'Providers', icon: 'layers', accent: 'var(--bl-terracotta)', subtitle: 'API key 只写；已保存的密钥不会回显给浏览器。',
      right: h('button', { className: 'bl-btn small', onClick: onAddProvider }, h(Icon, { name: 'plus', size: 12 }), '新增 provider') },
      providers.length === 0 ? h('div', { className: 'bl-empty' }, '尚未配置 provider') :
        h('div', { style: { display: 'flex', flexDirection: 'column', gap: 10 } },
          providers.map((provider, index) => h('div', { key: provider.id + '-' + index, className: 'bl-tool-card' },
            h('div', { className: 'bl-tool-head' },
              h('span', { className: 'bl-tool-id' }, provider.id || '（未命名）'),
              h('button', { className: 'bl-btn small danger', onClick: () => removeProvider(index) }, '删除')),
            h('div', { className: 'bl-grid' },
              h(Field, { label: 'id' }, h(TextInput, { mono: true, value: provider.id, onChange: v => updateProvider(index, { id: v }) })),
              h(Field, { label: 'kind' }, h(TextInput, { mono: true, value: provider.kind || 'openai_compatible', onChange: v => updateProvider(index, { kind: v }) })),
              h(Field, { label: 'base_url' }, h(TextInput, { mono: true, value: provider.base_url || '', onChange: v => updateProvider(index, { base_url: v }) })),
              h(Field, { label: 'api_key_env' }, h(TextInput, { mono: true, value: provider.api_key_env || '', onChange: v => updateProvider(index, { api_key_env: v }) })),
              h(Field, { label: 'timeout_secs' }, h(NumberInput, { value: provider.timeout_secs, step: 1, min: 1, onChange: v => updateProvider(index, { timeout_secs: v }) })),
              h(SecretField, {
                configured: provider.api_key_configured,
                value: (secrets.providers || {})[provider.id] || '',
                onChange: v => setSecrets(Object.assign({}, secrets, { providers: Object.assign({}, secrets.providers || {}, { [provider.id]: v }) })),
                clear: !!(clears.providers || {})[provider.id],
                onClearChange: v => setClears(Object.assign({}, clears, { providers: Object.assign({}, clears.providers || {}, { [provider.id]: v }) })),
                envName: provider.api_key_env,
              })))))),
    h(Card, { title: 'Models', icon: 'models', accent: 'var(--bl-amber)', subtitle: '模型与参数；temperature / reasoning_effort / token 上限均会传给模型客户端。',
      right: h('button', { className: 'bl-btn small', onClick: onAddModel }, h(Icon, { name: 'plus', size: 12 }), '新增 model') },
      models.length === 0 ? h('div', { className: 'bl-empty' }, '尚未配置 model') :
        h('div', { style: { display: 'flex', flexDirection: 'column', gap: 10 } },
          models.map((model, index) => h('div', { key: model.id + '-' + index, className: 'bl-tool-card' },
            h('div', { className: 'bl-tool-head' },
              h('span', { className: 'bl-tool-id' }, model.id || '（未命名）'),
              h('button', { className: 'bl-btn small danger', onClick: () => removeModel(index) }, '删除')),
            h('div', { className: 'bl-grid bl-grid-3' },
              h(Field, { label: 'id' }, h(TextInput, { mono: true, value: model.id, onChange: v => updateModel(index, { id: v }) })),
              h(Field, { label: 'provider' }, h(Select, { value: model.provider || '', onChange: v => updateModel(index, { provider: v }), options: [{ value: '', label: '选择 provider' }].concat(providers.map(p => ({ value: p.id, label: p.id }))) })),
              h(Field, { label: 'model' }, h(TextInput, { mono: true, value: model.model || '', onChange: v => updateModel(index, { model: v }) })),
              h(Field, { label: 'temperature' }, h(NumberInput, { value: model.temperature, step: 0.05, onChange: v => updateModel(index, { temperature: v }) })),
              h(Field, { label: 'max_tokens' }, h(NumberInput, { value: model.max_tokens == null ? '' : model.max_tokens, step: 1, min: 1, onChange: v => updateModel(index, { max_tokens: v }) })),
              h(Field, { label: 'context_length' }, h(NumberInput, { value: model.context_length == null ? '' : model.context_length, step: 1, min: 1, onChange: v => updateModel(index, { context_length: v }) })),
              h(Field, { label: 'reasoning_effort' },
                h(Select, { value: model.reasoning_effort || '', onChange: v => updateModel(index, { reasoning_effort: v }), options: [
                  { value: '', label: '不发送' }, { value: 'none', label: 'none' }, { value: 'minimal', label: 'minimal' }, { value: 'low', label: 'low' }, { value: 'medium', label: 'medium' }, { value: 'high', label: 'high' },
                ] })),
              h(Field, { label: 'timeout_secs' }, h(NumberInput, { value: model.timeout_secs, step: 1, min: 1, onChange: v => updateModel(index, { timeout_secs: v }) })),
              h(Field, { label: 'input_cost_per_1k' }, h(NumberInput, { value: model.input_cost_per_1k, step: 0.0001, onChange: v => updateModel(index, { input_cost_per_1k: v }) })),
              h(Field, { label: 'output_cost_per_1k' }, h(NumberInput, { value: model.output_cost_per_1k, step: 0.0001, onChange: v => updateModel(index, { output_cost_per_1k: v }) }))))))),
    h(Card, { title: 'Pools', icon: 'layers', accent: 'var(--bl-plum)', subtitle: '按顺序失败切换的模型池；成员为 model id。',
      right: h('button', { className: 'bl-btn small', onClick: onAddPool }, h(Icon, { name: 'plus', size: 12 }), '新增 pool') },
      pools.length === 0 ? h('div', { className: 'bl-empty' }, '尚未配置模型池') :
        h('div', { style: { display: 'flex', flexDirection: 'column', gap: 9 } },
          pools.map((pool, index) => h('div', { key: pool.id + '-' + index, className: 'bl-tool-card' },
            h('div', { className: 'bl-tool-head' },
              h('span', { className: 'bl-tool-id' }, pool.id || '（未命名）'),
              h('button', { className: 'bl-btn small danger', onClick: () => removePool(index) }, '删除')),
            h('div', { className: 'bl-grid' },
              h(Field, { label: 'id' }, h(TextInput, { mono: true, value: pool.id, onChange: v => updatePool(index, { id: v }) })),
              h(Field, { label: 'members', hint: '逗号分隔 model id，按顺序尝试。' },
                h(TextInput, { mono: true, value: (pool.members || []).join(', '), onChange: v => updatePool(index, { members: v.split(',') }) })))))))
  )
}

function BatonPanel() {
  const [data, setData] = useState(null)
  const [loading, setLoading] = useState(true)
  const [error, setError] = useState('')
  const [tab, setTab] = useState('overview')
  const [saving, setSaving] = useState(false)
  const [reloading, setReloading] = useState(false)
  const [toast, setToast] = useState(null)
  const [fp, setFp] = useState(null)
  const [searchDraft, setSearchDraft] = useState(null)
  const [dialogueDraft, setDialogueDraft] = useState(null)
  const [toolsDraft, setToolsDraft] = useState(null)
  const [providers, setProviders] = useState([])
  const [models, setModels] = useState([])
  const [pools, setPools] = useState([])
  const [roles, setRoles] = useState({})
  const [secrets, setSecrets] = useState({ fp: '', search: '', dialogue: '', providers: {} })
  const [clears, setClears] = useState({ fp: false, search: false, dialogue: false, providers: {} })
  const [phase, setPhase] = useState({ fp: '', search: '', dialogue: '', models: '', tools: '' })
  const [fpTestText, setFpTestText] = useState('')
  const [fpTestResult, setFpTestResult] = useState(null)
  const [searchTestQuery, setSearchTestQuery] = useState('')
  const [searchTestResult, setSearchTestResult] = useState(null)
  const [dlgQuestion, setDlgQuestion] = useState('')
  const [dlgContext, setDlgContext] = useState('')
  const [dlgResult, setDlgResult] = useState(null)
  const [markers, setMarkers] = useState('')
  const [previewName, setPreviewName] = useState('')
  const [previewInput, setPreviewInput] = useState('{}')
  const [previewResult, setPreviewResult] = useState(null)
  const [observerFilter, setObserverFilter] = useState('all')
  // 'current' follows the selected DSH session; 'all' aggregates every bucket;
  // any other string is a concrete bucket id pinned by the user.
  const [observerSessionView, setObserverSessionView] = useState('current')
  const [ingestText, setIngestText] = useState('')
  const [guidanceDraft, setGuidanceDraft] = useState(null)
  const [guidanceSaved, setGuidanceSaved] = useState(false)
  const [serviceDraft, setServiceDraft] = useState(null)
  const toastTimer = useRef(null)
  const [lastResult, setLastResult] = useState(null)

  const notify = useCallback((message, tone) => {
    setToast({ message, tone: tone || 'ok' })
    if (toastTimer.current) clearTimeout(toastTimer.current)
    toastTimer.current = setTimeout(() => setToast(null), 3600)
  }, [])

  const applyPayload = useCallback((payload, only) => {
    setData(payload)
    if (!only || only === 'fingerprint') setFp(payload.fingerprint.config)
    if (!only || only === 'search') setSearchDraft(payload.search.config)
    if (!only || only === 'dialogue') setDialogueDraft(payload.dialogue.config)
    if (!only || only === 'tools') {
      setToolsDraft({
        disabled_builtins: payload.tools.disabled_builtins || [],
        cli_tools: (payload.tools.cli_tools || []).map(t => Object.assign({}, t, { tags: (t.tags || []).slice() })),
      })
    }
    if (!only || only === 'models') {
      setProviders((payload.models.providers || []).map(p => Object.assign({}, p)))
      setModels((payload.models.models || []).map(m => Object.assign({}, m)))
      setPools((payload.models.pools || []).map(p => Object.assign({}, p, { members: (p.members || []).slice() })))
      setRoles(Object.assign({}, payload.models.roles || {}))
    }
    if (!only) {
      setMarkers('')
      setSecrets({ fp: '', search: '', dialogue: '', providers: {} })
      setClears({ fp: false, search: false, dialogue: false, providers: {} })
      setLastResult(null)
      setGuidanceDraft(Object.assign({}, payload.guidance || { enabled: true, extra: '' }))
      setServiceDraft(Object.assign({}, payload.fingerprint.service_config || {}))
    } else if (only === 'fingerprint' || only === 'search' || only === 'dialogue') {
      setSecrets(s => Object.assign({}, s, { [only]: '' }))
      setClears(c => Object.assign({}, c, { [only]: false }))
    } else if (only === 'models') {
      setSecrets(s => Object.assign({}, s, { providers: {} }))
      setClears(c => Object.assign({}, c, { providers: {} }))
    }
  }, [])

  const hydrate = useCallback(payload => applyPayload(payload, null), [applyPayload])

  const load = useCallback(async () => {
    setLoading(true)
    setError('')
    try {
      const payload = await api('/state')
      hydrate(payload)
      void refreshFlagSummary()
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    } finally {
      setLoading(false)
    }
  }, [hydrate])

  useEffect(() => { load() }, [load])
  useEffect(() => () => { if (toastTimer.current) clearTimeout(toastTimer.current) }, [])


  // Follow DSH's selected Session. Switching Sessions must show THAT session's
  // data: clear every one-shot debug result (they carry no session identity),
  // return the observer scope to the new session, and reload /state so the
  // fingerprint/KB, observer buckets and counts all describe the new session.
  const followedSession = useActiveSessionId()
  const observerFocus = useObserverFocusRequest()
  const lastFollowed = useRef(followedSession)
  useEffect(() => {
    if (lastFollowed.current === followedSession) return
    lastFollowed.current = followedSession
    setFpTestResult(null)
    setSearchTestResult(null)
    setDlgResult(null)
    setPreviewResult(null)
    setLastResult(null)
    setFpTestText('')
    setSearchTestQuery('')
    setDlgQuestion('')
    setDlgContext('')
    setObserverSessionView('current')
    setObserverFilter('all')
    load()
  }, [followedSession, load])

  // Sidebar hover-card "在观察层查看" jumps here with a concrete session.
  useEffect(() => {
    if (!observerFocus) return
    const target = consumeObserverFocusRequest()
    if (!target) return
    setTab('observer')
    setObserverSessionView(target)
    setObserverFilter('all')
    void refreshFlagSummary()
  }, [observerFocus])

  const reload = useCallback(async () => {
    setReloading(true)
    try {
      const payload = await api('/reload', { method: 'POST', body: {} })
      hydrate(payload)
      notify('已从磁盘重新加载配置')
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setReloading(false)
    }
  }, [hydrate, notify])

  const copyConfigPath = useCallback(async () => {
    if (!data) return
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(data.configDir)
        notify('已复制配置目录路径')
      } else {
        notify(data.configDir)
      }
    } catch (e) {
      notify('复制失败：' + (e instanceof Error ? e.message : String(e)), 'error')
    }
  }, [data, notify])

  const markerList = () => markers.split(',').map(s => s.trim()).filter(Boolean)

  const saveSection = useCallback(async (key, body, label) => {
    setSaving(true)
    setPhase(p => Object.assign({}, p, { [key]: 'saving' }))
    try {
      const payload = await api('/config', { method: 'PUT', body })
      applyPayload(payload, key)
      notify(label + '已保存')
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setSaving(false)
      setPhase(p => Object.assign({}, p, { [key]: '' }))
    }
  }, [applyPayload, notify])

  const saveTools = useCallback(async () => {
    if (!toolsDraft) return
    setSaving(true)
    try {
      const payload = await api('/tools', { method: 'PUT', body: {
        settings: { disabled_builtins: toolsDraft.disabled_builtins },
        cli_tools: toolsDraft.cli_tools,
      } })
      applyPayload(payload, 'tools')
      notify('工具配置已保存')
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setSaving(false)
    }
  }, [toolsDraft, applyPayload, notify])

  const saveModels = useCallback(async () => {
    const providerPayload = providers.map(p => {
      const out = Object.assign({}, p)
      const secret = (secrets.providers || {})[p.id]
      if (secret && secret.trim()) out.api_key = secret
      if ((clears.providers || {})[p.id]) out.clear_api_key = true
      delete out.api_key_configured
      return out
    })
    const modelPayload = models.map(m => {
      const out = Object.assign({}, m)
      if (out.max_tokens === '') delete out.max_tokens
      if (out.context_length === '') delete out.context_length
      return out
    })
    await saveSection('models', { providers: providerPayload, models: modelPayload, pools, roles }, '模型配置')
  }, [providers, models, pools, roles, secrets, clears, saveSection])

  const saveFp = useCallback(async () => {
    if (!fp) return
    const body = Object.assign({}, fp)
    delete body.api_key_configured
    if (secrets.fp.trim()) body.api_key = secrets.fp
    if (clears.fp) body.clear_api_key = true
    await saveSection('fingerprint', { fingerprint: body }, '指纹配置')
  }, [fp, secrets, clears, saveSection])

  const saveSearch = useCallback(async () => {
    if (!searchDraft) return
    const body = Object.assign({}, searchDraft)
    delete body.api_key_configured
    if (secrets.search.trim()) body.api_key = secrets.search
    if (clears.search) body.clear_api_key = true
    await saveSection('search', { search: body }, '搜索配置')
  }, [searchDraft, secrets, clears, saveSection])

  const saveDialogue = useCallback(async () => {
    if (!dialogueDraft) return
    const body = Object.assign({}, dialogueDraft)
    delete body.api_key_configured
    if (secrets.dialogue.trim()) body.api_key = secrets.dialogue
    if (clears.dialogue) body.clear_api_key = true
    await saveSection('dialogue', { dialogue: body }, '对话配置')
  }, [dialogueDraft, secrets, clears, saveSection])

  // Merge a fresh payload without touching the editable drafts: service and
  // guidance actions must not silently discard unsaved edits on other tabs.
  const mergeServerState = useCallback(payload => {
    setData(payload)
    setFp(prev => prev || payload.fingerprint.config)
    setSearchDraft(prev => prev || payload.search.config)
    setDialogueDraft(prev => prev || payload.dialogue.config)
    setToolsDraft(prev => prev || {
      disabled_builtins: payload.tools.disabled_builtins || [],
      cli_tools: (payload.tools.cli_tools || []).map(t => Object.assign({}, t, { tags: (t.tags || []).slice() })),
    })
    setProviders(prev => (prev && prev.length) ? prev : (payload.models.providers || []).map(p => Object.assign({}, p)))
    setModels(prev => (prev && prev.length) ? prev : (payload.models.models || []).map(m => Object.assign({}, m)))
    setPools(prev => (prev && prev.length) ? prev : (payload.models.pools || []).map(p => Object.assign({}, p, { members: (p.members || []).slice() })))
    setRoles(prev => (prev && Object.keys(prev).length) ? prev : Object.assign({}, payload.models.roles || {}))
  }, [])

  // Lightweight status refresh used by the service card: re-reads /state
  // without resetting unsaved drafts on other tabs.
  const refreshService = useCallback(async () => {
    try {
      mergeServerState(await api('/state'))
    } catch { /* status refresh is best effort */ }
  }, [mergeServerState])

  // Auto-start runs in the background when the web profile loads. While the
  // supervisor is starting/stopping (or a managed child is still booting),
  // poll /state so the panel transitions 启动中 -> 运行中 without a manual
  // reload; this is the same supervisor/manual buttons, so PID/error/buttons
  // all reflect the auto-started process.
  const serviceState = data && data.fingerprint && data.fingerprint.service ? data.fingerprint.service.state : ''
  const serviceManaged = !!(data && data.fingerprint && data.fingerprint.service && data.fingerprint.service.managed)
  const serviceHealthy = !!(data && data.fingerprint && data.fingerprint.service && data.fingerprint.service.healthy)
  useEffect(() => {
    if (!(serviceState === 'starting' || serviceState === 'stopping' || (serviceManaged && !serviceHealthy))) return
    const timer = setInterval(refreshService, 1500)
    return () => clearInterval(timer)
  }, [serviceState, serviceManaged, serviceHealthy, refreshService])

  const saveServiceConfig = useCallback(async () => {
    if (!serviceDraft) return
    setPhase(p => Object.assign({}, p, { service: 'saving' }))
    try {
      const body = { embedding_service: {
        auto_start: serviceDraft.auto_start !== false,
        host: serviceDraft.host,
        port: serviceDraft.port,
        start_timeout_secs: serviceDraft.start_timeout_secs,
        script_path: serviceDraft.script_path || '',
        python_path: serviceDraft.python_path || '',
      } }
      const payload = await api('/config', { method: 'PUT', body })
      setData(payload)
      setServiceDraft(Object.assign({}, payload.fingerprint.service_config || {}))
      notify('嵌入服务配置已保存')
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setPhase(p => Object.assign({}, p, { service: '' }))
    }
  }, [serviceDraft, notify])

  const saveGuidance = useCallback(async () => {
    if (!guidanceDraft) return
    setSaving(true)
    try {
      const payload = await api('/config', { method: 'PUT', body: { guidance: { enabled: !!guidanceDraft.enabled, extra: guidanceDraft.extra || '' } } })
      setData(payload)
      // Adopt the saved values so the card reflects what the server stored.
      setGuidanceDraft(Object.assign({}, payload.guidance || guidanceDraft))
      setGuidanceSaved(true)
      notify('引导设置已保存，下一请求生效')
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setSaving(false)
    }
  }, [guidanceDraft, notify])

  const controlService = useCallback(async action => {
    setPhase(p => Object.assign({}, p, { service: action === 'start' ? 'starting' : 'stopping' }))
    try {
      const payload = await api('/service/' + action, { method: 'POST', body: {} })
      mergeServerState(payload)
      const status = payload.fingerprint && payload.fingerprint.service
      if (action === 'start') notify(status && status.healthy ? '嵌入服务已启动' : '嵌入服务已启动（等待健康检查）')
      else notify('嵌入服务已停止')
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
      try {
        const payload = await api('/state')
        mergeServerState(payload)
      } catch { /* state refresh is best effort */ }
    } finally {
      setPhase(p => Object.assign({}, p, { service: '' }))
    }
  }, [mergeServerState, notify])

  const testFingerprint = useCallback(async () => {
    setPhase(p => Object.assign({}, p, { fp: 'testing' }))
    try {
      const payload = await api('/test/fingerprint', { method: 'POST', body: { text: fpTestText, private_markers: markerList() } })
      setFpTestResult(payload.result)
      setLastResult(payload.result)
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setPhase(p => Object.assign({}, p, { fp: '' }))
    }
  }, [fpTestText, markers, notify])

  const testSearch = useCallback(async () => {
    setPhase(p => Object.assign({}, p, { search: 'testing' }))
    try {
      const payload = await api('/test/search', { method: 'POST', body: { query: searchTestQuery, private_markers: markerList() } })
      setSearchTestResult(payload)
      setLastResult(payload.outcome)
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setPhase(p => Object.assign({}, p, { search: '' }))
    }
  }, [searchTestQuery, markers, notify])

  const testDialogue = useCallback(async () => {
    setPhase(p => Object.assign({}, p, { dialogue: 'testing' }))
    try {
      const payload = await api('/test/dialogue', { method: 'POST', body: { question: dlgQuestion, context: dlgContext, private_markers: markerList() } })
      setDlgResult(payload)
      setLastResult(payload.outcome)
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setPhase(p => Object.assign({}, p, { dialogue: '' }))
    }
  }, [dlgQuestion, dlgContext, markers, notify])

  const previewTool = useCallback(async () => {
    let parsed
    try {
      parsed = JSON.parse(previewInput || '{}')
    } catch (e) {
      notify('input JSON 格式错误', 'error')
      return
    }
    setPhase(p => Object.assign({}, p, { tools: 'preview' }))
    try {
      const payload = await api('/tools/preview', { method: 'POST', body: { name: previewName, input: parsed } })
      setPreviewResult(payload)
    } catch (e) {
      setPreviewResult({ ok: false, error: e instanceof Error ? e.message : String(e) })
    } finally {
      setPhase(p => Object.assign({}, p, { tools: '' }))
    }
  }, [previewName, previewInput, notify])

  // Viewing "all" reads the aggregate across buckets (no session param); a
  // concrete bucket id narrows the read to that session only.
  const observerViewOpts = useCallback(() => {
    if (observerSessionView === 'all') return { session: null }
    if (observerSessionView === 'current') return {} // api() injects the active session
    return { session: observerSessionView }
  }, [observerSessionView])

  const reloadObserver = useCallback(async () => {
    try {
      const payload = await api('/observer', observerViewOpts())
      setData(prev => prev ? Object.assign({}, prev, {
        observer: { counts: payload.counts, candidates: payload.candidates, buckets: payload.buckets || [], session_id: payload.session_id, session_meta: payload.session_meta || (prev.observer && prev.observer.session_meta) || {} },
        counts: Object.assign({}, prev.counts, { candidates: payload.counts.total }),
      }) : prev)
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    }
  }, [notify, observerViewOpts])

  // Changing the observer session bucket (current / all / a pinned bucket)
  // must actually refetch /observer for that view; otherwise the buttons
  // appear to do nothing and show the previous bucket's candidates.
  // Declared after reloadObserver: the hook dependency array reads it during render.
  const observerViewMounted = useRef(false)
  useEffect(() => {
    if (!observerViewMounted.current) { observerViewMounted.current = true; return }
    reloadObserver()
  }, [observerSessionView, reloadObserver])

  // Resolve the observer target session for a write:
  //   'all'     -> null (aggregate; caller must pass all:true for clear)
  //   'current' -> the selected DSH session (api() injects it)
  //   else      -> the pinned bucket id
  const observerTargetSession = useCallback(() => {
    // Read the rendered session value (not the module variable) so this
    // callback rebuilds when the selected session changes.
    const liveSession = followedSession || activeSessionId || null
    if (observerSessionView === 'all') return null
    if (observerSessionView === 'current') return liveSession
    return observerSessionView
  }, [observerSessionView, followedSession])

  const decideCandidate = useCallback(async (id, status) => {
    setPhase(p => Object.assign({}, p, { observer: 'busy' }))
    try {
      // The aggregate view has no session target: the server applies the
      // decision to every bucket holding this normalized value. A pinned or
      // current-session view passes its explicit bucket.
      const target = observerTargetSession()
      const body = target ? { id, status, session_id: target } : { id, status }
      await api('/observer/decision', { method: 'POST', body, session: target })
      await reloadObserver()
      void refreshFlagSummary()
      notify(status === 'confirmed' ? '已确认为 Flag' : status === 'excluded' ? '已排除' : '已恢复待确认')
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setPhase(p => Object.assign({}, p, { observer: '' }))
    }
  }, [reloadObserver, notify, observerTargetSession])

  const clearCandidates = useCallback(async status => {
    setPhase(p => Object.assign({}, p, { observer: 'busy' }))
    try {
      const clearBody = status ? { status } : {}
      // Session targeting rides in the body (the server reads body.session_id
      // first); 'all' asks the server to clear every bucket.
      const target = observerTargetSession()
      if (observerSessionView === 'all') clearBody.all = true
      else if (target) clearBody.session_id = target
      await api('/observer/clear', { method: 'POST', body: clearBody, session: target })
      await reloadObserver()
      void refreshFlagSummary()
      notify(observerSessionView === 'all' ? '已清理全部会话候选' : '已清理候选')
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setPhase(p => Object.assign({}, p, { observer: '' }))
    }
  }, [reloadObserver, notify])

  const ingestTextNow = useCallback(async () => {
    if (!ingestText.trim()) return
    setPhase(p => Object.assign({}, p, { observer: 'busy' }))
    try {
      const body = { text: ingestText, tool_name: 'manual' }
      // Manual scans belong to a session bucket; in the aggregate ("all") view
      // they go to the selected DSH session rather than a shared bucket, and
      // in the follow-current view they go to that same session.
      const targetSession = observerTargetSession() || (observerSessionView === 'all' ? (followedSession || activeSessionId) : null)
      if (targetSession) body.session_id = targetSession
      const payload = await api('/observer/ingest', { method: 'POST', body, session: targetSession || null })
      setData(prev => prev ? Object.assign({}, prev, {
        observer: { counts: payload.counts, candidates: payload.candidates, buckets: payload.buckets || [], session_id: payload.session_id, session_meta: prev.observer && prev.observer.session_meta || {} },
        counts: Object.assign({}, prev.counts, { candidates: payload.counts.total }),
      }) : prev)
      setIngestText('')
      void refreshFlagSummary()
      notify((payload.results || []).length ? '已加入候选池' : '未发现 flag 形态')
    } catch (e) {
      notify(e instanceof Error ? e.message : String(e), 'error')
    } finally {
      setPhase(p => Object.assign({}, p, { observer: '' }))
    }
  }, [ingestText, notify, observerSessionView, observerTargetSession, followedSession])

  if (loading && !data) {
    return h('div', { style: { display: 'contents' } }, h('style', null, CSS), h('div', { className: 'bl-root' }, h('div', { className: 'bl-card bl-card-tint' }, h('div', { className: 'bl-loading' }, h('span', { className: 'bl-spinner' }), '正在读取 Baton 配置…'))))
  }
  if (error && !data) {
    return h('div', { style: { display: 'contents' } }, h('style', null, CSS), h('div', { className: 'bl-root' },
      h('div', { className: 'bl-card bl-card-tint' },
        h('h3', { className: 'bl-card-title' }, 'Baton Layers 暂时不可用'),
        h('div', { className: 'bl-note err', style: { marginTop: 10 } }, error),
        h('div', { style: { marginTop: 12 } }, h('button', { className: 'bl-btn primary', onClick: load }, '重试')))))
  }

  const tabs = [
    { id: 'overview', label: '总览', icon: 'layers' },
    { id: 'fingerprint', label: '指纹', icon: 'fingerprint', count: data.fingerprint.configured ? '●' : '○' },
    { id: 'search', label: '搜索', icon: 'search', count: data.search.configured ? '●' : '○' },
    { id: 'dialogue', label: '对话', icon: 'dialogue', count: data.dialogue.configured ? '●' : '○' },
    { id: 'tools', label: '工具', icon: 'tools', count: (data.tools.cli_tools || []).length },
    { id: 'models', label: '模型', icon: 'models', count: (data.counts.models || 0) },
    { id: 'observer', label: '观察', icon: 'layers', count: (data.observer && data.observer.counts ? data.observer.counts.pending : 0) },
  ]
  const toolCount = (data.tools.cli_tools || []).length
  return h('div', { className: 'bl-root' },
    h('style', null, CSS),
    h('header', { className: cx('bl-hero', tab !== 'overview' && 'compact') },
      h('div', { className: 'bl-hero-top' },
        h('div', null,
          h('div', { className: 'bl-kicker' }, h('span', { className: 'bl-kicker-dot' }), 'Baton Layers · DeepSeek Harness'),
          h('h2', { className: 'bl-title' }, '三层能力台'),
          h('p', { className: 'bl-subtitle' }, '工具层 · 指纹层 · 对话层 · 搜索层 —— 在 DSH 中统一查看状态、调整配置并直接调试。')),
        h('div', { className: 'bl-hero-actions' },
          h('button', { className: 'bl-btn', onClick: reload, disabled: reloading }, h(Icon, { name: 'refresh', size: 13 }), reloading ? '加载中…' : '重新加载'))),
      h('div', { className: 'bl-pills' },
        h(Pill, { tone: data.fingerprint.ok ? 'ok' : 'err' }, '指纹 ' + (data.fingerprint.backend || '—')),
        h(Pill, { tone: data.search.configured ? 'ok' : 'warn' }, '搜索 ' + (data.search.provider || '未配置')),
        h(Pill, { tone: data.dialogue.configured ? 'ok' : 'warn' }, '对话 ' + (data.dialogue.configured ? '已配置' : '未配置')),
        h(Pill, { tone: toolCount ? 'ok' : 'warn' }, 'CLI ' + toolCount),
        h(Pill, { tone: (data.counts.models || 0) ? 'ok' : 'warn' }, '模型 ' + (data.counts.models || 0)),
        h('span', { className: 'bl-path' }, data.configDir)),
      ),
    h('nav', { className: 'bl-tabs', role: 'tablist' },
      tabs.map(item => h('button', { key: item.id, type: 'button', role: 'tab', 'aria-selected': tab === item.id, className: cx('bl-tab', tab === item.id && 'active'), onClick: () => setTab(item.id) },
        h(Icon, { name: item.icon, size: 14 }), item.label,
        item.count != null && h('span', { className: 'bl-tab-count' }, String(item.count))))),
    tab === 'overview' && h(Overview, { data, onTab: setTab, onReload: reload, onCopy: copyConfigPath, reloading, test: { lastResult }, saving,
      onGuidance: setGuidanceDraft, onGuidanceSave: saveGuidance, guidanceDraft, guidanceSaved }),
    tab === 'fingerprint' && h(FingerprintTab, {
      data, draft: fp, onChange: setFp, onSave: saveFp, onReset: () => setFp(data.fingerprint.config), saving: phase.fingerprint === 'saving',
      secret: secrets.fp, onSecret: v => setSecrets(s => Object.assign({}, s, { fp: v })), clear: clears.fp, onClear: v => setClears(c => Object.assign({}, c, { fp: v })),
      testText: fpTestText, onTestText: setFpTestText, onTest: testFingerprint, testing: phase.fp === 'testing', result: fpTestResult, markers, onMarkers: setMarkers,
      servicePhase: phase.service, onService: controlService, onServiceRefresh: refreshService,
      serviceDraft, onServiceDraftChange: setServiceDraft, onServiceSave: saveServiceConfig, serviceSaving: phase.service === 'saving',
    }),
    tab === 'search' && h(SearchTab, {
      data, draft: searchDraft, onChange: setSearchDraft, onSave: saveSearch, onReset: () => setSearchDraft(data.search.config), saving: phase.search === 'saving',
      secret: secrets.search, onSecret: v => setSecrets(s => Object.assign({}, s, { search: v })), clear: clears.search, onClear: v => setClears(c => Object.assign({}, c, { search: v })),
      testQuery: searchTestQuery, onTestQuery: setSearchTestQuery, onTest: testSearch, testing: phase.search === 'testing', result: searchTestResult, markers, onMarkers: setMarkers,
    }),
    tab === 'dialogue' && h(DialogueTab, {
      data, draft: dialogueDraft, onChange: setDialogueDraft, onSave: saveDialogue, onReset: () => setDialogueDraft(data.dialogue.config), saving: phase.dialogue === 'saving',
      secret: secrets.dialogue, onSecret: v => setSecrets(s => Object.assign({}, s, { dialogue: v })), clear: clears.dialogue, onClear: v => setClears(c => Object.assign({}, c, { dialogue: v })),
      question: dlgQuestion, onQuestion: setDlgQuestion, context: dlgContext, onContext: setDlgContext, onTest: testDialogue, testing: phase.dialogue === 'testing', result: dlgResult, markers, onMarkers: setMarkers,
    }),
    tab === 'tools' && h(ToolsTab, {
      data, draft: toolsDraft, onChange: setToolsDraft, onSave: saveTools, onReset: () => hydrate(data), saving: phase.tools === 'saving',
      previewName, onPreviewName: setPreviewName, previewInput, onPreviewInput: setPreviewInput, onPreview: previewTool, previewing: phase.tools === 'preview', previewResult,
    }),
    tab === 'models' && h(ModelsTab, {
      data, providers, models, pools, roles, setProviders, setModels, setPools, setRoles, secrets, setSecrets, clears, setClears,
      onSave: saveModels, onReset: () => hydrate(data), saving: phase.models === 'saving',
      onAddProvider: () => setProviders(list => list.concat([{ id: 'provider-' + (list.length + 1), kind: 'openai_compatible', base_url: 'http://127.0.0.1:8080/v1', api_key_env: '', api_key_configured: false, timeout_secs: 60 }])),
      onAddModel: () => setModels(list => list.concat([{ id: 'model-' + (list.length + 1), provider: (providers[0] && providers[0].id) || '', model: '', temperature: 0.1, max_tokens: 8192, context_length: null, reasoning_effort: '', timeout_secs: 60, input_cost_per_1k: 0, output_cost_per_1k: 0 }])),
      onAddPool: () => setPools(list => list.concat([{ id: 'pool-' + (list.length + 1), members: [] }])),
      removeProvider: index => setProviders(list => list.filter((_, i) => i !== index)),
      removeModel: index => setModels(list => list.filter((_, i) => i !== index)),
      removePool: index => setPools(list => list.filter((_, i) => i !== index)),
    }),
    tab === 'observer' && h(ObserverTab, {
      data, filter: observerFilter, onFilter: setObserverFilter,
      onDecide: decideCandidate, onClear: clearCandidates,
      onIngest: ingestTextNow, ingestText, onIngestText: setIngestText,
      busy: phase.observer === 'busy',
      sessionView: observerSessionView, onSessionView: setObserverSessionView,
    }),
    toast && h('div', { className: 'bl-toast ' + (toast.tone || '') }, toast.message))
}

const inject = ['slots']

// Sidebar "observer" entry: click to jump to the observer tab in the panel.
function ObserverPanelIcon({ size }) {
  return h('svg', { width: 16, height: 16, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', strokeWidth: 1.7, strokeLinecap: 'round', strokeLinejoin: 'round' },
    h('path', { d: 'M2 12s3.5-6.5 10-6.5S22 12 22 12s-3.5 6.5-10 6.5S2 12 2 12z' }),
    h('circle', { cx: 12, cy: 12, r: 2.6 }))
}

function BatonMainPanel() {
  return h('div', { className: 'bl-main-shell', 'data-baton-layers-panel': 'main' },
    h('div', { className: 'bl-main-inner' }, h(BatonPanel)))
}

// Non-interactive Session-row badge: visible at rest so a session with a
// pending/confirmed flag is obvious before opening anything. Hovering the row
// opens the native DSH hover card that renders SessionFlagHover below.
function SessionFlagBadge({ sessionId }) {
  const list = useSessionListState()
  const summary = useFlagSummary()
  const row = sessionId ? summary.sessions[sessionKeyOf(sessionId)] : null
  if (!row) return null
  const pending = row.counts.pending || 0
  const confirmed = row.counts.confirmed || 0
  if (!pending && !confirmed) return null
  const catalog = buildSessionCatalog(summary.session_meta, list)
  const meta = sessionMetaForBucket(sessionId, catalog)
  return h('span', {
    className: 'bl-sb-flag-badge',
    'data-baton-flags': 'badge',
    title: sessionTooltip(meta, pending ? ('Baton 观察层：' + pending + ' 条待确认候选；悬停此会话查看') : ('Baton 观察层：已确认 ' + confirmed + ' 条；悬停此会话查看')),
    style: {
      display: 'inline-flex', alignItems: 'center', gap: 2, marginLeft: 4,
      padding: '0 5px', height: 16, borderRadius: 999,
      border: '1px solid ' + (pending ? 'var(--dsw-alias-state-warn-primary, #b7791f)' : 'var(--dsw-alias-state-success-primary, #5d7145)'),
      color: pending ? 'var(--dsw-alias-state-warn-primary, #b7791f)' : 'var(--dsw-alias-state-success-primary, #5d7145)',
      background: 'var(--dsw-alias-bg-layer-2, transparent)',
      fontSize: 9.5, fontWeight: 700, lineHeight: '15px', whiteSpace: 'nowrap',
      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
    },
  }, pending ? ('⚑ ' + pending) : ('✓ ' + confirmed))
}

// Session-row hover-card section: a small "flag window" beside the normal
// Session row (the same native hover card that shows the full title), so the
// operator sees the task's pending flags without opening the observer tab.
function SessionFlagHover({ sessionId }) {
  const summary = useFlagSummary()
  const list = useSessionListState()
  const row = sessionId ? summary.sessions[sessionKeyOf(sessionId)] : null
  if (!row || !row.counts.total) return null
  const catalog = buildSessionCatalog(summary.session_meta, list)
  const meta = sessionMetaForBucket(sessionId, catalog)
  const pending = row.pending_candidates || []
  const shown = pending.slice(0, 3)
  return h('div', {
    'data-baton-flags': 'hover',
    style: {
      marginTop: 8, paddingTop: 8,
      borderTop: '1px solid var(--dsw-alias-border-l1, rgba(128,128,128,.25))',
      display: 'flex', flexDirection: 'column', gap: 5,
    },
  },
    h('div', { style: { display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap', fontSize: 11, fontWeight: 700, color: 'var(--dsw-alias-label-primary, inherit)' } },
      h('span', null, '⚑ Baton 候选 Flag'),
      h('span', {
        title: sessionTooltip(meta),
        style: {
          display: 'inline-flex', alignItems: 'center', gap: 4,
          padding: '1px 6px', borderRadius: 999,
          border: '1px solid var(--dsw-alias-border-l1, rgba(128,128,128,.35))',
          fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
          fontSize: 9.5, fontWeight: 600,
          color: 'var(--dsw-alias-label-secondary, inherit)',
        },
      }, '#' + meta.short),
      h('span', { style: { fontWeight: 500, color: 'var(--dsw-alias-label-secondary, inherit)' } }, '待确认 ' + row.counts.pending + ' · 共 ' + row.counts.total)),
    shown.map(c => h('div', {
      key: c.id, title: sessionTooltip(meta),
      style: {
        fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
        fontSize: 11, lineHeight: 1.45, wordBreak: 'break-all',
        color: 'var(--dsw-alias-label-primary, inherit)',
      },
    }, c.value)),
    shown.length === 0 && h('div', { style: { fontSize: 11, color: 'var(--dsw-alias-label-secondary, inherit)' } }, row.counts.confirmed ? ('无待确认；已确认 ' + row.counts.confirmed + ' 条') : '无待确认候选'),
    pending.length > shown.length && h('div', { style: { fontSize: 10.5, color: 'var(--dsw-alias-label-secondary, inherit)' } }, '还有 ' + (pending.length - shown.length) + ' 条待确认…'),
    h('div', { style: { display: 'flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' } },
      h('button', {
        type: 'button',
        onClick: e => { e.stopPropagation(); e.preventDefault(); openObserverForSession(sessionId) },
        style: {
          border: '1px solid var(--dsw-alias-border-l2, rgba(128,128,128,.4))',
          background: 'transparent', color: 'var(--dsw-alias-brand-primary, inherit)',
          borderRadius: 999, padding: '2px 8px', fontSize: 10.5, cursor: 'pointer',
        },
      }, '在观察层查看 →'),
      h('span', { style: { fontSize: 10, color: 'var(--dsw-alias-label-secondary, inherit)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap', maxWidth: 170 } }, truncateTitle(sessionDisplayTitle(meta), 24))))
}

function apply(ctx) {
  clientCtx = ctx
  try {
    layoutService = (ctx.get ? ctx.get('layout') : undefined) || ctx.layout || null
  } catch (e) { /* layout service may be absent in embedded panels */ }
  // Mirror the DSH session catalog so observer buckets can show real titles
  // (and the session hover card can name the task) instead of raw ids.
  try {
    const applySessions = sessions => {
      if (!sessions || !sessions.list || typeof sessions.list.getSnapshot !== 'function') return
      ctx.effect(() => {
        const sync = () => setSessionListState(sessions.list.getSnapshot())
        const unsubscribe = sessions.list.subscribe(sync)
        sync()
        return () => { try { unsubscribe() } catch (e) { /* ignore */ } }
      }, 'baton-layers: session catalog')
    }
    const sessionsNow = (ctx.get ? ctx.get('sessions') : undefined) || ctx.sessions
    if (sessionsNow) applySessions(sessionsNow)
    else if (typeof ctx.inject === 'function') {
      ctx.inject(['sessions'], sctx => {
        applySessions((sctx.get ? sctx.get('sessions') : undefined) || sctx.sessions)
      })
    }
  } catch (e) {
    // Without the session catalog the observer still works with short ids.
  }
  // Poll observer summaries so the sidebar badge/hover window update on its
  // own; the observer page itself keeps its own refresh paths.
  try {
    ctx.effect(() => {
      void refreshFlagSummary()
      flagSummaryTimer = setInterval(() => { void refreshFlagSummary() }, 5000)
      const onVisible = () => {
        if (typeof document === 'undefined' || document.visibilityState === 'visible') void refreshFlagSummary()
      }
      if (typeof document !== 'undefined') document.addEventListener('visibilitychange', onVisible)
      return () => {
        if (flagSummaryTimer) { clearInterval(flagSummaryTimer); flagSummaryTimer = null }
        if (typeof document !== 'undefined') document.removeEventListener('visibilitychange', onVisible)
      }
    }, 'baton-layers: observer summary poll')
  } catch (e) { /* ambient sidebar flags are optional */ }
  // Track the selected DSH Session so observer data is read per session bucket.
  // ctx.uiSession is provided by @deepseek-ai/dsh-client-ui-session (declared in
  // package.json dsh.client.inject); adapter.current emits the main-view session.
  try {
    const uiSession = ctx.get ? ctx.get('uiSession') : undefined
    const current = uiSession && uiSession.adapter && uiSession.adapter.current
    if (current && typeof current.getSnapshot === 'function' && typeof current.subscribe === 'function') {
      ctx.effect(() => {
        const sync = () => {
          const binding = current.getSnapshot()
          const key = binding && typeof binding.key === 'string' ? binding.key : null
          setActiveSessionId(key)
        }
        const unsubscribe = current.subscribe(sync)
        sync()
        return () => { try { unsubscribe() } catch (e) { /* ignore */ } }
      }, 'baton-layers: active session')
    }
  } catch (e) {
    // A composition without uiSession still works: reads aggregate all buckets.
  }
  ctx.effect(() => ctx.slots.inject('settings.section', () => ctx.slots.register({
    name: 'settings.section',
    id: 'baton-layers',
    order: 45,
    label: () => 'Baton Layers',
  }, BatonPanel)), 'baton-layers: settings section')
  // Expose a sidebar panel entry so the panel can be reached without opening
  // Settings. It shares id 'baton-layers' with the main panel registration.
  ctx.effect(() => ctx.slots.inject('main', () => ctx.slots.register({
    name: 'main', key: 'baton-layers',
  }, BatonMainPanel)), 'baton-layers: main panel')
  ctx.effect(() => ctx.slots.inject('sidebar.panellist', () => ctx.slots.register({
    name: 'sidebar.panellist', id: 'baton-layers', order: 60, label: () => 'Baton Layers',
  }, ObserverPanelIcon)), 'baton-layers: sidebar entry')
  ctx.effect(() => ctx.slots.inject('sidebar.session.row.trailing', () => ctx.slots.register({
    name: 'sidebar.session.row.trailing', id: 'baton-flags', order: 20,
  }, SessionFlagBadge)), 'baton-layers: session flag badge')
  ctx.effect(() => ctx.slots.inject('sidebar.session.row.hover', () => ctx.slots.register({
    name: 'sidebar.session.row.hover', id: 'baton-flags', order: 20,
  }, SessionFlagHover)), 'baton-layers: session flag hover')
}

exports.inject = inject
exports.apply = apply
exports.BatonPanel = BatonPanel
exports.BatonMainPanel = BatonMainPanel
exports.__test = {
  sessionKeyOf, shortBucket, buildSessionCatalog, sessionMetaForBucket, sessionTooltip,
  sessionDisplayTitle, candidateSessionIds, setSessionListState, setFlagSummary,
  ObserverTab, SessionFlagBadge, SessionFlagHover,
}
return module.exports
}});
