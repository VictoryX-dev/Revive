// Mock data for the shell's commands (src/commands/shell.rs).
export const shellState = {
  running: false, closing: false, preparing: false,
  get can_play() { return !this.preparing; },
  get blockers() { return this.preparing ? ['Preparing pipelines'] : []; },
  get blocker() { return this.blockers[0] || null; },
  summary: ['Series X', '1440p', 'FSR Native', '60 fps cap', 'fullscreen'],
  unsaved: 0, first_start: false, crashed: false, mods_on: 2, copying: false,
  runtime: '0.1.0', launcher: 'developer build', update: { state: 'developer' },
  plain_background: false, guide: false, import_offer: false, game_art_key: 'mock',
};

export default {
  shell_view: () => ({ ...shellState }),
  window_icon: () => null,
  launcher_theme: () => null,
  poll: () => ({ ...shellState }),
  play_or_close: (_, m) => {
    if (shellState.preparing) return { ...shellState };
    shellState.running = !shellState.running;
    m.toast(shellState.running ? 'Game started.' : 'Game exited with code 0 (0x00000000)', 'ok');
    return { ...shellState };
  },
  save_settings: (_, m) => { if (shellState.unsaved) m.toast(`Settings saved (${shellState.unsaved} changes): they apply at the next start.`); shellState.unsaved = 0; return { ...shellState }; },
  dismiss_guide: () => null,
  update_install: (_, m) => { m.toast('Downloading the update… (preview)', 'info'); return { ...shellState }; },
  update_check: () => ({ ...shellState }),
  guide_view: () => ({
    paths: [['Game', 'ok', 'found'], ['Runtime', 'ok', 'revive-runtime 0.1.0'], ['FidelityFX (FSR)', 'ok', 'all three DLLs'], ['Saves and settings', 'ok', 'writable'], ['Cache', 'warn', 'will be made at the first start']].map(([what, kind, text]) => ({ what, check: { kind, text } })),
    cache_filled: true,
    settings: [['Console: auto', false, 'Series S on a card under 12 GB'], ['Stream budget: auto', true, 'lower on a card with less memory'], ['Frame-rate cap: 60', true, 'the default'], ['Intro video: skipped', true, 'straight to the game']],
  }),
  guide_use_defaults: () => null,
  import_view: () => importState(),
  import_set_folder: ({ folder }) => { importFolder = folder; return importState(); },
  import_pick_folder: () => { importFolder = 'C:\\Users\\u\\Downloads\\VictoryX-r6'; return importState(); },
  import_start: (_, m) => { m.toast('saves and settings imported: 14 files, 0.3 GB.'); shellState.import_offer = false; return { ...importState(), open: false }; },
  import_close: () => { shellState.import_offer = false; return null; },
};

let importFolder = '';
function importState() {
  const ok = !!importFolder;
  return {
    folder: importFolder, has_cache: ok, no_runtime: false, error: null, progress: null, open: true, can: ok,
    root: ok ? { kind: 'ok', text: `earlier install at ${importFolder}` } : { kind: 'warn', text: 'no folder chosen' },
    copies: ok ? ['storage', 'settings.ini', 'menu_style.ini', 'controls.ini', 'cache'] : null,
  };
}
