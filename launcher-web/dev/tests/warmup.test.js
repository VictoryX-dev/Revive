// Isolate the page so progress reports can be supplied without waiting on timers.
import mock from '../mock/warmup.js';
import { mount, remainingSeconds } from '../../frontend/pages/warmup.js';
import { morph } from '../../frontend/js/morph.js';
import { icon } from '../../frontend/js/icons.js';
import { language, setLanguage } from '../../frontend/js/i18n.js';
import * as ui from '../../frontend/js/ui.js';

let root;
const $ = (selector) => root.querySelector(selector);
const ok = (value, why) => { if (!value) throw new Error(why); };
const calls = [];
let view;
let replies;
const finished = (phase = 'done') => ({
  ...view, prep: { ...view.prep, phase, available: true, active: false, done: 100, total: 100 },
});
const stats = { elapsed_ms: 72500, loaded: 1234, made: 0, passed: 82, link_hits: 56, link_misses: 3, link_shared: 17 };
const results = () => Object.fromEntries(Array.from(root.querySelectorAll('.prep-results dt'),
  (label) => [label.textContent, label.nextElementSibling.textContent]));
const api = {
  ui, icon, fx: { live: () => false },
  render(el, html) { morph(el, html); ui.syncSegs(el); },
  go(page) { calls.push([page]); },
  invoke: () => replies.warmup_view ? replies.warmup_view() : view,
  call(cmd, args) {
    calls.push([cmd, args]);
    if (replies[cmd]) return replies[cmd](args);
    const response = mock[cmd](args, { emit() {} });
    view = mock.warmup_view();
    return response;
  },
};

const tests = {
  'estimates ignore the initial count, duplicate reports, stalls and restarts'() {
    const samples = [];
    const estimate = (now, done, total = 1000) => remainingSeconds(samples, { active: true, done, total }, now);
    ok(estimate(0, 0, 0) === null && estimate(100, 800) === null, 'reading and first report');
    ok(estimate(300, 802) === null && estimate(1500, 802) === null, 'not enough advances');
    ok(estimate(2100, 820) === 18, '10 jobs per second, 180 remaining');
    ok(estimate(8100, 820) === null && estimate(9000, 825) === null, 'stale pace discarded');
    ok(estimate(10000, 830, 900) === null, 'total changed');
    ok(estimate(11000, 850, 900) === null && estimate(12000, 3, 900) === null, 'counter restarted');
    ok(estimate(14000, 900, 900) === null && !samples.length, 'finished');
  },
  async 'scope survives refresh, locks during preparation and can change on retry'(page) {
    ok($('[data-v="full"][aria-pressed="true"]'), 'full by default');
    $('[data-v="drawn"]').click();
    await page.refresh();
    ok($('[data-v="drawn"][aria-pressed="true"]'), 'chosen scope kept');
    const button = $('[data-act="prepare"]');
    button.focus();
    button.click();
    await page.refresh();
    ok(calls[0][0] === 'prepare_pipelines' && calls[0][1].drawnOnly === true, 'drawn-only request');
    ok($('[data-v="full"]:disabled') && $('[data-act="rebuild"]:disabled'), 'locked while active');
    ok($('.prep-bar.indet:not([aria-valuenow])'), 'no made-up percentage');
    ok(document.activeElement === $('[data-act="cancel-prep"]'), 'focus on Cancel');
    button.click();
    await page.refresh();
    ok(calls[1][0] === 'cancel_preparation' && $('[data-act="prepare"]:enabled'), 'can retry');
    $('[data-v="full"]').click();
    ok($('[role="status"]').textContent.includes('Drawn only'), 'result keeps its original scope');
    button.click();
    await page.refresh();
    ok(calls[2][1].drawnOnly === false, 'explicit full retry');
  },
  async 'Prepare now and later refreshes never request Play'(page) {
    $('[data-act="prepare"]').click();
    await page.refresh();
    ok(!calls[0][1].playAfter && !$('.prep-hint'), 'prepare only by default');
    view = finished();
    await page.refresh();
    ok(calls.length === 1, 'no launch');
  },
  async 'Prepare and play waits for this job to exit and starts once'(page) {
    $('[data-v="drawn"]').click();
    const button = $('[data-act="prepare-play"]');
    button.focus();
    button.click();
    button.click();
    await page.refresh();
    const jobId = view.prep.job_id;
    ok(calls.length === 1 && calls[0][1].playAfter && calls[0][1].drawnOnly, 'one explicit drawn-only request');
    ok($('.prep-hint') && !$('.prep-head').textContent.includes('use other pages'), 'stay on page hint');
    ok(document.activeElement === $('[data-act="cancel-prep"]'), 'focus on Cancel');
    view.prep.done = view.prep.total = 100;
    await page.refresh();
    ok(calls.length === 1, '100% is not an exit');
    view = finished();
    await Promise.all([page.refresh(), page.refresh()]);
    await page.refresh();
    ok(calls.length === 2 && calls[1][0] === 'play_prepared' && calls[1][1].jobId === jobId, 'one start for the accepted job');
  },
  async 'a fast completion with a failed Play command does not retry'(page) {
    replies.prepare_pipelines = () => {
      view = finished();
      view.prep.job_id = 7;
      return { ...view, play_job_id: 7 };
    };
    replies.play_prepared = () => { throw new Error('Could not launch'); };
    $('[data-act="prepare-play"]').click();
    await page.refresh();
    await page.refresh();
    ok(calls.length === 2 && calls[1][1].jobId === 7, 'one launch attempt');
  },
  async 'a refused request cannot adopt a previous success'(page) {
    view = finished();
    view.prep.job_id = 20;
    replies.prepare_pipelines = () => view;
    $('[data-act="prepare-play"]').click();
    await page.refresh();
    replies.prepare_pipelines = () => ({ ...view, play_job_id: 21 });
    $('[data-act="prepare-play"]').click();
    await page.refresh();
    replies.prepare_pipelines = () => ({ ...view, play_job_id: 20 });
    $('[data-act="prepare-play"]').click();
    await page.refresh();
    ok(calls.length === 3 && calls.every(([cmd]) => cmd === 'prepare_pipelines'), 'no new accepted matching job');
  },
  async 'Cancel wins a race with a successful exit'(page) {
    $('[data-act="prepare-play"]').click();
    await page.refresh();
    replies.cancel_preparation = () => { view = finished(); return view; };
    $('[data-act="cancel-prep"]').click();
    await page.refresh();
    ok(calls.length === 2 && calls[1][0] === 'cancel_preparation', 'cancel disarmed Play immediately');
  },
  async 'a stale success cannot outrun a newer refresh'(page) {
    $('[data-act="prepare-play"]').click();
    await page.refresh();
    view = finished();
    const stale = page.refresh();
    view = finished('cancelled');
    await Promise.all([stale, page.refresh()]);
    ok(calls.length === 1, 'superseded result ignored');
  },
  async 'navigation during a delayed start ignores the response before the page unmounts'(page) {
    let accept;
    replies.prepare_pipelines = () => new Promise((resolve) => { accept = resolve; });
    replies.warmup_view = () => ({ ...view, prep: { ...view.prep, phase: 'running', active: true, job_id: 41 } });
    const stale = page.refresh();
    $('[data-act="prepare-play"]').click();
    await stale;
    ok(!$('[data-act="cancel-prep"]'), 'an older refresh cannot replace the pending action');
    root.id = 'page';
    root.classList.add('leave');
    view = finished();
    view.prep.job_id = 42;
    accept({ ...view, play_job_id: 42 });
    await page.refresh();
    ok(calls.length === 1, 'no launch during the router transition');
  },
  async 'leaving the page disarms a late result and a second mount cannot inherit it'(page) {
    $('[data-act="prepare-play"]').click();
    await page.refresh();
    const other = document.createElement('main');
    document.body.appendChild(other);
    const observer = mount(other, api);
    try {
      await observer.refresh();
      ok(!other.querySelector('.prep-hint'), 'observer does not own the job');
      view = finished();
      const pending = page.refresh();
      page.unmount();
      await pending;
      await observer.refresh();
      ok(calls.length === 1, 'neither mount launches');
    } finally { observer.unmount(); }
  },
  async 'processed counts are accessible and distinct from the final prepared count'(page) {
    view.prep = { ...view.prep, phase: 'running', active: true, done: 29, total: 100, message: 'Preparing pipelines…' };
    await page.refresh();
    const bar = $('.prep-bar[role="progressbar"]');
    ok(bar.getAttribute('aria-valuenow') === '29' && bar.getAttribute('aria-valuemax') === '100', 'actual counts');
    ok(bar.getAttribute('aria-valuetext').includes('29%') && !bar.closest('[role="status"]'), 'no live chatter');
    view.prep.done = 100;
    await page.refresh();
    ok($('.prep-bar') && !$('.prep-title.ok'), 'wait for process exit');
    view.prep = { ...view.prep, active: false, phase: 'done', message: '98 pipelines prepared, 2 skipped.' };
    await page.refresh();
    ok(!$('.prep-bar') && $('[role="status"]').textContent.includes('98 pipelines prepared, 2 skipped.'), 'final result');
    ok(!$('.prep-results') && !$('.prep-time'), 'legacy result has no invented statistics');
  },
  async 'successful preparation keeps operation counts separate from processed jobs'(page) {
    $('[data-act="prepare"]').click();
    await page.refresh();
    view = finished();
    Object.assign(view.prep, { stats, message: '100 pipelines prepared.' });
    await page.refresh();
    const counts = results();
    ok($('[role="status"]').textContent.includes('100 pipelines prepared.'), 'independent completion message');
    ok($('.prep-time').textContent === '1 min 13 s', 'measured duration');
    ok(counts['Loaded from cache'] === '1,234' && counts['Built from scratch'] === '0' && counts['Already on disk'] === '82', 'host operations');
    ok(counts.Reused === '73' && counts['Translation attempts'] === '3', 'disk hits plus shared stages, attempts separate');
    ok(!$('.prep-results').textContent.includes('%') && !$('.prep-bar'), 'no inferred rate');
    $('[data-act="prepare"]').click();
    await page.refresh();
    ok(!$('.prep-results') && !$('.prep-time'), 'no stale counts on retry');
  },
  async 'optional counts and malformed reports never produce misleading totals'(page) {
    view = finished();
    view.prep.stats = { ...stats, elapsed_ms: 320, passed: 0, link_hits: 0, link_shared: 0, link_misses: 0 };
    await page.refresh();
    ok($('.prep-time').textContent === '320 ms' && !results()['Already on disk'], 'fast job with no disk skips');
    ok(root.querySelectorAll('.prep-group').length === 1 && !results().Reused, 'no linked stages');
    view.prep.stats = { loaded: 22, link_hits: 5, link_shared: -1, link_misses: 2 };
    await page.refresh();
    ok(!results().Reused && results()['Translation attempts'] === '2', 'incomplete reuse totals withheld');
    for (const bad of [null, {}, { elapsed_ms: 0, loaded: 0, made: 0, passed: 0 },
      { elapsed_ms: -10, loaded: NaN, made: 1.5, passed: '5', link_hits: Number.MAX_SAFE_INTEGER, link_shared: 1, link_misses: -4 }]) {
      view.prep.stats = bad;
      await page.refresh();
      ok(!$('.prep-results') && !$('.prep-time') && $('.prep-title.ok'), 'completion survives an unusable report');
    }
    for (const phase of ['running', 'cancelled', 'error']) {
      Object.assign(view.prep, { stats, phase, active: phase === 'running' });
      await page.refresh();
      ok(!$('.prep-results') && !$('.prep-time'), 'results only after successful exit');
    }
  },
  async 'translated results wrap and use local numeric formats'(page) {
    const before = language();
    root.style.width = '450px';
    view = finished();
    view.prep.stats = { ...stats, elapsed_ms: 1750, made: 32 };
    try {
      for (const [locale, built, reused, time] of [
        ['hu', 'Újonnan létrehozva', 'Újra felhasználva', '1,8 mp'],
        ['de', 'Neu erstellt', 'Wiederverwendet', '1,8 s'],
      ]) {
        setLanguage(locale);
        await page.refresh();
        const summary = $('.prep-results');
        ok(summary.lang === locale && results()[built] === '32' && results()[reused] === '73', locale + ' labels');
        ok($('.prep-time').textContent === time, locale + ' duration');
        ok(summary.scrollWidth <= summary.clientWidth + 1, locale + ' result fits');
      }
    } finally { setLanguage(before); }
  },
  async 'recording-only import displays the selected bytes and never invokes full import'(page) {
    const folder = 'D:\\Earlier';
    const recording = { files: 4, bytes: 248430246, size_text: '248.4 MB' };
    view = { ...view, filled: false, import: { ...view.import, folder, can: true, check: { ok: true, text: folder }, recording } };
    replies.warmup_import_recording = () => view;
    await page.refresh();
    ok($('.recording-note').textContent.includes('4 files · 248.4 MB'), 'size preview');
    const button = $('[data-act="import-recording"]');
    $('#wu-install').value = 'D:\\New selection';
    button.click();
    ok(!calls.length, 'stale selection cannot be imported');
    $('#wu-install').value = folder;
    button.click();
    await page.refresh();
    ok(calls.length === 1 && calls[0][0] === 'warmup_import_recording' && calls[0][1].path === folder, 'explicit recording command');
    view.copying = true;
    await page.refresh();
    ok($('[data-act="import-recording"]:disabled'), 'copy locks quick import');
    view.copying = false;
    view.filled = true;
    await page.refresh();
    ok(!$('[data-act="import-recording"]'), 'no merging with existing recording');
    view.filled = false;
    view.import.recording = { reason: 'Missing <input>' };
    await page.refresh();
    ok(!$('.recording-note') && root.textContent.includes('Missing <input>'), 'escaped problem');
    ok(!$('[data-act="import-recording"]') && $('[data-act="import"]:enabled'), 'full copy available independently');
  },
  async 'full import confirms replacement and refuses a changed destination'(page) {
    const folder = 'D:\\Earlier';
    view = { ...view, import: { ...view.import, folder, can: true, check: { ok: true, text: folder } } };
    const into = view.import.into;
    const click = async () => { $('[data-act="import"]').click(); await page.refresh(); };
    replies.warmup_import = () => view;
    try {
      await page.refresh();
      api.confirm = async ({ text, danger }) => { ok(text.includes(into) && danger, 'shows destination'); return false; };
      await click();
      ok(!calls.length, 'cancel leaves files alone');
      api.confirm = async () => { view.import.into = 'other'; return true; };
      await click();
      ok(!calls.length, 'changed path needs a fresh confirmation');
      api.confirm = async () => true;
      await click();
      ok(calls.length === 1 && calls[0][0] === 'warmup_import' && calls[0][1].path === folder && calls[0][1].destination === 'other', 'confirmed selection');
    } finally { delete api.confirm; }
  },
  async 'empty cache actions only navigate and focus the import form'(page) {
    view.filled = view.prep.available = false;
    await page.refresh();
    ok(!$('[data-act="prepare-play"]'), 'cannot prepare an empty cache');
    $('[data-act="show-import"]').click();
    ok($('.fold.open') && document.activeElement === $('#wu-install'), 'ready to paste an install path');
    $('[data-act="open-play"]').click();
    ok(calls.length === 1 && calls[0][0] === 'play', 'no launch, copy or deletion');
    view.custom = true;
    await page.refresh();
    ok(!$('[data-act="show-import"]'), 'no quick import for custom folders');
  },
  async 'errors allow retry and older backends keep their original commands'(page) {
    delete view.prep.job_id;
    await page.refresh();
    ok(!$('[data-act="prepare-play"]') && $('.prep-scope'), 'older backend supports scope only');
    delete view.prep.drawn_only;
    Object.assign(view.prep, { phase: 'error', message: 'Device <error>' });
    await page.refresh();
    ok(!$('.prep-scope') && $('[role="status"]').textContent.includes('Device <error>'), 'escaped diagnostic');
    $('[data-act="prepare"]:enabled').click();
    await page.refresh();
    ok(calls[0][1] === undefined, 'legacy request has no arguments');
    delete view.prep;
    await page.refresh();
    ok(!$('.prep-head') && $('[data-act="open-cache"]'), 'cache controls without preparation');
  },
  async 'AOT DXC Shader Pack displays Ready status, explanation, and prerequisite hints'(page) {
    const card = $('[data-key="shader-pack"]');
    ok(card && card.textContent.includes('AOT DXC Shader Pack'), 'card heading');
    ok(card.textContent.includes('dxc -O3') && card.textContent.includes('shader-pack.bin') && card.textContent.includes('100% identical visuals'), 'explanation text');
    ok(card.textContent.includes('Ready · 18.4 MB') && card.textContent.includes('342 shaders packed'), 'ready status and size');
    ok($('[data-act="build-pack"]:enabled').textContent.includes('Build shader pack'), 'enabled build button');

    view.shader_pack = {
      ...view.shader_pack,
      present: false, valid: false, bytes: 0, size_text: '0 B', entries: null,
      has_shaders: false, dxc_available: false, runtime_ready: true, available: false,
      blocked: 'No recorded shaders (created-shaders.bin) yet. Play once or import a cache first.',
    };
    await page.refresh();
    ok(card.textContent.includes('DXC missing'), 'dxc missing badge when neither shaders nor dxc present');
    ok($('[data-act="install-dxc"]:enabled'), 'one-click Install DXC offered when dxc missing');
    ok($('[data-key="pack-hint"]').textContent.includes('created-shaders.bin') && $('[data-key="pack-hint"]').textContent.includes('DirectXShaderCompiler v1.8.2502'), 'missing both hint');

    view.shader_pack.has_shaders = true;
    await page.refresh();
    ok(card.textContent.includes('Not built yet') && $('[data-act="install-dxc-build"]:enabled'), 'one-click Install DXC & build offered when shaders exist');
    ok($('[data-key="pack-hint"]').textContent.includes('DirectXShaderCompiler v1.8.2502'), 'one-click dxc & build hint');

    view.shader_pack.has_shaders = false;
    view.shader_pack.dxc_available = true;
    await page.refresh();
    ok(card.textContent.includes('DXC ready') && $('[data-act="build-pack"]:disabled'), 'DXC ready badge and disabled build when shaders missing');
    ok($('[data-key="pack-hint"]').textContent.includes('created-shaders.bin'), 'missing created-shaders.bin hint');

    view.shader_pack = { ...view.shader_pack, has_shaders: true, present: false, valid: false, available: false };
    await page.refresh();
    ok(card.textContent.includes('Not built yet'), 'not built yet badge when dxc and shaders ready');

    view.shader_pack = { ...view.shader_pack, has_shaders: true, present: true, valid: false, available: true, blocked: undefined };
    await page.refresh();
    ok($('[data-act="build-pack"]:enabled'), 'enabled when created-shaders.bin and dxc.exe exist even with invalid old pack');
    ok($('[data-key="pack-hint"].warn').textContent.includes('unrecognised header'), 'invalid pack header warning');
  },
  async 'AOT DXC Shader Pack builds with live progress, locks pipeline prep, cancels, and completes with stats'(page) {
    const button = $('[data-act="build-pack"]');
    button.focus();
    button.click();
    await page.refresh();
    ok(calls.length === 1 && calls[0][0] === 'warmup_compile_shader_pack', 'compile command called');
    ok($('.pack-bar.indet') && $('[data-act="cancel-pack"]'), 'indeterminate progress and cancel button');
    ok(document.activeElement === $('[data-act="cancel-pack"]'), 'focus preserved on cancel');
    ok($('[data-act="prepare"]:disabled') && $('[data-act="rebuild"]:disabled'), 'pipeline prep and cache clear locked while building pack');

    view.shader_pack = { ...view.shader_pack, active: true, phase: 'running', done: 171, total: 342, message: 'Compiling shader pack with DXC…' };
    await page.refresh();
    const bar = $('.pack-bar[role="progressbar"]');
    ok(bar.getAttribute('aria-valuenow') === '171' && bar.getAttribute('aria-valuemax') === '342', 'live progress bar attributes');
    ok($('.pack-count').textContent.includes('171 / 342') && $('.pack-count').textContent.includes('50%'), 'live done/total shader count');

    $('[data-act="cancel-pack"]').click();
    await page.refresh();
    ok(calls[1][0] === 'warmup_cancel_shader_pack', 'cancel pack command called');
    ok($('[data-act="build-pack"]:enabled'), 'can rebuild after cancel');

    $('[data-act="build-pack"]').click();
    await page.refresh();
    view.shader_pack = {
      ...view.shader_pack,
      active: false, phase: 'done', done: 342, total: 342, message: '342 shaders packed.',
      present: true, valid: true, bytes: 18400000, size_text: '18.4 MB', entries: 342,
      stats: { elapsed_ms: 4200, packed: 342, skipped: 118, refused: 3, bytes: 18400000 },
    };
    await page.refresh();
    ok($('.pack-title.ok').textContent.includes('Ready · 18.4 MB'), 'ready size badge after build');
    ok($('.pack-time').textContent === '4.2 s', 'elapsed build duration');
    const packMeta = Object.fromEntries(Array.from(root.querySelectorAll('.pack-results dt'),
      (label) => [label.textContent, label.nextElementSibling.textContent]));
    ok(packMeta.Packed === '342' && packMeta.Skipped === '118' && packMeta.Refused === '3' && packMeta['Pack size'] === '18.4 MB', 'pack stats summary');
  },
  async 'AOT DXC Shader Pack translates cleanly to German and Hungarian'(page) {
    const before = language();
    view.shader_pack = {
      ...view.shader_pack,
      active: false, phase: 'done', done: 120, total: 120, message: '120 shaders packed.',
      present: true, valid: true, bytes: 12500000, size_text: '12.5 MB', entries: 120,
      stats: { elapsed_ms: 2500, packed: 120, skipped: 15, refused: 1, bytes: 12500000 },
    };
    try {
      for (const [locale, title, btnText, packedLabel] of [
        ['de', 'AOT-DXC-Shader-Paket', 'Shader-Paket erstellen', 'Gepackt'],
        ['hu', 'AOT DXC shader-csomag', 'Shader-csomag készítése', 'Csomagolva'],
      ]) {
        setLanguage(locale);
        await page.refresh();
        const card = $('[data-key="shader-pack"]');
        ok(card.textContent.includes(title), `${locale} title`);
        ok($('[data-act="build-pack"]').textContent === btnText, `${locale} button`);
        ok(card.textContent.includes(packedLabel), `${locale} stats label`);
      }
    } finally { setLanguage(before); }
  },
  async 'AOT DXC Shader Pack locks while pipeline prep or game runs and displays errors cleanly'(page) {
    view.prep = { ...view.prep, active: true, phase: 'running', done: 10, total: 100 };
    await page.refresh();
    ok($('[data-act="build-pack"]:disabled'), 'disabled while pipeline prep is active');
    view.prep = { ...view.prep, active: false, phase: 'idle', done: 0, total: 0 };
    view.running = true;
    await page.refresh();
    ok($('[data-act="build-pack"]:disabled'), 'disabled while game is running');
    view.running = false;
    view.shader_pack = {
      ...view.shader_pack,
      active: false, phase: 'error', message: 'DXC exited with error <detail>',
      present: true, valid: true, bytes: 18400000, size_text: '18.4 MB', available: true,
    };
    await page.refresh();
    ok($('.pack-title.err') && $('[data-key="pack-status"]').textContent.includes('DXC exited with error <detail>'), 'escaped error text');
    ok($('[data-key="pack-hint"]').textContent.includes('18.4 MB') && $('[data-act="build-pack"]:enabled'), 'existing pack noted and retry enabled');
  },
};

for (const [name, result] of Object.entries({
  'an error': () => finished('error'),
  'a cancellation': () => finished('cancelled'),
  'a different job': () => { const v = finished(); v.prep.job_id++; return v; },
  'a blocked launch': () => { const v = finished(); v.prep.available = false; return v; },
  'a running game': () => ({ ...finished(), running: true }),
  'a different pipeline folder': () => ({ ...finished(), pipeline_dir: 'different' }),
})) {
  tests[`Prepare and play disarms on ${name}`] = async (page) => {
    $('[data-act="prepare-play"]').click();
    await page.refresh();
    const lateSuccess = finished();
    view = result();
    await page.refresh();
    view = lateSuccess;
    await page.refresh();
    ok(calls.length === 1, 'no launch even after a later success');
  };
}

ui.installComponents();
const idle = mock.warmup_view();
const lines = [];
let failed = 0;
for (const [name, run] of Object.entries(tests)) {
  calls.length = 0;
  replies = { play_prepared: () => view };
  view = { ...idle, prep: { ...idle.prep }, shader_pack: { ...idle.shader_pack } };
  root = document.createElement('main');
  root.className = 'page-warmup';
  document.body.replaceChildren(root);
  const page = mount(root, api);
  try {
    await page.refresh();
    await run(page);
    lines.push(`ok    ${name}`);
  } catch (e) {
    failed++;
    lines.push(`FAIL  ${name}: ${e.message}`);
  } finally {
    mock.cancel_preparation();
    mock.warmup_cancel_shader_pack();
    page.unmount();
  }
}
lines.push(`${failed ? 'FAILED' : 'PASSED'} ${lines.length - failed} of ${lines.length}`);
const out = document.createElement('pre');
out.id = 'test-results';
out.textContent = lines.join('\n');
document.body.replaceChildren(out);
