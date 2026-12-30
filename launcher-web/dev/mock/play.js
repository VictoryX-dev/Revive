// Mock data for the Play page's commands (src/commands/play.rs).
import { shellState } from './shell.js';
const view = {
  sessions: [
    { started: 1798475000, modified: 1798475100 },
    { started: 1797320000, modified: 1797320460 },
    { started: 1797311000, modified: 1797311004 },
  ],
  title: 'Ready to play', get running() { return shellState.running; }, get preparing() { return shellState.preparing; },
  game_line: 'Your game · E:\\Games\\MyGame',
  game: { name: 'Your game', folder: 'E:\\Games\\MyGame', splash: true, logo: true, key: 'mock' },
  warnings: [],
  shader_pack_nudge: { show: false, dxc_ready: true },
  setup_done: true,
  steps: { found: true, ready: true, detected: true, played: true, next: 2, desc1: 'Found: the launcher knows where your game is.' },
  stats: { played: '20 h 31 min', last: { value: '34 min ago', note: 'clean exit', crash: false, hover: 'Exited normally.' }, first_start: false },
  why: {
    profile: 'Quality', detected: 'detected 2 days ago', explain: 'AMD Radeon RX 9070 XT, 16 GB: FSR 4 at Native quality.',
    rows: [
      ['Graphics', 'AMD Radeon RX 9070 XT · 15.8 GB', 'FSR with native anti-aliasing', true],
      ['Processor', '8 cores, 16 threads · 3D V-Cache', 'Game threads kept on the fast cores', true],
      ['Memory', '31.1 GB', 'Enough for the full stream budget', true],
      ['Screen', '2560x1440 · 165 Hz', 'Upscaling quality by the card\'s memory', true],
      ['Console', 'Series X', 'The game runs as a Series X', true],
    ],
  },
  hardware: {
    gpu_name: 'AMD Radeon RX 9070 XT',
    arch_tier: 'AMD RDNA 4',
    driver: '32.0.21025.1024',
    vram: '15.8 GB',
    vram_budget: 'Series X · 6,236 MB stream budget',
    vram_tone: 'ok',
    upscaler: {
      active: 'FSR 4.1.2 · Native',
      dll: 'FSR 4.1.2 (RDNA 4 ML upscaler)',
      fg: 'FSR Frame Generation ready',
      tone: 'ok',
    },
    cache: {
      status: 'Warm',
      tone: 'ok',
      compiled_blobs: 4127,
      manifest_entries: 4127,
      drawn_pipelines: 1850,
      detail: '4,127 compiled blobs cached · 1,850 drawn',
    },
    shader_pack: {
      present: true,
      valid: true,
      entries: 342,
      size_text: '18.4 MB',
      dxc_available: true,
    },
    nv_profile: {
      applicable: false,
      configured: null,
      mb: null,
      recommended_mb: null,
      can_fix: false,
      shader_cache_disabled: false,
      shader_cache_warning: null,
      tone: 'ok',
      label: 'Not needed (AMD)',
      detail: 'Driver shader-heap override applies to NVIDIA GPUs only',
      command: null,
    },
    power: {
      throttled: false,
      kind: 'ok',
      effective_mode: 2,
      on_battery: false,
      tone: 'ok',
      label: 'Balanced (AC)',
      detail: 'No Windows Energy Saver or power-plan CPU throttling detected',
    },
    vram_usage: {
      available: true,
      tone: 'ok',
      used_mb: 1420,
      total_mb: 16179,
      background_mb: 180,
      label: '1.4 of 15.8 GB in use',
      detail: 'Background GPU apps: steamwebhelper.exe (180 MB)',
      apps: [{ name: 'steamwebhelper.exe', mb: 180, processes: 2 }],
    },
  },
  seeds: {
    run_file: 'run-20261213T101500Z.log',
    ago: '34 min ago',
    new_pipelines: 6,
    waited_pipelines: 2,
    longest_wait_ms: 84,
    catalogue_pipelines: 4127,
    samples: [
      { pso: '9a4c1e02f8b13d77c0412e88a9b35f10', ms: 84 },
      { pso: '3f18b20c7d91e4a56012c9f481b70d2e', ms: 39 },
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
  run_performance: ({ started }) => {
    if (started === 1797311000) return null;
    const recent = started === 1798475000;
    return {
      series: 'X', render: recent ? '2560x1440' : '1712x960', upscale: '2560x1440', output: '2560x1440',
      frame_generation: false, ray_tracing: true, target_fps: 60,
      samples: recent ? 15 : 10, avg_fps: recent ? 55.91 : 50.83,
      at_target_percent: recent ? 26.67 : 0, worst_ms: recent ? 520.7 : 59.3,
      p95_ms: recent ? 21.2 : 23.8, pipeline_wait_ms: recent ? 2400 : null,
      uncached: recent ? 0 : 1514,
      mean_draws: recent ? 6058.2 : 5900, median_busy_pct: recent ? 100 : null,
      peak_local_mib: recent ? 9265 : null, peak_budget_pct: recent ? 81.03 : null,
      slow_reports: recent ? 2 : 1,
      trend: recent ? [43.9, 53.8, 50.4, 53.8, 54.5, 54.9, 57, 57.8, 55.7, 58.1, 59.8, 60, 60, 60, 59]
        : [50, 52.3, 43.1, 55, 53.8, 49.1, 52.4, 51.9, 51.6, 49.1],
    };
  },
  pick_game_exe: () => structuredClone(view),
  detect_settings: (_, m) => { m.toast('Set up for this PC: already on the Quality profile.'); return structuredClone(view); },
  set_launch_option: ({ what, value }) => {
    if (what === 'sdk_install' || what === 'sdk_cancel') return structuredClone(view);
    view.launch[what] = value;
    if (what === 'console') view.launch.rec_console = value === 'auto' ? null : 'Auto';
    return structuredClone(view);
  },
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
