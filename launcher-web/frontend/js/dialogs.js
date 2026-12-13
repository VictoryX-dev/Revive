// The shell's first-run dialogs (app.rs): the walkthrough (five short pages) and the offer to
// bring saves from an earlier install. Opened at the start when the shell view says so, and on
// the DOM events `revive:guide` (Help) and `revive:import` (Tools > Saves).

const GUIDE_PAGES = 5;

export function installDialogs(api) {
  const { ui, icon } = api;
  const { esc } = ui;
  let open = null; // 'guide' | 'import'
  let scrim = null;

  const shut = () => {
    scrim?.remove();
    scrim = null;
    open = null;
    document.removeEventListener('keydown', keys, true);
  };
  const keys = (e) => {
    if (e.key === 'Escape') { e.stopPropagation(); e.preventDefault(); scrim?.querySelector('[data-act="close"]')?.click(); }
  };
  const frame = (cls) => {
    shut();
    scrim = document.createElement('div');
    scrim.className = 'scrim';
    scrim.innerHTML = `<div class="glass dialog card accent ${cls}"></div>`;
    document.body.appendChild(scrim);
    document.addEventListener('keydown', keys, true);
    return scrim.firstChild;
  };

  // ---- The walkthrough ----------------------------------------------------------------------
  let page = 0;
  async function guide(at = 0) {
    page = at;
    const box = frame('guide');
    open = 'guide';
    const close = async () => { shut(); await api.invoke('dismiss_guide').catch(() => {}); if (api.shell?.import_offer) importOffer(); };
    const draw = async () => {
      const g = await api.invoke('guide_view');
      const text = (t) => `<p class="lilac">${esc(t)}</p>`;
      let body = '';
      switch (page) {
        case 0:
          body = `<div class="h3">Welcome to Project ReVIve</div>${text('ReVIve runs your Xbox Series dump of the game on this PC with the ReVIve runtime (revive-runtime.exe, next to this launcher). The launcher finds your files, picks the console and memory settings for your graphics card, and starts the game the known-stable way.')}${text('Four short steps: your paths, the first start, the settings, and playing.')}`;
          break;
        case 1:
          body = `<div class="h3">1 · Your paths</div>${text('ReVIve needs your dump\'s game_scarlett_master.exe and the runtime (revive-runtime.exe, next to this launcher). Most are found by themselves; a red line below needs you to pick it.')}
            <div class="g-list">${g.paths.map((p) => `<div class="g-row"><span class="semi">${esc(p.what)}</span><span class="${p.check.kind}">${esc(p.check.text)}</span></div>`).join('')}</div>
            ${ui.btn('Open Paths', { act: 'paths' })}`;
          break;
        case 2:
          body = `<div class="h3">2 · The first start</div>${text('At its first start the game compiles every shader pipeline for your graphics card: a counter runs at the top of its window and your input waits until it is done. On an empty cache that is 5 to 15 minutes. Leave it running; later starts take moments.')}${text('It happens again after a graphics driver update or a new ReVIve build. Already played with an earlier install? The Warm-up page imports its cache, which can save most of that wait.')}
            <div class="g-row">${g.cache_filled ? `<span class="ok">${icon('check', 15)} The cache holds pipelines from an earlier start.</span>` : '<span class="attn">● The cache is empty: the next start compiles them all.</span>'}</div>${ui.btn('Open Warm-up', { act: 'warmup' })}`;
          break;
        case 3:
          body = `<div class="h3">3 · Settings</div>${text('The defaults are the known-stable start, the combination known to run well. The console and the stream budget follow your card. Change them any time on the Settings page; the picture (upscaler, frame generation, quality) is set in the game\'s menu, F10.')}
            <div class="g-list">${g.settings.map(([what, ok, why]) => `<div class="g-row"><span class="${ok ? 'ok' : 'attn'}">${ok ? '✔' : '○'}</span><span class="semi">${esc(what)}</span><span class="faint">${esc(why)}</span></div>`).join('')}</div>${ui.btn('Use these settings', { act: 'defaults' })}`;
          break;
        default:
          body = `<div class="h3">4 · Play</div>${text('Press PLAY at the bottom of the window (or F5). In the game, F10 opens its settings menu and F9 the performance panel.')}${text('Something wrong? Each run\'s log is in the logs folder: send the newest with your build number (Help & about). Updates, new builds and help: the Help & about page.')}${ui.btn('Open Help & about', { act: 'help' })}`;
      }
      const dots = Array.from({ length: GUIDE_PAGES }, (_, i) => `<span class="g-dot${i === page ? ' on' : ''}"></span>`).join('');
      box.innerHTML = `<div class="hstack"><div class="h2">Getting started</div><span class="spacer"></span><span class="faint">${page + 1} of ${GUIDE_PAGES}</span></div>
        <div class="g-body">${body}</div>
        <div class="dialog-foot">${ui.btn('Close', { act: 'close', title: 'Open it again from Help & about.' })}<div class="g-dots">${dots}</div>
        <div class="hstack">${page > 0 ? ui.btn('Back', { act: 'back' }) : ''}${ui.btn(page + 1 === GUIDE_PAGES ? 'Done' : 'Next', { kind: 'slant', act: 'next' })}</div></div>`;
    };
    box.addEventListener('click', async (e) => {
      const a = e.target.closest('[data-act]')?.dataset.act;
      switch (a) {
        case 'close': return close();
        case 'next': if (page + 1 === GUIDE_PAGES) return close(); page += 1; return draw();
        case 'back': page = Math.max(0, page - 1); return draw();
        case 'paths': api.go('tools', { tab: 'advanced', reveal: 'paths' }); return;
        case 'warmup': api.go('warmup'); return;
        case 'help': api.go('help'); return;
        case 'defaults': await api.call('guide_use_defaults').catch(() => {}); api.toast('The known-stable settings are set.', 'ok'); return draw();
      }
    });
    await draw();
  }

  // ---- Bring your saves? --------------------------------------------------------------------
  let withCache = true;
  let importBox = null;
  async function drawImport(v) {
    if (!importBox) return;
    v = v || (await api.invoke('import_view', { withCache }));
    if (!v.open && !v.progress) { shut(); importBox = null; return; }
    const prog = v.progress
      ? `<div class="progress"><div class="bar"><i style="width:${Math.round(v.progress.fraction * 100)}%"${v.progress.counting ? ' class="ambient indet"' : ''}></i></div>
         <div class="faint mono">${v.progress.counting ? 'counting the files…' : `${esc(v.progress.what)}: ${v.progress.files_done} of ${v.progress.files_total} files, ${v.progress.gb_done.toFixed(1)} of ${v.progress.gb_total.toFixed(1)} GB`}</div></div>`
      : '';
    const html = `<div class="h2">Bring your saves?</div>
      <p class="lilac">ReVIve keeps the game's saves and settings in a folder of its own, and it has none yet. If you played with an earlier install, its saves, storage, game settings, menu options and controls.ini can be copied over: that folder itself is left as it is.</p>
      <div class="muted small-label">Earlier install (the folder with bin\\ and data\\)</div>
      <div class="hstack nowrap"><input class="field grow" data-folder value="${esc(v.folder)}" placeholder="pick its folder with Browse, or paste its path" spellcheck="false">${ui.btn('Browse…', { act: 'browse' })}</div>
      <div class="${v.root.kind} small-line">${esc(v.root.text)}</div>
      <div class="row-lite">${ui.toggle('with-cache', withCache && v.has_cache, { disabled: !v.has_cache })}<span class="${v.has_cache ? '' : 'faint'}">Its cache too (the pipelines it compiled: a shorter first start)</span></div>
      ${v.copies ? `<div class="muted small-line">copies: ${esc(v.copies.join(', '))}</div>` : ''}
      ${v.error ? `<div class="err small-line">${esc(v.error)}</div>` : ''}
      ${v.no_runtime ? '<div class="warn small-line">No runtime found yet: controls.ini is left out (it goes beside revive-runtime.exe).</div>' : ''}
      ${prog}
      <div class="dialog-foot">${ui.btn('No, start fresh', { act: 'close', title: 'Not asked again; Tools > Saves offers it later.' })}${ui.btn('Import', { kind: 'slant', act: 'import', disabled: !v.can })}</div>`;
    api.render(importBox, html);
  }

  async function importOffer() {
    importBox = frame('import');
    open = 'import';
    importBox.addEventListener('click', async (e) => {
      const a = e.target.closest('[data-act]')?.dataset.act;
      if (a === 'close') { await api.invoke('import_close').catch(() => {}); shut(); importBox = null; }
      if (a === 'browse') drawImport(await api.invoke('import_pick_folder', { withCache }));
      if (a === 'import') drawImport(await api.call('import_start', { withCache }).catch(() => null));
    });
    importBox.addEventListener('change', async (e) => {
      if (e.target.matches('[data-folder]')) drawImport(await api.invoke('import_set_folder', { folder: e.target.value, withCache }));
    });
    importBox.addEventListener('ui-change', (e) => { if (e.detail.name === 'with-cache') { withCache = e.detail.value; drawImport(); } });
    await drawImport();
  }

  api.on('refresh', () => { if (open === 'import') drawImport(); });
  document.addEventListener('revive:guide', () => guide(0));
  document.addEventListener('revive:import', () => importOffer());
  // At the start: the walkthrough first, then the import offer (as the egui launcher does).
  let started = false;
  api.on('shell', (s) => {
    if (started || !s) return;
    started = true;
    if (s.guide) guide(0);
    else if (s.import_offer) importOffer();
  });
}
