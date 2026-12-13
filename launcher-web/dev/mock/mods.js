// Mock data for the mods page's commands (src/commands/mods.rs), the same JSON shape.
// `?empty` in the URL starts with no mods; `?amd` on a non-NVIDIA card (preview.html?empty#mods).
const USER = 'C:\\Users\\Player\\AppData\\Local\\VictoryX\\mods';
const PKG = 'C:\\Games\\ReVIve\\mods';
const st = {
  builtin: { style_new: true, style_pending: false, trainer: true, mfg: false, mfg_pending: false, nvidia: !location.search.includes('amd') },
  saved: { style_new: true, mfg: false },
  mods: location.search.includes('empty') ? [] : [
    { name: 'BetterCamera.asi', on: true, size: 184320, folder: PKG, user: false },
    { name: 'ReShadeBridge.dll', on: true, size: 2621440, folder: USER, user: true },
    { name: 'TrainerMenu.asi', on: false, size: 96256, folder: USER, user: true },
  ],
};

const size = (b) => (b >= 1 << 20 ? `${(b / (1 << 20)).toFixed(1)} MB` : `${Math.round(b / 1024)} KB`);
const view = () => ({
  builtin: { ...st.builtin },
  mods: st.mods.map((m) => ({ ...m, size_text: size(m.size) })),
  user_folder: USER,
  running: false,
});
const find = (name) => st.mods.find((m) => m.name === name);

export default {
  mods_view: () => view(),
  mods_set_builtin: ({ key, on }) => {
    const b = st.builtin;
    if (key === 'style') { b.style_new = on; b.style_pending = on !== st.saved.style_new; }
    if (key === 'trainer') b.trainer = on;
    if (key === 'mfg') {
      if (!b.nvidia) throw new Error('For NVIDIA cards only: not offered on this PC.');
      b.mfg = on; b.mfg_pending = on !== st.saved.mfg;
    }
    return view();
  },
  mods_toggle: ({ name, on }, m) => {
    const f = find(name);
    if (f) { f.on = on; m.toast(`${name} is ${on ? 'loaded' : 'not loaded'} at the next start.`, 'ok'); }
    return view();
  },
  mods_add_dialog: (_, m) => {
    const name = `NewMod${st.mods.length + 1}.asi`;
    st.mods.push({ name, on: true, size: 51200, folder: USER, user: true });
    m.toast(`${name} added: it loads at the next start.`, 'ok');
    return view();
  },
  mods_add_paths: ({ paths }, m) => {
    for (const p of paths) {
      const name = p.split(/[\\/]/).pop();
      if (!/\.(dll|asi)$/i.test(name)) { m.toast(`Not added: ${name} is not a mod: the game loads .dll and .asi files`, 'err'); continue; }
      st.mods = st.mods.filter((x) => x.name.toLowerCase() !== name.toLowerCase() || x.folder !== USER);
      st.mods.push({ name, on: true, size: 40960, folder: USER, user: true });
      m.toast(`${name} added: it loads at the next start.`, 'ok');
    }
    return view();
  },
  mods_remove: ({ name }, m) => {
    st.mods = st.mods.filter((x) => x.name !== name);
    m.toast(`${name} moved to the Recycle Bin: it is not loaded any more.`, 'ok');
    return view();
  },
  mods_open_folder: ({ name }, m) => { m.toast(`(preview) Opens ${name ? find(name)?.folder : USER}`, 'info'); return null; },
};
