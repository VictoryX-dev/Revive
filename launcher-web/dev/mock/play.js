// Mock data for the Play page's commands (src/commands/play.rs).
const view = {
  title: 'Ready to play', running: false,
  game_line: 'Your game · E:\\Games\\MyGame',
  game: { name: 'Your game', folder: 'E:\\Games\\MyGame', splash: true, logo: true, key: 'mock' },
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

const handlers = {
  play_view: () => structuredClone(view),
  pick_game_exe: () => structuredClone(view),
  detect_settings: (_, m) => { m.toast('Set up for this PC: already on the Quality profile.'); return structuredClone(view); },
  set_launch_option: ({ what, value }) => { view.launch[what] = value; if (what === 'console') view.launch.rec_console = value === 'auto' ? null : 'Auto'; return structuredClone(view); },
  create_shortcut: (_, m) => { m.toast('Desktop shortcut created: C:\\Users\\u\\Desktop\\ReVIve Game.lnk'); return structuredClone(view); },
  game_output: () => ['> revive-runtime.exe run game.exe --execute', 'info: ready'],
};

// The game's art in the preview: neutral generated gradients, never a game's own pictures.
const svg = (w, h, body) => `data:image/svg+xml;utf8,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" width="${w}" height="${h}" viewBox="0 0 ${w} ${h}">${body}</svg>`)}`;
const art = {
  splash: svg(1600, 900, '<defs><linearGradient id="a" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#1b2533"/><stop offset="0.55" stop-color="#3a4a62"/><stop offset="1" stop-color="#6b3442"/></linearGradient><radialGradient id="b" cx="0.72" cy="0.35" r="0.5"><stop offset="0" stop-color="#9fb3cf" stop-opacity="0.45"/><stop offset="1" stop-color="#9fb3cf" stop-opacity="0"/></radialGradient></defs><rect width="1600" height="900" fill="url(#a)"/><rect width="1600" height="900" fill="url(#b)"/>'),
  backdrop: svg(480, 270, '<defs><linearGradient id="a" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#111821"/><stop offset="0.6" stop-color="#202a3a"/><stop offset="1" stop-color="#3a1c25"/></linearGradient></defs><rect width="480" height="270" fill="url(#a)"/>'),
  logo: svg(128, 128, '<defs><linearGradient id="a" x1="0" y1="0" x2="1" y2="1"><stop offset="0" stop-color="#3a4a62"/><stop offset="1" stop-color="#6b3442"/></linearGradient></defs><rect width="128" height="128" rx="20" fill="url(#a)"/><circle cx="64" cy="64" r="26" fill="none" stroke="#f0f4fa" stroke-opacity="0.6" stroke-width="6"/>'),
};
Object.assign(handlers, { game_art: () => ({ ...art }) });
export default handlers;
