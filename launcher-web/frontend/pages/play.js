// Play: the state at a glance, the first-run steps (or one "You're all set" line once done),
// three figures from the run logs, why these settings, and the launch options.
// Commands: src/commands/play.rs.
import { t, tb } from '../js/i18n.js';
import { sessionReport } from './session-report.js';


// ---- The game's own art (read at run time from the user's game folder: game_art) -----------
// The splash fills the hero banner and, as a small copy blurred beforehand, the page behind the
// cards (#bg .art); the square icon sits beside the game's name. Kept per game: `key` changes
// with the game picked (the shell view's game_art_key, play_view's game.key).
let art = null;
let artKey = null;
let artLoading = null;
let mounted = null;

function loadArt(api, key) {
  if (key == null || (key === artKey && (art || artLoading))) return;
  artKey = key;
  art = null;
  backdrop();
  artLoading = api.invoke('game_art')
    .then((a) => { if (artKey === key) { art = a; backdrop(); if (mounted) showArt(mounted); } })
    .catch(() => {})
    .finally(() => { artLoading = null; });
}

/** The page's backdrop: the blurred copy when there is one (Plain background hides it in CSS). */
function backdrop() {
  const b = document.querySelector('#bg .art');
  const on = !!art?.backdrop;
  if (b && on) b.style.backgroundImage = `url("${art.backdrop}")`;
  document.documentElement.classList.toggle('game-art', on);
}

/** Puts the loaded art into the banner and the icon (they keep it across re-renders: data-keep). */
function showArt(el) {
  if (!art) return;
  const hero = el.querySelector('.hero-art');
  if (hero && !hero.classList.contains('in')) {
    if (art.splash) { hero.style.backgroundImage = `url("${art.splash}")`; hero.classList.remove('skel'); hero.classList.add('in'); }
    else hero.classList.remove('skel');
  }
  const ic = el.querySelector('.game-ic');
  if (ic && !ic.classList.contains('in')) {
    if (art.logo) { ic.style.backgroundImage = `url("${art.logo}")`; ic.classList.remove('skel'); ic.classList.add('in'); }
    else ic.remove();
  }
}

/** The art follows the game picked from the start, on every page. */
export function global(api) {
  api.on('shell', (s) => loadArt(api, s?.game_art_key));
}

export function mount(el, api) {
  mounted = el;
  const { ui, icon } = api;
  const { esc } = ui;
  let v = null;
  let outputOpen = false;
  let fixingNvHeap = false;
  let buildingShaderPack = false;
  let lines = [];
  const report = sessionReport(api);
  let revision = 0;

  const step = (n, title, desc, done, next, action) => `
    <div class="step${done ? ' done' : ''}${next ? ' next' : ''}" data-key="step-${n}">
      <div class="num">${done ? icon('check', 18) : n}</div>
      <div class="grow"><div class="h3">${esc(title)}</div><div class="sub">${esc(desc)}</div></div>
      <div class="hstack">${done ? ui.badge('Done', 'green') : ''}${action}</div>
    </div>`;

  const steps = () => {
    const s = v.steps;
    const a1 = s.found && !s.ready
      ? ui.btn('Check the paths', { act: 'paths' })
      : !s.ready ? ui.btn('Choose game file…', { kind: 'slant', act: 'pick' }) : ui.link('Change', { act: 'pick' });
    const a2 = s.detected || s.fresh === false ? ui.link(t('Quick setup'), { act: 'setup', disabled: v.preparing || v.copying || v.running }) : ui.btn('Detect and save', { kind: 'slant', act: 'detect', disabled: !s.ready || v.preparing || v.copying || v.running });
    return ui.card(`<div class="h2">Get started</div><div class="sub">Three steps, once. Each one says what to do.</div>
      <div class="steps">${step(1, 'Find your game', s.desc1, s.ready, s.next === 0, a1)}
      ${step(2, 'Set up for this PC', 'Saves settings for your graphics card, processor, memory and screen. A fresh setup also does this on first Play.', s.detected, s.next === 1, a2)}
      ${step(3, 'Play', 'Press PLAY or F5. New effects may stutter the first time. Import an earlier cache in Warm-up to get a head start.', s.played, s.next === 2, ui.link(t('Warm-up'), { act: 'warmup' }))}</div>`, { accent: true, key: 'steps' });
  };

  const allSet = () => `<div class="glass all-set" data-key="allset">${icon('check', 18)}<b>You're all set</b><span class="muted">Prepare recorded pipelines before playing, especially after a driver change.</span><span class="spacer"></span>${ui.btn(t('Warm-up'), { act: 'warmup', icon: 'bolt' })}${ui.link(t('Quick setup'), { act: 'setup', disabled: v.preparing || v.copying || v.running, title: t('Tune for this PC') })}</div>`;

  const tile = (ic, label, value, note, dot, title) => `<div class="glass card tight tile" title="${esc(title || '')}">
      <div class="tile-label">${icon(ic, 15)}${esc(label)}</div>
      <div class="tile-value">${dot ? `<span class="dot ${dot}"></span>` : ''}<span data-count="${esc(value)}">${esc(value)}</span>${note ? `<span class="tile-note ${dot === 'err' ? 'err' : ''}">${esc(note)}</span>` : ''}</div></div>`;

  const stats = () => {
    const s = v.stats;
    const last = s.last;
    const warm = !v.preparing && !s.first_start && v.hardware?.cache?.status === 'Warm';
    const blobsNote = warm && v.hardware.cache.compiled_blobs > 0
      ? `${v.hardware.cache.compiled_blobs.toLocaleString()} blobs`
      : '';
    return `<div class="grid3" data-key="stats">
      ${tile('clock', 'Played', s.played, '', null, 'Time in the game, from the run logs the launcher keeps.')}
      ${last ? tile('history', 'Last played', last.value, last.note, last.crash ? 'err' : null, last.hover) : tile('history', 'Last played', 'Never', '', null, '')}
      ${v.preparing ? tile('bolt', 'Pipelines', 'Preparing', '', 'warn', 'Open Warm-up to see progress.') : s.first_start ? tile('bolt', 'Pipelines', 'No recording', '', 'warn', 'Import an earlier cache or play once.') : warm ? tile('bolt', 'Pipelines', 'Warm', blobsNote, 'ok', v.hardware.cache.detail) : tile('bolt', 'Pipelines', 'Recorded', '', 'ok', 'Prepare them for this driver in Warm-up.')}
    </div>`;
  };

  const optItem = (label, primary, secondary, tone = 'ok', extra = '', tip = '', foot = '') => `
    <div class="hw-opt-item"${tip ? ` title="${esc(tip)}"` : ''}>
      <div class="hw-opt-k"><span class="dot ${tone}"></span><span>${esc(label)}</span>${extra}</div>
      <div class="hw-opt-v">${esc(primary)}</div>
      <div class="hw-opt-sub">${esc(secondary)}</div>${foot}
    </div>`;

  const nvHeapBanner = () => {
    const nv = v.hardware?.nv_profile;
    if (!nv?.applicable || (nv.configured !== false && !nv.shader_cache_disabled)) return '';
    const curMb = nv.mb || 512;
    const recMb = nv.recommended_mb || 2048;
    const heapUnconfigured = nv.configured === false;
    const showFix = heapUnconfigured || nv.can_fix === true;
    const fixBtn = showFix
      ? ui.btn(
          fixingNvHeap ? t('Applying…') : t('Fix NVIDIA Profile ({mb} MB + DXCache)', { mb: recMb }),
          {
            kind: 'slant',
            act: 'fix-nvprofile',
            icon: 'bolt',
            disabled: fixingNvHeap || nv.can_fix === false,
            data: { mb: recMb },
            title: nv.command || '',
          },
        )
      : '';
    const copyBtn = nv.command
      ? ui.btn(t('Copy command'), { kind: 'sm ghost', act: 'copy-nvprofile', icon: 'copy', title: nv.command })
      : '';
    const titleText = heapUnconfigured
      ? t('NVIDIA {mb} MiB shader heap limit detected', { mb: curMb })
      : t('NVIDIA global shader cache disabled');
    const subText = heapUnconfigured
      ? t("NVIDIA's default 512 MiB driver shader heap causes 0x887A0005 / 0x887A0006 GPU crashes. Apply the ReVIve driver profile once to set a {mb} MiB shader heap and an isolated unlimited DXCache (asks for Administrator permission).", { mb: recMb })
      : (nv.shader_cache_warning || t('NVIDIA Shader Cache Size is Disabled in NVIDIA Control Panel — every start recompiles shaders from scratch. Apply the ReVIve driver profile for an isolated unlimited DXCache and set Shader Cache Size to Driver Default or 10 GB+.'));
    const extraWarn = heapUnconfigured && nv.shader_cache_disabled
      ? `<div class="sub" style="margin-top:4px">${esc(nv.shader_cache_warning || t('Enable Shader Cache Size in NVIDIA Control Panel, or apply the ReVIve NVIDIA profile for an isolated unlimited DXCache.'))}</div>`
      : '';
    return `<section class="glass card nv-heap-banner" data-key="nv-heap-banner">
      <div class="nv-heap-head">
        <div class="icon-tile warn">${icon('warn', 18)}</div>
        <div class="grow">
          <div class="hstack"><span class="h2">${esc(titleText)}</span>${ui.badge(t('Action advised'), 'yellow')}</div>
          <div class="sub">${esc(subText)}</div>${extraWarn}
        </div>
        <div class="hstack nv-heap-actions">${fixBtn}${copyBtn}</div>
      </div>
    </section>`;
  };

  const shaderPackNudgeBanner = () => {
    const nudge = v.shader_pack_nudge;
    if (!nudge?.show) return '';
    const dxcReady = nudge.dxc_ready !== false;
    const subText = dxcReady
      ? t('AOT DXC Shader Pack not built yet — recorded gameplay shaders are ready to compile with dxc -O3 for lower GPU register pressure and higher FPS.')
      : t('AOT DXC Shader Pack not built yet — recorded gameplay shaders are ready to compile with dxc -O3 for lower GPU register pressure and higher FPS (automatically fetches verified DXC 1.8.2502 first).');
    const buildBtn = ui.btn(
      buildingShaderPack ? t('Starting…') : t('Build shader pack'),
      {
        kind: 'slant',
        act: 'build-shader-pack',
        icon: 'bolt',
        disabled: buildingShaderPack || v.preparing || v.copying || v.running,
        title: dxcReady
          ? t('Compile shader-pack.bin from recorded shaders in Warm-up.')
          : t('Fetches and SHA-256-verifies Microsoft DirectXShaderCompiler v1.8.2502, then builds shader-pack.bin.'),
      },
    );
    return `<section class="glass card nv-heap-banner shader-pack-nudge" data-key="shader-pack-nudge">
      <div class="nv-heap-head">
        <div class="icon-tile warn">${icon('cube', 18)}</div>
        <div class="grow">
          <div class="hstack"><span class="h2">${esc(t('AOT DXC Shader Pack not built yet'))}</span>${ui.badge(t(dxcReady ? 'DXC ready' : 'Action advised'), 'yellow')}</div>
          <div class="sub">${esc(subText)}</div>
        </div>
        <div class="hstack nv-heap-actions">${buildBtn}</div>
      </div>
    </section>`;
  };

  const shaderPackItem = (sp) => {
    if (!sp || typeof sp !== 'object') return '';
    const hasEntries = sp.valid && (!Number.isInteger(sp.entries) || sp.entries > 0);
    const action = !hasEntries && !v.preparing
      ? `<span class="spacer"></span>${ui.link(t('Warm-up'), { act: 'warmup' })}`
      : '';
    if (hasEntries) {
      const n = Number.isInteger(sp.entries) && sp.entries > 0 ? sp.entries : null;
      const primary = n && sp.size_text
        ? t('Ready · {n} shaders ({size})', { n: n.toLocaleString(), size: sp.size_text })
        : sp.size_text
          ? t('Ready · {size}', { size: sp.size_text })
          : t('Ready');
      const sub = sp.dxc_available ? t('shader-pack.bin active · DXC ready') : t('shader-pack.bin active');
      return optItem(t('AOT DXC Shader Pack'), primary, sub, 'ok', action);
    }
    if (sp.present && !sp.valid) {
      return optItem(t('AOT DXC Shader Pack'), t('Rebuild needed'), t('Open Warm-up to replace shader-pack.bin'), 'warn', action);
    }
    const sub = sp.dxc_available
      ? t('Build in Warm-up · DXC ready')
      : t('Build in Warm-up · one-click DXC install available');
    return optItem(t('AOT DXC Shader Pack'), t('Not built yet'), sub, 'warn', action);
  };

  const amdAgsItem = () => {
    if (v.sdk_downloads?.gpu_vendor !== 'amd') return '';
    const agsBundle = (v.sdk_downloads?.bundles || []).find((b) => b.kind === 'ags');
    if (!agsBundle) return '';
    if (agsBundle.installed) {
      return optItem(
        t('AMD GPU Services (AGS)'),
        t('Ready · v6.3.1'),
        t('amd_ags_x64.dll active · native Radeon DX12 device & intrinsics'),
        'ok',
        '',
        agsBundle.active_dir || agsBundle.source || '',
      );
    }
    const sdkJob = v.sdk_downloads?.job;
    const active = !!(sdkJob?.active && sdkJob.kind === 'ags');
    const action = active
      ? `<span class="spacer"></span>${ui.btn(t('Cancel'), { kind: 'sm danger', act: 'sdk-cancel' })}`
      : `<span class="spacer"></span>${ui.btn(t('Install AMD AGS'), {
          kind: 'sm primary',
          act: 'sdk-install',
          disabled: !agsBundle.can_install || !!sdkJob?.active,
          data: { kind: 'ags' },
          title: agsBundle.blocked_reason || agsBundle.source || '',
        })}`;
    const sub = active
      ? (sdkJob.step_label || t('Downloading…'))
      : t('Optional · native Radeon DX12 device & shader intrinsics');
    return optItem(t('AMD GPU Services (AGS)'), t('Optional'), sub, 'ok', action, agsBundle.source || '');
  };

  const hardwareCard = () => {
    const h = v.hardware;
    if (!h) return '';
    const spEmpty = h.shader_pack?.valid && h.shader_pack.entries === 0 && v.shader_pack_nudge?.show;
    const spBad = (h.shader_pack?.present && !h.shader_pack.valid) || spEmpty ? 'warn' : 'ok';
    const allOk = [h.vram_tone, h.upscaler?.tone, h.cache?.tone, spBad, h.nv_profile?.tone, h.power?.tone, h.vram_usage?.tone]
      .every((x) => !x || x === 'ok');
    const headBadge = ui.badge(t(allOk ? 'Ready' : 'Action advised'), allOk ? 'green' : 'yellow');
    const cacheAction = h.cache?.tone !== 'ok' && !v.preparing
      ? `<span class="spacer"></span>${ui.link(t('Warm-up'), { act: 'warmup' })}`
      : '';
    const recMb = h.nv_profile?.recommended_mb || 2048;
    const nvNeedsFix = h.nv_profile?.applicable
      && (h.nv_profile.configured === false || (h.nv_profile.shader_cache_disabled && h.nv_profile.can_fix === true));
    const nvFixInline = nvNeedsFix
      ? ui.btn(fixingNvHeap ? t('Applying…') : t('Fix it'), {
          kind: 'sm primary',
          act: 'fix-nvprofile',
          disabled: fixingNvHeap || h.nv_profile.can_fix === false,
          data: { mb: recMb },
          title: t('Fix NVIDIA Profile ({mb} MB + DXCache)', { mb: recMb }),
        })
      : '';
    const nvCopyInline = h.nv_profile?.command
      ? ui.btn(t('Copy command'), { kind: 'sm ghost', act: 'copy-nvprofile', icon: 'copy', title: h.nv_profile.command })
      : '';
    const nvAction = nvFixInline || nvCopyInline
      ? `<span class="spacer"></span>${nvFixInline}${nvCopyInline}`
      : '';
    const powerAction = h.power?.throttled
      ? `<span class="spacer"></span>${ui.link(t('Power settings'), { act: 'power-settings' })}`
      : '';
    const vramChips = h.vram_usage?.apps?.length
      ? `<div class="hw-vram-chips" data-key="play-vram-apps">${h.vram_usage.apps.map((a) => `<span class="mono hw-vram-chip">${esc(a.name)} · ${esc(a.mb.toLocaleString())} MB</span>`).join('')}</div>`
      : '';
    const cacheOffBanner = h.nv_profile?.shader_cache_disabled
      ? `<div class="seed-banner" data-key="nv-cache-off">${icon('warn', 15)}
          <div class="grow"><b>${esc(t('NVIDIA global shader cache disabled'))}</b>
            <span class="muted"> · ${esc(h.nv_profile.shader_cache_warning || t('Enable Shader Cache Size in NVIDIA Control Panel, or apply the ReVIve NVIDIA profile for an isolated unlimited DXCache.'))}</span></div></div>`
      : '';
    const sd = v.seeds;
    const hasSeeds = sd && (sd.new_pipelines > 0 || sd.waited_pipelines > 0);
    const seedBanner = hasSeeds
      ? `<div class="seed-banner" data-key="play-seeds">${icon('bolt', 15)}
          <div class="grow"><b>${esc(t('Captured pipeline seeds & live stalls'))}</b>
            <span class="muted"> · ${esc(`${sd.new_pipelines.toLocaleString()} new pipelines · ${sd.waited_pipelines.toLocaleString()} stalls > 25 ms${sd.longest_wait_ms ? ` (longest ${sd.longest_wait_ms} ms)` : ''}`)}</span></div>
          ${ui.btn(t('Export in Tools'), { kind: 'sm', act: 'tools-fix' })}</div>`
      : '';
    const upscalerDllKind = h.upscaler?.dll?.includes('nvngx_dlss.dll missing') ? 'dlss'
      : h.upscaler?.dll?.includes('libxess.dll missing') ? 'xess'
        : h.upscaler?.dll?.includes('FidelityFX DLLs missing') ? 'fidelityfx' : null;
    const sdkJob = v.sdk_downloads?.job;
    const sdkBundle = upscalerDllKind
      ? (v.sdk_downloads?.bundles || []).find((b) => b.kind === upscalerDllKind)
      : null;
    const upscalerAction = sdkJob?.active && sdkJob.kind === upscalerDllKind
      ? `<span class="spacer"></span>${ui.btn(t('Cancel'), { kind: 'sm danger', act: 'sdk-cancel' })}`
      : sdkBundle && !sdkBundle.installed
        ? `<span class="spacer"></span>${ui.btn(tb(sdkBundle.install_label || 'Install'), { kind: 'sm primary', act: 'sdk-install', disabled: !sdkBundle.can_install || !!sdkJob?.active, data: { kind: sdkBundle.kind }, title: sdkBundle.blocked_reason || sdkBundle.source || '' })}`
        : '';
    const upscalerSub = sdkJob?.active && sdkJob.kind === upscalerDllKind
      ? (sdkJob.step_label || t('Downloading…'))
      : h.upscaler.dll;
    return ui.card(`${ui.cardHead(t('Effective hardware & optimizations'), t('Detected architecture, active upscaler and cache readiness'), 'gauge', headBadge)}
      <div class="hw-opt-grid">
        ${optItem(t('GPU & architecture'), h.arch_tier, h.gpu_name, 'ok', '', h.driver ? `Driver ${h.driver}` : '')}
        ${optItem(t('VRAM & stream budget'), h.vram, h.vram_budget, h.vram_tone || 'ok')}
        ${optItem(t('Active upscaler'), h.upscaler.active, upscalerSub, h.upscaler.tone || 'ok', upscalerAction, h.upscaler.fg || '')}
        ${optItem(t('Pipeline cache'), h.cache.status, h.cache.detail, h.cache.tone || 'ok', cacheAction)}
        ${shaderPackItem(h.shader_pack)}
        ${amdAgsItem()}
        ${optItem(t('NVIDIA shader heap & DXCache'), h.nv_profile.label, h.nv_profile.detail, h.nv_profile.tone || 'ok', nvAction)}
        ${h.power ? optItem(t('Windows power mode'), h.power.label, h.power.detail, h.power.tone || 'ok', powerAction) : ''}
        ${h.vram_usage ? optItem(t('Pre-flight GPU memory'), h.vram_usage.label, h.vram_usage.detail, h.vram_usage.tone || 'ok', '', '', vramChips) : ''}
      </div>${cacheOffBanner}${seedBanner}`, { accent: true, key: 'hw-ready', cls: 'hw-ready-card' });
  };

  const why = () => {
    const w = v.why;
    const rows = w.rows.map(([what, found, decision, ok]) => `<div class="why-row"><span class="dot ${ok ? 'ok' : 'attn'}"></span><span class="what">${esc(what)}</span><div><div class="found">${esc(found)}</div><div class="lilac">→ ${esc(decision)}</div></div></div>`).join('');
    return ui.card(`${ui.cardHead('Why these settings', `Suggested for this PC · ${w.detected}`, 'scan')}
      <div class="why">${rows}</div>
      <div class="hstack" style="margin-top:14px">${ui.btn(t('Tune for this PC'), { act: 'setup', disabled: v.running || v.preparing || v.copying, title: v.running ? 'Close the game first.' : w.explain })}</div>`, { accent: true, key: 'why' });
  };

  const launch = () => {
    const l = v.launch;
    const consoleRow = ui.row({
      key: 'console', title: 'Console', help: 'Auto picks it from your card\'s memory.', marks: { restart: true },
      control: ui.seg('console', l.console, [{ v: 'auto', label: 'Auto' }, { v: 'series-x', label: 'Series X' }, { v: 'series-s', label: 'Series S' }]),
      rec: l.rec_console ? { label: l.rec_console, act: 'rec', data: { what: 'console', value: l.tuned_console || 'auto' } } : null,
    });
    const capRow = ui.row({
      key: 'cap', title: 'Frame-rate cap', help: 'A steady cap feels smoother than a high one.',
      control: ui.select('frame_rate', l.frame_rate, l.frame_rates, { width: 200 }),
      rec: l.rec_cap ? { label: l.rec_cap, act: 'rec', data: { what: 'frame_rate', value: l.tuned_cap || '60' } } : null,
    });
    const winRow = ui.row({ key: 'window', title: 'Window', help: 'Alt+Enter switches it in the game too.', control: ui.select('window', l.window, l.windows, { width: 200 }) });
    const scRow = ui.row({ key: 'shortcut', title: 'Desktop shortcut', help: 'Starts the game straight away, without this window.', control: ui.btn('Create', { act: 'shortcut', disabled: !l.can_shortcut, title: l.can_shortcut ? '' : 'Find your game first (step 1).' }) });
    return ui.card(`${ui.cardHead('Launch options', 'Used at every start. More in Settings.', 'play')}${consoleRow}${capRow}${winRow}${scRow}`, { accent: true, key: 'launch' });
  };

  const output = () => {
    if (!v.output.lines && !v.output.exit) return '';
    const exit = v.output.exit ? `<span class="${v.output.exit.ok ? 'ok' : 'attn'}">Last exit ${esc(v.output.exit.text)}</span>` : '';
    const log = outputOpen ? `<div class="log selectable" data-keep style="margin-top:10px;max-height:240px"></div>` : '';
    return ui.card(`<div class="hstack">${ui.link(`${outputOpen ? '▾' : '▸'} Game output · ${v.output.lines} lines`, { act: 'output' })}${exit}<span class="spacer"></span>${ui.btn('Copy', { kind: 'sm', act: 'copy-output' })}</div>${log}`, { key: 'output' });
  };

  /** The game's name and folder, its square icon beside them (filled in by showArt). */
  const gameLine = () => {
    const g = v.game;
    if (!g.folder) return ui.infoLine('Your game was not found yet: step 1 below.', 'attn');
    const ic = g.logo ? '<span class="game-ic skel" data-keep></span>' : '';
    return `<div class="hero-game">${ic}<div><div class="game-name">${esc(g.name || 'Your game')}</div><div class="game-path selectable">${esc(g.folder)}</div></div></div>`;
  };

  /** The hero banner (the game's splash, a slate gradient over it), or the plain header. */
  const header = (warn) => v.game.splash
    ? `<section class="hero glass" data-key="hero"><div class="hero-art skel" data-keep></div><div class="hero-shade"></div>
        <div class="hero-body"><h1 class="h1">${esc(v.title)}</h1>${gameLine()}${warn}</div></section>`
    : `<div class="page-head" data-key="head"><div><h1 class="h1">${esc(v.title)}</h1>${v.game.folder ? gameLine() : ui.infoLine('Your game was not found yet: step 1 below.', 'attn')}${warn}</div></div>`;

  const draw = async () => {
    const ticket = ++revision;
    const next = await api.invoke('play_view');
    if (ticket !== revision || mounted !== el) return;
    v = next;
    const warn = v.warnings.map((w) => `<div title="${esc(w.full)}">${ui.infoLine(w.short, 'attn')}</div>`).join('');
    loadArt(api, v.game.key);
    api.render(el, `
      ${header(warn)}
      ${nvHeapBanner()}
      ${shaderPackNudgeBanner()}
      ${v.stats.last?.crash ? ui.card(`<div class="hstack">${icon('warn', 16)}<b>${esc(v.stats.last.hover)}</b><span class="spacer"></span>${ui.btn(t('Review crash and logs'), { act: 'logs' })}</div>`, { key: 'last-crash' }) : ''}
      ${v.setup_done ? allSet() : steps()}
      ${stats()}
      ${hardwareCard()}
      ${!v.running && v.sessions?.length ? '<div data-key="report" data-keep class="session-report"></div>' : ''}
      <div class="grid2 collapse" data-key="cards">${why()}${launch()}</div>
      ${output()}`);
    showArt(el);
    report.show(el.querySelector('.session-report'), v.sessions);
    const log = el.querySelector('.log[data-keep]');
    if (log && outputOpen) {
      lines = await api.invoke('game_output');
      const atEnd = log.scrollTop + log.clientHeight >= log.scrollHeight - 4;
      log.innerHTML = lines.slice(-2000).map((l) => {
        const low = l.toLowerCase();
        const c = /error|panicked|failed/.test(low) ? 'e' : low.includes(' warn') ? 'w' : l.startsWith('>') ? 'c' : '';
        return c ? `<span class="${c}">${esc(l)}</span>` : esc(l);
      }).join('\n');
      if (atEnd) log.scrollTop = log.scrollHeight;
    }
  };

  const act = async (a, d) => {
    switch (a) {
      case 'pick': await api.call('pick_game_exe'); break;
      case 'detect': await api.call('detect_settings'); break;
      case 'warmup': api.go('warmup'); return;
      case 'build-shader-pack': {
        if (buildingShaderPack) return;
        buildingShaderPack = true;
        el.querySelectorAll('[data-act="build-shader-pack"]').forEach((b) => { b.disabled = true; });
        try {
          if (v?.shader_pack_nudge?.dxc_ready === false) {
            await api.call('warmup_install_dxc', { buildAfter: true });
          } else {
            await api.call('warmup_compile_shader_pack');
          }
          api.go('warmup');
          return;
        } finally {
          buildingShaderPack = false;
        }
      }
      case 'setup': api.go('settings', { quick: true }); return;
      case 'report-pin': report.toggleReference(); return;
      case 'retry-report': report.retry(); return;
      case 'paths': api.go('tools', { tab: 'advanced', paths: true }); return;
      case 'tools-fix': api.go('tools', { tab: 'fix' }); return;
      case 'logs': api.go('tools', { tab: 'logs' }); return;
      case 'copy-nvprofile':
        if (v?.hardware?.nv_profile?.command) api.copy(v.hardware.nv_profile.command, 'nv-profile command copied.');
        return;
      case 'fix-nvprofile': {
        if (fixingNvHeap) return;
        const mb = Number(d.mb) || v?.hardware?.nv_profile?.recommended_mb || 2048;
        fixingNvHeap = true;
        el.querySelectorAll('[data-act="fix-nvprofile"]').forEach((b) => { b.disabled = true; });
        try {
          await api.call('fix_nvidia_heap', { mb });
        } finally {
          fixingNvHeap = false;
        }
        break;
      }
      case 'power-settings':
        await api.call('open_power_settings');
        return;
      case 'sdk-install':
        if (d.kind === 'ags') await api.call('set_launch_option', { what: 'sdk_install', value: 'ags' });
        else if (d.kind) await api.call('settings_install_sdk', { kind: d.kind });
        break;
      case 'sdk-cancel':
        if (v?.sdk_downloads?.job?.kind === 'ags') await api.call('set_launch_option', { what: 'sdk_cancel', value: 'ags' });
        else await api.call('settings_cancel_sdk');
        break;
      case 'shortcut': await api.call('create_shortcut'); break;
      case 'rec': await api.call('set_launch_option', { what: d.what, value: d.value }); break;
      case 'output': outputOpen = !outputOpen; break;
      case 'copy-output': api.copy((await api.invoke('game_output')).join('\n'), 'Game output copied.'); return;
      default: return;
    }
    draw();
  };

  const onClick = (e) => {
    const b = e.target.closest('[data-act]');
    if (b && el.contains(b) && !b.disabled) act(b.dataset.act, b.dataset).catch(() => {});
  };
  const onChange = (e) => {
    const { name, value } = e.detail;
    if (name === 'report-session') { report.select(value); return; }
    if (['console', 'frame_rate', 'window'].includes(name)) api.call('set_launch_option', { what: name, value }).then(draw).catch(draw);
  };
  el.addEventListener('click', onClick);
  el.addEventListener('ui-change', onChange);
  draw();
  return { refresh: draw, unmount() { report.show(null); if (mounted === el) mounted = null; } };
}
