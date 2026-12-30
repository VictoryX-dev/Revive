// Shared components as HTML strings, and their behaviour. Pages build markup with these and
// listen for `ui-change` events ({ name, value } in event.detail) on their container.
import { icon } from './icons.js';
import { t } from './i18n.js';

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
export function btn(label, { kind = '', act, icon: ic, title, disabled, data = {}, cls = '', aria } = {}) {
  const d = Object.fromEntries(Object.entries(data).map(([k, v]) => [`data-${k}`, v]));
  return `<button class="btn ${kind} ${cls}"${attrs({ 'data-act': act, title, disabled, 'aria-label': aria, ...d })}>${ic ? icon(ic, 15) : ''}${esc(label)}</button>`;
}

export function link(label, { act, red, title, disabled, data = {}, aria } = {}) {
  const d = Object.fromEntries(Object.entries(data).map(([k, v]) => [`data-${k}`, v]));
  return `<button class="link${red ? ' red' : ''}"${attrs({ 'data-act': act, title, disabled, 'aria-label': aria, ...d })}>${esc(label)}</button>`;
}

/** An animated on/off switch; emits ui-change { name, value: true|false }. aria: its name for screen readers. */
export function toggle(name, on, { disabled, title, aria } = {}) {
  return `<button class="toggle" role="switch" aria-checked="${!!on}"${attrs({ 'data-name': name, disabled, title, 'aria-label': aria })}></button>`;
}

/** A segmented control: options [{ v, label, title? }]; emits ui-change { name, value: v }.
 *  Left/Right/Home/End move between the choices. aria: the control's name for screen readers. */
export function seg(name, value, options, { disabled, aria } = {}) {
  const b = options
    .map((o) => `<button type="button" data-v="${esc(o.v)}" aria-pressed="${String(o.v) === String(value)}"${attrs({ title: o.title, disabled })}>${esc(o.label)}</button>`)
    .join('');
  return `<div class="seg${disabled ? ' disabled' : ''}" data-name="${esc(name)}" data-key="seg-${esc(name)}" role="group"${attrs({ 'aria-label': aria })}><span class="seg-ind"></span>${b}</div>`;
}

/** A drop-down: options [{ v, label }]; emits ui-change { name, value: v }. label: the text shown
 *  instead of the chosen option's; aria: the control's name for screen readers. */
export function select(name, value, options, { width, disabled, label, aria } = {}) {
  const cur = options.find((o) => String(o.v) === String(value));
  const opts = esc(JSON.stringify(options));
  return `<div class="select" data-name="${esc(name)}" data-value="${esc(value)}" data-options="${opts}"${width ? ` style="min-width:${width}px"` : ''}><button type="button" role="combobox" aria-haspopup="listbox" aria-expanded="false"${attrs({ disabled, 'aria-label': aria })}>${esc(label ?? cur?.label ?? value)}</button></div>`;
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
export function row({ key, title, help, tip, marks = {}, control = '', rec, sub = '' }) {
  const m = [
    marks.changed ? '<span class="mark changed" role="img"' + attrs({ 'aria-label': t('Changed from the default'), title: t('Changed from the default') }) + '></span>' : '',
    marks.unsaved ? `<span class="mark unsaved">${esc(t('Unsaved'))}</span>` : '',
    marks.restart ? `<span class="mark restart" title="${esc(t('Applies at the next start'))}">${esc(t('Next start'))}</span>` : '',
  ].join('');
  const r = rec
    ? `<div class="row-rec">${esc(t('Recommended:'))} <b>${esc(rec.label)}</b>${link(t('Use it'), { act: rec.act, red: true, data: rec.data })}</div>`
    : '';
  return `<div class="row" data-key="row-${esc(key)}" data-row="${esc(key)}" role="group" aria-label="${esc(title)}"${tip ? ` title="${esc(tip)}"` : ''}>
    <div><div class="row-title">${esc(title)}${m}</div>${help ? `<div class="row-help">${esc(help)}</div>` : ''}${sub}</div>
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

/** A collapsible section; its open state is the page's to keep. Closed, its body is inert: Tab skips it. */
export function fold(id, head, body, open) {
  return `<div class="fold${open ? ' open' : ''}" data-key="fold-${esc(id)}"><button class="fold-head" data-act="fold" data-fold="${esc(id)}" aria-expanded="${!!open}"><span class="chev"></span>${head}</button><div class="fold-body"><div${open ? '' : ' inert'}>${body}</div></div></div>`;
}

/** Opens or closes a fold in place, for a page that does not render again on the click. */
export function setFold(el, open) {
  if (!el) return;
  el.classList.toggle('open', open);
  el.querySelector('.fold-head').setAttribute('aria-expanded', String(open));
  el.querySelector('.fold-body > div').toggleAttribute('inert', !open);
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

/** Arrow keys, Home and End within a list of buttons: focuses the next one. True when it handled the key. */
export function moveFocus(e, items, [prev, next]) {
  const at = items.indexOf(document.activeElement);
  if (at < 0) return false;
  const to = { [prev]: at - 1, [next]: at + 1, Home: 0, End: items.length - 1 }[e.key];
  if (to == null) return false;
  e.preventDefault();
  items[Math.max(0, Math.min(items.length - 1, to))].focus();
  return true;
}

let menu = null;
/** Closes the open drop-down, if any: it takes the keys while it is open. */
export function closeMenu() {
  if (!menu) return;
  const b = menu.owner.querySelector('button');
  menu.owner.classList.remove('open');
  b.setAttribute('aria-expanded', 'false');
  b.removeAttribute('aria-controls');
  b.removeAttribute('aria-activedescendant');
  menu.el.remove();
  menu = null;
}

/** Highlights option `i` of the open menu. Focus stays on the drop-down's button. */
function highlight(i) {
  const items = Array.from(menu.el.children);
  menu.hi = Math.max(0, Math.min(items.length - 1, i));
  items.forEach((b, n) => b.classList.toggle('hi', n === menu.hi));
  const on = items[menu.hi];
  if (!on) return;
  const top = on.offsetTop - 5;
  const bot = on.offsetTop + on.offsetHeight + 5 - menu.el.clientHeight;
  if (menu.el.scrollTop > top) menu.el.scrollTop = Math.max(0, top);
  else if (menu.el.scrollTop < bot) menu.el.scrollTop = bot;
  menu.owner.querySelector('button').setAttribute('aria-activedescendant', on.id);
}

function openMenu(sel) {
  closeMenu();
  const options = JSON.parse(sel.dataset.options || '[]');
  const r = sel.getBoundingClientRect();
  const el = document.createElement('div');
  el.className = 'select-menu';
  el.id = 'select-menu';
  el.setAttribute('role', 'listbox');
  el.style.minWidth = `${r.width}px`;
  el.innerHTML = options
    .map((o, i) => `<button type="button" id="select-opt-${i}" role="option" tabindex="-1" data-v="${esc(o.v)}" aria-selected="${String(o.v) === sel.dataset.value}">${esc(o.label)}</button>`)
    .join('');
  document.body.appendChild(el);
  const h = el.offsetHeight;
  const below = window.innerHeight - r.bottom - 10;
  el.style.left = `${Math.min(r.left, window.innerWidth - el.offsetWidth - 10)}px`;
  el.style.top = `${below >= h || below > r.top ? r.bottom + 4 : r.top - h - 4}px`;
  sel.classList.add('open');
  const b = sel.querySelector('button');
  b.setAttribute('aria-expanded', 'true');
  b.setAttribute('aria-controls', el.id);
  menu = { el, owner: sel, top: r.top, hi: 0, typed: '', typedAt: 0 };
  highlight(Math.max(0, options.findIndex((o) => String(o.v) === sel.dataset.value)));
  el.addEventListener('click', (e) => {
    const b = e.target.closest('button');
    if (!b) return;
    const owner = menu.owner;
    closeMenu();
    owner.querySelector('button').focus({ preventScroll: true });
    if (b.dataset.v !== owner.dataset.value) {
      owner.dataset.value = b.dataset.v;
      owner.querySelector('button').textContent = b.textContent;
      emit(owner, b.dataset.v);
    }
  });
}

const typing = () => !!menu.typed && Date.now() - menu.typedAt < 700;

/** Letters typed in an open menu go to the first option that starts with them. */
function typeAhead(ch, items) {
  menu.typed = (typing() ? menu.typed : '') + ch.toLowerCase();
  menu.typedAt = Date.now();
  const i = items.findIndex((b) => b.textContent.toLowerCase().startsWith(menu.typed));
  if (i >= 0) highlight(i);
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
      if (sb.disabled || s.classList.contains('disabled') || sb.getAttribute('aria-pressed') === 'true') return;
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
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    if (!menu) {
      const sel = (e.key === 'ArrowDown' || e.key === 'ArrowUp') && document.activeElement?.closest('.select');
      if (sel) { openMenu(sel); e.preventDefault(); e.stopPropagation(); return; }
      const s = document.activeElement?.closest('.seg');
      if (s && moveFocus(e, Array.from(s.querySelectorAll('button')), ['ArrowLeft', 'ArrowRight'])) e.stopPropagation();
      return;
    }
    const items = Array.from(menu.el.children);
    const to = { ArrowDown: menu.hi + 1, ArrowUp: menu.hi - 1, Home: 0, End: items.length - 1 }[e.key];
    if (e.key === 'Tab') { closeMenu(); return; }
    if (e.key === 'Escape') closeMenu();
    else if (to != null) highlight(to);
    else if (e.key === 'Enter' || (e.key === ' ' && !typing())) items[menu.hi]?.click();
    else if (e.key.length === 1) typeAhead(e.key, items);
    else return;
    e.preventDefault();
    e.stopPropagation();
  }, true);
  window.addEventListener('resize', () => { closeMenu(); syncSegs(); });
  // The page scrolling moves the drop-down away from its menu; the menu's own scrolling does not.
  document.addEventListener('scroll', (e) => {
    if (menu && !menu.el.contains(e.target) && Math.abs(menu.owner.getBoundingClientRect().top - menu.top) > 1) closeMenu();
  }, true);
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
  el.innerHTML = `<div class="t-icon">${icon(TOAST_ICON[kind] || 'info', 14)}</div><div class="t-text">${esc(text)}</div><button class="t-x" title="${esc(t('Dismiss'))}">${icon('cross', 13)}</button><div class="t-life"></div>`;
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
export function confirmDialog({ title, text, yes = 'OK', no = t('Cancel'), danger = false }) {
  return new Promise((resolve) => {
    const from = document.activeElement;
    const s = document.createElement('div');
    s.className = 'scrim';
    s.innerHTML = `<div class="glass dialog card accent" role="alertdialog" aria-modal="true" aria-labelledby="confirm-title" aria-describedby="confirm-text"><div class="h2" id="confirm-title">${esc(title)}</div><div class="lilac" id="confirm-text">${esc(text)}</div>
      <div class="dialog-foot">${btn(no, { act: 'no' })}${btn(yes, { act: 'yes', kind: danger ? 'danger' : 'slant' })}</div></div>`;
    const done = (v) => { s.remove(); document.removeEventListener('keydown', key, true); from?.focus?.({ preventScroll: true }); resolve(v); };
    const key = (e) => {
      const no = s.querySelector('[data-act="no"]');
      const onNo = document.activeElement === no;
      if (e.key === 'Escape') { e.stopPropagation(); done(false); }
      // preventDefault: the key must not also press the button focus goes back to.
      else if (e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); done(!onNo); }
      else if (e.key === 'Tab') { e.preventDefault(); (onNo ? s.querySelector('[data-act="yes"]') : no).focus(); }
    };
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
