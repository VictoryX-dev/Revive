// Tools: Fix problems, Crashes & logs, Saves, This PC and Advanced (app/pages.rs's tools page).
// Commands: src/commands/tools.rs. The tab, the open folds, the log's filter and the variables'
// filter are this page's own state; everything else comes from tools_view.
import { t, tb } from '../js/i18n.js';

const TABS = [
  { id: 'fix', name: 'Fix problems' },
  { id: 'logs', name: 'Crashes & logs' },
  { id: 'saves', name: 'Saves' },
  { id: 'pc', name: 'This PC' },
  { id: 'advanced', name: 'Advanced' },
];

/** egui's `--tab` words (and the palette's) to a tab. */
const WORDS = { tools: 'fix', problems: 'fix', fix: 'fix', logs: 'logs', saves: 'saves', hardware: 'pc', pc: 'pc', advanced: 'advanced' };

const LOG_LH = 18; // a log line's height in px (tools.css .tl-log)

export function mount(el, api, opts = {}) {
  const { ui, icon } = api;
  const { esc } = ui;
  // `?tools=<tab>` in the address: the browser preview's way to open a tab (the app has none).
  let tab = WORDS[opts.tab] || WORDS[new URLSearchParams(location.search).get('tools')] || 'fix';
  let v = null;
  let drawnTab = null;
  const folds = new Set();
  let revealPaths = !!opts.paths;
  if (revealPaths) { tab = 'advanced'; folds.add('paths'); }
  // Crashes & logs: the run shown, its lines, the filter and the level (0 all, 1 warnings, 2 errors).
  const log = { path: null, file: '', lines: [], levels: [], shown: [], filter: '', level: 0, loading: false, max: 5000, stick: true };
  // Advanced: the variables' filter and their groups' open state (null: as by default).
  let varFilter = '';
  const varOpen = new Map();
  let extraTimer = 0;
  let filterTimer = 0;
  let fixingNvHeap = false;

  // ---- Small pieces ------------------------------------------------------------------------
  const kv = (rows) => `<div class="tl-kv">${rows.map(([k, val, cls]) => `<span class="k">${esc(k)}</span><span class="v ${cls || ''}">${esc(val)}</span>`).join('')}</div>`;
  const foldCard = (id, title, summary, sumKind, body, { cls = '' } = {}) =>
    `<section class="glass card tl-fold ${cls}" data-key="foldcard-${id}">${ui.fold(id, `<span class="h3">${esc(title)}</span><span class="spacer"></span><span class="tl-sum ${sumKind || ''}">${esc(summary)}</span>`, body, folds.has(id))}</section>`;

  const nvHeapBanner = (nv) => {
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
    return `<section class="glass card tl-nv-banner" data-key="nv-heap-banner">
      <div class="tl-nv-head">
        <div class="icon-tile warn">${icon('warn', 18)}</div>
        <div class="grow">
          <div class="hstack"><span class="h2">${esc(titleText)}</span>${ui.badge(t('Action advised'), 'yellow')}</div>
          <div class="sub">${esc(subText)}</div>${extraWarn}
        </div>
        <div class="hstack">${fixBtn}${copyBtn}</div>
      </div>
    </section>`;
  };

  // ---- Header and tabs ---------------------------------------------------------------------
  const head = () => {
    const crash = v.crashed && tab !== 'logs'
      ? `<div class="tl-crashline" data-key="crashline">${icon('warn', 15)}<span>The last run ended in a crash.</span>${ui.link('See what happened', { act: 'tab', red: true, data: { tab: 'logs' } })}</div>`
      : '';
    return `<div class="page-head" data-key="head"><div><h1 class="h1">Tools</h1>
      ${ui.infoLine('Fixes, crash reports and logs, your saves, this PC\'s details and the advanced options.')}${crash}</div></div>`;
  };

  const tabs = () => {
    const b = TABS.map((t) => {
      let extra = '';
      if (t.id === 'fix' && v.fixes_on > 0) extra = `<span class="tl-count">${v.fixes_on}</span>`;
      if (t.id === 'logs' && v.crashed) extra = '<span class="tl-dot" title="The last run crashed"></span>';
      if (t.id === 'advanced') extra = '<span class="tl-adv-tag">for testing</span>';
      return `<button role="tab" class="tl-tab${t.id === tab ? ' on' : ''}${t.id === 'advanced' ? ' adv' : ''}" aria-selected="${t.id === tab}" data-act="tab" data-tab="${t.id}">${esc(t.name)}${extra}</button>`;
    }).join('');
    return `<div class="tl-tabs" role="tablist" data-key="tabs">${b}<span class="tl-ind"></span></div>`;
  };

  // ---- Fix problems ------------------------------------------------------------------------
  const fixRow = (f) => ui.row({
    key: `fix-${f.key}`,
    title: f.symptom,
    help: f.help,
    tip: `Runtime variable: ${f.env}`,
    marks: { changed: f.value !== '', restart: true },
    control: ui.seg(`fix:${f.key}`, f.value, f.options),
  });

  const seedsCard = (sd) => {
    if (!sd) return '';
    const active = sd.new_pipelines > 0 || sd.waited_pipelines > 0;
    const sub = [sd.run_file, sd.ago].filter(Boolean).join(' · ');
    if (!active) {
      return ui.card(`<div class="hstack tl-seed-clean"><span class="dot ok"></span>
        <div class="grow"><b>${esc(t('Captured pipeline seeds & live stalls'))}</b>
          <div class="sub">0 new pipelines · 0 stalls &gt; 25 ms in the latest session${sub ? ` (${esc(sub)})` : ''}</div></div></div>`, { key: 'fix-seeds' });
    }
    const chips = (sd.samples || []).slice(0, 4).map((s) =>
      `<span class="mono tl-seed-chip" title="${esc(s.pso)}">${esc(s.pso.slice(0, 12))}… · ${esc(String(s.ms))} ms</span>`).join('');
    return ui.card(`${ui.cardHead(t('Captured pipeline seeds & live stalls'), sub, 'flame', ui.badge(`${sd.new_pipelines + sd.waited_pipelines} captured`, 'yellow'))}
      <div class="tl-seed-figs">
        <div><div class="v">${esc(sd.new_pipelines.toLocaleString())}</div><div class="k">new_pipelines</div></div>
        <div><div class="v">${esc(sd.waited_pipelines.toLocaleString())}</div><div class="k">waited_pipelines (&gt; 25 ms)</div></div>
        <div><div class="v">${esc(sd.longest_wait_ms ? `${sd.longest_wait_ms.toLocaleString()} ms` : '—')}</div><div class="k">longest live PSO wait</div></div>
      </div>
      ${chips ? `<div class="tl-seed-chips">${chips}</div>` : ''}
      <div class="muted tl-para">Your latest session discovered new pipelines or hit unrecorded &gt; 25 ms PSO waits. Prepare them locally in Warm-up, or export a report zip so the new pipeline seeds can be bundled.</div>
      <div class="hstack">${ui.btn(t('Open Warm-up'), { act: 'go-warmup', icon: 'bolt' })}
        ${ui.btn('Zip logs for a report', { kind: 'primary', act: 'zip', icon: 'download' })}</div>`, { accent: true, key: 'fix-seeds' });
  };

  const fixTab = () => {
    const x = v.fix;
    const nvWarn = nvHeapBanner(x.optimizations?.nv_profile);
    const seeds = seedsCard(x.seeds);
    const common = ui.card(`${ui.cardHead('What goes wrong?', 'Turn on the fix for what you see. Each says what it changes; all can be undone.', 'bolt')}
      <div class="tl-rows">${x.common.map(fixRow).join('')}</div>`, { accent: true, key: 'fix-common' });
    const expert = foldCard('expert', 'Expert fixes', x.expert_on > 0 ? `${x.expert_on} on` : 'Only when support asks for them', x.expert_on > 0 ? 'warn' : '',
      `<div class="tl-rows">${x.expert.map(fixRow).join('')}</div>`);
    const foot = `<div class="hstack" data-key="fix-foot">
      ${ui.btn('Turn every fix off', { kind: 'danger', act: 'fixes-off', disabled: v.fixes_on === 0, title: v.fixes_on === 0 ? 'No fix is on.' : 'Every fix back to its default.' })}
      ${ui.btn('Zip logs for a report', { act: 'zip', icon: 'download', title: 'One zip with the newest logs and your settings, your Windows user and PC names taken out.' })}</div>`;
    return nvWarn + seeds + common + expert + foot;
  };

  // ---- Crashes & logs ----------------------------------------------------------------------
  const crashCard = (c) => {
    const fix = c.fix
      ? `<div class="tl-crash-fix"><b>GPU diagnostics (DRED)</b> ${c.fix.on ? '<span class="ok">Enabled</span>' : ui.link('Enable for next start', { act: 'crash-fix', red: true })}<div class="muted">Recording can slow the game. Turn it off in Fix problems after collecting the report.</div></div>`
      : '';
    return `<section class="glass card tl-crash" data-key="crash">
      <div class="hstack"><span class="h2">The game closed unexpectedly</span>${ui.badge('Crash', 'red')}<span class="spacer"></span><span class="muted">${esc(c.ago)} · ${esc(c.duration)} in</span></div>
      <div class="lilac tl-crash-end">${esc(c.end)}</div>
      ${c.guidance ? `<div class="tl-para">${esc(c.guidance)}</div>` : ''}${fix}
      <div class="hstack" style="margin-top:14px">${ui.btn('Make a crash report', { kind: 'slant', act: 'zip', icon: 'download', title: 'Zips the newest logs and your settings (your Windows user and PC names taken out) and shows the zip. Nothing is sent by itself.' })}
      ${ui.link('Ask for help in the community', { act: 'community' })}</div></section>`;
  };

  const runRow = (r) => `<button class="tl-run${r.path === log.path ? ' sel' : ''} ${r.end}" data-act="run" data-path="${esc(r.path)}" data-key="run-${esc(r.file)}" title="${esc(r.file)}">
      <span class="t">${esc(r.ago)}</span><span class="s">${esc(r.end_label)}${r.duration ? ` · ${esc(r.duration)}` : ''}</span></button>`;

  const logsTab = () => {
    const x = v.logs;
    let s = x.crash ? crashCard(x.crash) : '';
    if (!x.runs.length) {
      return s + ui.card(`${ui.cardHead('No runs yet', 'Each start from this launcher writes a log here. Press Play to make the first one.', 'history')}`, { key: 'noruns' });
    }
    const levels = ui.seg('log-level', log.level, [{ v: 0, label: 'All' }, { v: 1, label: 'Warnings' }, { v: 2, label: 'Errors' }]);
    const count = log.loading ? 'Reading…' : `${log.shown.length.toLocaleString()} of ${log.lines.length.toLocaleString()} lines${log.lines.length >= log.max ? ` (the newest ${log.max.toLocaleString()})` : ''}`;
    s += `<div class="tl-logs" data-key="logs">
      <section class="glass card tl-runs" data-key="runs"><div class="h3">Runs</div><div class="sub">${x.runs.length} kept in the logs folder</div>
        <div class="tl-runlist">${x.runs.map(runRow).join('')}</div></section>
      <section class="glass card tl-viewer" data-key="viewer">
        <div class="tl-vhead"><div class="grow"><div class="h3 mono-name">${esc(log.file)}</div><div class="sub" data-key="logcount">${esc(count)}</div></div>
          <label class="tl-search">${icon('search', 14)}<input class="field" data-key="logfilter" data-name="log-filter" placeholder="Filter lines…" value="${esc(log.filter)}" spellcheck="false"></label>${levels}</div>
        <div class="log tl-log selectable" data-keep data-key="logview" tabindex="0"><div class="tl-log-sizer"></div><div class="tl-log-rows"></div></div>
        <div class="hstack" style="margin-top:12px">${ui.btn('Open logs folder', { act: 'open', icon: 'folder', data: { which: 'logs' } })}
          ${ui.btn('Zip logs for a report', { act: 'zip', icon: 'download', title: 'Your Windows user and PC names are taken out.' })}
          ${ui.btn('Copy launch info', { kind: 'ghost', act: 'copy-launch', icon: 'copy', title: 'The start\'s variables and command, for a report.' })}</div></section></div>`;
    return s;
  };

  // The log view draws only the lines in sight (a long log stays fast).
  const lineCls = (i) => {
    const l = log.lines[i];
    if (log.levels[i] === 2) return 'e';
    if (log.levels[i] === 1) return 'w';
    return l.startsWith('>') ? 'c' : '';
  };
  function paintLog() {
    const box = el.querySelector('.tl-log');
    if (!box) return;
    const n = log.shown.length;
    box.querySelector('.tl-log-sizer').style.height = `${Math.max(n * LOG_LH, 1)}px`;
    const rows = box.querySelector('.tl-log-rows');
    if (!n) {
      rows.style.transform = 'translateY(0)';
      rows.innerHTML = `<div class="tl-empty">${log.loading ? '' : log.lines.length ? 'No line matches.' : 'This log is empty.'}</div>`;
      return;
    }
    const top = box.scrollTop;
    const from = Math.max(0, Math.floor(top / LOG_LH) - 20);
    const to = Math.min(n, Math.ceil((top + box.clientHeight) / LOG_LH) + 20);
    if (box.dataset.from === String(from) && box.dataset.to === String(to) && box.dataset.gen === String(log.gen)) return;
    box.dataset.from = from; box.dataset.to = to; box.dataset.gen = log.gen;
    rows.style.transform = `translateY(${from * LOG_LH}px)`;
    let h = '';
    for (let k = from; k < to; k++) {
      const i = log.shown[k];
      const c = lineCls(i);
      h += `<div${c ? ` class="${c}"` : ''}>${esc(log.lines[i]) || ' '}</div>`;
    }
    rows.innerHTML = h;
  }
  function filterLog() {
    const q = log.filter.trim().toLowerCase();
    const shown = [];
    for (let i = 0; i < log.lines.length; i++) {
      if (log.level === 1 && log.levels[i] < 1) continue;
      if (log.level === 2 && log.levels[i] < 2) continue;
      if (q && !log.lines[i].toLowerCase().includes(q)) continue;
      shown.push(i);
    }
    log.shown = shown;
    log.gen = (log.gen || 0) + 1;
  }
  function wireLog() {
    const box = el.querySelector('.tl-log');
    if (!box || box.dataset.wired) return;
    box.dataset.wired = '1';
    let raf = 0;
    box.addEventListener('scroll', () => {
      log.stick = box.scrollTop + box.clientHeight >= box.scrollHeight - LOG_LH * 2;
      if (!raf) raf = requestAnimationFrame(() => { raf = 0; paintLog(); });
    }, { passive: true });
  }
  function afterLog(scrollEnd) {
    wireLog();
    const box = el.querySelector('.tl-log');
    if (!box) return;
    delete box.dataset.gen;
    box.querySelector('.tl-log-sizer').style.height = `${Math.max(log.shown.length * LOG_LH, 1)}px`;
    if (scrollEnd || log.stick) box.scrollTop = box.scrollHeight;
    paintLog();
    const c = el.querySelector('[data-key="logcount"]');
    if (c) c.textContent = `${log.shown.length.toLocaleString()} of ${log.lines.length.toLocaleString()} lines${log.lines.length >= log.max ? ` (the newest ${log.max.toLocaleString()})` : ''}`;
  }
  async function pickRun(path) {
    log.path = path;
    log.loading = true;
    try {
      const r = await api.invoke('tools_log', { path });
      if (log.path !== path) return;
      Object.assign(log, { file: r.file, lines: r.lines, levels: r.levels, max: r.max, stick: true });
    } catch (e) {
      api.toast(String(e?.message ?? e), 'err');
      Object.assign(log, { file: '', lines: [], levels: [] });
    }
    log.loading = false;
    filterLog();
    render();
    afterLog(true);
  }

  // ---- Saves -------------------------------------------------------------------------------
  const savesTab = () => {
    const x = v.saves;
    const entries = x.entries.length
      ? x.entries.map((e) => `<div class="tl-item" data-key="save-${esc(e.name)}"><div class="grow"><div class="t">${esc(e.name)}</div>${e.ago ? `<div class="s">${esc(e.ago)}</div>` : ''}</div><span class="lilac">${esc(e.size)}</span></div>`).join('')
      : '<div class="muted tl-none">No saves yet. Played with an earlier install? Import its saves.</div>';
    const backups = x.backups.length
      ? x.backups.map((b) => `<div class="tl-item" data-key="bk-${esc(b.path)}"><div class="grow"><div class="t">${esc(b.ago)}</div><div class="s">${esc(b.why)} · ${esc(b.size)}</div></div>
          ${ui.btn('Restore…', { kind: 'sm', act: 'restore', data: { path: b.path, ago: b.ago, why: b.why }, disabled: v.running, title: v.running ? 'Close the game first.' : 'Put these saves back (asks first; the saves there now are backed up).' })}</div>`).join('')
      : '<div class="muted tl-none">No backups yet.</div>';
    return `<div class="grid2 collapse tl-saves" data-key="saves">
      ${ui.card(`${ui.cardHead('Save files', '', 'folder')}<div class="faint tl-path selectable" title="${esc(x.dir)}">${esc(x.dir)}</div>
        <div class="tl-list">${entries}</div>
        <div class="hstack tl-foot">${ui.btn('Open folder', { act: 'open', icon: 'folder', data: { which: 'saves' } })}
        ${ui.btn('Import from an earlier install…', { act: 'import', disabled: !x.can_import, title: x.can_import ? 'Copies the saves and settings of an earlier install (that folder is left as it is).' : 'Close the game first (or wait for the copy).' })}</div>`, { accent: true, key: 'savefiles' })}
      ${ui.card(`${ui.cardHead('Backups', `Taken before every start from this launcher. The newest ${x.keep} are kept.`, 'history')}
        <div class="tl-list">${backups}</div>
        <div class="hstack tl-foot">${ui.btn('Back up now', { kind: 'slant', act: 'backup', disabled: !x.entries.length, title: x.entries.length ? 'A copy of your saves now.' : 'There are no saves to back up yet.' })}
        ${ui.link('Open backups folder', { act: 'open', data: { which: 'backups' } })}</div>`, { accent: true, key: 'backups' })}
      </div>${ui.infoLine('Several player profiles with their own saves are not offered yet: the game keeps one set of saves.')}`;
  };

  // ---- This PC -----------------------------------------------------------------------------
  const pcOptCard = (opt) => {
    if (!opt) return '';
    const toneCls = (tone) => (tone === 'ok' ? 'ok' : tone ? 'attn' : '');
    const sp = opt.shader_pack;
    const spBad = sp?.present && !sp.valid ? 'warn' : 'ok';
    const allOk = [opt.vram_tone, opt.upscaler?.tone, opt.cache?.tone, spBad, opt.nv_profile?.tone, opt.power?.tone, opt.vram_usage?.tone]
      .every((x) => !x || x === 'ok');
    const headBadge = ui.badge(t(allOk ? 'Ready' : 'Action advised'), allOk ? 'green' : 'yellow');
    const rows = [
      [t('GPU & architecture'), `${opt.arch_tier} · ${opt.gpu_name}${opt.driver ? ` (driver ${opt.driver})` : ''}`, 'ok'],
      [t('VRAM & stream budget'), `${opt.vram} · ${opt.vram_budget}`, toneCls(opt.vram_tone)],
      [t('Active upscaler'), `${opt.upscaler.active} · ${opt.upscaler.dll}`, toneCls(opt.upscaler.tone)],
      [t('Pipeline cache'), `${opt.cache.status} · ${opt.cache.detail}`, toneCls(opt.cache.tone)],
    ];
    if (sp && typeof sp === 'object') {
      if (sp.valid) {
        const n = Number.isInteger(sp.entries) && sp.entries > 0 ? sp.entries : null;
        const main = n && sp.size_text
          ? t('Ready · {n} shaders ({size})', { n: n.toLocaleString(), size: sp.size_text })
          : sp.size_text
            ? t('Ready · {size}', { size: sp.size_text })
            : t('Ready');
        rows.push([t('AOT DXC Shader Pack'), sp.dxc_available ? `${main} · ${t('DXC ready')}` : main, 'ok']);
      } else if (sp.present) {
        rows.push([t('AOT DXC Shader Pack'), t('Rebuild needed · invalid shader-pack.bin header (rebuild in Warm-up)'), 'attn']);
      } else {
        rows.push([
          t('AOT DXC Shader Pack'),
          sp.dxc_available ? t('Not built yet · build in Warm-up (DXC ready)') : t('Not built yet · build in Warm-up'),
          'attn',
        ]);
      }
    }
    rows.push([t('NVIDIA shader heap & DXCache'), `${opt.nv_profile.label} — ${opt.nv_profile.detail}`, toneCls(opt.nv_profile.tone)]);
    if (opt.power) {
      rows.push([t('Windows power mode'), `${opt.power.label} — ${opt.power.detail}`, toneCls(opt.power.tone)]);
    }
    if (opt.vram_usage) {
      rows.push([t('Pre-flight GPU memory'), `${opt.vram_usage.label} — ${opt.vram_usage.detail}`, toneCls(opt.vram_usage.tone)]);
    }
    const vramChips = opt.vram_usage?.apps?.length
      ? `<div class="tl-seed-chips tl-vram-chips" data-key="pc-vram-apps">${opt.vram_usage.apps.map((a) => `<span class="mono tl-seed-chip">${esc(a.name)} · ${esc(a.mb.toLocaleString())} MB</span>`).join('')}</div>`
      : '';
    const cacheOff = opt.nv_profile?.shader_cache_disabled
      ? `<div class="tl-nv-cache-warn" data-key="pc-nv-cache-off">${icon('warn', 15)}<div><b>${esc(t('NVIDIA global shader cache disabled'))}</b> — ${esc(opt.nv_profile.shader_cache_warning || t('Enable Shader Cache Size in NVIDIA Control Panel, or apply the ReVIve NVIDIA profile for an isolated unlimited DXCache.'))}</div></div>`
      : '';
    const recMb = opt.nv_profile?.recommended_mb || 2048;
    const actions = [];
    if ((sp && typeof sp === 'object' && !sp.valid) || opt.cache?.tone !== 'ok') {
      actions.push(ui.btn(t('Open Warm-up'), { kind: 'sm', act: 'go-warmup', icon: 'bolt' }));
    }
    const nvNeedsFix = opt.nv_profile?.applicable
      && (opt.nv_profile.configured === false || (opt.nv_profile.shader_cache_disabled && opt.nv_profile.can_fix === true));
    if (nvNeedsFix) {
      actions.push(ui.btn(
        fixingNvHeap ? t('Applying…') : t('Fix NVIDIA Profile ({mb} MB + DXCache)', { mb: recMb }),
        {
          kind: 'sm primary',
          act: 'fix-nvprofile',
          icon: 'bolt',
          disabled: fixingNvHeap || opt.nv_profile.can_fix === false,
          data: { mb: recMb },
          title: opt.nv_profile.command || '',
        },
      ));
    }
    if (opt.nv_profile?.command) {
      actions.push(ui.btn(t('Copy command'), { kind: 'sm', act: 'copy-nvprofile', icon: 'copy', title: opt.nv_profile.command }));
      actions.push(`<span class="mono faint selectable">${esc(opt.nv_profile.command)}</span>`);
    }
    if (opt.power?.throttled) {
      actions.push(ui.btn(t('Power settings'), { kind: 'sm', act: 'power-settings', icon: 'setting' }));
    }
    const foot = actions.length ? `<div class="hstack tl-foot">${actions.join('')}</div>` : '';
    return ui.card(`${ui.cardHead(t('Effective hardware & optimizations'), t('Detected architecture, active upscaler and cache readiness'), 'gauge', headBadge)}
      ${kv(rows)}${vramChips}${cacheOff}${foot}`, { accent: true, key: 'pc-opt' });
  };

  const pcTab = () => {
    const x = v.pc;
    const opt = pcOptCard(x.optimizations);
    const hw = ui.card(`${ui.cardHead('This PC', 'What the launcher read from your hardware.', 'monitor', ui.btn('Detect again', { kind: 'sm', act: 'detect' }))}
      ${kv(x.hw.map(([k, val]) => [k, val]))}`, { accent: true, key: 'hw' });
    const pf = ui.card(`${ui.cardHead('Page file', 'Windows\' extra memory on the disk.', 'layers')}
      <div class="muted tl-para">The game uses more memory than many PCs have. Windows' page file makes up the rest; when it is too small, loading can crash.</div>
      ${kv([['Memory', x.ram], ['With the page file', x.commit], ['Advice', x.page_small ? 'Make it larger: at least 32 GB, or system managed' : 'Fine as it is', x.page_small ? 'attn' : 'ok']])}
      <div class="hstack tl-foot">${ui.btn('Open Windows\' memory settings', { act: 'memory', icon: 'setting', title: 'Opens Windows\' Performance Options: Advanced > Virtual memory > Change. Windows asks for administrator rights and a restart; the launcher changes nothing itself.' })}</div>`, { accent: true, key: 'pagefile' });
    const sc = ui.card(`<div class="hstack tl-sc"><div class="icon-tile">${icon('play', 18)}</div><div class="grow"><div class="h2">Desktop shortcut</div><div class="sub">A Desktop icon that starts the game with your saved settings, without this window.</div></div>
      ${ui.btn('Create desktop shortcut', { act: 'shortcut', disabled: !x.can_shortcut, title: x.can_shortcut ? 'Saves your settings, then makes the icon.' : 'Find your game first (Play, step 1).' })}</div>`, { key: 'shortcut' });
    const n = x.notes.length + x.warnings.length;
    const dec = foldCard('decisions', 'What the launcher decided for this PC', `${n} notes`, x.warnings.length ? 'warn' : '',
      `<ul class="tl-notes">${x.notes.map((t) => `<li>${esc(t)}</li>`).join('')}${x.warnings.map((t) => `<li class="warn">${icon('warn', 13)} ${esc(t)}</li>`).join('')}</ul>`);
    return `${opt}<div class="grid2 collapse" data-key="pcgrid">${hw}${pf}</div>${sc}${dec}`;
  };

  // ---- Advanced ----------------------------------------------------------------------------
  const PATH_SDK = { fidelityfx_dir: 'fidelityfx', dlss_dir: 'dlss', xess_dir: 'xess' };
  const pathRow = (p) => {
    const found = p.found && p.found.length > 1
      ? ui.select('runtime-found', '', p.found.map((f) => ({ v: f, label: f })), { width: 110, label: 'found…' })
      : '';
    const sdkId = PATH_SDK[p.id];
    const sdk = v?.advanced?.sdk_downloads;
    const sdkBundle = sdkId ? (sdk?.bundles || []).find((b) => b.kind === sdkId) : null;
    const sdkActive = sdk?.job?.active && sdk.job.kind === sdkId;
    const sdkBtn = sdkActive
      ? ui.btn(`${sdk.job.pct ? `${sdk.job.pct}% · ` : ''}Cancel`, { kind: 'sm danger', act: 'sdk-cancel', title: sdk.job.step_label || 'Cancel download' })
      : sdkBundle && !sdkBundle.installed
        ? ui.btn(sdkBundle.install_label || 'Install', { kind: 'sm primary', act: 'sdk-install', icon: 'download', disabled: !sdkBundle.can_install || !!sdk?.busy, data: { kind: sdkId }, title: sdkBundle.blocked_reason || `One-click SHA-256-verified download from ${sdkBundle.source}` })
        : '';
    return `<div class="tl-pathrow" data-key="path-${p.id}">
      <div class="tl-plabel">${esc(p.label)}</div>
      <div class="tl-pinput"><input class="field mono" data-path="${p.id}" value="${esc(p.value ?? '')}" placeholder="${esc(p.auto ? `auto: ${p.auto}` : '(not found)')}" spellcheck="false">
        ${sdkBtn}${ui.btn('Browse…', { kind: 'sm', act: 'browse', data: { id: p.id } })}${ui.btn('auto', { kind: 'sm ghost', act: 'auto', data: { id: p.id }, title: 'Use the discovered path', disabled: p.value == null })}</div>
      <div class="tl-check ${p.check.kind}">${esc(sdkActive ? (sdk.job.step_label || 'Downloading…') : tb(p.check.text))}${found}</div>
      ${p.hash ? `<div class="faint mono">${esc(p.hash)}</div>` : ''}${p.note ? `<div class="faint tl-small">${esc(tb(p.note))}</div>` : ''}</div>`;
  };

  const extraBody = (x) => {
    const count = `${x.on} on${x.off ? ` · ${x.off} off` : ''}${x.bad ? ` · ${x.bad} not understood` : ''}`;
    const has = x.text.trim() !== '';
    const lines = x.lines.map((l) => l.kind === 'var'
      ? `<div class="tl-xline${l.on ? '' : ' off'}" data-key="x-${l.i}">${ui.toggle(`extra-on:${l.i}`, l.on, { title: l.on ? 'Switch this line off' : 'Switch this line on' })}<span class="mono n">${esc(l.name)}</span><span class="mono val" title="${esc(l.value)}">= ${esc(l.value)}</span><span class="tag ${l.tag_kind}">${esc(l.tag)}</span><button class="tl-x" data-act="extra-remove" data-i="${l.i}" title="Remove this line">${icon('cross', 12)}</button></div>`
      : `<div class="tl-xline bad" data-key="x-${l.i}"><span class="mono err">line ${l.line}</span><span class="err">${esc(l.why)}</span><span></span><span></span><button class="tl-x" data-act="extra-remove" data-i="${l.i}" title="Remove this line">${icon('cross', 12)}</button></div>`).join('');
    return `<div class="hstack"><span class="tl-sum ${x.bad ? 'bad' : ''}">${esc(count)}</span><span class="spacer"></span>
        ${ui.btn('Paste', { kind: 'sm', act: 'extra-paste', title: 'Add the clipboard\'s lines at the end; a variable already in the list is replaced in place. Takes NAME=value, set NAME=value, $env:NAME="value" and PowerShell\'s @{NAME=\'value\'}.' })}
        ${ui.btn('Copy', { kind: 'sm', act: 'extra-copy', disabled: !has, title: 'Copy every line' })}
        ${x.can_undo ? ui.btn('Undo clear', { kind: 'sm', act: 'extra-undo' }) : ui.btn('Clear', { kind: 'sm', act: 'extra-clear', disabled: !has, title: 'Remove every line (Undo brings them back)' })}</div>
      <div class="faint tl-small">Extra variables, one NAME=value per line, as if set before the game starts: they win over everything. Start a line with # to switch it off.</div>
      <textarea class="field tl-extra" data-key="extra-text" rows="5" spellcheck="false" placeholder="REVIVE_HDR=1&#10;# REVIVE_LOG=debug      (switched off)">${esc(x.text)}</textarea>
      ${lines ? `<div class="tl-xlines">${lines}</div>` : ''}`;
  };

  const variablesBody = (a) => {
    const groups = [];
    for (const r of a.rows) {
      let g = groups.find((x) => x.name === r.group);
      if (!g) groups.push((g = { name: r.group, rows: [] }));
      g.rows.push(r);
    }
    const q = varFilter.trim().toLowerCase();
    let any = false;
    const body = groups.map((g) => {
      const shown = g.rows.filter((r) => !q || [r.name, r.value, r.group, r.why].some((s) => s.toLowerCase().includes(q)));
      if (!shown.length) return '';
      any = true;
      const open = q !== '' || (varOpen.has(g.name) ? varOpen.get(g.name) : g.name === 'extra');
      const title = g.name === 'extra' ? 'extra (your test switches)' : g.name;
      const n = q ? `${shown.length} of ${g.rows.length}` : String(g.rows.length);
      const rows = open
        ? `<div class="tl-vars">${shown.map((r) => `<span class="mono n" title="[${esc(r.group)}] ${esc(r.why)}">${esc(r.name)}</span><span class="mono val${r.mine ? ' warn' : ''}" title="[${esc(r.group)}] ${esc(r.why)}">${esc(r.value)}</span>`).join('')}</div>`
        : '';
      return `<div class="tl-vgroup${open ? ' open' : ''}" data-key="vg-${esc(g.name)}"><button class="tl-vhead2" data-act="vgroup" data-group="${esc(g.name)}"><span class="chev"></span><b>${esc(title)}</b><span class="faint">${esc(n)}</span></button>${rows}</div>`;
    }).join('');
    const vars = `<div class="tl-sub" data-key="vars"><div class="hstack"><span class="h3">Variables</span><span class="faint">${a.rows.length} set</span><span class="spacer"></span>${ui.btn('Copy all', { kind: 'sm', act: 'copy-preview', icon: 'copy', title: 'Every NAME=value line and the command' })}</div>
      <div class="hstack tl-vfilter"><label class="tl-search grow">${icon('search', 14)}<input class="field" data-key="varfilter" data-name="var-filter" placeholder="Filter: name, value, group or why" value="${esc(varFilter)}" spellcheck="false"></label>
        ${ui.btn('Expand', { kind: 'sm ghost', act: 'vexpand', title: 'Open every group' })}${ui.btn('Collapse', { kind: 'sm ghost', act: 'vcollapse', title: 'Close every group' })}</div>
      <div class="faint tl-small">Every inherited ${esc(a.prefix)}* is cleared, so only the launcher's own choices apply. Point at a row for why. Yellow: set by your test switches.</div>
      ${body}${any ? '' : '<div class="muted">Nothing matches the filter.</div>'}</div>`;
    const cmd = `<div class="tl-sub" data-key="cmd"><div class="hstack"><span class="h3">Command</span><span class="spacer"></span>${ui.btn('Copy', { kind: 'sm', act: 'copy-command', icon: 'copy' })}
        ${ui.btn('Desktop shortcut', { kind: 'sm', act: 'shortcut', disabled: !a.can_shortcut, title: a.can_shortcut ? 'Saves your current settings and creates a Desktop shortcut that starts the game directly without opening the launcher.' : `Cannot create shortcut: ${a.shortcut_why}` })}</div>
      <div class="mono tl-cmd selectable">${esc(a.command)}</div>${a.workdir ? `<div class="faint mono tl-small">in ${esc(a.workdir)}</div>` : ''}</div>`;
    return vars + cmd;
  };

  const advancedTab = () => {
    const a = v.advanced;
    const nExtra = a.extra.on;
    return `<div class="tl-advnote" data-key="advnote">${icon('warn', 16)}<span>For testing what support or a developer asks for. Everyday settings are on the Settings page.</span></div>
      <div class="tl-adv" data-key="adv">
      ${foldCard('paths', 'Paths', a.paths_summary.text, a.paths_summary.kind, a.paths.map(pathRow).join(''))}
      ${foldCard('switches', 'Test switches', nExtra > 0 ? `${nExtra} on` : `${a.prefix}* variables of your own`, nExtra > 0 ? 'warn' : '', extraBody(a.extra))}
      ${foldCard('diag', 'Diagnostics', `log ${a.log_level || 'default'}`, '', `<div class="tl-diag"><span class="mono muted">REVIVE_LOG</span><input class="field mono" data-key="loglevel" data-name="log-level-text" value="${esc(a.log_level ?? '')}" placeholder="runtime default (info)" spellcheck="false"></div>`)}
      ${foldCard('vars', 'Variables and command', `${a.rows.length} set`, '', variablesBody(a))}</div>`;
  };

  // ---- Drawing -----------------------------------------------------------------------------
  const BODY = { fix: fixTab, logs: logsTab, saves: savesTab, pc: pcTab, advanced: advancedTab };

  function syncInd() {
    const bar = el.querySelector('.tl-tabs');
    const on = bar?.querySelector('.tl-tab.on');
    const ind = bar?.querySelector('.tl-ind');
    if (!on || !ind) return;
    const first = !ind.style.width;
    if (first) bar.classList.add('no-anim');
    ind.style.width = `${on.offsetWidth}px`;
    ind.style.transform = `translateX(${on.offsetLeft}px)`;
    ind.classList.toggle('adv', on.classList.contains('adv'));
    if (first) requestAnimationFrame(() => bar.classList.remove('no-anim'));
  }

  function render() {
    if (!v || !v[tab]) return;
    api.render(el, `${head()}${tabs()}<div class="tl-body tab-${tab}" data-key="body-${tab}">${BODY[tab]()}</div>`);
    syncInd();
    const body = el.querySelector('.tl-body');
    if (drawnTab !== tab) {
      if (drawnTab !== null) api.fx.stagger(body);
      drawnTab = tab;
    }
    if (tab === 'logs') afterLog(false);
    if (revealPaths && tab === 'advanced') {
      revealPaths = false;
      el.querySelector('[data-key="foldcard-paths"]')?.scrollIntoView({ block: 'start', behavior: api.fx.live() ? 'smooth' : 'auto' });
    }
  }

  async function load() {
    const want = tab;
    const nv = await api.invoke('tools_view', { tab: want });
    if (want !== tab) return;
    v = nv;
    if (tab === 'logs' && v.logs.runs.length && (!log.path || !v.logs.runs.some((r) => r.path === log.path))) {
      render();
      await pickRun(v.logs.runs[0].path);
      return;
    }
    render();
  }

  function setTab(t) {
    if (!TABS.some((x) => x.id === t) || t === tab) return;
    tab = t;
    if (v && v[tab]) render();
    else {
      // The tab bar moves at once; the body follows when its data is in.
      el.querySelectorAll('.tl-tab').forEach((b) => { const on = b.dataset.tab === t; b.classList.toggle('on', on); b.setAttribute('aria-selected', String(on)); });
      syncInd();
    }
    load();
  }

  const act = (cmd, args) => api.call(cmd, args).then(load).catch(() => load());

  // ---- Events ------------------------------------------------------------------------------
  async function onClick(e) {
    const b = e.target.closest('[data-act]');
    if (!b || b.disabled || !el.contains(b)) return;
    const d = b.dataset;
    switch (d.act) {
      case 'tab': setTab(d.tab); break;
      case 'fold':
        if (folds.has(d.fold)) folds.delete(d.fold); else folds.add(d.fold);
        ui.setFold(b.closest('.fold'), folds.has(d.fold));
        break;
      case 'fixes-off': act('tools_fixes_off'); break;
      case 'go-warmup': api.go('warmup'); break;
      case 'copy-nvprofile': {
        const cmd = v?.pc?.optimizations?.nv_profile?.command || v?.fix?.optimizations?.nv_profile?.command;
        if (cmd) api.copy(cmd, 'nv-profile command copied.');
        break;
      }
      case 'fix-nvprofile': {
        if (fixingNvHeap) break;
        const opt = v?.pc?.optimizations || v?.fix?.optimizations;
        const mb = Number(d.mb) || opt?.nv_profile?.recommended_mb || 2048;
        fixingNvHeap = true;
        el.querySelectorAll('[data-act="fix-nvprofile"]').forEach((btn) => { btn.disabled = true; });
        try {
          await api.call('fix_nvidia_heap', { mb });
        } finally {
          fixingNvHeap = false;
        }
        await load();
        break;
      }
      case 'power-settings':
        api.call('open_power_settings').catch(() => {});
        break;
      case 'zip': act('tools_zip_report'); break;
      case 'crash-fix': act('tools_crash_fix_on'); break;
      case 'community': api.call('help_open_link', { which: 'fluxer' }).catch(() => {}); break;
      case 'run': if (d.path !== log.path) pickRun(d.path); break;
      case 'open': act('tools_open_folder', { which: d.which }); break;
      case 'copy-launch': api.copy(v.logs.launch_info, 'Launch info copied.'); break;
      case 'backup': act('tools_backup_now'); break;
      case 'restore': {
        const yes = await api.confirm({
          title: 'Restore this backup?',
          text: `The saves from ${d.ago} (${d.why.toLowerCase()}) take the place of the saves there now. Those are backed up first, so you can go back.`,
          yes: 'Restore',
        });
        if (yes) act('tools_restore', { path: d.path });
        break;
      }
      case 'import':
        await api.call('tools_import_saves').catch(() => {});
        document.dispatchEvent(new CustomEvent('revive:import'));
        break;
      case 'detect': act('tools_detect_again'); break;
      case 'memory': act('tools_memory_settings'); break;
      case 'shortcut': act('tools_shortcut'); break;
      case 'browse': api.call('tools_pick_path', { id: d.id }).then(load).catch(() => {}); break;
      case 'auto': act('tools_set_path', { id: d.id, value: null }); break;
      case 'sdk-install': if (d.kind) act('settings_install_sdk', { kind: d.kind }); break;
      case 'sdk-cancel': act('settings_cancel_sdk'); break;
      case 'extra-paste': act('tools_extra', { op: 'paste' }); break;
      case 'extra-copy': api.copy(v.advanced.extra.text, 'Test switches copied.'); break;
      case 'extra-clear': act('tools_extra', { op: 'clear' }); break;
      case 'extra-undo': act('tools_extra', { op: 'undo' }); break;
      case 'extra-remove': act('tools_extra', { op: 'remove', index: Number(d.i) }); break;
      case 'copy-preview': api.copy(v.advanced.preview, 'Variables and command copied.'); break;
      case 'copy-command': api.copy(v.advanced.command, 'Command copied.'); break;
      case 'vgroup': {
        if (varFilter.trim()) break;
        const g = d.group;
        const was = varOpen.has(g) ? varOpen.get(g) : g === 'extra';
        varOpen.set(g, !was);
        render();
        break;
      }
      case 'vexpand': case 'vcollapse':
        for (const r of v.advanced.rows) varOpen.set(r.group, d.act === 'vexpand');
        render();
        break;
    }
  }

  function onChange(e) {
    const { name, value } = e.detail;
    if (name.startsWith('fix:')) act('tools_set_fix', { key: name.slice(4), value: value || null });
    else if (name === 'log-level') { log.level = Number(value); filterLog(); afterLog(false); }
    else if (name.startsWith('extra-on:')) act('tools_extra', { op: 'on', index: Number(name.slice(9)), on: !!value });
    else if (name === 'runtime-found') act('tools_set_path', { id: 'runtime_exe', value });
  }

  function onInput(e) {
    const t = e.target;
    if (t.dataset.name === 'log-filter') {
      log.filter = t.value;
      clearTimeout(filterTimer);
      filterTimer = setTimeout(() => { filterLog(); afterLog(false); }, 90);
    } else if (t.dataset.name === 'var-filter') {
      varFilter = t.value;
      clearTimeout(filterTimer);
      filterTimer = setTimeout(render, 120);
    } else if (t.classList.contains('tl-extra')) {
      clearTimeout(extraTimer);
      const text = t.value;
      extraTimer = setTimeout(async () => {
        try {
          const a = await api.invoke('tools_set_extra', { text });
          if (!v) return;
          v.advanced = a;
          render();
          // A pasted table is spread out: show the text as it is kept.
          const ta = el.querySelector('.tl-extra');
          if (ta && ta.value === text && a.extra.text !== text) ta.value = a.extra.text;
        } catch (err) { api.toast(String(err?.message ?? err), 'err'); }
      }, 350);
    }
  }

  // Paths and the log level are taken when the field is left (or Enter), as one change.
  function onCommit(e) {
    const t = e.target;
    if (t.dataset.path) {
      const value = t.value.trim();
      act('tools_set_path', { id: t.dataset.path, value: value || null });
    } else if (t.dataset.name === 'log-level-text') {
      act('tools_set_log_level', { value: t.value });
    }
  }
  function onKey(e) {
    if (e.key === 'Enter' && (e.target.dataset.path || e.target.dataset.name === 'log-level-text')) e.target.blur();
  }

  const onResize = () => syncInd();
  el.addEventListener('click', onClick);
  el.addEventListener('ui-change', onChange);
  el.addEventListener('input', onInput);
  el.addEventListener('change', onCommit);
  el.addEventListener('keydown', onKey);
  window.addEventListener('resize', onResize);

  load().catch((e) => {
    el.innerHTML = `<div class="glass card">${ui.infoLine(`This page did not load: ${e?.message ?? e}`, 'attn')}</div>`;
  });

  return {
    refresh: () => load().catch(console.error),
    open(o = {}) {
      if (o.paths) { revealPaths = true; folds.add('paths'); setTab('advanced'); if (tab === 'advanced') render(); return; }
      const t = WORDS[o.tab] || o.tab;
      if (t) setTab(t);
    },
    unmount() {
      clearTimeout(extraTimer);
      clearTimeout(filterTimer);
      window.removeEventListener('resize', onResize);
    },
  };
}

/** The palette's entries for this page: its tabs and its everyday actions. */
export function global(api) {
  api.addPaletteItems(() => [
    ...TABS.map((t) => ({ title: t.name, desc: `Tools > ${t.name}`, where: 'Tools', icon: 'toolbox', group: 'Tools', words: t.id, run: () => api.go('tools', { tab: t.id }) })),
    { title: 'Make a crash report', desc: 'Zip the newest logs and your settings, your Windows user and PC names taken out.', where: 'Tools', icon: 'download', group: 'Tools', words: 'zip logs report crash', run: () => api.call('tools_zip_report').catch(() => {}) },
    { title: 'Back up saves now', desc: 'A copy of your saves now (Tools > Saves).', where: 'Tools', icon: 'history', group: 'Tools', words: 'backup saves', run: () => api.call('tools_backup_now').catch(() => {}) },
    { title: 'Open logs folder', desc: 'Each run\'s log, in Explorer.', where: 'Tools', icon: 'folder', group: 'Tools', words: 'logs folder', run: () => api.call('tools_open_folder', { which: 'logs' }).catch(() => {}) },
  ]);
}
