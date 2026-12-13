// Mock data for the Play page's commands (src/commands/play.rs).
const view = {
  title: 'Ready to play', running: false,
  game_line: 'Grand Theft Auto VI · E:\\Games\\GTA6\\GTA6.Xbox.v1.0.2.1',
  warnings: [],
  setup_done: true,
  steps: { found: true, ready: true, detected: true, played: true, next: 2, desc1: 'Found: the launcher knows where your game is.' },
  stats: { played: '20 h 31 min', last: { value: '34 min ago', note: 'clean exit', crash: false, hover: 'Exited normally.' }, first_start: false },
  why: {
    profile: 'Quality', detected: 'detected 2 days ago', explain: 'AMD Radeon RX 9070 XT, 16 GB: FSR 4 at Native quality.',
    rows: [
      ['Graphics', 'AMD Radeon RX 9070 XT · 15.8 GB', 'FSR upscaling, quality quality', true],
      ['Processor', '8 cores, 16 threads · 3D V-Cache', 'Game threads kept on the fast cores', true],
      ['Memory', '31.1 GB', 'Enough for the full stream budget', true],
      ['Screen', '2560x1440 · 165 Hz', 'Upscaling quality by the card\'s memory', true],
      ['Console', 'Series X', 'The game runs as a Series X', true],
    ],
  },
  launch: {
    console: 'series-x', rec_console: 'Auto', frame_rate: '60', rec_cap: null, window: 'fullscreen', can_shortcut: true,
    frame_rates: [['0', 'Game menu (F10)'], ['30', '30 fps'], ['40', '40 fps'], ['60', '60 fps (recommended)'], ['120', '120 fps'], ['240', '240 fps']].map(([v, label]) => ({ v, label })),
    windows: [['game', 'Game menu (F10)'], ['windowed', 'Windowed'], ['borderless', 'Borderless'], ['fullscreen', 'Fullscreen']].map(([v, label]) => ({ v, label })),
  },
  output: { lines: 0, exit: null },
};

export default {
  play_view: () => structuredClone(view),
  pick_game_exe: () => structuredClone(view),
  detect_settings: (_, m) => { m.toast('Set up for this PC: already on the Quality profile.'); return structuredClone(view); },
  set_launch_option: ({ what, value }) => { view.launch[what] = value; if (what === 'console') view.launch.rec_console = value === 'auto' ? null : 'Auto'; return structuredClone(view); },
  create_shortcut: (_, m) => { m.toast('Desktop shortcut created: C:\\Users\\you\\Desktop\\ReVIve Game.lnk'); return structuredClone(view); },
  game_output: () => ['> revive-runtime.exe run game_scarlett_master.exe --execute', 'info: ready'],
};
