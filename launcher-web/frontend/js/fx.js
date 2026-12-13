// The effects: the looping background video, the highlight that follows the pointer over glass,
// the PLAY ripple, counters that count up, and the switch that stops all of it. Everything stops
// (the video paused on its frame, no requestAnimationFrame, CSS animations paused) while the game
// runs, while the window is minimised or not focused, after a while without input, with Reduce
// effects or reduced motion, and the video with Plain background; nothing then costs CPU or GPU.

const root = document.documentElement;
const state = { gameRunning: false, hidden: document.hidden, blurred: !document.hasFocus(), idle: false, reduce: false, plain: false, minimized: false };
let nativeFocus = false; // the window tells focus itself (src/window.rs): the DOM's blur/focus are then ignored
let idleTimer = 0;
const IDLE_MS = 30000;

/** Whether effects are allowed to move right now. */
export function live() {
  return !state.gameRunning && !state.hidden && !state.minimized && !state.blurred && !state.idle && !state.reduce && !matchMedia('(prefers-reduced-motion: reduce)').matches;
}

function apply() {
  const paused = state.gameRunning || state.hidden || state.minimized || state.blurred || state.idle;
  root.classList.toggle('paused', paused);
  video();
}

/** The background video plays only while effects may move; paused it keeps its frame. */
function video() {
  const v = document.querySelector('#bg video');
  if (!v) return;
  if (live() && !state.plain && !root.classList.contains('novideo')) {
    if (v.paused) v.play().catch(() => {});
  } else if (!v.paused) v.pause();
}

export function setPlain(on) { state.plain = !!on; apply(); }
/** From the window (src/window.rs): focus and minimised. */
export function setFocused(on) { nativeFocus = true; state.blurred = !on; apply(); if (on) wakeUp(); }
export function setMinimized(on) { state.minimized = !!on; apply(); }

export function setGameRunning(on) { state.gameRunning = !!on; apply(); }
export function setReduce(on) { state.reduce = !!on; root.classList.toggle('reduce', !!on); apply(); }

/** Wires the background video: the JPEG (its poster) stays when it cannot play. */
export function installVideo() {
  const v = document.querySelector('#bg video');
  if (!v) return;
  const fail = () => { root.classList.add('novideo'); v.removeAttribute('src'); };
  v.addEventListener('error', fail, true);
  v.querySelector('source')?.addEventListener('error', fail);
  v.addEventListener('playing', () => root.classList.add('video-on'), { once: true });
  video();
}

function wakeUp() {
  if (state.idle) { state.idle = false; apply(); }
  clearTimeout(idleTimer);
  idleTimer = setTimeout(() => { state.idle = true; apply(); }, IDLE_MS);
}

// ---- The highlight under the pointer on glass cards and buttons ----------------------------
let lit = null;
let pending = null;
function light() {
  const e = pending;
  pending = null;
  if (!e) return;
  const g = state.reduce ? null : e.target.closest?.('.glass');
  if (lit && lit !== g) lit.classList.remove('lit');
  lit = g;
  if (!g) return;
  const r = g.getBoundingClientRect();
  g.style.setProperty('--mx', `${e.clientX - r.left}px`);
  g.style.setProperty('--my', `${e.clientY - r.top}px`);
  g.classList.add('lit');
}

export function install() {
  document.addEventListener('visibilitychange', () => { state.hidden = document.hidden; apply(); });
  window.addEventListener('blur', () => { if (!nativeFocus) { state.blurred = true; apply(); } });
  window.addEventListener('focus', () => { if (!nativeFocus) { state.blurred = false; apply(); wakeUp(); } });
  for (const ev of ['pointerdown', 'keydown', 'wheel']) window.addEventListener(ev, wakeUp, { passive: true });
  window.addEventListener('pointermove', (e) => {
    wakeUp();
    if (state.reduce) return;
    if (!pending) requestAnimationFrame(light);
    pending = e;
  }, { passive: true });
  document.addEventListener('pointerleave', () => { lit?.classList.remove('lit'); lit = null; });
  // A ripple where a button is pressed (PLAY and the primary buttons).
  document.addEventListener('pointerdown', (e) => {
    const b = e.target.closest('.play, .btn.primary, .btn.slant');
    if (!b || b.disabled || !live()) return;
    const r = b.getBoundingClientRect();
    const d = Math.max(r.width, r.height) * 2.2;
    const s = document.createElement('span');
    s.className = 'ripple';
    s.style.cssText = `width:${d}px;height:${d}px;left:${e.clientX - r.left - d / 2}px;top:${e.clientY - r.top - d / 2}px`;
    b.appendChild(s);
    setTimeout(() => s.remove(), 650);
  });
  apply();
  wakeUp();
}

/** Counts the numbers in `[data-count]` elements up from zero ("20 h 31 min" counts 20 and 31). */
export function countUp(root = document) {
  for (const el of root.querySelectorAll('[data-count]')) {
    const text = el.dataset.count;
    if (el.dataset.counted === text) continue;
    el.dataset.counted = text;
    const parts = text.split(/(\d+)/);
    if (!live() || parts.length < 2) { el.textContent = text; continue; }
    const t0 = performance.now();
    const dur = 900;
    const step = (now) => {
      const k = Math.min(1, (now - t0) / dur);
      const ease = 1 - Math.pow(1 - k, 3);
      el.textContent = parts.map((p, i) => (i % 2 ? String(Math.round(Number(p) * ease)) : p)).join('');
      if (k < 1 && live()) requestAnimationFrame(step);
      else el.textContent = text;
    };
    requestAnimationFrame(step);
  }
}

/** Gives a page's cards their entrance order (the stagger). */
export function stagger(el) {
  let i = 0;
  for (const c of el.children) c.style.setProperty('--i', String(i++));
  el.classList.add('stagger');
  setTimeout(() => el.classList.remove('stagger'), 1400);
}
