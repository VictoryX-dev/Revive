// Help & about (app/pages.rs's help page): versions and the update, release notes, keyboard
// shortcuts, getting started with the walkthrough, the community links and the logs zip.
// Commands: src/commands/help.rs; checking for and installing an update are the shell's
// update_check / update_install (the same updater as the sidebar's).

// The keyboard shortcuts: key groups (keys in a group pressed together), the separator between
// groups, what it does.
const SHORTCUTS = [
  [[['1'], ['6']], '–', 'Go to a page'],
  [[['Ctrl', 'K']], '', 'Search every setting'],
  [[['F5']], '', 'Play'],
  [[['Ctrl', 'S']], '', 'Save settings'],
  [[['Esc']], '', 'Clear the search, close a question'],
  [[['F9'], ['F10']], '·', 'In the game: overlay · menu'],
];

export function mount(el, api) {
  const { ui, icon } = api;
  const { esc } = ui;
  let v = null;

  const updateLine = (u) => {
    switch (u.state) {
      case 'available': return `<span class="hp-dot warn"></span>${esc(v.update_text)}`;
      case 'downloading': return `<span class="hp-dot warn"></span>Downloading ${esc(u.tag)}: ${Math.round(u.pct)}%`;
      case 'checking': return '<span class="hp-spin"></span>Checking…';
      case 'uptodate': return `<span class="hp-dot ok"></span>${esc(v.update_text)}`;
      case 'failed': return `<span class="hp-dot err"></span>${esc(v.update_text)}`;
      case 'started': return `<span class="hp-dot ok"></span>Updating: reopening…`;
      default: return `<span class="hp-dot"></span>${esc(v.update_text)}`;
    }
  };

  const about = () => {
    const u = v.update;
    const busy = u.state === 'checking' || u.state === 'downloading' || u.state === 'started';
    let actions;
    if (u.state === 'available') {
      actions = `${ui.btn(`Install ${u.tag}`, { kind: 'slant', act: 'install', icon: 'download', disabled: v.running, title: v.running ? 'Close the game first.' : `ReVIve ${u.full} is out. Downloads it, updates in place and reopens. Your settings, saves and pipelines stay where they are.` })}
        ${ui.btn('Check again', { kind: 'ghost', act: 'check' })}`;
    } else {
      actions = ui.btn(u.state === 'checking' ? 'Checking…' : 'Check for updates', { kind: 'slant', act: 'check', icon: 'download', disabled: busy || u.state === 'developer', title: u.state === 'developer' ? 'A developer build has no update check.' : 'Ask GitHub for the newest release.' });
    }
    const bar = u.state === 'downloading' ? `<div class="hp-bar"><span style="width:${Math.max(2, Math.min(100, u.pct)).toFixed(1)}%"></span></div>` : '';
    return ui.card(`<div class="hp-brand"><img src="assets/emblem.png" alt="" draggable="false"><div><div class="wordmark">RE<i>VI</i>VE</div><div class="sub">The launcher for the ReVIve runtime</div></div></div>
      <div class="hp-kv">
        <span class="k">Launcher</span><span class="v selectable">${esc(v.launcher)}</span>
        <span class="k">Runtime</span><span class="v selectable">${esc(v.runtime)}</span>
        <span class="k">Updates</span><span class="v hp-upd">${updateLine(u)}</span>
      </div>${bar}
      <div class="hstack hp-foot">${actions}${ui.btn('Release notes', { act: 'notes', icon: 'arrow', title: v.releases })}</div>`, { accent: true, key: 'about' });
  };

  const keys = () => ui.card(`${ui.cardHead('Keyboard shortcuts', 'Optional: everything also has a button.', 'enter')}
      <div class="hp-keys">${SHORTCUTS.map(([groups, sep, what]) => `<div class="hp-key">${groups.map((g) => g.map((k) => ui.kbd(k)).join('<span class="plus">+</span>')).join(`<span class="sep">${esc(sep)}</span>`)}</div><div class="lilac">${esc(what)}</div>`).join('')}</div>`, { accent: true, key: 'keys' });

  const steps = () => {
    const s = [
      { done: v.game_found, title: 'Find your game', text: 'Point ReVIve at your own copy of the game (Play, step 1).', go: 'play' },
      { done: v.detected, title: 'Set up for this PC', text: 'Press Detect settings: settings for this PC, with reasons.', go: 'play' },
      { done: v.played, title: 'Play', text: 'Press PLAY (or F5). The first start builds its pipelines once: 5-15 minutes.', go: 'warmup' },
    ];
    const next = s.findIndex((x) => !x.done);
    const rows = s.map((x, i) => `<div class="hp-step${x.done ? ' done' : ''}${i === next ? ' next' : ''}" data-key="hstep-${i}">
        <div class="num">${x.done ? icon('check', 16) : i + 1}</div><div class="grow"><div class="h3">${esc(x.title)}</div><div class="sub">${esc(x.text)}</div></div>
        ${i === next ? ui.link('Go', { act: 'go', red: true, data: { page: x.go } }) : ''}</div>`).join('');
    return ui.card(`${ui.cardHead('Getting started', 'Three steps, once. If something goes wrong: Tools > Fix problems.', 'play')}
      <div class="hp-steps">${rows}</div>
      <div class="hstack hp-foot">${ui.btn('Show the walkthrough again', { act: 'guide' })}${ui.link('Fix problems', { act: 'fix' })}</div>`, { accent: true, key: 'start' });
  };

  const help = () => ui.card(`${ui.cardHead('Get help', 'Say what happened and attach the logs zip. Your Windows user and PC names are taken out.', 'help')}
      <div class="hp-links">${v.links.map((l) => `<div class="hp-link" data-key="link-${l.id}"><div class="grow"><div class="t">${esc(l.what)}</div><div class="faint hp-url">${esc(l.url)}</div></div>
        ${ui.link('Copy link', { act: 'copy-link', data: { url: l.url } })}${ui.btn('Open', { kind: 'sm', act: 'open-link', data: { which: l.id }, title: l.url })}</div>`).join('')}</div>
      <div class="hstack hp-foot">${ui.btn('Zip logs for a report', { act: 'zip', icon: 'download', title: 'One zip with the newest logs and your settings, your Windows user and PC names taken out. Nothing is sent by itself.' })}</div>`, { accent: true, key: 'gethelp' });

  const draw = async () => {
    v = await api.invoke('help_view');
    api.render(el, `<div class="page-head" data-key="head"><div><h1 class="h1">Help &amp; about</h1>${ui.infoLine('Point at anything in the launcher to read what it does.')}</div></div>
      <div class="grid2 collapse hp-grid" data-key="row1">${about()}${keys()}</div>
      <div class="grid2 collapse hp-grid" data-key="row2">${steps()}${help()}</div>`);
  };

  const after = () => draw().catch(console.error);

  async function onClick(e) {
    const b = e.target.closest('[data-act]');
    if (!b || b.disabled || !el.contains(b)) return;
    const d = b.dataset;
    switch (d.act) {
      case 'check': api.call('update_check').then(after).catch(() => {}); break;
      case 'install': api.call('update_install').then(after).catch(() => {}); break;
      case 'notes': api.call('help_open_link', { which: 'releases' }).catch(() => {}); break;
      case 'open-link': api.call('help_open_link', { which: d.which }).catch(() => {}); break;
      case 'copy-link': api.copy(d.url, `Copied ${d.url}`); break;
      case 'zip': api.call('help_zip_report').catch(() => {}); break;
      case 'guide':
        await api.call('help_show_guide').catch(() => {});
        document.dispatchEvent(new CustomEvent('revive:guide'));
        break;
      case 'fix': api.go('tools', { tab: 'fix' }); break;
      case 'go': api.go(d.page); break;
    }
  }
  el.addEventListener('click', onClick);
  // The update's state moves on its own (the check, the download): the shell's view says so.
  const off = api.on('shell', (s, was) => { if (JSON.stringify(s?.update) !== JSON.stringify(was?.update)) after(); });

  draw().catch((e) => {
    el.innerHTML = `<div class="glass card">${ui.infoLine(`This page did not load: ${e?.message ?? e}`, 'attn')}</div>`;
  });
  return { refresh: after, unmount: off };
}

/** The palette's entries for this page. */
export function global(api) {
  api.addPaletteItems(() => [
    { title: 'Release notes', desc: 'What is new in each ReVIve build (GitHub).', where: 'Help & about', icon: 'arrow', group: 'Help', words: 'changelog releases', run: () => api.call('help_open_link', { which: 'releases' }).catch(() => {}) },
    { title: 'Zip logs for a report', desc: 'The newest logs and your settings, your Windows user and PC names taken out.', where: 'Help & about', icon: 'download', group: 'Help', words: 'zip logs report', run: () => api.call('help_zip_report').catch(() => {}) },
    { title: 'Community chat', desc: 'Ask for help (Fluxer).', where: 'Help & about', icon: 'help', group: 'Help', words: 'community discord fluxer help', run: () => api.call('help_open_link', { which: 'fluxer' }).catch(() => {}) },
    { title: 'Show the walkthrough', desc: 'The getting started steps again.', where: 'Help & about', icon: 'play', group: 'Help', words: 'walkthrough guide tutorial', run: () => api.call('help_show_guide').then(() => document.dispatchEvent(new CustomEvent('revive:guide'))).catch(() => {}) },
  ]);
}
