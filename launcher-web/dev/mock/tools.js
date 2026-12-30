// Mock data for the tools page's commands (src/commands/tools.rs), in the same JSON shape.
import { shellState } from './shell.js';

const FIXES = [
  { key: 'pipeline_wait', symptom: 'Short stutters while driving or turning', help: 'A draw whose pipeline is still being made waits for it at most this long a frame, instead of until it is made: the frame goes on, and what it draws shows a frame or two later.', env: 'REVIVE_PIPELINE_WAIT_MS', options: [['', 'Wait until made'], ['8', '8 ms a frame'], ['4', '4 ms a frame']], expert: false },
  { key: 'cores', symptom: 'Stutter on an Intel CPU with E-cores', help: 'The game\'s threads are not bound to the fast cores: Windows places them. On a Ryzen with two core dies, "one die" keeps them on the first.', env: 'REVIVE_CORES', options: [['', 'Fast cores'], ['free', 'Let Windows place'], ['ccd', 'One die (Ryzen)']], expert: false },
  { key: 'fg_hudless', symptom: 'Crashes with frame generation on', help: 'Frame generation gets the picture without the HUD from a second copy: steadier on some drivers, a little more memory.', env: 'REVIVE_FG_HUDLESS', options: [['', 'Off'], ['1', 'On']], expert: false },
  { key: 'dred', symptom: 'GPU device removed', help: 'Records what the graphics card did last, so the log says where it stopped. A little slower.', env: 'REVIVE_D3D12_DRED', options: [['', 'Off'], ['1', 'On']], expert: false },
  { key: 'shader_opt', symptom: 'Broken shaders after a driver update', help: 'Shaders are translated without the optimiser: slower to build, safer on new drivers.', env: 'REVIVE_SHADER_OPT', options: [['', 'Optimised'], ['0', 'Plain']], expert: true, rebuild: true },
  { key: 'upload_ring', symptom: 'Texture pop-in on slow disks', help: 'A larger upload ring for streamed textures (more video memory).', env: 'REVIVE_UPLOAD_RING_MB', options: [['', 'Default'], ['256', '256 MB'], ['512', '512 MB']], expert: true },
];

const st = {
  fixes: { pipeline_wait: '8' },
  extra: 'REVIVE_HDR=1\n# REVIVE_LOG=debug\nREVIVE_HDR=0\nnot a variable',
  cleared: null,
  log_level: null,
  paths: { game_exe: null, runtime_exe: null, fidelityfx_dir: null, dlss_dir: null, game_data_dir: null, game_cache_dir: 'D:\\ReVIve\\cache' },
  backups: [
    { path: 'C:\\Users\\u\\AppData\\Local\\ReVIve\\backups\\saves-20261213T101500Z-launch', ago: '25 min ago', why: 'Before a start', size: '3.1 MB', files: 12 },
    { path: 'C:\\Users\\u\\AppData\\Local\\ReVIve\\backups\\saves-20261212T201000Z-launch', ago: 'yesterday', why: 'Before a start', size: '3.1 MB', files: 12 },
    { path: 'C:\\Users\\u\\AppData\\Local\\ReVIve\\backups\\saves-20261211T190000Z-manual', ago: '2 days ago', why: 'Backed up by you', size: '3.0 MB', files: 12 },
    { path: 'C:\\Users\\u\\AppData\\Local\\ReVIve\\backups\\saves-20261210T190000Z-restore', ago: '3 days ago', why: 'Before a restore', size: '2.9 MB', files: 11 },
  ],
};

const RUNS = [
  { file: 'run-20261213T101500Z.log', ago: '25 min ago', end: 'crash', end_label: 'Crashed', duration: '1 h 12 min' },
  { file: 'run-20261212T201000Z.log', ago: 'yesterday', end: 'clean', end_label: 'Clean exit', duration: '2 h 4 min' },
  { file: 'run-20261211T190000Z.log', ago: '2 days ago', end: 'stopped', end_label: 'Stopped', duration: '14 min' },
  { file: 'run-20261209T180000Z.log', ago: '4 days ago', end: 'unknown', end_label: 'End not recorded', duration: '' },
  { file: 'run-20261208T180000Z.log', ago: '5 days ago', end: 'clean', end_label: 'Clean exit', duration: '3 h 40 min' },
].map((r) => ({ ...r, path: `C:\\Users\\u\\AppData\\Local\\ReVIve\\logs\\${r.file}` }));

function makeLog(n, crash) {
  const out = ['> revive-runtime.exe run "D:\\Games\\MyGame\\game.exe" --execute --console series-x -- -skipToIIS', 'REVIVE_CACHE_DIR=D:\\ReVIve\\cache', 'REVIVE_WARM_FROM_BLOBS=1'];
  const words = ['streaming: area loaded', 'pipelines: warmed 412 from blobs', 'audio: voice pool grown', 'gpu: present 16.6 ms', 'hle: DirectStorage request batch', 'input: pad connected'];
  for (let i = 0; i < n; i++) {
    const t = `[${String(Math.floor(i / 60)).padStart(2, '0')}:${String(i % 60).padStart(2, '0')}.${String(i % 1000).padStart(3, '0')}]`;
    if (i % 97 === 13) out.push(`${t}  WARN gpu: descriptor heap at 91% (${i})`);
    else if (i % 389 === 77) out.push(`${t} ERROR hle: XMemAlloc failed for 64 MB, retrying`);
    else out.push(`${t}  INFO ${words[i % words.length]} #${i}`);
  }
  if (crash) out.push('ReVIve: host GPU failure: device removed: Hung (0x887A0006)', 'exit code: Some(-2005270523)');
  else out.push('exit code: 0');
  return out;
}

function extraView() {
  const lines = st.extra.split('\n');
  const rows = [];
  let on = 0, off = 0, bad = 0;
  const lastOn = (name) => { for (let j = lines.length - 1; j >= 0; j--) if (lines[j].trim().startsWith(`${name}=`)) return j; return -1; };
  lines.forEach((raw, i) => {
    const l = raw.trim();
    if (!l) return;
    const isOff = l.startsWith('#');
    const body = isOff ? l.slice(1).trim() : l;
    const m = body.match(/^([A-Z_][A-Z0-9_]*)=(.*)$/);
    if (!m) { if (!isOff) { bad++; rows.push({ i, kind: 'bad', line: i + 1, why: 'not NAME=value' }); } return; }
    if (isOff) off++; else on++;
    const j = lastOn(m[1]);
    const [tag, tag_kind] = isOff ? ['off', 'faint'] : j !== i && j >= 0 ? [`replaced by line ${j + 1}`, 'faint'] : m[1] === 'REVIVE_HDR' ? ['overrides the launcher', 'warn'] : ['added', 'muted'];
    rows.push({ i, kind: 'var', name: m[1], value: m[2], on: !isOff, tag, tag_kind });
  });
  return { text: st.extra, lines: rows, on, off, bad, can_undo: st.cleared != null && !st.extra.trim() };
}

function advanced() {
  const p = st.paths;
  const legacySharedCaches = [
    'C:\\Users\\u\\AppData\\Local\\VictoryX\\game\\cache',
    'C:\\Users\\u\\AppData\\Local\\VictoryX\\cache',
  ];
  const legacySharedDatas = [
    'C:\\Users\\u\\AppData\\Local\\VictoryX\\game\\data',
    'C:\\Users\\u\\AppData\\Local\\VictoryX\\data',
  ];
  const autoCache = 'C:\\Users\\u\\AppData\\Local\\ReVIve\\cache';
  const autoData = 'C:\\Users\\u\\AppData\\Local\\ReVIve\\data';
  const effectiveCache = p.game_cache_dir || autoCache;
  const effectiveData = p.game_data_dir || autoData;
  const norm = (s) => (s || '').replace(/\//g, '\\').replace(/\\+$/, '').toLowerCase();
  const cacheCheck = legacySharedCaches.some((x) => norm(effectiveCache) === norm(x))
    ? { kind: 'warn', text: "shared with other forks — click auto to isolate ReVIve's cache" }
    : { kind: 'ok', text: 'folder exists' };
  const dataCheck = legacySharedDatas.some((x) => norm(effectiveData) === norm(x))
    ? { kind: 'warn', text: "Shared legacy VictoryX data folder — other forks can overwrite settings.ini here. Clear to use ReVIve's isolated data folder." }
    : { kind: 'ok', text: 'folder exists' };
  const paths = [
    { id: 'game_exe', label: 'Game exe (your own dump)', value: p.game_exe, auto: 'D:\\Games\\MyGame\\game.exe', folder: false, check: { kind: 'ok', text: 'game.exe found' } },
    { id: 'runtime_exe', label: 'Runtime revive-runtime.exe', value: p.runtime_exe, auto: 'C:\\ReVIve\\revive-runtime.exe', folder: false, check: { kind: 'ok', text: 'revive-runtime 0.1.0 (2026.12.09-r9)' }, found: ['C:\\ReVIve\\revive-runtime.exe', 'D:\\old\\ReVIve\\revive-runtime.exe'], hash: 'blake3 4f1c09ab72de55c1' },
    { id: 'fidelityfx_dir', label: 'FidelityFX folder (REVIVE_FSR_PATH)', value: p.fidelityfx_dir, auto: 'C:\\ReVIve\\fidelityfx', folder: true, check: { kind: 'warn', text: 'FSR 3.1 found; FSR 4 needs an RDNA 4 card' } },
    { id: 'dlss_dir', label: 'DLSS folder (REVIVE_DLSS_PATH)', value: p.dlss_dir, auto: null, folder: true, check: { kind: 'bad', text: 'no nvngx_dlss.dll found' }, note: 'NVIDIA\'s nvngx_dlss.dll (and nvngx_dlssg.dll for its frame generation) in a dlss folder beside revive-runtime.exe. ReVIve ships nothing of NVIDIA\'s.' },
    { id: 'game_data_dir', label: 'Data folder: saves and settings (REVIVE_DATA_DIR)', value: p.game_data_dir, auto: autoData, folder: true, check: dataCheck, note: 'Isolated to %LOCALAPPDATA%\\ReVIve\\data by default so other forks cannot overwrite settings.ini or saves.' },
    { id: 'game_cache_dir', label: 'Cache folder (REVIVE_CACHE_DIR)', value: p.game_cache_dir, auto: autoCache, folder: true, check: cacheCheck, note: 'Isolated to %LOCALAPPDATA%\\ReVIve\\cache by default so other forks never contaminate ReVIve\'s pipeline or shader caches.' },
  ];
  const ex = extraView();
  const rows = [
    ['paths', 'REVIVE_CACHE_DIR', effectiveCache, p.game_cache_dir ? 'your cache folder' : 'the default isolated ReVIve cache folder'],
    ['paths', 'REVIVE_DATA_DIR', effectiveData, p.game_data_dir ? 'your data folder' : 'the default isolated ReVIve data folder'],
    ['paths', 'REVIVE_FSR_PATH', 'C:\\ReVIve\\fidelityfx', 'found beside the runtime'],
    ['launch', 'REVIVE_WARM_FROM_BLOBS', '1', 'always: warms all pipelines at the menu'],
    ['launch', 'REVIVE_FRAME_RATE', '60', 'the frame-rate cap'],
    ['launch', 'REVIVE_TRAINER', '1', 'the default'],
    ['launch', 'REVIVE_PROMPTS', 'auto', 'the default'],
    ['launch', 'REVIVE_DS_TRIGGERS', '1', 'the default'],
    ...Object.entries(st.fixes).map(([k, val]) => ['fixes', FIXES.find((f) => f.key === k).env, val, `Fix problems: ${FIXES.find((f) => f.key === k).symptom}`]),
    ...(st.log_level ? [['diagnostics', 'REVIVE_LOG', st.log_level, 'Diagnostics']] : []),
    ...ex.lines.filter((l) => l.kind === 'var' && l.on).map((l) => ['extra', l.name, l.value, `your extra variable${l.tag === 'overrides the launcher' ? ' (overrides the launcher)' : ''}`]),
  ].map(([group, name, value, why]) => ({ group, name, value, why, mine: why.startsWith('your extra variable') }));
  const command = 'revive-runtime.exe run "D:\\Games\\MyGame\\game.exe" --execute --console series-x -- -skipToIIS';
  const bad = paths.filter((x) => x.check.kind === 'bad').length;
  const warn = paths.filter((x) => x.check.kind === 'warn').length;
  return {
    paths,
    paths_summary: bad ? { kind: 'bad', text: `${bad} problem${bad === 1 ? '' : 's'}` } : warn ? { kind: 'warn', text: `${warn} to check` } : { kind: 'ok', text: 'All found' },
    extra: ex,
    log_level: st.log_level,
    rows,
    prefix: 'REVIVE_',
    command,
    workdir: 'C:\\ReVIve',
    preview: rows.map((r) => `${r.name}=${r.value}`).join('\n') + `\n\n${command}`,
    can_shortcut: true,
    shortcut_why: '',
  };
}

function optimizations() {
  return {
    gpu_name: 'AMD Radeon RX 9070 XT',
    arch_tier: 'AMD RDNA 4',
    driver: '32.0.21025.1024',
    vram: '15.9 GB',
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
      total_mb: 16281,
      background_mb: 180,
      label: '1.4 of 15.9 GB in use',
      detail: 'Background GPU apps: steamwebhelper.exe (180 MB)',
      apps: [{ name: 'steamwebhelper.exe', mb: 180, processes: 2 }],
    },
  };
}

function view(tab) {
  const fixesOn = Object.keys(st.fixes).length;
  const v = { crashed: RUNS[0].end === 'crash' && !shellState.running, fixes_on: fixesOn, running: shellState.running };
  const row = (f) => ({ key: f.key, symptom: f.symptom, help: f.help, env: f.env, options: f.options.map(([val, label]) => ({ v: val, label })), value: st.fixes[f.key] || '', rebuild: !!f.rebuild });
  const all = !tab;
  const seeds = {
    run_file: RUNS[0].file,
    ago: RUNS[0].ago,
    new_pipelines: 6,
    waited_pipelines: 2,
    longest_wait_ms: 84,
    catalogue_pipelines: 4127,
    samples: [
      { pso: '9a4c1e02f8b13d77c0412e88a9b35f10', ms: 84 },
      { pso: '3f18b20c7d91e4a56012c9f481b70d2e', ms: 39 },
    ],
  };
  if (all || tab === 'fix') v.fix = { common: FIXES.filter((f) => !f.expert).map(row), expert: FIXES.filter((f) => f.expert).map(row), expert_on: FIXES.filter((f) => f.expert && st.fixes[f.key]).length, seeds, optimizations: optimizations() };
  if (all || tab === 'logs') {
    v.logs = {
      crash: v.crashed ? { ago: '25 min ago', duration: '1 h 12 min', end: 'Host GPU failure · exit 0x887A0005 · device hung 0x887A0006', guidance: 'Record GPU diagnostics for one run.', fix: { key: 'dred', symptom: 'GPU device removed', on: !!st.fixes.dred } } : null,
      runs: RUNS,
      launch_info: advanced().preview,
    };
  }
  if (all || tab === 'saves') {
    v.saves = {
      dir: 'C:\\Users\\u\\AppData\\Local\\ReVIve\\data\\7952987A\\saves',
      entries: [
        { name: 'profile0', ago: '25 min ago', size: '2.8 MB' },
        { name: 'storage.bin', ago: '25 min ago', size: '220 KB' },
        { name: 'photos', ago: '3 days ago', size: '61 KB' },
      ],
      backups: st.backups,
      keep: 10,
      can_import: !shellState.running,
    };
  }
  if (all || tab === 'pc') {
    v.pc = {
      hw: [
        ['* GPU 0', 'AMD Radeon RX 9070 XT [1002:7550] 15.9 GB VRAM, discrete, RDNA 4'],
        ['GPU 1', 'AMD Radeon(TM) Graphics [1002:13C0] 0.5 GB VRAM, integrated'],
        ['CPU', 'AMD Ryzen 7 9800X3D 8-Core Processor: 8 cores, 16 threads, 3D V-Cache'],
        ['Memory', '31.2 GB'],
        ['Page file', '36.0 GB with the page file'],
        ['Monitor', '2560x1440 · 165 Hz'],
        ['Windows', '11 Pro 26300'],
      ],
      ram: '31.2 GB',
      commit: '36.0 GB',
      page_small: true,
      can_shortcut: true,
      shortcut_why: '',
      notes: ['Series X: the card has 16 GB of video memory.', 'Stream budget: auto (the full budget for this card).', 'FSR 4 is available on this card.', 'Game threads kept on the fast cores (one CCD with 3D V-Cache).'],
      warnings: ["Windows' page file is small: memory plus page file is 36 GB; at least 48 GB is advised."],
      optimizations: optimizations(),
    };
  }
  if (all || tab === 'advanced') v.advanced = advanced();
  return v;
}

const logs = {};

export default {
  tools_view: ({ tab }) => view(tab),
  tools_set_fix: ({ key, value }, m) => {
    const f = FIXES.find((x) => x.key === key);
    const was = st.fixes[key] || '';
    if (value) st.fixes[key] = value; else delete st.fixes[key];
    if (f.rebuild && (value || '') !== was) m.toast('Changed: every shader is translated again at the next start (a longer wait once).', 'warn');
    return null;
  },
  tools_fixes_off: (_, m) => { st.fixes = {}; m.toast('Every fix is off again.'); return null; },
  tools_crash_fix_on: (_, m) => { st.fixes.dred = '1'; m.toast('GPU diagnostics enabled.'); return null; },
  tools_zip_report: (_, m) => {
    m.toast('Report zip written: C:\\Users\\u\\AppData\\Local\\ReVIve\\logs\\revive-report-20261213T104000Z.zip (includes 6 new pipelines, 2 stalls > 25 ms)');
    return null;
  },
  tools_log: ({ path }) => {
    const r = RUNS.find((x) => x.path === path);
    if (!r) throw new Error('That run\'s log is gone.');
    const lines = (logs[path] ||= makeLog(r.end === 'crash' ? 4980 : 900, r.end === 'crash'));
    const levels = lines.map((l) => { const s = l.toLowerCase(); return s.includes('error') || s.includes('panicked') || s.includes('failed') ? 2 : s.includes(' warn') || s.includes('warning') ? 1 : 0; });
    return { file: r.file, path, lines, levels, max: 5000 };
  },
  tools_open_folder: ({ which }, m) => { m.toast(`(preview) Explorer opens the ${which} folder.`, 'info'); return null; },
  tools_backup_now: (_, m) => {
    st.backups.unshift({ path: `C:\\Users\\u\\AppData\\Local\\ReVIve\\backups\\saves-${Date.now()}-manual`, ago: 'just now', why: 'Backed up by you', size: '3.1 MB', files: 12 });
    st.backups = st.backups.slice(0, 10);
    m.toast('Backup taken.');
    return null;
  },
  tools_restore: (_, m) => {
    st.backups.unshift({ path: `C:\\Users\\u\\AppData\\Local\\ReVIve\\backups\\saves-${Date.now()}-restore`, ago: 'just now', why: 'Before a restore', size: '3.1 MB', files: 12 });
    m.toast('Backup restored. The saves it replaced were backed up first.');
    return null;
  },
  tools_import_saves: () => { shellState.import_offer = true; return null; },
  tools_detect_again: (_, m) => { m.toast('Hardware read again.'); return null; },
  tools_memory_settings: (_, m) => { m.toast('(preview) Windows\' Performance Options open.', 'info'); return null; },
  tools_shortcut: (_, m) => { m.toast('Desktop shortcut created: C:\\Users\\u\\Desktop\\ReVIve Game.lnk'); return null; },
  tools_set_path: ({ id, value }) => { st.paths[id] = value || null; return null; },
  tools_pick_path: () => false,
  tools_set_extra: ({ text }) => { st.extra = text; return advanced(); },
  tools_extra: ({ op, index, on, text }, m) => {
    const lines = st.extra.split('\n');
    if (op === 'on') { const l = lines[index].replace(/^#\s*/, ''); lines[index] = on ? l : `# ${l}`; st.extra = lines.join('\n'); }
    if (op === 'remove') { lines.splice(index, 1); st.extra = lines.join('\n'); }
    if (op === 'clear') { st.cleared = st.extra; st.extra = ''; }
    if (op === 'undo') { st.extra = st.cleared || ''; st.cleared = null; }
    if (op === 'paste') { const t = text || 'REVIVE_LOG=debug'; st.extra = `${st.extra}\n${t}`.trim(); m.toast('Pasted 1 line(s): 1 added, 0 replaced.'); }
    return null;
  },
  tools_set_log_level: ({ value }) => { st.log_level = value.trim() || null; return null; },
};
