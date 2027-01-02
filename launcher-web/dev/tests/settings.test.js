// Tests of the Settings page and the shared controls it uses, in a real browser on the mock
// backend (dev/mock.js). The result is one <pre id="test-results"> that dev/test.ps1 reads.
import '../mock.js';

const backend = window.__REVIVE_MOCK__;
const invoke = backend.invoke;
const calls = [];
let editView = null; // a test's change to the settings view the page gets
backend.invoke = async (cmd, args) => {
  calls.push([cmd, args]);
  const r = await invoke(cmd, args);
  return cmd === 'settings_view' && editView ? editView(structuredClone(r)) : r;
};

const $ = (s) => document.querySelector(s);
const $$ = (s) => Array.from(document.querySelectorAll(s));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const active = () => document.activeElement;
const fail = (m) => { throw new Error(m); };
const ok = (v, m) => { if (!v) fail(m); };
const eq = (a, b, m = 'value') => { if (JSON.stringify(a) !== JSON.stringify(b)) fail(`${m}: got ${JSON.stringify(a)}, want ${JSON.stringify(b)}`); };
async function until(f, what) {
  for (let i = 0; i < 150; i++) { const v = f(); if (v) return v; await sleep(20); }
  return fail(`timed out: ${what}`);
}
const press = (key, on = active()) => {
  const e = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
  on.dispatchEvent(e);
  return e;
};
const sets = () => calls.filter(([c]) => c === 'set_setting').map(([, a]) => [a.key, a.value]);
const title = () => $('.cat-title')?.textContent;
const rowKeys = () => $$('.cat-body [data-row]').map((r) => r.dataset.row);
const openCat = async (name) => {
  const b = $$('.cat').find((x) => x.textContent.startsWith(name)) || fail(`no category ${name}`);
  b.click();
  await until(() => title() === name, name);
};
const refresh = async () => { const { api } = await import('../../frontend/js/main.js'); api.go('help'); await until(() => $('.page-help h1'), 'Help'); api.go('settings'); await until(title, 'Settings'); };

const QUICK = ['g:resolution', 'o:frame_rate', 'g:upscaler', 'g:upscaler_mode', 'g:frame_generation', 'o:perf_overlay'];

const tests = {
  async 'Quick setup shows the frame budget and matches the renderer grid at 4K'() {
    const { quickSummary } = await import('../../frontend/pages/settings.js');
    const rows = Object.entries({ 'g:resolution': '3840x2160', 'g:upscaler': 'fsr', 'g:upscaler_mode': 'performance', 'o:frame_rate': '60' })
      .map(([key, value]) => ({ key, control: { value, options: [{ v: value }] } }));
    eq(quickSummary([{ rows }]), 'Render 1920 × 1088 → 3840 × 2160   ·   60 FPS cap · 16.67 ms per frame');
    eq(quickSummary([{ rows: [rows[0]] }]), 'Output 3840 × 2160');
    eq(quickSummary([{ rows: [] }]), '');
    ok($('[data-key="quick-summary"]').textContent.includes('16.67 ms'), 'live frame budget');
  },
  async 'Quick setup respects the XeSS minimum at 1440p Ultra Performance'() {
    const { quickSummary } = await import('../../frontend/pages/settings.js');
    const summary = (provider, mode) => {
      const rows = Object.entries({ 'g:resolution': '2560x1440', 'g:upscaler': provider, 'g:upscaler_mode': mode })
        .map(([key, value]) => ({ key, control: { value, options: [{ v: value }] } }));
      return quickSummary([{ rows }]);
    };
    eq(summary('xess', 'ultra performance'), 'Render 864 × 480 → 2560 × 1440');
    eq(summary('fsr', 'ultra performance'), 'Render 848 × 480 → 2560 × 1440');
    eq(summary('xess', 'native'), 'Native 2560 × 1440');
  },
  async 'Fixes & tweaks sits above Launcher & look, warns, and each fix is a switch'() {
    await openCat('Fixes & tweaks');
    const names = $$('.cat').map((x) => x.textContent);
    ok(names.at(-2).startsWith('Fixes & tweaks') && names.at(-1).startsWith('Launcher & look'), names.join());
    ok($('.saves-card .info-line.attn').textContent.includes('Back up your saves'), 'the risk');
    eq($$('.cat-body [data-row^="s:fix_"]').length, 21);
    ok($$('.cat-body [data-row^="s:fix_"] .toggle').every((x) => x.getAttribute('aria-checked') === 'false'), 'all off');
    calls.length = 0;
    $('[data-row="s:fix_lost_lines"] .toggle').click();
    await until(() => sets().length, 'set_setting');
    eq(sets(), [['s:fix_lost_lines', '1']]);
    await until(() => $('[data-row="s:fix_lost_lines"] .toggle').getAttribute('aria-checked') === 'true', 'on');
    $('[data-row="s:fix_lost_lines"] .toggle').click();
    await until(() => sets().length === 2, 'set_setting');
    eq(sets()[1], ['s:fix_lost_lines', '0']);
  },
  async 'restoring saves asks before anything is replaced'() {
    await openCat('Fixes & tweaks');
    const { api } = await import('../../frontend/js/main.js');
    const ask = api.confirm;
    const done = () => calls.filter(([c]) => c === 'saves_restore_zip').map(([, a]) => a.path);
    try {
      for (const yes of [false, true]) {
        calls.length = 0;
        let asked = null;
        api.confirm = async (x) => { ok(!done().length, 'asked first'); asked = x; return yes; };
        $('[data-act="saves-restore"]').click();
        await until(() => asked, 'the question');
        ok(asked.danger && asked.text.includes('SaveGameBackup-') && asked.text.includes('62'), asked.text);
        await sleep(60);
        eq(done().length, yes ? 1 : 0, yes ? 'after yes' : 'after no');
      }
      calls.length = 0;
      $('[data-act="saves-backup"]').click();
      await until(() => calls.some(([c]) => c === 'saves_backup_zip'), 'saves_backup_zip');
    } finally { api.confirm = ask; }
    await openCat('Quick setup');
  },
  async 'Settings opens on Quick setup with the backend\'s rows, grouped by category'() {
    eq(title(), 'Quick setup');
    eq(rowKeys(), QUICK);
    eq($$('.quick-group .h3').map((h) => h.textContent), ['Display', 'Upscaling & frames', 'Performance overlay']);
    eq($('.cat[aria-current]').dataset.key, 'cat-quick');
    ok($('[data-row="g:upscaler_mode"] .row-rec'), 'the recommended value is shown');
  },
  async 'a change in Quick setup is the same set_setting, and shows in the category'() {
    calls.length = 0;
    $('[data-row="g:frame_generation"] [data-v="2x"]').click();
    await until(() => $('[data-row="g:frame_generation"] .mark.unsaved'), 'the Unsaved mark');
    eq(sets(), [['g:frame_generation', '2x']]);
    await openCat('Upscaling & frames');
    eq($('[data-row="g:frame_generation"] [aria-pressed="true"]').dataset.v, '2x');
  },
  async 'Quick setup shows only what the backend sends, and the in-game menu\'s own option beside the launcher\'s'() {
    editView = (v) => {
      v.categories[1].main = v.categories[1].main.filter((r) => !r.key.startsWith('g:'));
      const cap = v.categories[0].main.find((r) => r.key === 'o:frame_rate');
      v.categories[0].main.push({ ...cap, key: 'g:frame_rate', title: 'Game cap' });
      return v;
    };
    await openCat('Display');
    await openCat('Quick setup');
    eq(rowKeys(), ['g:resolution', 'o:frame_rate', 'g:frame_rate', 'o:perf_overlay']);
    ok(!$$('.quick-group .h3').some((h) => h.textContent.startsWith('Upscaling')), 'no empty group');
  },
  async 'without any of its rows there is no Quick setup'() {
    editView = (v) => { v.categories.forEach((c) => { c.main = c.main.filter((r) => /stretch|intro/.test(r.key)); c.more = []; }); return v; };
    await openCat('Launcher & look');
    ok(!$('[data-key="cat-quick"]'), 'no entry');
    editView = null;
    await openCat('Display');
    ok($('[data-key="cat-quick"]'), 'back again');
  },
  async '"All options" opens the category and keeps the keyboard there'() {
    await openCat('Quick setup');
    const l = $('.quick-group .link');
    l.focus();
    l.click();
    await until(() => active().dataset.key === 'cat-0', 'focus on Display');
    eq(title(), 'Display');
  },
  async 'arrow keys move in the category list'() {
    $('[data-key="cat-quick"]').focus();
    ok(press('ArrowDown').defaultPrevented, 'handled');
    eq(active().dataset.key, 'cat-0');
    press('End'); eq(active().dataset.key, 'cat-8');
    press('ArrowDown'); eq(active().dataset.key, 'cat-8');
    press('Home'); eq(active().dataset.key, 'cat-quick');
  },
  async 'arrow keys move in a segmented control without changing it'() {
    await openCat('Upscaling & frames');
    calls.length = 0;
    const b = $$('[data-row="g:upscaler"] .seg button');
    b[0].focus();
    press('ArrowRight'); ok(active() === b[1], 'second choice');
    press('End'); ok(active() === b.at(-1), 'last choice');
    await sleep(60);
    eq(sets(), []);
  },
  async 'a drop-down works by keyboard: open, move, choose, focus stays'() {
    await openCat('Display');
    calls.length = 0;
    const b = $('[data-row="g:resolution"] .select > button');
    b.focus();
    press('ArrowDown');
    eq(b.getAttribute('aria-expanded'), 'true');
    eq($(`#${b.getAttribute('aria-activedescendant')}`).textContent, 'Auto (screen)', 'the current choice first');
    press('ArrowDown');
    ok($('.select-menu .hi').textContent === '1920x1080', 'highlight moved');
    press('3'); eq($('.select-menu .hi').textContent, '3840x2160', 'typed');
    press('Enter');
    await until(() => sets().length, 'set_setting');
    eq(sets(), [['g:resolution', '3840x2160']]);
    ok(!$('.select-menu'), 'closed');
    await sleep(80);
    ok(active() === $('[data-row="g:resolution"] .select > button'), 'focus on the drop-down');
    eq(active().getAttribute('aria-expanded'), 'false');
    press('ArrowDown'); press('Escape');
    ok(!$('.select-menu'), 'Escape closes');
    press('ArrowDown'); ok(!press('Tab').defaultPrevented && !$('.select-menu'), 'Tab closes and moves on');
  },
  async 'a long drop-down stays open while it scrolls to the highlight'() {
    editView = (v) => { v.categories[0].main[1].control.options = Array.from({ length: 60 }, (_, i) => ({ v: `r${i}`, label: `Size ${i}` })); return v; };
    await openCat('Quick setup');
    $('[data-row="g:resolution"] .select > button').focus();
    press('ArrowDown'); press('End');
    await sleep(120);
    ok($('.select-menu'), 'still open');
    ok($('.select-menu').scrollTop > 0, 'scrolled');
    eq($('.select-menu .hi').textContent, 'Size 59');
    press('Escape');
    editView = null;
  },
  async 'closed "More options" cannot take the focus; open, it can'() {
    await openCat('Display');
    const head = $('.fold-head');
    const inside = () => $('.fold-body button, .fold-body input');
    eq(head.getAttribute('aria-expanded'), 'false');
    inside().focus(); ok(active() !== inside(), 'skipped while closed');
    head.click();
    await until(() => $('.fold-head').getAttribute('aria-expanded') === 'true', 'open');
    inside().focus(); ok(active() === inside(), 'reachable while open');
  },
  async 'every control has a name, a slider says its value'() {
    for (const name of ['Quick setup', ...$$('.cat').slice(1).map((b) => b.querySelector('span').textContent)]) {
      await openCat(name);
      const bare = $$('.cat-body :is(input, .toggle, .seg, .select > button)').filter((c) => !c.getAttribute('aria-label'));
      eq(bare.map((c) => c.outerHTML.slice(0, 80)), [], name);
    }
    await openCat('Upscaling & frames');
    const r = $('input[type=range]');
    r.value = 3;
    r.dispatchEvent(new Event('input', { bubbles: true }));
    eq(r.getAttribute('aria-valuetext'), '0.4');
  },
  async '"Use it" leaves the keyboard on the row\'s control'() {
    await openCat('Quick setup');
    editView = (v) => { if (sets().some(([k]) => k === 'g:upscaler_mode')) v.categories[1].main[1].rec = null; return v; };
    calls.length = 0;
    const l = $('[data-row="g:upscaler_mode"] .row-rec button');
    l.focus(); l.click();
    await until(() => active() === $('[data-row="g:upscaler_mode"] .select > button'), 'focus on the drop-down');
    eq(sets(), [['g:upscaler_mode', 'quality']]);
    editView = null;
  },
  async 'moving a HUD widget keeps the focus on it'() {
    let list = ['a', 'b', 'c'];
    editView = (v) => {
      const s = sets().at(-1);
      if (s?.[0] === 'h:hud_widgets') list = s[1].split(',');
      v.hud.rows.push({ key: 'h:hud_widgets', title: 'Widgets', help: '', marks: {}, core: false, kind: 'widgets', custom: true, missing: [], presets: [], list: list.map((k) => ({ key: k, name: k.toUpperCase() })) });
      v.hud.custom = true;
      return v;
    };
    calls.length = 0;
    await openCat('Performance overlay');
    const up = $('[aria-label="Up: C"]');
    up.focus(); up.click();
    await until(() => list.join() === 'a,c,b' && $$('.w-item .grow')[1].textContent === 'C', 'C in the middle');
    await until(() => active().getAttribute('aria-label') === 'Up: C', 'still on Up');
    active().click();
    await until(() => active().getAttribute('aria-label') === 'Down: C', 'on Down once Up is disabled');
    editView = null;
  },
  async 'the palette finds Quick setup and a setting, and focuses the setting'() {
    await openCat('Controls');
    const find = async (q) => {
      $('#topbar .searchbox').click();
      await until(() => $('.palette .item'), 'results');
      const i = $('.palette input');
      i.value = q;
      i.dispatchEvent(new Event('input', { bubbles: true }));
      eq($(`#${i.getAttribute('aria-activedescendant')}`).getAttribute('aria-selected'), 'true');
      press('Enter');
    };
    await find('quick setup');
    await until(() => title() === 'Quick setup', 'Quick setup');
    await find('v-sync');
    await until(() => active()?.closest('[data-row="g:sync_interval"]'), 'focus on V-Sync');
    eq(title(), 'Display');
  },
  async 'Enter on Cancel cancels "Reset all"'() {
    calls.length = 0;
    const reset = $('[data-act="reset"]');
    const ask = async () => { reset.focus(); reset.click(); await until(() => $('[role="alertdialog"]'), 'the dialog'); };
    await ask();
    for (const key of ['k', 'f']) {
      active().dispatchEvent(new KeyboardEvent('keydown', { key, ctrlKey: true, bubbles: true, cancelable: true }));
      ok(!$('.palette'), 'a confirmation must stay the only open dialog');
    }
    press('Tab'); eq(active().dataset.act, 'no');
    press('Enter');
    await sleep(80);
    ok(!$('.scrim') && !calls.some(([c]) => c === 'reset_all_settings'), 'nothing reset');
    ok(active() === reset, 'focus back on the button');
    await ask();
    press('Enter');
    await until(() => calls.some(([c]) => c === 'reset_all_settings'), 'Enter on Reset resets');
  },
  async 'DualSense speaker Auto, 50% and Mute are distinct and leave vibration unchanged'() {
    await openCat('Controls');
    calls.length = 0;
    const key = 's:ds_speaker_volume';
    const speaker = () => $('[data-row="s:ds_speaker_volume"] [role="combobox"]');
    const reset = () => $('[data-act="rec"][data-key="s:ds_speaker_volume"][data-value="auto"]');
    eq(speaker().textContent, 'Auto');
    ok(!reset(), 'already automatic');
    speaker().focus();
    press('ArrowDown');
    eq($$('.select-menu [role="option"]').map((o) => o.dataset.v),
      ['auto', '0', '10', '20', '30', '40', '50', '60', '70', '80', '90', '100']);
    press('5');
    eq($('.select-menu .hi').textContent, '50%');
    press('Enter');
    await until(() => speaker()?.textContent === '50%' && reset(), 'explicit 50% with Auto reset');
    await refresh();
    eq(speaker().textContent, '50%', 'explicit half volume survives redraw');
    reset().focus();
    reset().click();
    await until(() => speaker()?.textContent === 'Auto' && !reset(), 'Auto restored');
    ok(active() === speaker(), 'reset keeps focus on the speaker control');
    speaker().click();
    $('.select-menu [data-v="0"]').click();
    await until(() => speaker()?.textContent === 'Mute' && reset(), 'mute with Auto reset');
    press('ArrowLeft', speaker());
    eq(speaker().textContent, 'Mute');
    speaker().click();
    $('.select-menu [data-v="auto"]').click();
    await until(() => speaker()?.textContent === 'Auto' && !reset(), 'Auto from menu');
    eq(sets(), [[key, '50'], [key, 'auto'], [key, '0'], [key, 'auto']]);
  },
  async 'the category stays chosen after leaving the page'() {
    await openCat('Controls');
    await refresh();
    eq(title(), 'Controls');
  },
  async 'Ctrl+K over an open drop-down closes it, and the palette gets the keys'() {
    await openCat('Display');
    calls.length = 0;
    const b = $('[data-row="g:resolution"] .select > button');
    b.focus();
    press('ArrowDown');
    ok($('.select-menu'), 'the drop-down is open');
    b.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true, cancelable: true }));
    await until(() => $('.palette .item'), 'results');
    ok(!$('.select-menu'), 'the drop-down closed');
    eq(b.getAttribute('aria-expanded'), 'false');
    const i = $('.palette input');
    ok(active() === i, 'focus in the search field');
    eq(i.getAttribute('aria-activedescendant'), 'palette-0');
    press('ArrowDown');
    eq(i.getAttribute('aria-activedescendant'), 'palette-1');
    ok(!press('a').defaultPrevented, 'letters go to the search field');
    press('Escape');
    ok(!$('.palette'), 'Escape closes the palette');
    ok(active() === b, 'focus back on the drop-down');
    eq(sets(), []);
  },
  async 'a disabled segmented control takes neither the focus nor a change'() {
    const ui = await import('../../frontend/js/ui.js');
    const host = document.createElement('div');
    document.body.appendChild(host);
    try {
      const options = [{ v: 'a', label: 'A' }, { v: 'b', label: 'B' }];
      let changes = 0;
      host.addEventListener('ui-change', () => changes++);
      host.innerHTML = ui.seg('test', 'a', options, { disabled: true });
      const [a, b] = host.querySelectorAll('button');
      a.focus(); ok(active() !== a, 'not focusable');
      b.click();
      b.dispatchEvent(new MouseEvent('click', { bubbles: true }));
      eq([a, b].map((x) => x.getAttribute('aria-pressed')), ['true', 'false']);
      eq(changes, 0, 'changes while disabled');
      host.innerHTML = ui.seg('test', 'a', options);
      host.querySelectorAll('button')[1].click();
      eq(changes, 1, 'changes while enabled');
    } finally { host.remove(); }
  },
  async 'Native profiles respect overrides and missing provider DLLs'() {
    editView = (v) => ({ ...v, provider_ready: false });
    await openCat('Display');
    await openCat('Quick setup');
    ok($('.native-choices button')?.disabled, 'missing provider blocks native AA');
    ok(!$('[data-key="quick-summary"]').textContent.includes('Native '), 'no native claim');
    editView = (v) => ({ ...v, native_controls: false });
    await openCat('Display');
    await openCat('Quick setup');
    ok(!$('.native-choices'), 'overrides hide the controls');
    editView = null;
    await openCat('Display');
  },
  async 'Native profiles keep the FPS cap and AA provider and never save automatically'() {
    await openCat('Quick setup');
    $('[data-row="g:frame_generation"] [data-v="2x"]').click();
    await until(() => $('[data-row="g:frame_generation"] [aria-pressed="true"]')?.dataset.v === '2x', 'FG starts active');
    calls.length = 0;
    for (const [id, size] of [['1440p', '2560 × 1440'], ['2160p', '3840 × 2160']]) {
      const b = $('.native-choices [data-name="native-' + id + '"]');
      ok(b && !b.disabled, 'can pick ' + id);
      b.click();
      await until(() => $('[data-key="quick-summary"]').textContent.includes('Native ' + size), 'native resolution');
      ok($('[data-key="quick-summary"]').textContent.includes('60 FPS cap'), 'cap unchanged');
      eq($('[data-row="g:frame_generation"] [aria-pressed="true"]').dataset.v, 'off');
      eq($('[data-row="g:upscaler"] [aria-pressed="true"]').dataset.v, 'fsr');
    }
    ok(!calls.some(([cmd]) => cmd === 'save_settings'), 'changes stay pending');
  },
  async 'The mock 1440p tune and dock agree on native rendering without generated frames'() {
    await invoke('set_setting', { key: 'g:resolution', value: '2560x1440' });
    await invoke('set_setting', { key: 'g:upscaler_mode', value: 'balanced' });
    await invoke('set_setting', { key: 'g:frame_generation', value: '2x' });
    await invoke('save_settings');
    const before = await invoke('settings_view');
    ok(!before.tune.lower_scale && !before.tune.blocked, '1440p keeps native scale');
    await invoke('apply_profile', { name: 'auto-tune' });
    const after = await invoke('shell_view');
    ok(after.summary.includes('FSR Native') && !after.summary.includes('frame generation 2x'), 'native dock');
    eq(after.unsaved, 0);
  },
  async 'Tune saves its preview without saving unrelated edits'() {
    await invoke('set_setting', { key: 'g:resolution', value: '3840x2160' });
    await invoke('set_setting', { key: 'g:upscaler_mode', value: 'native' });
    await invoke('set_setting', { key: 'g:frame_generation', value: '2x' });
    await invoke('set_setting', { key: 'o:frame_rate', value: '120' });
    await invoke('revert_settings'); // the mock keeps the values, as if they were saved
    await invoke('set_setting', { key: 'g:upscaler_sharpening', value: '0.6' });
    await openCat('Display');
    await openCat('Quick setup');
    const parts = $$('.tune-part').map((p) => p.textContent);
    eq(parts.length, 2);
    ok(parts[0].includes('Launcher settings') && parts[0].includes('60 fps') && !parts[0].includes('Balanced'), 'launcher options');
    ok(parts[1].includes('Game settings') && parts[1].includes('Native →') && parts[1].includes('Balanced'), 'game settings');
    ok($('.tune .info-line').textContent.includes('below the output resolution'), 'the lower scale is said');
    ok($('.tune-why li'), 'the reasons');
    ok($('.native-choices button'), 'the Native buttons stay');
    calls.length = 0;
    const b = $('.tune [data-name="auto-tune"]');
    b.focus(); b.click();
    await until(() => !document.querySelector('.tune-changes'), 'tuned settings');
    eq(calls.filter(([c]) => c === 'apply_profile').map(([, a]) => a), [{ name: 'auto-tune' }]);
    ok(!calls.some(([c]) => c === 'save_settings'), 'no unrelated edits saved');
    ok(!$('[data-row="g:upscaler_mode"] .mark.unsaved') && !$('[data-row="o:frame_rate"] .mark.unsaved'), 'both types of tuned options were saved');
    ok($('[data-key="quick-summary"]').textContent.includes('60 FPS cap'), 'the cap');
    ok(!$('.tune-changes') && $('.tune [data-name="auto-tune"]').disabled, 'nothing left to change');
    await openCat('Upscaling & frames');
    ok(document.querySelector('[data-row="g:upscaler_sharpening"] .mark.unsaved'), 'unrelated edit remains unsaved');
    eq(document.querySelector('[data-row="g:upscaler_sharpening"] input').getAttribute('aria-valuetext'), '0.6', 'an unrelated edit');
  },
  async 'Tune does not replace a different unsaved change'() {
    await openCat('Quick setup');
    $('[data-row="g:frame_generation"] [data-v="2x"]').click();
    await until(() => $('[data-key="tune-status"]').textContent.includes('unsaved changes first: Frame generation'), 'the reason');
    ok($('.tune [data-name="auto-tune"]').disabled, 'blocked');
    eq($('[data-row="g:frame_generation"] [aria-pressed="true"]').dataset.v, '2x');
  },
  async 'Play routes a GPU failure to the report without silently applying a fix'() {
    const { api } = await import('../../frontend/js/main.js');
    const old = backend.invoke;
    calls.length = 0;
    backend.invoke = async (cmd, args) => {
      const view = await old(cmd, args);
      if (cmd === 'play_view') view.stats.last = { crash: true, hover: 'Host GPU failure', value: '25 min ago', note: 'crashed' };
      return view;
    };
    try {
      api.go('play');
      const btn = await until(() => $('[data-key="last-crash"] [data-act="logs"]'), 'report shortcut');
      btn.click();
      const card = await until(() => $('.tl-crash'), 'report card');
      ok(card.textContent.includes('0x887A0005') && card.textContent.includes('0x887A0006'), 'both codes');
      ok(card.querySelector('[data-act="crash-fix"]'), 'diagnostics action available');
      ok(!calls.some(([cmd]) => cmd === 'tools_crash_fix_on' || cmd === 'tools_zip_report'), 'no automatic actions');
    } finally { backend.invoke = old; }
  },
  async 'Play opens Warm-up, preparation reports progress and cancellation allows a retry'() {
    const { api } = await import('../../frontend/js/main.js');
    api.go('play');
    (await until(() => document.querySelector('[data-act="warmup"]'), 'Warm-up shortcut')).click();
    const prepare = () => document.querySelector('[data-act="prepare"]:not(:disabled)');
    (await until(prepare, 'Prepare now')).click();
    const cancel = await until(() => document.querySelector('[data-act="cancel-prep"]'), 'Cancel preparation');
    ok(document.querySelector('.prep-bar[role="progressbar"]'), 'progress indicator');
    ok(document.querySelector('[data-act="rebuild"]:disabled'), 'cache protected');
    cancel.click();
    await until(() => document.querySelector('.prep-title')?.textContent.includes('cancelled'), 'cancelled status');
    ok(prepare(), 'preparation can be retried');
    eq(calls.filter(([cmd]) => cmd === 'prepare_pipelines' || cmd === 'cancel_preparation').map(([cmd]) => cmd),
      ['prepare_pipelines', 'cancel_preparation']);
    ok(!calls.some(([cmd]) => cmd === 'warmup_rebuild'), 'never clears the cache');
  },
  async 'Upscaling & frames links FSR Ray Regeneration to FidelityFX 2.4.0 and DLSS 4 Transformer RR to DLSS 4 SDK readiness'() {
    const { api } = await import('../../frontend/js/main.js');
    api.go('settings');
    await until(title, 'Settings');
    await openCat('Upscaling & frames');

    // Default AMD view: FSR Ray Regeneration shown with FidelityFX 2.4.0 ready badge & SDK description.
    const ffxCard = $('[data-key="sdk-item-fidelityfx"]');
    ok(ffxCard && ffxCard.textContent.includes('FSR 4 / 3.1 + Frame Generation + Ray Regeneration'), 'FidelityFX 2.4.0 features include Ray Regeneration');
    const ffxRow = $('[data-row="g:ray_regeneration"]');
    ok(ffxRow && ffxRow.textContent.includes('FSR Ray Regeneration'), 'FSR Ray Regeneration row rendered on AMD');
    ok(ffxRow.textContent.includes('FidelityFX 2.4.0 ready') && ffxRow.textContent.includes('amd_fidelityfx_denoiser_dx12.dll'), 'row shows denoiser DLL readiness');
    ok(!$('[data-row="g:ray_reconstruction"]'), 'DLSS Ray Reconstruction hidden on AMD by default');

    // Missing denoiser DLL exposes 1-click Install FidelityFX directly on the row.
    editView = (v) => {
      const ffx = v.sdk_downloads.bundles.find((b) => b.kind === 'fidelityfx');
      ffx.installed = false;
      ffx.partial = true;
      ffx.missing_dlls = ['amd_fidelityfx_denoiser_dx12.dll'];
      const row = v.categories[1].main.find((r) => r.key === 'g:ray_regeneration');
      row.sdk.ready = false;
      return v;
    };
    await openCat('Display');
    await openCat('Upscaling & frames');
    calls.length = 0;
    const installFfxLink = $('[data-key="row-sdk-g:ray_regeneration"] [data-act="sdk-install"][data-kind="fidelityfx"]');
    ok(installFfxLink && installFfxLink.textContent === 'Install FidelityFX', 'row links directly to 1-click Install FidelityFX');
    installFfxLink.click();
    await until(() => sets().some(([k, val]) => k === 'sdk:install' && val === 'fidelityfx'), 'clicking row link triggers FidelityFX 2.4.0 install');

    // NVIDIA RTX view: DLSS 4 Transformer Ray Reconstruction shown with nvngx_dlssd.dll readiness link.
    editView = (v) => {
      v.sdk_downloads.gpu_vendor = 'nvidia';
      const dlss = v.sdk_downloads.bundles.find((b) => b.kind === 'dlss');
      dlss.relevant = true;
      dlss.recommended = true;
      dlss.installed = false;
      v.categories[1].main = v.categories[1].main
        .filter((r) => r.key !== 'g:ray_regeneration')
        .concat([{
          key: 'g:ray_reconstruction',
          title: 'DLSS Ray Reconstruction',
          help: 'Uses DLSS 4 Transformer Ray Reconstruction on ray-traced reflections instead of DLSS SR (needs dlss\\nvngx_dlssd.dll). NVIDIA RTX only.',
          tip: 'DLSS 4 Transformer Ray Reconstruction',
          marks: { changed: false, unsaved: false, restart: false },
          control: { type: 'seg', value: 'default', options: [{ v: 'default', label: 'Auto' }, { v: 'off', label: 'Off' }, { v: 'on', label: 'On' }] },
          rec: null,
          sdk: { kind: 'dlss', name: 'DLSS 4', dll: 'nvngx_dlssd.dll', ready: false },
        }]);
      return v;
    };
    await openCat('Display');
    await openCat('Upscaling & frames');
    const dlssRow = $('[data-row="g:ray_reconstruction"]');
    ok(dlssRow && dlssRow.textContent.includes('DLSS 4 Transformer Ray Reconstruction'), 'NVIDIA row shows DLSS 4 Transformer Ray Reconstruction');
    ok(!$('[data-row="g:ray_regeneration"]'), 'FSR Ray Regeneration hidden on NVIDIA');
    calls.length = 0;
    const installDlssLink = $('[data-key="row-sdk-g:ray_reconstruction"] [data-act="sdk-install"][data-kind="dlss"]');
    ok(installDlssLink && installDlssLink.textContent === 'Install DLSS 4', 'NVIDIA row links to 1-click Install DLSS 4');
    installDlssLink.click();
    await until(() => sets().some(([k, val]) => k === 'sdk:install' && val === 'dlss'), 'clicking row link triggers DLSS 4 install');
    editView = null;
  },
  async 'the frame generation unlock asks before it downloads'() {
    calls.length = 0;
    await openCat('Display');
    await openCat('Upscaling & frames');
    ok(!$('[data-key="sdk-item-fg-unlock"]'), 'not offered unless the backend lists it');
    editView = (v) => {
      v.sdk_downloads.bundles.push({
        kind: 'fg-unlock', name: 'MFG Unlocker', version: 'v1.8.2', features: 'Unofficial mod',
        install_label: 'Install MFG Unlocker', upscaler: true, relevant: true, installed: false, can_install: true,
        confirm: { title: 'Install the unlock?', text: 'An unofficial mod.', yes: 'Download and install' },
      });
      return v;
    };
    const install = async (answer) => {
      await openCat('Display');
      await openCat('Upscaling & frames');
      (await until(() => $('[data-key="sdk-item-fg-unlock"] [data-act="sdk-install"]'), 'Install')).click();
      const box = await until(() => document.querySelector('[role="alertdialog"]'), 'the question');
      ok(box.textContent.includes('An unofficial mod.'), 'says what it is');
      box.querySelector(`[data-act="${answer}"]`).click();
      await until(() => !document.querySelector('[role="alertdialog"]'), 'the question goes');
    };
    await install('no');
    await sleep(100);
    ok(!sets().some(([k]) => k === 'sdk:install'), 'nothing is downloaded without a yes');
    await install('yes');
    await until(() => sets().some(([k, val]) => k === 'sdk:install' && val === 'fg-unlock'), 'downloads after a yes');
    editView = null;
  },
  async 'mesh draws and native TAA change only their own startup setting'() {
    calls.length = 0;
    for (const [category, key, values, choice] of [
      ['Performance', 's:mesh_count', ['auto', 'off', 'heap', 'all'], 'heap'],
      ['Upscaling & frames', 's:native_taa', ['off', 'on'], 'on'],
    ]) {
      await openCat(category);
      const row = `.fold-body [data-row="${key}"]`;
      const head = $(row).closest('.fold-body').parentElement.querySelector('.fold-head');
      if (head.getAttribute('aria-expanded') === 'false') head.click();
      await until(() => $(row).closest('.fold-body').inert === false, 'more options');
      eq($$(`${row} [data-v]`).map(b => b.dataset.v), values);
      eq($(`${row} [aria-pressed="true"]`).dataset.v, values[0]);
      $(`${row} [data-v="${choice}"]`).click();
      await until(() => $(`${row} .mark.unsaved`), key);
    }
    eq(sets(), [['s:mesh_count', 'heap'], ['s:native_taa', 'on']]);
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
    editView = null;
    $('.select-menu')?.remove();
    $('.scrim')?.remove();
  }
  lines.push(`${failed ? 'FAILED' : 'PASSED'} ${lines.length - failed} of ${lines.length}`);
  return lines;
}

const out = document.createElement('pre');
out.id = 'test-results';
out.textContent = (await run().catch((e) => [`FAIL  start: ${e.message}`, 'FAILED'])).join('\n');
document.body.replaceChildren(out);
