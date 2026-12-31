// The shell: sidebar, title bar, top bar, launch bar, the router that mounts one page at a
// time (pages/registry.js), keyboard shortcuts, toasts and the backend's wake-ups.
import { invoke, listen, win, inApp } from './api.js';
import { icon } from './icons.js';
import { morph } from './morph.js';
import * as ui from './ui.js';
import * as fx from './fx.js';
import { t, tb, LANGUAGES, language, setLanguage } from './i18n.js';
import { THEMES, theme, setTheme, initTheme, logo } from './themes.js';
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
  /** Web-only preferences (not in launcher.toml): reduce effects, language, theme. */
  prefs: {
    get reduce() { return localStorage.getItem('revive.reduce') === '1'; },
    set reduce(on) { localStorage.setItem('revive.reduce', on ? '1' : '0'); fx.setReduce(on); },
    /** The launcher's own language (i18n.js); the game's is a setting of the game. */
    get language() { return language(); },
    set language(id) { setLanguage(id); redraw(); },
    languages: LANGUAGES.map((l) => ({ v: l.id, label: l.name })),
    /** The launcher's colours and emblem (themes.js). */
    get theme() { return theme(); },
    set theme(id) { setTheme(id); redraw(); },
    get themes() { return THEMES.map((x) => ({ id: x.id, name: x.name, logo: logo(x.id) })); },
  },
};

// ---- Shell markup -------------------------------------------------------------------------
function frame() {
  document.body.insertAdjacentHTML('afterbegin', `
  <div id="bg"><div class="img"></div><div class="art"></div></div>
  <div id="app">
    <aside id="side">
      <div class="brand" data-tauri-drag-region>
        <img class="emblem" data-logo src="${logo()}" alt="ReVIve" draggable="false" data-tauri-drag-region>
      </div>
      <nav id="nav"></nav>
      <div class="side-foot" id="side-foot"></div>
    </aside>
    <div id="main">
      <div id="titlebar"><div class="drag" data-tauri-drag-region></div>
        <button class="wbtn" data-win="min">${icon('min', 15)}</button>
        <button class="wbtn" data-win="max">${icon('max', 13)}</button>
        <button class="wbtn close" data-win="close">${icon('cross', 15)}</button></div>
      <div id="topbar"></div>
      <div id="scroller"><div id="page"></div></div>
      <div id="dock"></div>
    </div>
  </div>
  <div id="toasts"></div>`);
  labelWindow();
  const img = $('.brand .emblem');
  img.addEventListener('error', () => {
    img.outerHTML = '<div class="wordmark sm">RE<i>VI</i>VE</div>';
  });
}

function labelWindow() {
  for (const [id, label] of [['min', 'Minimise'], ['max', 'Maximise'], ['close', 'Close']]) {
    const b = $(`[data-win="${id}"]`);
    b.title = t(label);
    b.setAttribute('aria-label', t(label));
  }
}

/** Pages whose texts are not translated yet are marked English, so screen readers say them right. */
const TRANSLATED = new Set(['settings']);
function markPage() {
  if (!current) return;
  if (TRANSLATED.has(current.id)) current.el.removeAttribute('lang');
  else current.el.lang = 'en';
}

/** Everything again in the language or theme just picked. */
function redraw() {
  labelWindow();
  drawNav();
  drawSideFoot();
  drawTop();
  drawDock();
  markPage();
  refreshPage();
}

function drawNav() {
  const s = shell || {};
  const html = PAGES.map((p, i) => {
    let b = '';
    if (p.id === 'warmup' && s.preparing) b = ui.badge(t('Preparing'), 'yellow');
    else if (p.id === 'warmup' && s.first_start) b = ui.badge(t('First start'), 'yellow');
    if (p.id === 'mods' && s.mods_on > 0) b = ui.badge(String(s.mods_on));
    if (p.id === 'settings' && s.unsaved > 0) b = ui.badge(String(s.unsaved), 'yellow');
    if (p.id === 'tools' && s.crashed) b = ui.badge(t('Crash'), 'red');
    return `<button class="nav-item${current?.id === p.id ? ' on' : ''}" data-key="nav-${p.id}" data-go="${p.id}" title="${esc(t(p.tip))} (${esc(t('key {n}', { n: i + 1 }))})">${icon(p.icon, 18)}<span>${esc(t(p.name))}</span>${b ? `<span class="nbadge">${b}</span>` : ''}<span class="key">${i + 1}</span></button>`;
  }).join('');
  morph($('#nav'), html);
}

function updateLine(u) {
  switch (u?.state) {
    case 'available': return `<div class="kv"><span class="warn">● ${esc(t('{tag} ready', { tag: u.tag }))}</span>${ui.link(t('Install'), { act: 'update-install', title: t('Downloads it, updates in place and reopens. Settings, saves and pipelines stay.') })}</div>`;
    case 'downloading': return `<div class="kv"><span>${esc(t('Downloading {n}%', { n: Math.round(u.pct) }))}</span></div>`;
    case 'checking': return `<div class="kv faint">${esc(t('Checking for updates…'))}</div>`;
    case 'uptodate': return `<div class="kv">${ui.link(t('Up to date'), { act: 'update-check', title: t('Click to check again.') })}</div>`;
    case 'failed': return `<div class="kv">${ui.link(t('Update check failed'), { act: 'update-check', title: `${u.why}\n${t('Click to try again.')}` })}</div>`;
    case 'developer': return `<div class="kv faint">${esc(t('Developer build'))}</div>`;
    case 'started': return `<div class="kv ok">${esc(t('Updating: reopening…'))}</div>`;
    default: return '';
  }
}

function drawSideFoot() {
  const s = shell;
  if (!s) return;
  const notice = s.first_start
    ? `<div class="glass notice" data-go="warmup" data-key="notice" title="${esc(t('Open Warm-up'))}"><div class="h3">${esc(t(s.running ? 'Building pipelines' : 'First start ahead'))}</div><div class="sub">${esc(t(s.running ? 'The game records new effects as you play.' : 'Import a cache or play once to record pipelines.'))}</div>${s.running ? '<div class="bar-indet"></div>' : ''}</div>`
    : '';
  morph($('#side-foot'), `${notice}
    <div class="glass status card accent" data-key="status"><div class="eyebrow">${esc(t('Status'))}</div>
      <div class="kv"><span>${esc(t('Runtime'))}</span><b>${esc(s.runtime)}</b></div>
      <div class="kv"><span>${esc(t('Launcher'))}</span><b>${esc(tb(s.launcher))}</b></div>${updateLine(s.update)}</div>
    <div class="side-note">${esc(t('ReVIve ships no game files'))}</div>`);
}

function drawTop() {
  const u = shell?.update;
  const upd = u?.state === 'available'
    ? ui.btn(t('Install update {tag}', { tag: u.tag }), { kind: 'slant sm', act: 'update-install', icon: 'download', disabled: shell.running || shell.preparing, title: shell.preparing ? t('Preparing pipelines') : shell.running ? t('Close the game first.') : `${t('ReVIve {version} is out.', { version: u.full })} ${t('Downloads it, updates in place and reopens. Settings, saves and pipelines stay.')}` })
    : u?.state === 'downloading' ? `<span class="muted semi">${esc(t('Downloading update {n}%', { n: Math.round(u.pct) }))}</span>` : '';
  morph($('#topbar'), `<button class="glass searchbox" data-act="search" data-key="search" title="${esc(t('Search every setting'))} (Ctrl+K)" aria-keyshortcuts="Control+K">${icon('search', 16)}<span>${esc(t('Search every setting…'))}</span>${ui.kbd('Ctrl K')}</button>
    <div class="spacer"></div>${upd}<div data-key="language" title="${esc(t('The launcher\'s menus, launch bar and Settings. Other pages are in English for now. The game\'s language is its own setting.'))}">${ui.select('language', language(), api.prefs.languages, { width: 116, aria: t('Launcher language') })}</div>${ui.btn(t('Help'), { act: 'go-help', title: t('Help, versions and shortcuts (key {n})', { n: PAGES.findIndex((p) => p.id === 'help') + 1 }) })}`);
}

function drawDock() {
  const s = shell;
  if (!s) return;
  const st = s.running ? 'run' : s.can_play ? '' : 'bad';
  const ic = s.running ? 'play' : s.can_play ? 'check' : 'cross';
  const eyebrow = t(s.running ? 'Game running' : s.can_play ? 'Starts with' : "Can't start yet");
  const unsaved = s.unsaved > 0 ? `<button class="unsaved-pill" data-act="save" data-key="unsaved" title="${esc(t('Save the changed settings now (Ctrl+S). Play saves them too.'))}">${esc(t('{n} unsaved · Save', { n: s.unsaved }))}</button>` : '';
  const line = s.can_play || s.running
    ? `<div class="summary">${s.summary.map((x) => esc(tb(x))).join('<span class="sep">·</span>')}</div>`
    : `<div class="blocker">${ui.link(t('Fix it'), { act: 'fix-it' })}<span>${esc(tb(s.blocker || ''))}</span></div>`;
  const label = s.running ? t(s.closing ? 'CLOSING…' : 'CLOSE GAME') : t('PLAY');
  const title = s.running ? t('Close the running game.') : s.can_play ? t('Start the game with these settings (F5). Unsaved settings are saved first.') : `${t("Can't start yet")}: ${s.blockers.join('; ')}`;
  const inner = s.running ? `<span class="sq"></span><span class="word">${esc(label)}</span>` : `<span class="tri"></span><span class="word">${esc(label)}</span><span class="kbd">F5</span>`;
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
    markPage();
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
  $('#topbar').addEventListener('ui-change', (e) => { if (e.detail.name === 'language') api.prefs.language = e.detail.value; });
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
    if (!typing && !mod && !e.altKey && /^[1-9]$/.test(e.key) && Number(e.key) <= PAGES.length) { go(PAGES[Number(e.key) - 1].id); }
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
  ...PAGES.map((p, i) => ({ title: t(p.name), desc: t(p.tip), where: `${t('Page')} · ${i + 1}`, icon: p.icon, words: p.name, group: t('Pages'), top: true, run: () => go(p.id) })),
  { title: t(shell?.running ? 'Close the game' : 'Play'), desc: t(shell?.running ? 'Close the running game.' : 'Start the game with these settings (F5).'), where: t('Action'), icon: 'play', words: 'play close', group: t('Actions'), top: true, run: play },
  { title: t('Save settings'), desc: t('Write the changed game settings (Ctrl+S).'), where: t('Action'), icon: 'check', words: 'save settings', group: t('Actions'), run: save },
  { title: t('Check for updates'), desc: t('Ask GitHub for the newest release.'), where: t('Action'), icon: 'download', words: 'check updates', group: t('Actions'), run: () => api.call('update_check').then(applyShell) },
  ...LANGUAGES.filter((l) => l.id !== language()).map((l) => ({ title: `${t('Launcher language')}: ${l.name}`, where: t('Action'), icon: 'window', words: 'launcher language', group: t('Actions'), run: () => { api.prefs.language = l.id; } })),
  ...THEMES.filter((x) => x.id !== theme()).map((x) => ({ title: `${t('Launcher theme')}: ${x.name}`, where: t('Action'), icon: 'window', words: 'launcher theme colour color dark logo', group: t('Actions'), run: () => { api.prefs.theme = x.id; } })),
]);

// ---- Start ----------------------------------------------------------------------------------
async function start() {
  await initTheme();
  document.body.insertAdjacentHTML('beforeend', `<div id="splash"><div class="inner"><img data-logo src="${logo()}" alt=""><div class="wordmark">RE<i>VI</i>VE</div><div class="tagline">COMPATIBILITY RUNTIME</div><div class="load"></div></div></div>`);
  frame();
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
  // `#page` or `#page:state` (--screenshot's state of a page, given to its mount as opts.state).
  const [first, state] = (location.hash.slice(1) || 'play').split(':');
  go(PAGES.some((p) => p.id === first) ? first : 'play', { state });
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
