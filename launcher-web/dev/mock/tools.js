// Mock data for the tools page's commands (src/commands/tools.rs), in the same JSON shape.
import { shellState } from './shell.js';

const FIXES = [
  { key: 'pipeline_wait', symptom: 'Short stutters while driving or turning', help: 'A draw whose pipeline is still being made waits for it at most this long a frame, instead of until it is made: the frame goes on, and what it draws shows a frame or two later.', env: 'VICTORYX_PIPELINE_WAIT_MS', options: [['', 'Wait until made'], ['8', '8 ms a frame'], ['4', '4 ms a frame']], expert: false },
  { key: 'cores', symptom: 'Stutter on an Intel CPU with E-cores', help: 'The game\'s threads are not bound to the fast cores: Windows places them. On a Ryzen with two core dies, "one die" keeps them on the first.', env: 'VICTORYX_CORES', options: [['', 'Fast cores'], ['free', 'Let Windows place'], ['ccd', 'One die (Ryzen)']], expert: false },
  { key: 'fg_hudless', symptom: 'Crashes with frame generation on', help: 'Frame generation gets the picture without the HUD from a second copy: steadier on some drivers, a little more memory.', env: 'VICTORYX_FG_HUDLESS', options: [['', 'Off'], ['1', 'On']], expert: false },
  { key: 'dred', symptom: 'The game closes without a message', help: 'Records what the graphics card did last, so the log says where it stopped. A little slower.', env: 'VICTORYX_DRED', options: [['', 'Off'], ['1', 'On']], expert: false },
  { key: 'shader_opt', symptom: 'Broken shaders after a driver update', help: 'Shaders are translated without the optimiser: slower to build, safer on new drivers.', env: 'VICTORYX_SHADER_OPT', options: [['', 'Optimised'], ['0', 'Plain']], expert: true, rebuild: true },
  { key: 'upload_ring', symptom: 'Texture pop-in on slow disks', help: 'A larger upload ring for streamed textures (more video memory).', env: 'VICTORYX_UPLOAD_RING_MB', options: [['', 'Default'], ['256', '256 MB'], ['512', '512 MB']], expert: true },
];

const st = {
  fixes: { pipeline_wait: '8' },
  extra: 'VICTORYX_HDR=1\n# VICTORYX_LOG=debug\nVICTORYX_HDR=0\nnot a variable',
  cleared: null,
  log_level: null,
  paths: { game_exe: null, runtime_exe: null, fidelityfx_dir: null, dlss_dir: null, game_data_dir: null, game_cache_dir: 'D:\\ReVIve\\cache' },
  backups: [
    { path: 'C:\\Users\\you\\AppData\\Local\\VictoryX\\backups\\saves-20261213T101500Z-launch', ago: '25 min ago', why: 'Before a start', size: '3.1 MB', files: 12 },
    { path: 'C:\\Users\\you\\AppData\\Local\\VictoryX\\backups\\saves-20261212T201000Z-launch', ago: 'yesterday', why: 'Before a start', size: '3.1 MB', files: 12 },
    { path: 'C:\\Users\\you\\AppData\\Local\\VictoryX\\backups\\saves-20261211T190000Z-manual', ago: '2 days ago', why: 'Backed up by you', size: '3.0 MB', files: 12 },
    { path: 'C:\\Users\\you\\AppData\\Local\\VictoryX\\backups\\saves-20261210T190000Z-restore', ago: '3 days ago', why: 'Before a restore', size: '2.9 MB', files: 11 },
  ],
};

const RUNS = [
  { file: 'run-20261213T101500Z.log', ago: '25 min ago', end: 'crash', end_label: 'Crashed', duration: '1 h 12 min' },
  { file: 'run-20261212T201000Z.log', ago: 'yesterday', end: 'clean', end_label: 'Clean exit', duration: '2 h 4 min' },
  { file: 'run-20261211T190000Z.log', ago: '2 days ago', end: 'stopped', end_label: 'Stopped', duration: '14 min' },
  { file: 'run-20261209T180000Z.log', ago: '4 days ago', end: 'unknown', end_label: 'End not recorded', duration: '' },
  { file: 'run-20261208T180000Z.log', ago: '5 days ago', end: 'clean', end_label: 'Clean exit', duration: '3 h 40 min' },
].map((r) => ({ ...r, path: `C:\\Users\\you\\AppData\\Local\\VictoryX\\logs\\${r.file}` }));

function makeLog(n, crash) {
  const out = ['> revive-runtime.exe run "D:\\Games\\Forza\\game_scarlett_master.exe" --execute --console series-x -- -skipToIIS', 'VICTORYX_CACHE_DIR=D:\\ReVIve\\cache', 'VICTORYX_WARM_FROM_BLOBS=1'];
  const words = ['streaming: area loaded', 'pipelines: warmed 412 from blobs', 'audio: voice pool grown', 'gpu: present 16.6 ms', 'hle: DirectStorage request batch', 'input: pad connected'];
  for (let i = 0; i < n; i++) {
    const t = `[${String(Math.floor(i / 60)).padStart(2, '0')}:${String(i % 60).padStart(2, '0')}.${String(i % 1000).padStart(3, '0')}]`;
    if (i % 97 === 13) out.push(`${t}  WARN gpu: descriptor heap at 91% (${i})`);
    else if (i % 389 === 77) out.push(`${t} ERROR hle: XMemAlloc failed for 64 MB, retrying`);
    else out.push(`${t}  INFO ${words[i % words.length]} #${i}`);
  }
  if (crash) out.push('ERROR: the game panicked at vx-gpu/src/queue.rs:812: device removed (DXGI_ERROR_DEVICE_HUNG)', 'exit code: -1073741819 (0xC0000005)');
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
    const [tag, tag_kind] = isOff ? ['off', 'faint'] : j !== i && j >= 0 ? [`replaced by line ${j + 1}`, 'faint'] : m[1] === 'VICTORYX_HDR' ? ['overrides the launcher', 'warn'] : ['added', 'muted'];
    rows.push({ i, kind: 'var', name: m[1], value: m[2], on: !isOff, tag, tag_kind });
  });
  return { text: st.extra, lines: rows, on, off, bad, can_undo: st.cleared != null && !st.extra.trim() };
}

function advanced() {
  const p = st.paths;
  const paths = [
    { id: 'game_exe', label: 'Game exe (your own dump)', value: p.game_exe, auto: 'D:\\Games\\Forza\\game_scarlett_master.exe', folder: false, check: { kind: 'ok', text: 'game_scarlett_master.exe found (Forza Horizon 6)' } },
    { id: 'runtime_exe', label: 'Runtime revive-runtime.exe', value: p.runtime_exe, auto: 'C:\\ReVIve\\revive-runtime.exe', folder: false, check: { kind: 'ok', text: 'revive-runtime 0.1.0 (2026.12.09-r9)' }, found: ['C:\\ReVIve\\revive-runtime.exe', 'D:\\old\\ReVIve\\revive-runtime.exe'], hash: 'blake3 4f1c09ab72de55c1' },
    { id: 'fidelityfx_dir', label: 'FidelityFX folder (VICTORYX_FSR_PATH)', value: p.fidelityfx_dir, auto: 'C:\\ReVIve\\fidelityfx', folder: true, check: { kind: 'warn', text: 'FSR 3.1 found; FSR 4 needs an RDNA 4 card' } },
    { id: 'dlss_dir', label: 'DLSS folder (VICTORYX_DLSS_PATH)', value: p.dlss_dir, auto: null, folder: true, check: { kind: 'bad', text: 'no nvngx_dlss.dll found' }, note: 'NVIDIA\'s nvngx_dlss.dll (and nvngx_dlssg.dll for its frame generation) in a dlss folder beside revive-runtime.exe. ReVIve ships nothing of NVIDIA\'s.' },
    { id: 'game_data_dir', label: 'Data folder: saves and settings (VICTORYX_DATA_DIR)', value: p.game_data_dir, auto: 'C:\\Users\\you\\AppData\\Local\\VictoryX\\game\\data', folder: true, check: { kind: 'ok', text: 'folder exists' } },
    { id: 'game_cache_dir', label: 'Cache folder (VICTORYX_CACHE_DIR)', value: p.game_cache_dir, auto: 'C:\\Users\\you\\AppData\\Local\\VictoryX\\game\\cache', folder: true, check: { kind: 'ok', text: 'folder exists' } },
  ];
  const ex = extraView();
  const rows = [
    ['paths', 'VICTORYX_CACHE_DIR', p.game_cache_dir || 'C:\\Users\\you\\AppData\\Local\\VictoryX\\game\\cache', 'your cache folder'],
    ['paths', 'VICTORYX_DATA_DIR', 'C:\\Users\\you\\AppData\\Local\\VictoryX\\game\\data', 'the default data folder'],
    ['paths', 'VICTORYX_FSR_PATH', 'C:\\ReVIve\\fidelityfx', 'found beside the runtime'],
    ['launch', 'VICTORYX_WARM_FROM_BLOBS', '1', 'always: warms all pipelines at the menu'],
    ['launch', 'VICTORYX_FRAME_RATE', '60', 'the frame-rate cap'],
    ['launch', 'VICTORYX_TRAINER', '1', 'the default'],
    ['launch', 'VICTORYX_PROMPTS', 'auto', 'the default'],
    ['launch', 'VICTORYX_DS_TRIGGERS', '1', 'the default'],
    ...Object.entries(st.fixes).map(([k, val]) => ['fixes', FIXES.find((f) => f.key === k).env, val, `Fix problems: ${FIXES.find((f) => f.key === k).symptom}`]),
    ...(st.log_level ? [['diagnostics', 'VICTORYX_LOG', st.log_level, 'Diagnostics']] : []),
    ...ex.lines.filter((l) => l.kind === 'var' && l.on).map((l) => ['extra', l.name, l.value, `your extra variable${l.tag === 'overrides the launcher' ? ' (overrides the launcher)' : ''}`]),
  ].map(([group, name, value, why]) => ({ group, name, value, why, mine: why.startsWith('your extra variable') }));
  const command = 'revive-runtime.exe run "D:\\Games\\Forza\\game_scarlett_master.exe" --execute --console series-x -- -skipToIIS';
  const bad = paths.filter((x) => x.check.kind === 'bad').length;
  const warn = paths.filter((x) => x.check.kind === 'warn').length;
  return {
    paths,
    paths_summary: bad ? { kind: 'bad', text: `${bad} problem${bad === 1 ? '' : 's'}` } : warn ? { kind: 'warn', text: `${warn} to check` } : { kind: 'ok', text: 'All found' },
    extra: ex,
    log_level: st.log_level,
    rows,
    prefix: 'VICTORYX_',
    command,
    workdir: 'C:\\ReVIve',
    preview: rows.map((r) => `${r.name}=${r.value}`).join('\n') + `\n\n${command}`,
    can_shortcut: true,
    shortcut_why: '',
  };
}

function view(tab) {
  const fixesOn = Object.keys(st.fixes).length;
  const v = { crashed: RUNS[0].end === 'crash' && !shellState.running, fixes_on: fixesOn, running: shellState.running };
  const row = (f) => ({ key: f.key, symptom: f.symptom, help: f.help, env: f.env, options: f.options.map(([val, label]) => ({ v: val, label })), value: st.fixes[f.key] || '', rebuild: !!f.rebuild });
  const all = !tab;
  if (all || tab === 'fix') v.fix = { common: FIXES.filter((f) => !f.expert).map(row), expert: FIXES.filter((f) => f.expert).map(row), expert_on: FIXES.filter((f) => f.expert && st.fixes[f.key]).length };
  if (all || tab === 'logs') {
    v.logs = {
      crash: v.crashed ? { ago: '25 min ago', duration: '1 h 12 min', end: 'Crashed (code 0xC0000005)', fix: { key: 'fg_hudless', symptom: 'Crashes with frame generation on', on: !!st.fixes.fg_hudless } } : null,
      runs: RUNS,
      launch_info: advanced().preview,
    };
  }
  if (all || tab === 'saves') {
    v.saves = {
      dir: 'C:\\Users\\you\\AppData\\Local\\VictoryX\\game\\data\\saves',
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
  tools_crash_fix_on: (_, m) => { st.fixes.fg_hudless = '1'; m.toast('Fix on: Crashes with frame generation on. It applies at the next start.'); return null; },
  tools_zip_report: (_, m) => { m.toast('Report zip written: C:\\Users\\you\\AppData\\Local\\VictoryX\\reports\\revive-report-20261213T104000Z.zip'); return null; },
  tools_log: ({ path }) => {
    const r = RUNS.find((x) => x.path === path);
    if (!r) throw new Error('That run\'s log is gone.');
    const lines = (logs[path] ||= makeLog(r.end === 'crash' ? 4980 : 900, r.end === 'crash'));
    const levels = lines.map((l) => { const s = l.toLowerCase(); return s.includes('error') || s.includes('panicked') || s.includes('failed') ? 2 : s.includes(' warn') || s.includes('warning') ? 1 : 0; });
    return { file: r.file, path, lines, levels, max: 5000 };
  },
  tools_open_folder: ({ which }, m) => { m.toast(`(preview) Explorer opens the ${which} folder.`, 'info'); return null; },
  tools_backup_now: (_, m) => {
    st.backups.unshift({ path: `C:\\Users\\you\\AppData\\Local\\VictoryX\\backups\\saves-${Date.now()}-manual`, ago: 'just now', why: 'Backed up by you', size: '3.1 MB', files: 12 });
    st.backups = st.backups.slice(0, 10);
    m.toast('Backup taken.');
    return null;
  },
  tools_restore: (_, m) => {
    st.backups.unshift({ path: `C:\\Users\\you\\AppData\\Local\\VictoryX\\backups\\saves-${Date.now()}-restore`, ago: 'just now', why: 'Before a restore', size: '3.1 MB', files: 12 });
    m.toast('Backup restored. The saves it replaced were backed up first.');
    return null;
  },
  tools_import_saves: () => { shellState.import_offer = true; return null; },
  tools_detect_again: (_, m) => { m.toast('Hardware read again.'); return null; },
  tools_memory_settings: (_, m) => { m.toast('(preview) Windows\' Performance Options open.', 'info'); return null; },
  tools_shortcut: (_, m) => { m.toast('Desktop shortcut created: C:\\Users\\you\\Desktop\\ReVIve Game.lnk'); return null; },
  tools_set_path: ({ id, value }) => { st.paths[id] = value || null; return null; },
  tools_pick_path: () => false,
  tools_set_extra: ({ text }) => { st.extra = text; return advanced(); },
  tools_extra: ({ op, index, on, text }, m) => {
    const lines = st.extra.split('\n');
    if (op === 'on') { const l = lines[index].replace(/^#\s*/, ''); lines[index] = on ? l : `# ${l}`; st.extra = lines.join('\n'); }
    if (op === 'remove') { lines.splice(index, 1); st.extra = lines.join('\n'); }
    if (op === 'clear') { st.cleared = st.extra; st.extra = ''; }
    if (op === 'undo') { st.extra = st.cleared || ''; st.cleared = null; }
    if (op === 'paste') { const t = text || 'VICTORYX_LOG=debug'; st.extra = `${st.extra}\n${t}`.trim(); m.toast('Pasted 1 line(s): 1 added, 0 replaced.'); }
    return null;
  },
  tools_set_log_level: ({ value }) => { st.log_level = value.trim() || null; return null; },
};
