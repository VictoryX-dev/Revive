// Tests of the launcher's themes (frontend/js/themes.js, css/themes.css) in a real browser on the
// mock backend. The result is one <pre id="test-results"> that dev/test.ps1 reads.
import '../mock.js';

const backend = window.__REVIVE_MOCK__;
const invoke = backend.invoke;
const calls = [];
backend.invoke = (cmd, args) => { calls.push([cmd, args]); return invoke(cmd, args); };

const STORE = 'revive.theme';
localStorage.removeItem(STORE);

const $ = (s) => document.querySelector(s);
const $$ = (s) => Array.from(document.querySelectorAll(s));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const fail = (m) => { throw new Error(m); };
const ok = (v, m) => { if (!v) fail(m); };
const eq = (a, b, m = 'value') => { if (JSON.stringify(a) !== JSON.stringify(b)) fail(`${m}: got ${JSON.stringify(a)}, want ${JSON.stringify(b)}`); };
async function until(f, what) {
  for (let i = 0; i < 150; i++) { const v = f(); if (v) return v; await sleep(20); }
  return fail(`timed out: ${what}`);
}
const { THEMES, setTheme, logo } = await import('../../frontend/js/themes.js');

const token = (name) => getComputedStyle(document.documentElement).getPropertyValue(name).trim();
const channels = (css) => css.match(/[\d.]+/g).slice(0, 3).map(Number);
const hex = (h) => [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16));
const light = (c) => c.map((v) => v / 255).map((v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4)).reduce((s, v, i) => s + v * [0.2126, 0.7152, 0.0722][i], 0);
const contrast = (a, b) => { const [x, y] = [light(a), light(b)].sort((p, q) => q - p); return (x + 0.05) / (y + 0.05); };

/** How many opaque pixels of a picture have each colour. */
async function colours(src) {
  const img = new Image();
  await new Promise((done, failed) => { img.onload = done; img.onerror = failed; img.src = src; });
  const c = document.createElement('canvas');
  c.width = img.naturalWidth;
  c.height = img.naturalHeight;
  const g = c.getContext('2d');
  g.drawImage(img, 0, 0);
  const p = g.getImageData(0, 0, c.width, c.height).data;
  const n = {};
  for (let i = 0; i < p.length; i += 4) {
    if (p[i + 3] !== 255) continue;
    const k = `${p[i]},${p[i + 1]},${p[i + 2]}`;
    n[k] = (n[k] || 0) + 1;
  }
  return n;
}

const FIXED = ['--status-ok', '--status-warn', '--status-attn', '--danger', '--danger-hover', '--danger-surface', '--danger-border', '--ok-rgb', '--warn-rgb', '--attn-rgb', '--danger-rgb'];

const tests = {
  'red is the default'() {
    eq(document.documentElement.dataset.theme, 'red');
    eq(token('--accent'), '#F42A42');
    eq($('.brand .emblem').getAttribute('src'), 'assets/emblem.png');
  },
  async 'the launcher category has a tile per theme, and one click changes colours, logo and icon'() {
    $$('.cats .cat').at(-1).click();
    await until(() => $('.theme-grid'), 'the launcher category');
    eq($$('.theme-tile').map((b) => b.textContent), THEMES.map((x) => x.name));
    calls.length = 0;
    $('.theme-tile[data-id="green"]').click();
    await until(() => $('.theme-tile[data-id="green"]')?.getAttribute('aria-pressed') === 'true', 'the green tile chosen');
    eq($$('.theme-tile[aria-pressed="true"]').length, 1);
    eq(localStorage.getItem(STORE), 'green');
    eq(token('--accent'), '#76B900');
    eq($('.brand .emblem').src, logo('green'));
    eq(calls.find(([c]) => c === 'window_icon')?.[1], { top: [118, 185, 0], bottom: [118, 185, 0] });
    eq(calls.find(([c]) => c === 'launcher_theme')?.[1], { id: 'green' });
    ok(!calls.some(([c]) => c === 'set_setting'), 'no game setting is touched');
  },
  async 'every logo is in its own colours, with no red left'() {
    for (const x of THEMES) {
      const n = await colours(logo(x.id));
      const count = (h) => n[hex(h).join()] || 0;
      if (x.logo[0] === x.logo[1]) ok(count(x.logo[0]) > 20000, `${x.id}: coloured part ${count(x.logo[0])}`);
      ok(count(x.ink) > 20000, `${x.id}: light part ${count(x.ink)}`);
      if (x.id !== 'red') eq(count('#F42A42'), 0, `${x.id}: red pixels`);
    }
  },
  'status, log and notification colours are the same in every theme'() {
    setTheme('red');
    const want = FIXED.map(token);
    ok(want.every(Boolean), 'every one is set');
    const probe = document.createElement('div');
    probe.innerHTML = '<div class="log"><span class="e">e</span><span class="w">w</span></div><span class="badge red">x</span><span class="badge green">x</span><span class="badge yellow">x</span><span class="err">x</span><button class="btn danger">x</button><div class="toast err"><i class="t-icon">x</i></div><div class="toast warn"><i class="t-icon">x</i></div>';
    for (const e of probe.querySelectorAll('*')) e.style.transition = 'none';
    document.body.append(probe);
    const look = () => Array.from(probe.querySelectorAll('.log span, .badge, .err:not(.toast), .btn.danger, .t-icon'))
      .map((e) => { const s = getComputedStyle(e); return e.matches('.t-icon') ? s.backgroundColor : s.color; });
    const first = look();
    eq(first.length, 9);
    for (const x of THEMES) {
      setTheme(x.id);
      eq(FIXED.map(token), want, x.id);
      eq(look(), first, x.id);
    }
    probe.hidden = true;
  },
  'text can be read in every theme'() {
    for (const x of THEMES) {
      setTheme(x.id);
      const bg = hex(token('--bg-canvas'));
      for (const [name, least] of [['--text-primary', 7], ['--text-secondary', 7], ['--text-muted', 4.5], ['--accent', 4.5], ['--danger', 4.5]]) {
        const c = contrast(hex(token(name)), bg);
        ok(c >= least, `${x.id} ${name}: ${c.toFixed(2)}`);
      }
      eq(channels(token('--accent-rgb')), hex(token('--accent')), `${x.id} --accent-rgb`);
      eq(channels(token('--canvas-rgb')), bg, `${x.id} --canvas-rgb`);
      eq(channels(token('--ink-rgb')), hex(token('--text-primary')), `${x.id} --ink-rgb`);
    }
  },
  'an unknown theme is the red'() {
    setTheme('nonsense');
    eq(document.documentElement.dataset.theme, 'red');
  },
};

async function run() {
  location.hash = '#settings';
  await import('../../frontend/js/main.js');
  await until(() => $('.cat-title'), 'the Settings page');
  await until(() => !$('#splash'), 'the splash to go');
  const lines = [];
  let failed = 0;
  for (const [name, f] of Object.entries(tests)) {
    try { await f(); lines.push(`ok    ${name}`); }
    catch (e) { failed++; lines.push(`FAIL  ${name}: ${e.message}`); }
  }
  lines.push(`${failed ? 'FAILED' : 'PASSED'} ${lines.length - failed} of ${lines.length}`);
  return lines;
}

const out = document.createElement('pre');
out.id = 'test-results';
out.textContent = (await run().catch((e) => [`FAIL  start: ${e.message}`, 'FAILED'])).join('\n');
localStorage.removeItem(STORE);
document.body.replaceChildren(out);
