// The shell: sidebar, title bar, top bar, launch bar, the router that mounts one page at a
// time (pages/registry.js), keyboard shortcuts, toasts and the backend's wake-ups.
import { invoke, listen, win, inApp } from './api.js';
import { icon } from './icons.js';
import { morph } from './morph.js';
import * as ui from './ui.js';
import * as fx from './fx.js';
import { openPalette, addProvider, paletteOpen } from './palette.js';
import { PAGES } from '../pages/registry.js';
import { installDialogs } from './dialogs.js';

const $ = (s) => document.querySelector(s);
const esc = ui.esc;

let shell = null; // the last shell view (src/commands/shell.rs)
let current = null; // { id, mod, handle, el }
const handlers = { refresh: new Set(), drop: new Set(), shell: new Set() };

// ---- The api pages get ----------------------------------------------------------------------
export const api = {
  invoke,
  /** A command that changes something: errors become a toast, the shell is read again. */
  async call(cmd, args) {
    try {
      const r = await invoke(cmd, args);
      refreshShell();
      return r;
    } catch (e) {
      ui.toast(String(e?.message ?? e), 'err');
      throw e;
    }
  },
  get shell() { return shell; },
  go: (id, opts) => go(id, opts),
  toast: ui.toast,
  confirm: ui.confirmDialog,
  copy: async (text, what = 'Copied.') => { if (await ui.copyText(text)) ui.toast(what, 'ok'); },
  /** Renders `html` into `el` in place (see morph.js), then wires segments and counters. */
  render(el, html) {
    morph(el, html);
    ui.syncSegs(el);
    fx.countUp(el);
    if (el.dataset.fresh) { delete el.dataset.fresh; fx.stagger(el); $('#scroller').scrollTop = 0; }
  },
  /** 'refresh' (something changed: read your view again), 'drop' (files dropped: paths), 'shell'. */
  on(name, fn) { handlers[name].add(fn); return () => handlers[name].delete(fn); },
  ui, icon, fx,
  addPaletteItems: addProvider,
  /** Web-only preferences (not in launcher.toml): reduce effects. */
  prefs: {
    get reduce() { return localStorage.getItem('revive.reduce') === '1'; },
    set reduce(on) { localStorage.setItem('revive.reduce', on ? '1' : '0'); fx.setReduce(on); },
  },
};

// ---- Shell markup -------------------------------------------------------------------------
function frame() {
  document.body.insertAdjacentHTML('afterbegin', `
  <div id="bg"><div class="img"></div><video class="vid" autoplay muted loop playsinline disablepictureinpicture disableremoteplayback preload="auto" poster="assets/background.jpg" aria-hidden="true"><source src="assets/background-loop.webm" type="video/webm"></video><div class="glow a"></div><div class="glow b"></div><div class="veil"></div><div class="grain"></div></div>
  <div id="app">
    <aside id="side">
      <div class="brand" data-tauri-drag-region>
        <img class="banner" src="assets/revive-banner.png" alt="REVIVE" draggable="false">
        <div class="tagline">COMPATIBILITY RUNTIME</div>
      </div>
      <nav id="nav"></nav>
      <div class="side-foot" id="side-foot"></div>
    </aside>
    <div id="main">
      <div id="titlebar"><div class="drag" data-tauri-drag-region></div>
        <button class="wbtn" data-win="min" title="Minimise">${icon('min', 15)}</button>
        <button class="wbtn" data-win="max" title="Maximise">${icon('max', 13)}</button>
        <button class="wbtn close" data-win="close" title="Close">${icon('cross', 15)}</button></div>
      <div id="topbar"></div>
      <div id="scroller"><div id="page"></div></div>
      <div id="dock"></div>
    </div>
  </div>
  <div id="toasts"></div>`);
  const img = $('.brand .banner');
  img.addEventListener('error', () => {
    img.outerHTML = '<div class="wordmark">RE<i>VI</i>VE</div>';
  });
}

function drawNav() {
  const s = shell || {};
  const html = PAGES.map((p, i) => {
    let b = '';
    if (p.id === 'warmup' && s.first_start) b = ui.badge('First start', 'yellow');
    if (p.id === 'mods' && s.mods_on > 0) b = ui.badge(String(s.mods_on));
    if (p.id === 'settings' && s.unsaved > 0) b = ui.badge(String(s.unsaved), 'yellow');
    if (p.id === 'tools' && s.crashed) b = ui.badge('Crash', 'red');
    return `<button class="nav-item${current?.id === p.id ? ' on' : ''}" data-key="nav-${p.id}" data-go="${p.id}" title="${esc(p.tip)} (key ${i + 1})">${icon(p.icon, 18)}<span>${esc(p.name)}</span>${b ? `<span class="nbadge">${b}</span>` : ''}<span class="key">${i + 1}</span></button>`;
  }).join('');
  morph($('#nav'), html);
}

function updateLine(u) {
  switch (u?.state) {
    case 'available': return `<div class="kv"><span class="warn">● ${esc(u.tag)} ready</span>${ui.link('Install', { act: 'update-install', title: 'Downloads it, updates in place and reopens. Settings, saves and pipelines stay.' })}</div>`;
    case 'downloading': return `<div class="kv"><span>Downloading ${Math.round(u.pct)}%</span></div>`;
    case 'checking': return '<div class="kv faint">Checking for updates…</div>';
    case 'uptodate': return `<div class="kv">${ui.link('Up to date', { act: 'update-check', title: 'Click to check again.' })}</div>`;
    case 'failed': return `<div class="kv">${ui.link('Update check failed', { act: 'update-check', title: `${u.why}\nClick to try again.` })}</div>`;
    case 'developer': return '<div class="kv faint">Developer build</div>';
    case 'started': return '<div class="kv ok">Updating: reopening…</div>';
    default: return '';
  }
}

function drawSideFoot() {
  const s = shell;
  if (!s) return;
  const notice = s.first_start
    ? `<div class="glass notice" data-go="warmup" data-key="notice" title="Open Warm-up"><div class="h3">${s.running ? 'Building pipelines' : 'First start ahead'}</div><div class="sub">${s.running ? 'In the game, before you can play. Leave it running.' : 'The game builds its pipelines once: 5-15 min.'}</div>${s.running ? '<div class="bar-indet"></div>' : ''}</div>`
    : '';
  morph($('#side-foot'), `${notice}
    <div class="glass status card accent" data-key="status"><div class="eyebrow">Status</div>
      <div class="kv"><span>Runtime</span><b>${esc(s.runtime)}</b></div>
      <div class="kv"><span>Launcher</span><b>${esc(s.launcher)}</b></div>${updateLine(s.update)}</div>
    <div class="side-note">ReVIve ships no game files</div>`);
}

function drawTop() {
  const u = shell?.update;
  const upd = u?.state === 'available'
    ? ui.btn(`Install update ${u.tag}`, { kind: 'slant sm', act: 'update-install', icon: 'download', disabled: shell.running, title: shell.running ? 'Close the game first.' : `ReVIve ${u.full} is out. Downloads it, updates in place and reopens. Settings, saves and pipelines stay.` })
    : u?.state === 'downloading' ? `<span class="muted semi">Downloading update ${Math.round(u.pct)}%</span>` : '';
  morph($('#topbar'), `<div class="glass searchbox" data-act="search" data-key="search" title="Search every setting (Ctrl+K)">${icon('search', 16)}<span>Search every setting…</span>${ui.kbd('Ctrl K')}</div>
    <div class="spacer"></div>${upd}${ui.btn('Help', { act: 'go-help', title: 'Help, versions and shortcuts (key 6)' })}`);
}

function drawDock() {
  const s = shell;
  if (!s) return;
  const st = s.running ? 'run' : s.can_play ? '' : 'bad';
  const ic = s.running ? 'play' : s.can_play ? 'check' : 'cross';
  const eyebrow = s.running ? 'Game running' : s.can_play ? 'Starts with' : "Can't start yet";
  const unsaved = s.unsaved > 0 ? `<button class="unsaved-pill" data-act="save" data-key="unsaved" title="Save the changed settings now (Ctrl+S). Play saves them too.">${s.unsaved} unsaved · Save</button>` : '';
  const line = s.can_play || s.running
    ? `<div class="summary">${s.summary.map(esc).join('<span class="sep">·</span>')}</div>`
    : `<div class="blocker">${ui.link('Fix it', { act: 'fix-it' })}<span>${esc(s.blocker || '')}</span></div>`;
  const label = s.running ? (s.closing ? 'CLOSING…' : 'CLOSE GAME') : 'PLAY';
  const title = s.running ? 'Close the running game.' : s.can_play ? 'Start the game with these settings (F5). Unsaved settings are saved first.' : `Can't start yet: ${s.blockers.join('; ')}`;
  const inner = s.running ? `<span class="sq"></span><span class="word">${label}</span>` : `<span class="tri"></span><span class="word">PLAY</span><span class="kbd">F5</span>`;
  morph($('#dock'), `<div class="glass dock card accent" data-key="dock">
    <div class="state ${st}">${icon(ic, 22)}</div>
    <div class="mid"><div class="top"><span class="eyebrow">${eyebrow}</span>${unsaved}</div>${line}</div>
    <div class="play-wrap${!s.can_play && !s.running ? ' off' : ''}"><button class="play${s.running ? ' running' : ''}" data-act="play" title="${esc(title)}"${!s.can_play && !s.running ? ' disabled' : ''}>${inner}</button></div></div>`);
}

function applyShell(s) {
  const was = shell;
  shell = s;
  document.documentElement.classList.toggle('plain', !!s.plain_background);
  fx.setGameRunning(s.running);
  fx.setPlain(s.plain_background);
  drawNav();
  drawSideFoot();
  drawTop();
  drawDock();
  for (const f of handlers.shell) f(s, was);
}

let shellBusy = null;
async function refreshShell() {
  if (shellBusy) return shellBusy;
  shellBusy = invoke('shell_view').then(applyShell).catch((e) => console.error(e)).finally(() => { shellBusy = null; });
  return shellBusy;
}

function refreshPage() {
  for (const f of handlers.refresh) f();
  current?.handle?.refresh?.();
}

// ---- Router -------------------------------------------------------------------------------
let switching = Promise.resolve();
export function go(id, opts = {}) {
  const p = PAGES.find((x) => x.id === id);
  if (!p) return;
  if (current?.id === id) { current.handle?.open?.(opts); return; }
  switching = switching.then(async () => {
    const page = $('#page');
    if (current) {
      page.classList.remove('enter');
      if (fx.live()) {
        page.classList.add('leave');
        await new Promise((r) => setTimeout(r, 150));
      }
      try { current.handle?.unmount?.(); } catch (e) { console.error(e); }
    }
    page.classList.remove('leave');
    page.innerHTML = '';
    const el = document.createElement('div');
    el.className = `page-body page-${id}`;
    el.dataset.fresh = '1';
    el.innerHTML = ui.skeleton(3);
    page.appendChild(el);
    $('#scroller').scrollTop = 0;
    current = { id, el, handle: null };
    if (location.hash.slice(1) !== id) history.replaceState(null, '', '#' + id);
    drawNav();
    void page.offsetWidth;
    page.classList.add('enter');
    try {
      const mod = await p.load();
      if (current?.el !== el) return;
      current.handle = (await mod.mount(el, api, opts)) || {};
    } catch (e) {
      console.error(e);
      el.innerHTML = `<div class="glass card">${ui.infoLine(`This page did not load: ${e?.message ?? e}`, 'attn')}</div>`;
    }
  });
  return switching;
}

// ---- Actions and keys ---------------------------------------------------------------------
async function play() {
  if (!shell) return;
  if (!shell.running && !shell.can_play) return;
  const s = await api.call('play_or_close').catch(() => null);
  if (s) applyShell(s);
  refreshPage();
}

async function save() {
  const s = await api.call('save_settings').catch(() => null);
  if (s) applyShell(s);
  refreshPage();
}

function wire() {
  document.addEventListener('click', (e) => {
    const g = e.target.closest('[data-go]');
    if (g && !e.target.closest('[data-act]')) { go(g.dataset.go); return; }
    const w = e.target.closest('[data-win]');
    if (w) {
      ({ min: win.minimize, max: win.toggleMaximize, close: win.close })[w.dataset.win]?.();
      return;
    }
    const a = e.target.closest('#side [data-act], #topbar [data-act], #dock [data-act]');
    if (!a) return;
    switch (a.dataset.act) {
      case 'play': play(); break;
      case 'save': save(); break;
      case 'fix-it': go('play'); break;
      case 'search': openPalette(); break;
      case 'go-help': go('help'); break;
      case 'update-install': api.call('update_install').then(applyShell).catch(() => {}); break;
      case 'update-check': api.call('update_check').then(applyShell).catch(() => {}); break;
    }
  });
  document.addEventListener('keydown', (e) => {
    const typing = /^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement?.tagName) || document.activeElement?.isContentEditable;
    const mod = e.ctrlKey || e.metaKey;
    if (mod && (e.key === 'k' || e.key === 'K' || e.key === 'f' || e.key === 'F')) { e.preventDefault(); openPalette(); return; }
    if (paletteOpen() || document.querySelector('.scrim')) return;
    if (e.key === 'F5' || (mod && e.key === 'Enter')) { e.preventDefault(); if (!shell?.running) play(); return; }
    if (mod && (e.key === 's' || e.key === 'S')) { e.preventDefault(); save(); return; }
    if (e.key === 'Escape') { if (typing) document.activeElement.blur(); current?.handle?.escape?.(); return; }
    if (!typing && !mod && !e.altKey && /^[1-6]$/.test(e.key)) { go(PAGES[Number(e.key) - 1].id); }
  });
  // Reload (F5 is Play) and the browser's own context menu are not the launcher's.
  document.addEventListener('contextmenu', (e) => { if (!e.target.closest('input, textarea, .selectable, .log')) e.preventDefault(); });
  const maxBtn = $('[data-win="max"]');
  const syncMax = async () => { maxBtn.innerHTML = icon((await win.isMaximized()) ? 'restore' : 'max', 13); };
  win.onResized?.(syncMax);
}

// ---- The backend's wake-ups: the game's output and end, a copy, the update check --------------
let polling = false;
let again = false;
async function onWake() {
  if (polling) { again = true; return; }
  polling = true;
  try {
    const s = await invoke('poll');
    applyShell(s);
    refreshPage();
  } catch (e) { console.error(e); }
  await new Promise((r) => setTimeout(r, 400));
  polling = false;
  if (again) { again = false; onWake(); }
}

// ---- Palette: the pages and the shell's actions --------------------------------------------
addProvider(() => [
  ...PAGES.map((p, i) => ({ title: p.name, desc: p.tip, where: `Page · ${i + 1}`, icon: p.icon, group: 'Pages', top: true, run: () => go(p.id) })),
  { title: shell?.running ? 'Close the game' : 'Play', desc: 'Start the game with these settings (F5).', where: 'Action', icon: 'play', group: 'Actions', top: true, run: play },
  { title: 'Save settings', desc: 'Write the changed game settings (Ctrl+S).', where: 'Action', icon: 'check', group: 'Actions', run: save },
  { title: 'Check for updates', desc: 'Ask GitHub for the newest release.', where: 'Action', icon: 'download', group: 'Actions', run: () => api.call('update_check').then(applyShell) },
]);

// ---- Start ----------------------------------------------------------------------------------
async function start() {
  document.body.insertAdjacentHTML('beforeend', `<div id="splash"><div class="inner"><img src="assets/revive-banner.png" alt="REVIVE"><div class="tagline">COMPATIBILITY RUNTIME</div><div class="load"></div></div></div>`);
  frame();
  fx.installVideo();
  ui.installComponents();
  fx.install();
  fx.setReduce(api.prefs.reduce);
  wire();
  installDialogs(api);
  drawNav();
  const t0 = performance.now();
  setTimeout(() => win.show(), 0);
  listen('toast', (t) => ui.toast(t.text, t.kind));
  listen('wake', onWake);
  listen('win-focus', (on) => fx.setFocused(on));
  listen('win-minimized', (on) => fx.setMinimized(on));
  listen('tauri://drag-drop', (p) => { const paths = p?.paths || []; if (paths.length) for (const f of handlers.drop) f(paths); document.body.classList.remove('dragging'); });
  listen('tauri://drag-enter', () => document.body.classList.add('dragging'));
  listen('tauri://drag-leave', () => document.body.classList.remove('dragging'));
  for (const p of PAGES) if (p.global) p.load().then((m) => m.global?.(api)).catch(console.error);
  window.addEventListener('hashchange', () => go(location.hash.slice(1)));
  const first = location.hash.slice(1) || 'play';
  go(PAGES.some((p) => p.id === first) ? first : 'play');
  try {
    applyShell(await invoke('shell_view'));
  } catch (e) {
    ui.toast(`The launcher could not read its state: ${e?.message ?? e}`, 'err');
  }
  setTimeout(() => $('#splash')?.classList.add('gone'), Math.max(0, 700 - (performance.now() - t0)));
  setTimeout(() => $('#splash')?.remove(), 1600);
  if (!inApp) document.documentElement.classList.add('preview');
}

start();
