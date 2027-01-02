// Mock data for the Settings page's commands (src/commands/settings.rs): the same shape as the
// Rust view, a few rows per category.
import shell, { shellState } from './shell.js';

const o = (v, label) => ({ v, label });
const marks = (changed = false, unsaved = false, restart = true) => ({ changed, unsaved, restart });
const r = (key, title, help, control, extra = {}) => ({ key, title, help, tip: help, marks: marks(), control, rec: null, ...extra });

function speakerVolume(value = 'auto') {
  const options = [o('auto', 'Auto'), o('0', 'Mute')];
  for (let n = 10; n <= 100; n += 10) options.push(o(String(n), n + '%'));
  const level = options.some((item) => item.v === value) ? value : 'auto';
  return {
    control: { type: 'select', value: level, options },
    rec: value === 'auto' ? null : { label: 'Auto', value: 'auto' },
  };
}

const cats = [
  { name: 'Display', icon: 'monitor', about: 'The window, the size the game draws at, and the frame-rate cap.', main: [
    r('o:window', 'Window at the start', 'A window, borderless or fullscreen. Alt+Enter switches it in the game.', { type: 'select', value: 'fullscreen', options: [o('game', 'Game menu (F10)'), o('windowed', 'Windowed'), o('borderless', 'Borderless'), o('fullscreen', 'Fullscreen')] }, { marks: marks(true) }),
    r('g:resolution', 'Resolution', 'The size the game draws at. Higher is sharper, but slower.', { type: 'select', value: 'default', options: [o('default', 'Auto (screen)'), o('1920x1080', '1920x1080'), o('2560x1440', '2560x1440'), o('3840x2160', '3840x2160')] }),
    r('o:frame_rate', 'Frame-rate cap', 'Highest frames per second. A steady cap feels smoother than a high one.', { type: 'select', value: '60', options: [o('0', 'Game menu (F10)'), o('30', '30 fps'), o('60', '60 fps (recommended)'), o('120', '120 fps')] }),
    r('s:stretch', 'Picture shape', 'Stretch the picture to fill the window instead of keeping its shape.', { type: 'seg', value: '0', options: [o('0', 'Keep'), o('1', 'Stretch')] }),
  ], more: [
    r('g:exposure', 'Brightness (exposure)', 'Makes the whole picture brighter or darker.', { type: 'slider', value: 'default', options: [o('default', 'Auto'), o('-1', '-1'), o('-0.5', '-0.5'), o('0.5', '+0.5'), o('1', '+1')] }),
    r('g:sync_interval', 'Wait for the screen (V-Sync)', 'Waits for the screen\'s refresh. Only used with no frame-rate cap.', { type: 'seg', value: 'default', options: [o('default', 'Auto'), o('0', 'Off'), o('1', 'On')] }),
  ], more_changed: 0 },
  { name: 'Upscaling & frames', icon: 'spark', about: 'How the picture is drawn and scaled up, and frames made between real ones.', main: [
    r('g:upscaler', 'Upscaler', 'Draws smaller, then scales up sharply: more FPS, slightly softer.', { type: 'seg', value: 'fsr', options: [o('default', 'Auto'), o('off', 'Off'), o('fsr', 'FSR'), o('dittosr', 'DittoSR')] }, { marks: marks(true) }),
    r('g:upscaler_mode', 'Upscaling quality', 'Quality is sharper; Balanced and Performance give more FPS.', { type: 'select', value: 'native', options: [o('default', 'Auto (quality)'), o('native', 'Native'), o('quality', 'Quality'), o('balanced', 'Balanced'), o('performance', 'Performance')] }, { marks: marks(true), rec: { label: 'Quality', value: 'quality' } }),
    r('g:upscaler_sharpening', 'Sharpening', 'Crispness after upscaling. Too much looks grainy.', { type: 'slider', value: '0.2', options: [o('default', 'Auto'), o('0', '0'), o('0.2', '0.2'), o('0.4', '0.4'), o('0.6', '0.6')] }),
    r('g:ray_regeneration', 'FSR Ray Regeneration', 'Uses AMD FidelityFX Ray Regeneration on ray-traced reflections before FSR upscaling (needs fidelityfx\\amd_fidelityfx_denoiser_dx12.dll). AMD Radeon RX 9000 (RDNA 4) only.', { type: 'seg', value: 'default', options: [o('default', 'Auto'), o('off', 'Off'), o('on', 'On')] }, { marks: marks(false, false, false), sdk: { kind: 'fidelityfx', name: 'FidelityFX 2.4.0', dll: 'amd_fidelityfx_denoiser_dx12.dll', ready: true } }),
    r('g:frame_generation', 'Frame generation', 'Adds frames between real ones: smoother, a little more input delay.', { type: 'seg', value: 'off', options: [o('default', 'Auto'), o('off', 'Off'), o('2x', '2x')] }, { marks: marks(true) }),
  ], more: [
    r('s:native_taa', 'Native 1440p TAA (experimental)', 'Full resolution on Series X at 2560×1440. Turn off upscaling and leave TAA enabled.',
      { type: 'seg', value: 'off', options: [o('off', 'Off'), o('on', 'On')] }),
  ], more_changed: 0 },
  { name: 'World & detail', icon: 'layers', about: 'What the game draws: the console it targets and its textures.', main: [
    r('o:console', 'Console', 'Which console the game thinks it runs on. Auto picks by your card\'s memory.', { type: 'seg', value: 'series-x', options: [o('auto', 'Auto'), o('series-x', 'Series X'), o('series-s', 'Series S')] }, { marks: marks(true), rec: { label: 'Auto', value: 'auto' } }),
  ], more: [], more_changed: 0, untested: true },
  { name: 'Performance', icon: 'gauge', about: 'Memory budgets, mesh draws and checks at startup.', main: [
    r('o:stream_budget', 'Stream budget', 'Memory for streamed textures. Auto suits your card; lower only if textures stall.', { type: 'budget', value: 'auto', mb: 2000, min: 500, max: 6236, options: [o('auto', 'Auto'), o('custom', 'Custom')] }),
  ], more: [
    r('s:mesh_count', 'Skip empty mesh draws', 'Auto checks all eligible mesh draws on any compatible GPU. Off restores the original behavior.',
      { type: 'seg', value: 'auto', options: [o('auto', 'Auto'), o('off', 'Off'), o('heap', 'Heap only'), o('all', 'All')] }),
  ], more_changed: 0 },
  { name: 'Performance overlay', icon: 'chart', about: 'The FPS and frame-time overlay (F9 in the game).', main: [
    r('o:perf_overlay', 'FPS overlay at start', 'Shows FPS and frame times from the start. F9 shows or hides it in the game.', { type: 'seg', value: 'game', options: [o('game', 'Game menu'), o('on', 'On'), o('off', 'Off')] }),
  ], more: [], more_changed: 0, hud: true },
  { name: 'Controls', icon: 'pad', about: 'Pads, button pictures and the DualSense\'s extras.', main: [
    r('s:ds_speaker_volume', 'Controller speaker volume', 'Set the volume of calls and police radio on DualSense. Zero mutes the speaker. Auto uses the connection default. Vibration stays independent.', speakerVolume().control),
    r('o:ds_triggers', 'DualSense triggers', 'Trigger resistance and rumble on a DualSense, over USB and Bluetooth.', { type: 'seg', value: 'on', options: [o('game', 'Game menu'), o('on', 'On'), o('off', 'Off')] }),
  ], more: [], more_changed: 0 },
  { name: 'In-game menu', icon: 'menu', about: 'The menu over the game (F10): its look and language.', main: [
    r('s:style', 'Menu look', 'ReVIve\'s look or the classic panel for the F10 menu.', { type: 'seg', value: 'new', options: [o('new', 'ReVIve'), o('classic', 'Classic')] }, { marks: marks(false, false, false) }),
  ], more: [], more_changed: 0 },
  { name: 'Fixes & tweaks', icon: 'bandage', about: 'Corrects mistakes in the game\'s own missions. Each one is optional and off at first.', saves: true, main: [
    r('s:fix_lost_lines', 'Restore lost lines', 'Spoken lines that never played are heard, and a few no longer repeat without end.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_mission_mixups', 'Clear mission mix-ups', 'In missions, orders meant for one person, car or lift no longer go to another.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_stuck_moments', 'Keep things moving', 'Trains run again after one mission, and a partner you call turns up.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_stunt_jumps', 'Keep stunt jumps on', 'Stunt jumps no longer stay off after one mission when you leave its car at the wrong moment.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_script_time', 'Steady mission timing', 'Button prompts, waits and reactions in missions last as long at a high frame rate as at 30 FPS.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_full_picks', 'Full random choice', 'Random picks of a line, a place or a move can also give the last one on their list.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_minigame_controls', 'Full minigame controls', 'The twin-stick arcade shooter also aims and fires straight up and down.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
  ], more: [
    r('s:fix_hideout_talks', 'Talks at hideouts', 'At six hideouts the talk starts half the time; in the original game it never does. May be intended.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_wanted_limit', 'Five stars after missions', 'After eight missions the wanted level stops at five stars again, not at six. May be intended.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_unsure_timing', 'Steady timing in more places', 'More waits and steps last as long at a high frame rate as at 30 FPS. Some could become too slow.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_second_group', 'Player against both groups', 'In one encounter you are set against a second group too, not twice against the first. May be intended.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_own_dispute', 'Everyone their own dispute', 'In one encounter with cars, the second and third person end by their own dispute, not the first one\'s. May be intended.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_sleep_scene', 'Both ways to go to sleep', 'Going to sleep shows its other scene, the one with the alarm, half the time. May be intended.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_soft_triggers', 'Easier breathing', 'Meditation accepts both triggers pressed most of the way, not only fully. May be intended.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_tiring_prompt', 'Prompts that do not tire', 'In one fight challenge each button prompt starts as easy as the first. May be intended.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_tv_call', 'Television after a call', 'The television comes on as soon as a phone call ends, not when the phone closes.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_water_level', 'All water levels', 'A water level chosen at random can also be the normal one, not only low or high. May be intended.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_third_mood', 'Third mood in talks', 'In story talks a third mood can come even when the two leads are not on good terms. Probably intended.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_hideout_remark', 'One more hideout remark', 'At one more hideout a general remark is heard half the time. The usual reminder can follow right after it.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_moved_furniture', 'Clear the old furniture', 'When the safehouse furniture is moved, the old set goes at once. Another set may then stay.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
    r('s:fix_middle_lift', 'Hold the middle lift', 'In one mission the middle lift waits when you leave your companion in it. Risky: it may stay open and stop the mission.', { type: 'toggle', value: false }, { marks: marks(false, false, true) }),
  ], more_changed: 0 },
  { name: 'Launcher & look', icon: 'window', about: 'What this launcher does at the start of the game, and how it looks.', main: [
    r('o:intro', 'Play the intro video', 'Off goes straight to the game.', { type: 'toggle', value: false }),
    r('o:trainer', 'Controller in mod menus', 'Mod menus get controller support. On by default.', { type: 'toggle', value: true }),
    r('o:all_cards', 'Show every card maker\'s options', 'Also shows options only other makers\' cards use (DLSS, Reflex, Anti-Lag 2).', { type: 'toggle', value: false }, { marks: marks(false, false, false) }),
    r('o:plain_background', 'Plain background', 'A plain dark window instead of the picture and the glass panels.', { type: 'toggle', value: false }, { marks: marks(false, false, false) }),
  ], more: [], more_changed: 0 },
];
cats.forEach((c) => { c.changes = [...c.main, ...c.more].filter((x) => x.marks.changed).length; });

const hud = {
  path: 'C:\\Users\\u\\AppData\\Local\\ReVIve\\data\\7952987A\\menu_style.ini',
  custom: false,
  preview: { x: 15, y: 15, w: 272, h: 230, accent: '#ff1a27', opacity: 0.9, bar: false, anchor: 'top-left', header: true, accent_bar: true, widgets: ['FPS', 'Frame time', '1% low', 'Graph', 'VRAM'] },
  rows: [
    { key: 'h:hud_preset', title: 'Preset', help: 'What the HUD shows. Shift+F9 goes through the presets while playing.', marks: {}, core: true, kind: 'choice', value: 'standard', default: 'standard', options: [o('minimal', 'Minimal: FPS only, small'), o('standard', 'Standard: key metrics and the frame-time graph (default)'), o('detailed', 'Detailed: everything'), o('custom', 'Custom: your own list')] },
    { key: 'h:hud_scale', title: 'Size', help: 'How large the HUD and its letters are.', marks: {}, core: true, kind: 'number', value: '100', default: '100', unit: '%', min: 50, max: 200 },
    { key: 'h:hud_accent', title: 'Accent colour', help: 'The accent bar, the header and the graph\'s target line.', marks: {}, core: false, kind: 'accent', value: 'auto', color: '#ff1a27', options: [o('auto', 'the theme\'s own (default)'), o('red', 'red'), o('amber', 'amber'), o('cyan', 'cyan')] },
    { key: 'h:hud_header', title: 'Header', help: 'The REVIVE header with the preset\'s name over the panel.', marks: {}, core: false, kind: 'switch', value: '1', default: '1' },
  ],
};

// The preview offers a native 1440p setup and shows the reduced-scale
// warning when trying the 4K example. Hardware detection lives in Rust.
function tune() {
  const res = find('g:resolution').control.value;
  const lower = res === '3840x2160';
  const values = {
    ...(res === 'default' ? { 'g:resolution': '2560x1440' } : {}),
    'o:console': 'series-x', 'o:frame_rate': '60', 'g:upscaler': 'fsr',
    'g:upscaler_mode': lower ? 'balanced' : 'native', 'g:frame_generation': 'off',
  };
  const rows = Object.entries(values).map(([key, to]) => ({ row: find(key), to })).filter(({ row, to }) => row.control.value !== to);
  const label = (row, v) => row.control.options.find((x) => x.v === v)?.label ?? v;
  const conflicts = rows.filter(({ row }) => row.marks.unsaved).map(({ row }) => row.title);
  return {
    gpu: 'AMD Radeon RX 9070 XT',
    blocked: shellState.running ? 'Close the game first.' : conflicts.length ? `Save or revert your unsaved changes first: ${conflicts.join(', ')}.` : null,
    changes: rows.map(({ row, to }) => ({ key: row.key, value: to, title: row.title, instant: row.key.startsWith('o:'), from: label(row, row.control.value), to: label(row, to) })),
    reasons: [lower ? 'Balanced upscaling leaves the card more room at this screen size.' : 'Native AA keeps the full output resolution.', 'Frame generation stays off for a lower input delay.'],
    lower_scale: lower, lower_output: false,
  };
}

const sdk_downloads = {
  gpu_vendor: 'amd',
  all_cards: false,
  running: false,
  busy: false,
  blocked: null,
  job: { active: false, kind: null, phase: 'idle', pct: null, bytes_done: 0, bytes_total: 0, step_label: '' },
  bundles: [
    {
      kind: 'fidelityfx',
      name: 'AMD FidelityFX',
      version: 'v2.4.0',
      features: 'FSR 4 / 3.1 + Frame Generation + Ray Regeneration',
      install_label: 'Install FidelityFX',
      vendor: 'amd',
      upscaler: true,
      relevant: true,
      recommended: true,
      installed: true,
      partial: false,
      can_install: true,
      required_dlls: ['amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll', 'amd_fidelityfx_framegeneration_dx12.dll', 'amd_fidelityfx_denoiser_dx12.dll'],
      present_dlls: ['amd_fidelityfx_loader_dx12.dll', 'amd_fidelityfx_upscaler_dx12.dll', 'amd_fidelityfx_framegeneration_dx12.dll', 'amd_fidelityfx_denoiser_dx12.dll'],
      missing_dlls: [],
    },
    {
      kind: 'xess',
      name: 'Intel XeSS',
      version: 'v3.0.2',
      features: 'XeSS + XeFG + XeLL',
      install_label: 'Install XeSS 3',
      vendor: 'intel',
      upscaler: true,
      relevant: true,
      recommended: false,
      installed: true,
      partial: false,
      can_install: true,
      required_dlls: ['libxess.dll', 'libxess_fg.dll', 'libxell.dll'],
      present_dlls: ['libxess.dll', 'libxess_fg.dll', 'libxell.dll'],
      missing_dlls: [],
    },
    {
      kind: 'dlss',
      name: 'NVIDIA DLSS 4',
      version: 'v310.9.16',
      features: 'SR + FG + Transformer Ray Reconstruction',
      install_label: 'Install DLSS 4',
      vendor: 'nvidia',
      upscaler: true,
      relevant: false,
      recommended: false,
      installed: false,
      partial: false,
      can_install: true,
      required_dlls: ['nvngx_dlss.dll', 'nvngx_dlssd.dll', 'nvngx_dlssg.dll'],
      present_dlls: [],
      missing_dlls: ['nvngx_dlss.dll', 'nvngx_dlssd.dll', 'nvngx_dlssg.dll'],
    },
  ],
};

const view = () => ({
  dirty: shellState.unsaved > 0, running: shellState.running,
  native_controls: true, provider_ready: find('g:upscaler').control.value === 'fsr',
  sdk_downloads, tune: tune(),
  profiles: { recommended: 'Quality', matching: null, base: 'Quality', differ: 2, items: [
    { name: 'Quality', desc: 'The best picture with a good frame rate: Ultra Quality upscaling, light sharpening, no frame generation.' },
    { name: 'Performance', desc: 'More frames per second: upscaling quality by your card and screen, console and memory on auto, 60 fps.' }] },
  categories: cats, total_changes: cats.reduce((n, c) => n + c.changes, 0), hud,
});

function find(key) {
  for (const c of cats) for (const x of [...c.main, ...c.more]) if (x.key === key) return x;
  return null;
}

function syncSummary() {
  const value = (key) => find(key).control.value;
  const label = (key) => find(key).control.options.find(o => o.v === value(key))?.label;
  const res = value('g:resolution');
  shellState.summary = [
    label('o:console'), res === 'default' ? '1440p' : res,
    value('g:upscaler') === 'fsr' ? 'FSR ' + label('g:upscaler_mode') : label('g:upscaler'),
    value('g:frame_generation') === '2x' ? 'frame generation 2x' : '',
    value('o:frame_rate') !== '0' ? value('o:frame_rate') + ' fps cap' : '', label('o:window'),
  ].filter(Boolean);
}
syncSummary();

export default {
  settings_view: view,
  save_settings: (args, m) => {
    cats.forEach(c => [...c.main, ...c.more].forEach(x => { x.marks.unsaved = false; }));
    return shell.save_settings(args, m);
  },
  search_index: () => cats.flatMap((c, i) => [...c.main.map((x) => [x, false]), ...c.more.map((x) => [x, true])].map(([x, more]) => ({ key: x.key, cat: i, where: c.name, more, title: x.title, help: x.help, words: x.help }))),
  set_setting: ({ key, value }) => {
    const x = find(key);
    if (x) {
      if (key === 's:ds_speaker_volume') Object.assign(x, speakerVolume(value));
      else if (x.control.type === 'toggle') x.control.value = value === 'true' || value === '1';
      else x.control.value = value;
      if (key === 'o:plain_background') shellState.plain_background = value === 'true';
      if ((key.startsWith('g:') || key.startsWith('s:')) && !x.marks.unsaved) { x.marks.unsaved = true; shellState.unsaved += 1; }
      syncSummary();
    }
    return view();
  },
  apply_profile: ({ name }, m) => {
    if (name === 'auto-tune') {
      const p = tune();
      if (p.blocked) throw new Error(p.blocked);
      for (const { key, value, instant } of p.changes) {
        const row = find(key);
        row.control.value = value;
        if (!instant) { row.marks.changed = true; row.marks.unsaved = false; }
      }
      syncSummary();
      m.toast('Saved the settings for this PC.');
      return view();
    }
    if (name === 'native-1440p' || name === 'native-2160p') {
      if (shellState.running || !view().provider_ready) throw new Error('Native AA unavailable');
      for (const [k, value] of [['resolution', name === 'native-1440p' ? '2560x1440' : '3840x2160'], ['upscaler_mode', 'native'], ['frame_generation', 'off']]) {
        const row = find('g:' + k);
        if (row.control.value === value) continue;
        row.control.value = value;
        if (!row.marks.unsaved) shellState.unsaved += 1;
        row.marks.changed = true;
        row.marks.unsaved = true;
      }
      syncSummary();
      cats.forEach((c) => { c.changes = [...c.main, ...c.more].filter((x) => x.marks.changed).length; });
      return view();
    }
    m.toast(`Recommended for this PC: 3 game settings changed (see Game settings); saved at the next Play. (${name})`);
    shellState.unsaved = 3;
    return view();
  },
  revert_settings: () => { shellState.unsaved = 0; cats.forEach((c) => [...c.main, ...c.more].forEach((x) => { x.marks.unsaved = false; })); return view(); },
  reset_all_settings: (_, m) => { m.toast('Every setting is back to its default. Press Save to write the game settings.'); return view(); },
  export_settings: (_, m) => { m.toast('Settings exported to C:\\Users\\u\\revive-settings.toml.'); return view(); },
  import_settings: () => view(),
  saves_backup_zip: (_, m) => m.toast('Saves backed up to C:\\Users\\u\\SaveGameBackup-2027-01-31-20-15-09.zip.'),
  saves_pick_zip: () => ({ path: 'C:\\Users\\u\\SaveGameBackup-2027-01-31-20-15-09.zip', name: 'SaveGameBackup-2027-01-31-20-15-09.zip', files: 62, size: '4.5 MB' }),
  saves_restore_zip: (_, m) => m.toast('Saves restored. The ones they replaced are in Tools, under the save backups.'),
};
