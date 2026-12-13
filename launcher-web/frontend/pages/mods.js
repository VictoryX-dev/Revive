// Mods (src/commands/mods.rs; the egui launcher's app/pages.rs mods_page): the built-in options
// and the .dll/.asi files the game loads at its start. Files dropped on the window are added
// (global(): the drop works from any page for mod files, as on this page for any file).

const MOD_RE = /\.(dll|asi)$/i;
let shown = null; // the mounted page's { draw(view) } while it is on screen

function builtinCard(api, b) {
  const { ui } = api;
  const rows = [
    ui.row({
      key: 'style', title: 'ReVIve look for the F10 menu',
      help: "ReVIve's look for the menu over the game, or the classic panel.",
      marks: { unsaved: b.style_pending },
      control: ui.toggle('builtin:style', b.style_new),
    }),
    ui.row({
      key: 'trainer', title: 'Controller in mod menus',
      help: 'Mod menus get controller support, and their input is kept from the game.',
      marks: { restart: true },
      control: ui.toggle('builtin:trainer', b.trainer),
    }),
    ui.row({
      key: 'mfg', title: 'Frame generation unlock',
      help: b.nvidia ? 'Unlocks DLSS frame generation on RTX 30 cards.' : 'For NVIDIA cards only: not offered on this PC.',
      marks: { unsaved: b.mfg_pending, restart: true },
      control: `${b.nvidia ? '' : ui.badge('N/A')}${ui.toggle('builtin:mfg', b.nvidia && b.mfg, { disabled: !b.nvidia, title: b.nvidia ? null : 'NVIDIA cards only' })}`,
    }),
  ].join('');
  return ui.card(`${ui.cardHead('Built in', 'Each takes effect at the next start.', 'spark')}<div class="rows">${rows}</div>`, { accent: true, key: 'builtin' });
}

function modRow(api, m) {
  const { ui, icon } = api;
  const remove = `<button class="btn ghost sm icon-only" data-act="remove" data-name="${ui.esc(m.name)}" title="Remove ${ui.esc(m.name)} (to the Recycle Bin)">${icon('cross', 14)}</button>`;
  const folder = `<button class="btn ghost sm icon-only" data-act="open" data-name="${ui.esc(m.name)}" title="Open its folder: ${ui.esc(m.folder)}">${icon('folder', 14)}</button>`;
  return `<div class="row mod-row${m.on ? '' : ' off'}" data-key="mod-${ui.esc(m.name.toLowerCase())}">
    <div class="mod-name"><div class="mod-ic">${icon('cube', 16)}</div><div class="grow">
      <div class="row-title">${ui.esc(m.name)}${m.on ? '' : '<span class="mark restart">Off</span>'}</div>
      <div class="row-help" title="${ui.esc(m.folder)}">${ui.esc(m.size_text)} · <span class="mono-path">${ui.esc(m.folder)}</span></div></div></div>
    <div class="row-ctl">${folder}${remove}${ui.toggle(`mod:${m.name}`, m.on, { title: m.on ? 'Loaded at the next start: click to keep it but not load it' : 'Kept, not loaded: click to load it at the next start' })}</div></div>`;
}

function modsCard(api, v) {
  const { ui, icon } = api;
  const actions = `<div class="hstack">${ui.btn('Add a mod…', { act: 'add', icon: 'download', kind: 'sm' })}${ui.btn('Open mods folder', { act: 'open', icon: 'folder', kind: 'sm' })}</div>`;
  const drop = `<div class="dropzone" data-key="drop">${icon('download', 18)}<span>Drop a .dll or .asi file here to add it</span></div>`;
  if (!v.mods.length) {
    return ui.card(`${ui.cardHead('Your mods', null, 'cube')}
      <div class="empty" data-key="empty"><div class="empty-ic ambient">${icon('cube', 30)}</div>
        <div class="h2">No mods yet</div><div class="muted">Add a .dll or .asi file, or drop one on this window.</div>
        <div class="hstack center">${ui.btn('Add a mod…', { act: 'add', kind: 'slant' })}${ui.btn('Open mods folder', { act: 'open' })}</div></div>${drop}`,
      { accent: true, key: 'mods' });
  }
  const on = v.mods.filter((m) => m.on).length;
  const sub = `Loaded in this order at the next start. Off: kept, but not loaded. ${on} of ${v.mods.length} on.`;
  return ui.card(`${ui.cardHead('Your mods', sub, 'cube', actions)}
    <div class="rows" data-key="list">${v.mods.map((m) => modRow(api, m)).join('')}</div>${drop}`, { accent: true, key: 'mods' });
}

function html(api, v) {
  const { ui } = api;
  return `<div class="page-head" data-key="head"><div><h1 class="h1">Mods</h1>
      <div class="sub">Mods are .dll or .asi files the game loads at its start.</div></div></div>
    <div class="glass card tight warnline" data-key="warn">${ui.infoLine('A mod can break after a game or ReVIve update: turn it off here if the game stops starting.', 'attn')}</div>
    ${builtinCard(api, v.builtin)}
    ${modsCard(api, v)}`;
}

export function mount(el, api) {
  let view = null;
  const draw = (v) => { if (v) { view = v; api.render(el, html(api, v)); } };
  const load = async () => draw(await api.invoke('mods_view'));
  const act = async (cmd, args) => { try { draw(await api.call(cmd, args)); } catch { load(); } };

  el.addEventListener('ui-change', (e) => {
    const { name, value } = e.detail;
    if (name?.startsWith('builtin:')) act('mods_set_builtin', { key: name.slice(8), on: value });
    else if (name?.startsWith('mod:')) act('mods_toggle', { name: name.slice(4), on: value });
  });
  el.addEventListener('click', async (e) => {
    const b = e.target.closest('[data-act]');
    if (!b || !el.contains(b)) return;
    const name = b.dataset.name;
    switch (b.dataset.act) {
      case 'add': act('mods_add_dialog'); break;
      case 'open': api.invoke('mods_open_folder', { name: name ?? null }).catch((err) => api.toast(String(err), 'err')); break;
      case 'remove': {
        const ok = await api.confirm({
          title: `Remove ${name}?`,
          text: 'It goes to the Recycle Bin and the game no longer loads it. You can restore it from there. To keep it but not load it, turn it off instead.',
          yes: 'Remove', danger: true,
        });
        if (ok) act('mods_remove', { name });
        break;
      }
    }
  });

  shown = { draw };
  load();
  return {
    refresh: load,
    unmount() { if (shown?.draw === draw) shown = null; },
  };
}

/** Files dropped on the window: mod files from any page; on this page every file (a wrong one gets the backend's "not a mod"). */
export function global(api) {
  api.on('drop', async (paths) => {
    const take = shown ? paths : paths.filter((p) => MOD_RE.test(p));
    if (!take.length) return;
    try {
      const v = await api.call('mods_add_paths', { paths: take });
      shown?.draw(v);
    } catch { /* the toast says why */ }
  });
}
