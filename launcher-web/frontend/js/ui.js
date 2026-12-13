// Shared components as HTML strings, and their behaviour. Pages build markup with these and
// listen for `ui-change` events ({ name, value } in event.detail) on their container.
import { icon } from './icons.js';

export const esc = (s) =>
  String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);

/** Attributes from an object: { 'data-act': 'x', disabled: true } -> ` data-act="x" disabled`. */
export function attrs(a = {}) {
  return Object.entries(a)
    .filter(([, v]) => v !== false && v != null)
    .map(([k, v]) => (v === true ? ` ${k}` : ` ${k}="${esc(v)}"`))
    .join('');
}

/** A button. kind: '' | 'primary' | 'slant' | 'ghost' | 'danger', plus 'sm'. act: data-act. */
export function btn(label, { kind = '', act, icon: ic, title, disabled, data = {}, cls = '' } = {}) {
  const d = Object.fromEntries(Object.entries(data).map(([k, v]) => [`data-${k}`, v]));
  return `<button class="btn ${kind} ${cls}"${attrs({ 'data-act': act, title, disabled, ...d })}>${ic ? icon(ic, 15) : ''}${esc(label)}</button>`;
}

export function link(label, { act, red, title, data = {} } = {}) {
  const d = Object.fromEntries(Object.entries(data).map(([k, v]) => [`data-${k}`, v]));
  return `<button class="link${red ? ' red' : ''}"${attrs({ 'data-act': act, title, ...d })}>${esc(label)}</button>`;
}

/** An animated on/off switch; emits ui-change { name, value: true|false }. */
export function toggle(name, on, { disabled, title } = {}) {
  return `<button class="toggle" role="switch" aria-checked="${!!on}"${attrs({ 'data-name': name, disabled, title })}></button>`;
}

/** A segmented control: options [{ v, label, title? }]; emits ui-change { name, value: v }. */
export function seg(name, value, options, { disabled } = {}) {
  const b = options
    .map((o) => `<button type="button" data-v="${esc(o.v)}" aria-pressed="${String(o.v) === String(value)}"${attrs({ title: o.title })}>${esc(o.label)}</button>`)
    .join('');
  return `<div class="seg${disabled ? ' disabled' : ''}" data-name="${esc(name)}" data-key="seg-${esc(name)}"><span class="seg-ind"></span>${b}</div>`;
}

/** A drop-down: options [{ v, label }]; emits ui-change { name, value: v }. */
export function select(name, value, options, { width, disabled, label } = {}) {
  const cur = options.find((o) => String(o.v) === String(value));
  const opts = esc(JSON.stringify(options));
  return `<div class="select" data-name="${esc(name)}" data-value="${esc(value)}" data-options="${opts}"${width ? ` style="min-width:${width}px"` : ''}><button type="button"${disabled ? ' disabled' : ''}>${esc(label ?? cur?.label ?? value)}</button></div>`;
}

export function badge(text, kind = '') {
  return `<span class="badge ${kind}">${esc(text)}</span>`;
}

export function kbd(text) {
  return `<span class="kbd">${esc(text)}</span>`;
}

/**
 * A setting's row: title, one line of what it does, its marks, its control, and the value
 * recommended for this PC with "Use it". marks: { changed, unsaved, restart }.
 * rec: { label, act, data } or null.
 */
export function row({ key, title, help, tip, marks = {}, control = '', rec }) {
  const m = [
    marks.changed ? '<span class="mark changed" title="Changed from the default"></span>' : '',
    marks.unsaved ? '<span class="mark unsaved">Unsaved</span>' : '',
    marks.restart ? '<span class="mark restart" title="Applies at the next start">Next start</span>' : '',
  ].join('');
  const r = rec
    ? `<div class="row-rec">Recommended: <b>${esc(rec.label)}</b>${link('Use it', { act: rec.act, red: true, data: rec.data })}</div>`
    : '';
  return `<div class="row" data-key="row-${esc(key)}" data-row="${esc(key)}"${tip ? ` title="${esc(tip)}"` : ''}>
    <div><div class="row-title">${esc(title)}${m}</div>${help ? `<div class="row-help">${esc(help)}</div>` : ''}</div>
    <div class="row-ctl">${control}</div>${r}</div>`;
}

/** A glass card. accent: the red bar on its top edge. */
export function card(body, { accent = false, cls = '', key, tight = false } = {}) {
  return `<section class="glass card${accent ? ' accent' : ''}${tight ? ' tight' : ''} ${cls}"${key ? ` data-key="${esc(key)}"` : ''}>${body}</section>`;
}

export function cardHead(title, sub, ic, right = '') {
  return `<div class="card-head">${ic ? `<div class="icon-tile">${icon(ic, 18)}</div>` : ''}<div class="grow"><div class="h2">${esc(title)}</div>${sub ? `<div class="sub">${esc(sub)}</div>` : ''}</div>${right}</div>`;
}

export function infoLine(text, kind = '') {
  return `<div class="info-line ${kind}">${icon(kind ? 'warn' : 'info', 15)}<span>${esc(text)}</span></div>`;
}

/** A collapsible section; its open state is the page's to keep. */
export function fold(id, head, body, open) {
  return `<div class="fold${open ? ' open' : ''}" data-key="fold-${esc(id)}"><button class="fold-head" data-act="fold" data-fold="${esc(id)}"><span class="chev"></span>${head}</button><div class="fold-body"><div>${body}</div></div></div>`;
}

export function skeleton(cards = 3) {
  let s = '<div class="stack">';
  s += '<div class="skel title"></div>';
  for (let i = 0; i < cards; i++) s += `<div class="glass card"><div class="skel line" style="width:30%"></div><div class="skel line" style="width:80%"></div><div class="skel line" style="width:60%"></div></div>`;
  return s + '</div>';
}

// ---- Behaviour --------------------------------------------------------------------------

function emit(el, value) {
  el.dispatchEvent(new CustomEvent('ui-change', { bubbles: true, detail: { name: el.dataset.name, value } }));
}

/** Puts every segmented control's sliding pill under its chosen button. */
export function syncSegs(root = document) {
  for (const s of root.querySelectorAll('.seg')) {
    const on = s.querySelector('button[aria-pressed="true"]');
    const ind = s.querySelector('.seg-ind');
    if (!ind) continue;
    if (!on) {
      ind.style.width = '0px';
      continue;
    }
    const first = !ind.style.width || ind.style.width === '0px';
    if (first) s.classList.add('no-anim');
    ind.style.width = `${on.offsetWidth}px`;
    ind.style.transform = `translateX(${on.offsetLeft}px)`;
    if (first) requestAnimationFrame(() => s.classList.remove('no-anim'));
  }
}

let menu = null;
function closeMenu() {
  if (!menu) return;
  menu.owner.classList.remove('open');
  menu.el.remove();
  menu = null;
}

function openMenu(sel) {
  closeMenu();
  const options = JSON.parse(sel.dataset.options || '[]');
  const r = sel.getBoundingClientRect();
  const el = document.createElement('div');
  el.className = 'select-menu';
  el.style.minWidth = `${r.width}px`;
  el.innerHTML = options
    .map((o) => `<button data-v="${esc(o.v)}" aria-selected="${String(o.v) === sel.dataset.value}">${esc(o.label)}</button>`)
    .join('');
  document.body.appendChild(el);
  const h = el.offsetHeight;
  const below = window.innerHeight - r.bottom - 10;
  el.style.left = `${Math.min(r.left, window.innerWidth - el.offsetWidth - 10)}px`;
  el.style.top = `${below >= h || below > r.top ? r.bottom + 4 : r.top - h - 4}px`;
  sel.classList.add('open');
  menu = { el, owner: sel, hi: options.findIndex((o) => String(o.v) === sel.dataset.value) };
  el.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: 'nearest' });
  el.addEventListener('click', (e) => {
    const b = e.target.closest('button');
    if (!b) return;
    const owner = menu.owner;
    closeMenu();
    if (b.dataset.v !== owner.dataset.value) {
      owner.dataset.value = b.dataset.v;
      owner.querySelector('button').textContent = b.textContent;
      emit(owner, b.dataset.v);
    }
  });
}

/** Wires the components once for the whole document. */
export function installComponents() {
  document.addEventListener('click', (e) => {
    const t = e.target;
    const tg = t.closest('.toggle');
    if (tg && !tg.disabled) {
      const on = tg.getAttribute('aria-checked') !== 'true';
      tg.setAttribute('aria-checked', String(on));
      emit(tg, on);
      return;
    }
    const sb = t.closest('.seg button');
    if (sb) {
      const s = sb.closest('.seg');
      if (sb.getAttribute('aria-pressed') === 'true') return;
      s.querySelectorAll('button').forEach((b) => b.setAttribute('aria-pressed', String(b === sb)));
      syncSegs(s.parentElement);
      emit(s, sb.dataset.v);
      return;
    }
    const sel = t.closest('.select');
    if (sel && !t.closest('.select-menu')) {
      if (menu?.owner === sel) closeMenu();
      else if (!sel.querySelector('button').disabled) openMenu(sel);
      return;
    }
    if (menu && !t.closest('.select-menu')) closeMenu();
  });
  document.addEventListener('keydown', (e) => {
    if (!menu) return;
    const items = Array.from(menu.el.querySelectorAll('button'));
    if (e.key === 'Escape') { closeMenu(); e.stopPropagation(); e.preventDefault(); }
    else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      menu.hi = Math.max(0, Math.min(items.length - 1, menu.hi + (e.key === 'ArrowDown' ? 1 : -1)));
      items.forEach((b, i) => b.classList.toggle('hi', i === menu.hi));
      items[menu.hi]?.scrollIntoView({ block: 'nearest' });
      e.preventDefault(); e.stopPropagation();
    } else if (e.key === 'Enter' && items[menu.hi]) { items[menu.hi].click(); e.preventDefault(); e.stopPropagation(); }
  }, true);
  window.addEventListener('resize', () => { closeMenu(); syncSegs(); });
  document.addEventListener('scroll', closeMenu, true);
}

// ---- Toasts -------------------------------------------------------------------------------

const TOAST_ICON = { ok: 'check', info: 'info', warn: 'warn', attn: 'warn', err: 'warn' };

/** A message at the bottom right: kind ok | info | warn | attn | err (errors stay until closed). */
export function toast(text, kind = 'info') {
  const box = document.getElementById('toasts');
  if (!box) return;
  for (const t of box.children) if (t.dataset.text === text && !t.classList.contains('out')) t.remove();
  const el = document.createElement('div');
  el.className = `glass toast ${kind}`;
  el.dataset.text = text;
  el.innerHTML = `<div class="t-icon">${icon(TOAST_ICON[kind] || 'info', 14)}</div><div class="t-text">${esc(text)}</div><button class="t-x" title="Dismiss">${icon('cross', 13)}</button><div class="t-life"></div>`;
  const go = () => { el.classList.add('out'); setTimeout(() => el.remove(), 360); };
  el.querySelector('.t-x').onclick = go;
  box.appendChild(el);
  while (box.children.length > 4) box.firstChild.remove();
  if (kind !== 'err') {
    const life = Math.min(12000, 5000 + text.length * 40);
    el.style.setProperty('--life', `${life}ms`);
    let left = life;
    let at = Date.now();
    let timer = setTimeout(go, left);
    el.addEventListener('mouseenter', () => { clearTimeout(timer); left -= Date.now() - at; el.querySelector('.t-life').style.animationPlayState = 'paused'; });
    el.addEventListener('mouseleave', () => { at = Date.now(); timer = setTimeout(go, Math.max(800, left)); el.querySelector('.t-life').style.animationPlayState = ''; });
  }
}

// ---- Dialogs ------------------------------------------------------------------------------

/** Asks before something that cannot be undone. Resolves true for yes. */
export function confirmDialog({ title, text, yes = 'OK', no = 'Cancel', danger = false }) {
  return new Promise((resolve) => {
    const s = document.createElement('div');
    s.className = 'scrim';
    s.innerHTML = `<div class="glass dialog card accent"><div class="h2">${esc(title)}</div><div class="lilac">${esc(text)}</div>
      <div class="dialog-foot">${btn(no, { act: 'no' })}${btn(yes, { act: 'yes', kind: danger ? 'danger' : 'slant' })}</div></div>`;
    const done = (v) => { s.remove(); document.removeEventListener('keydown', key, true); resolve(v); };
    const key = (e) => { if (e.key === 'Escape') { e.stopPropagation(); done(false); } if (e.key === 'Enter') { e.stopPropagation(); done(true); } };
    s.addEventListener('click', (e) => {
      const a = e.target.closest('[data-act]')?.dataset.act;
      if (a === 'yes') done(true);
      else if (a === 'no' || e.target === s) done(false);
    });
    document.addEventListener('keydown', key, true);
    document.body.appendChild(s);
    s.querySelector('[data-act="yes"]').focus();
  });
}

/** Copies text to the clipboard. */
export async function copyText(text) {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch {
    const t = document.createElement('textarea');
    t.value = text;
    document.body.appendChild(t);
    t.select();
    const ok = document.execCommand('copy');
    t.remove();
    return ok;
  }
}
