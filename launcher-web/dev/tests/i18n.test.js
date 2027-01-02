// Tests of the launcher's language (frontend/js/i18n.js) in a real browser on the mock backend.
// The result is one <pre id="test-results"> that dev/test.ps1 reads. The tests share the browser's
// storage with the other pages' tests: the language is taken out of it again at the end.
import '../mock.js';

const backend = window.__REVIVE_MOCK__;
const invoke = backend.invoke;
const calls = [];
backend.invoke = (cmd, args) => { calls.push([cmd, args]); return invoke(cmd, args); };

const STORE = 'revive.language';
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
const press = (key) => document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
const picker = () => $('#topbar [data-name="language"] > button');
const title = () => $('.cat-title')?.textContent;
async function pick(name) {
  picker().click();
  $$('.select-menu button').find((b) => b.textContent === name).click();
  await until(() => picker().textContent === name, name);
  await sleep(60);
}

const { t, tb, LANGUAGES, localizeSettings, setLanguage } = await import('../../frontend/js/i18n.js');

const tests = {
  'English is the default'() {
    eq(document.documentElement.lang, 'en');
    eq(picker().textContent, 'English');
    eq(picker().getAttribute('aria-label'), 'Launcher language');
    eq($('[data-go="settings"] span').textContent, 'Settings');
  },
  async 'picking a language by keyboard changes the shell and Quick setup, and is kept'() {
    calls.length = 0;
    picker().focus();
    press('ArrowDown'); press('m'); press('Enter');
    await until(() => title() === 'Gyorsbeállítás', 'Quick setup in Hungarian');
    ok(document.activeElement === picker(), 'focus stays on the picker');
    eq(localStorage.getItem(STORE), 'hu');
    eq(document.documentElement.lang, 'hu');
    eq($('[data-go="settings"] span').textContent, 'Beállítások');
    eq($('.play .word').textContent, 'JÁTÉK');
    eq($('[data-win="close"]').getAttribute('aria-label'), 'Bezárás');
    eq($('[data-row="g:resolution"] .row-title').firstChild.textContent, 'Felbontás');
    ok($('.dock .summary').textContent.includes('60 fps korlát'), 'a text the backend builds');
    ok(!calls.some(([c]) => c === 'set_setting'), 'no game setting is touched');
  },
  async 'choices still send the values the backend knows'() {
    calls.length = 0;
    $('[data-row="g:frame_generation"] [data-v="2x"]').click();
    await until(() => calls.some(([c]) => c === 'set_setting'), 'set_setting');
    eq(calls.find(([c]) => c === 'set_setting')[1], { key: 'g:frame_generation', value: '2x' });
    $('.profile').click();
    await until(() => calls.some(([c]) => c === 'apply_profile'), 'apply_profile');
    eq(calls.find(([c]) => c === 'apply_profile')[1], { name: 'Quality' });
  },
  async 'the row in Settings and the one in the top bar are the same choice'() {
    $('[data-key="cat-8"]').click();
    const row = await until(() => $('[data-row="web:language"] .select > button'), 'the row');
    row.click();
    $$('.select-menu button').find((b) => b.textContent === 'Deutsch').click();
    await until(() => title() === 'Launcher & Aussehen', 'German');
    eq(picker().textContent, 'Deutsch');
    eq(localStorage.getItem(STORE), 'de');
  },
  async 'search finds a setting by its translated and its English name'() {
    await pick('Magyar');
    for (const [q, want] of [['felbontas', 'Felbontás'], ['resolution', 'Felbontás']]) {
      $('#topbar .searchbox').click();
      await until(() => $('.palette .item'), 'results');
      const i = $('.palette input');
      i.value = q;
      i.dispatchEvent(new Event('input', { bubbles: true }));
      ok($$('.palette .item .t').slice(0, 3).some((x) => x.textContent === want), q);
      press('Escape');
    }
  },
  async 'an untranslated page stays English and says so'() {
    $('[data-go="help"]').click();
    await until(() => $('.page-help'), 'Help');
    eq($('.page-help').lang, 'en');
    $('[data-go="settings"]').click();
    await until(title, 'Settings');
    eq($('.page-settings').lang, '');
  },
  'a text without a translation, and an unknown language, fall back to English'() {
    eq(t('No such text {n}', { n: 3 }), 'No such text 3');
    eq(tb('Brand new option'), 'Brand new option');
    eq(tb('constructor'), 'constructor');
    eq(tb('Auto (Quality)'), 'Automatikus (Minőség)');
    setLanguage('xx');
    eq([document.documentElement.lang, t('Save')], ['en', 'Save']);
  },
  async 'localizing does not change the view it is given'() {
    setLanguage('de');
    const v = await invoke('settings_view');
    const before = JSON.stringify(v);
    ok(localizeSettings(v).categories[0].name === 'Anzeige', 'translated');
    eq(JSON.stringify(v), before);
  },
  'every table has the same texts, with the same places to fill'() {
    const [, first, ...rest] = LANGUAGES;
    const holes = (s) => (s.match(/\{\w+\}/g) || []).sort();
    for (const l of rest) eq(Object.keys(l.table).sort(), Object.keys(first.table).sort(), l.id);
    for (const l of [first, ...rest]) for (const [k, s] of Object.entries(l.table)) { ok(s, `${l.id}: ${k}`); eq(holes(s), holes(k), `${l.id}: ${k}`); }
  },
  async 'nothing is cut off in the sidebar or the launch bar in any language'() {
    for (const l of LANGUAGES) {
      await pick(l.name);
      for (const b of [...$$('.nav-item'), $('#topbar')]) ok(b.scrollWidth <= b.clientWidth + 1, `${l.id}: ${b.textContent.trim()}`);
      const p = $('.play').getBoundingClientRect(); // its light sweep is wider than the button
      const [a, z] = [$('.play .word').previousElementSibling, $('.play .word').nextElementSibling].map((x) => x.getBoundingClientRect());
      ok(a.left > p.left + 16 && z.right < p.right - 16, `${l.id}: ${$('.play').textContent}`);
    }
  },
};

async function run() {
  location.hash = '#settings';
  await import('../../frontend/js/main.js');
  await until(title, 'the Settings page');
  await until(() => !$('#splash'), 'the splash to go');
  const lines = [];
  let failed = 0;
  for (const [name, f] of Object.entries(tests)) {
    try { await f(); lines.push(`ok    ${name}`); }
    catch (e) { failed++; lines.push(`FAIL  ${name}: ${e.message}`); }
    $('.select-menu')?.remove();
  }
  lines.push(`${failed ? 'FAILED' : 'PASSED'} ${lines.length - failed} of ${lines.length}`);
  return lines;
}

const out = document.createElement('pre');
out.id = 'test-results';
out.textContent = (await run().catch((e) => [`FAIL  start: ${e.message}`, 'FAILED'])).join('\n');
localStorage.removeItem(STORE);
document.body.replaceChildren(out);
