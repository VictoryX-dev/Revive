// Warm-up (src/commands/warmup.rs; the egui launcher's app/pages.rs warmup_page and app.rs
// rebuild_card / cache_import_card): the pipeline cache's state and figures, what warm-up does,
// the cache folder, and (folded) rebuilding the pipelines and importing an earlier install's cache.

const STEPS = [
  'Reads the pipelines the game has met so far from the cache.',
  'Builds each one for this graphics card and driver.',
  'At the next start they load at once: no hitch when a new effect first shows.',
];

function statusCard(api, v, counted) {
  const { ui } = api;
  const s = v.stats;
  // Counted up once (fx.countUp); later renders carry data-counted so they do not count again.
  const fig = (value, what, count = true) => {
    const c = count ? ` data-count="${ui.esc(value)}"${counted ? ` data-counted="${ui.esc(value)}"` : ''}` : '';
    return `<div class="fig"><div class="fig-v"${c}>${ui.esc(value)}</div><div class="fig-k">${ui.esc(what)}</div></div>`;
  };
  const figures = s
    ? fig(String(s.pipeline_files), 'pipeline files') + fig(String(s.shader_files), 'shader files') + fig(s.size_text, 'cache size')
    : `<div class="fig"><div class="fig-v counting">Counting…</div><div class="fig-k">the cache</div></div>`;
  const last = v.last_run
    ? fig(v.last_run.ago, v.last_run.crashed ? `last run · ${v.last_run.end}` : 'last run', false)
    : fig('Not yet', 'last run', false);
  const built = v.built ? fig(v.built, 'pipelines last built', false) : '';
  // The runtime reports no exact share: a bar that moves while the game builds.
  const bar = v.running && !v.filled
    ? '<div class="wu-bar" data-key="bar" role="progressbar" aria-label="Building pipelines in the game"><i></i></div>'
    : '';
  return ui.card(`<div class="wu-state ${v.tone}" data-key="state">
      <span class="sq"></span><div class="grow"><div class="wu-title">${ui.esc(v.state)}</div><div class="sub">${ui.esc(v.sub)}</div></div>
      ${v.filled ? ui.badge('Ready', 'green') : ui.badge(v.running ? 'Building' : 'First start', 'yellow')}</div>
    ${bar}
    <div class="figs" data-key="figs">${figures}${last}${built}</div>
    <div class="hstack folder-line" data-key="folder">${ui.btn('Open cache folder', { act: 'open-cache', icon: 'folder' })}
      <span class="faint mono path" title="${ui.esc(v.cache_dir)}">${ui.esc(v.cache_dir)}</span></div>`, { accent: true, key: 'status' });
}

function explainCards(api) {
  const { ui } = api;
  const steps = STEPS.map((t, i) => `<li><span class="n">${i + 1}</span><span>${ui.esc(t)}</span></li>`).join('');
  return `<div class="grid2 collapse" data-key="explain">
    ${ui.card(`${ui.cardHead('What it does', 'In three steps, once per card and driver.', 'flame')}<ol class="steps">${steps}</ol>`, { accent: true, key: 'what' })}
    ${ui.card(`${ui.cardHead('When it runs again', null, 'history')}
      <p class="lilac para">After a graphics driver update or a new ReVIve build, the game builds what changed. Every pipeline is also prepared at the menu at each start, so none is built while you play.</p>
      <div class="hstack always"><b>Prepare every pipeline at the menu</b>${ui.badge('Always on', 'green')}</div>`, { accent: true, key: 'when' })}
  </div>`;
}

function copyBlock(api, c) {
  const { ui } = api;
  if (!c) return '';
  const pct = Math.round((c.fraction || 0) * 100);
  return `<div class="copy" data-key="copy">
    <div class="copy-bar${c.counting ? ' indet ambient' : ''}"><i style="width:${c.counting ? 35 : pct}%"></i><span>${ui.esc(c.text)}</span></div>
    <div class="hstack">${c.done ? '' : ui.btn('Cancel', { act: 'cancel-copy', kind: 'danger sm' })}<span class="faint mono path">${ui.esc(c.current)}</span></div></div>`;
}

function toolsFold(api, v, open) {
  const { ui } = api;
  const rebuild = `<div class="tool" data-key="rebuild">
    <div class="h3">Rebuild the pipelines</div>
    <p class="muted para">Every start already warms the pipelines from the cache (the short counter before you can play). If the game stutters, shows broken shaders or crashes while compiling, rebuild them: ReVIve's compiled shaders and pipelines are deleted and the next start compiles all of them again (5 to 15 minutes). Saves, settings and the streaming cache are not touched.</p>
    ${ui.btn('Rebuild pipelines…', { act: 'rebuild', disabled: !v.rebuild.can, title: v.rebuild.can ? 'Asks once more before anything is deleted.' : v.rebuild.why_not })}</div>`;
  const im = v.import;
  const check = im.folder || im.check.ok
    ? `<div class="check ${im.check.ok ? 'ok' : 'warn'}">${api.icon(im.check.ok ? 'check' : 'warn', 14)}<span>${ui.esc(im.check.text)}</span></div>`
    : '';
  const problem = im.problem ? `<div class="check err">${api.icon('cross', 14)}<span>${ui.esc(im.problem)}</span></div>` : '';
  const imp = `<div class="tool" data-key="import">
    <div class="h3">Import an existing cache</div>
    <p class="muted para">Played with an earlier install on this PC? Its cache folder holds the pipelines it compiled. Copied into ReVIve's cache, the first start loads them instead of compiling most of them again. Pipelines of another runtime build or another graphics driver are compiled again by the runtime, so nothing breaks when they do not match. Files already in ReVIve's cache are replaced.</p>
    <label class="muted lbl" for="wu-install">Earlier install (the folder with bin\\ and data\\)</label>
    <div class="pick"><input id="wu-install" class="field" spellcheck="false" placeholder="pick its folder with Browse, or paste its path" value="${ui.esc(im.folder)}">${ui.btn('Browse…', { act: 'browse' })}</div>
    ${check}${problem}
    <div class="hstack go">${ui.btn('Import cache', { act: 'import', kind: 'primary', disabled: !im.can, title: im.can ? `Copies its cache\\ into ${im.into}` : 'Pick an earlier install that has a cache folder, and close the game.' })}</div>
    ${copyBlock(api, v.copy)}</div>`;
  const head = `<div class="grow"><div class="h3">Fix or import the cache</div><div class="sub">Rebuild after broken shaders, or bring a cache from an earlier install</div></div>`;
  return `<div class="glass card fold-card" data-key="tools">${ui.fold('cache-tools', head, `${rebuild}<hr class="divider">${imp}`, open)}</div>`;
}

function html(api, v, open, counted) {
  const { ui } = api;
  return `<div class="page-head" data-key="head"><div><h1 class="h1">Warm-up</h1>
      <div class="sub">The game builds every graphics pipeline for your card once, before you can play. Later starts load them at once.</div></div></div>
    ${statusCard(api, v, counted)}
    ${explainCards(api)}
    ${toolsFold(api, v, open)}`;
}

export function mount(el, api) {
  let view = null;
  let open = false; // the fold, opened by hand or while a copy runs
  let counted = false; // the figures were shown (and counted up) once
  const draw = (v) => {
    if (!v) return;
    if (v.copying && !view?.copying) open = true;
    view = v;
    api.render(el, html(api, v, open, counted));
    if (v.stats) counted = true;
  };
  const load = async () => draw(await api.invoke('warmup_view'));
  const act = async (cmd, args) => { try { draw(await api.call(cmd, args)); } catch { load(); } };

  // The moving bar costs a little drawing: it moves only while the window is in front.
  const sync = () => el.classList.toggle('wu-still', !(document.hasFocus() && !document.hidden));
  window.addEventListener('focus', sync);
  window.addEventListener('blur', sync);
  document.addEventListener('visibilitychange', sync);
  sync();

  // The figures are counted on a thread (its end wakes the page); read again meanwhile, just in case.
  let timer = setInterval(() => { if (view && !view.stats) load(); }, 2000);

  el.addEventListener('click', async (e) => {
    const b = e.target.closest('[data-act]');
    if (!b || !el.contains(b) || b.disabled) return;
    switch (b.dataset.act) {
      case 'fold': {
        open = !open;
        b.closest('.fold')?.classList.toggle('open', open);
        break;
      }
      case 'open-cache': api.invoke('warmup_open_cache').catch((err) => api.toast(String(err), 'err')); break;
      case 'rebuild': {
        const ok = await api.confirm({
          title: 'Rebuild the pipelines?',
          text: 'Delete the compiled shaders and pipelines? The next start takes 5 to 15 minutes. This cannot be undone.',
          yes: 'Delete and rebuild', danger: true,
        });
        if (ok) act('warmup_rebuild');
        break;
      }
      case 'browse': act('warmup_pick_install'); break;
      case 'import': act('warmup_import'); break;
      case 'cancel-copy': act('warmup_cancel_copy'); break;
    }
  });
  el.addEventListener('change', (e) => {
    if (e.target.id === 'wu-install') act('warmup_set_install', { path: e.target.value });
  });
  el.addEventListener('keydown', (e) => {
    if (e.target.id === 'wu-install' && e.key === 'Enter') e.target.blur();
  });

  load();
  return {
    refresh: load,
    unmount() {
      clearInterval(timer);
      timer = 0;
      window.removeEventListener('focus', sync);
      window.removeEventListener('blur', sync);
      document.removeEventListener('visibilitychange', sync);
    },
  };
}
