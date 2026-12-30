// Mock data for the warm-up page's commands (src/commands/warmup.rs), the same JSON shape.
// `?first` in the URL: an empty cache (first start ahead); `?building`: the game builds now
// (preview.html?building#warmup); `?preperror`: the preparation fails halfway; `?noprep`: a backend without it.
import { shellState } from './shell.js';
const CACHE = 'C:\\Users\\u\\AppData\\Local\\ReVIve\\cache';
const q = location.search;
const packInitial = !q.includes('first') && !q.includes('building') && !q.includes('nopack');
const dxcAvailable = !q.includes('nodxc');
const dxcPath = dxcAvailable ? 'C:\\Program Files (x86)\\Windows Kits\\10\\bin\\10.0.26100.0\\x64\\dxc.exe' : null;
const st = {
  filled: !q.includes('first') && !q.includes('building'),
  get running() { return shellState.running; },
  install: '',
  copy: null,
  playJob: null,
  compiledBlobs: !q.includes('first') && !q.includes('building') ? 4127 : 0,
  prep: { job_id: 0, active: false, drawn_only: false, phase: 'idle', message: '', done: 0, total: 0 },
  shaderPack: {
    job_id: 0, active: false, phase: 'idle', message: '', done: 0, total: 0,
    stats: null, output_path: null,
    present: packInitial, valid: packInitial,
    bytes: packInitial ? 18400000 : 0,
    entries: packInitial ? 342 : null,
  },
};

if (q.includes('building')) shellState.running = true;

function installCheck() {
  if (!st.install) return { ok: false, text: 'no folder chosen' };
  if (/larp/i.test(st.install)) return { ok: true, text: `earlier install at ${st.install}\\Larp` };
  return { ok: false, text: `${st.install} is not an earlier install (no runtime in bin\\, no data\\7952987A)` };
}

function view() {
  const check = installCheck();
  const copying = !!st.copy && !st.copy.done;
  const free = !copying && !st.running && !st.prep.active && !st.shaderPack.active;
  const packAvailable = st.filled && dxcAvailable && free;
  const packBlocked = st.shaderPack.active || packAvailable ? null
    : st.running || copying ? 'Close the game and wait for any file copy to finish.'
      : st.prep.active ? 'Wait for preparation to finish, or cancel it.'
        : !st.filled ? 'No recorded shaders (created-shaders.bin) yet. Play once or import a cache first.'
          : 'Windows SDK dxc.exe was not found. Install the Windows SDK, set DXC, or place dxc.exe beside the runtime.';
  const state = st.filled
    ? ['Pipeline cache found', 'The game reuses what still matches this graphics card and driver, and builds the rest.', 'ok']
    : st.running
      ? ['Building in the game', "A counter runs at the top of the game's window. Leave it running: 5-15 minutes, once.", 'warn']
      : ['First start ahead', 'The next start builds the known pipelines before you can play: usually 5-15 minutes.', 'warn'];
  return {
    filled: st.filled, running: st.running, copying,
    state: state[0], sub: state[1], tone: state[2],
    stats: st.filled ? { pipeline_files: 4127, shader_files: 9860, bytes: 1288490188, size_text: '1.2 GB' } : { pipeline_files: 0, shader_files: 212, bytes: 3355443, size_text: '3.2 MB' },
    cache_ready: st.prep.active
      ? {
        status: 'Warming', tone: 'warn', compiled_blobs: st.compiledBlobs,
        manifest_entries: st.compiledBlobs, drawn_pipelines: 1850,
        detail: st.compiledBlobs > 0 ? `${st.compiledBlobs.toLocaleString('en-US')} compiled blobs checkpointed so far` : 'Preparing pipelines · incremental checkpoints active',
      }
      : !st.filled
        ? { status: 'Cold', tone: 'warn', compiled_blobs: 0, manifest_entries: 0, drawn_pipelines: 0, detail: 'No pipeline catalogue yet · import a cache or play once' }
        : st.compiledBlobs === 0
          ? { status: 'Cold (recorded)', tone: 'warn', compiled_blobs: 0, manifest_entries: 0, drawn_pipelines: 1850, detail: 'Catalogue recorded · run Warm-up to compile for this driver' }
          : { status: 'Warm', tone: 'ok', compiled_blobs: st.compiledBlobs, manifest_entries: st.compiledBlobs, drawn_pipelines: 1850, detail: `${st.compiledBlobs.toLocaleString('en-US')} compiled blobs cached · 1,850 drawn` },
    seeds: st.filled ? {
      run_file: 'run-20261213T101500Z.log', ago: '2 h ago', new_pipelines: 6, waited_pipelines: 2, longest_wait_ms: 84, catalogue_pipelines: 4127,
      samples: [{ pso: '9a4c1e02f8b13d77c0412e88a9b35f10', ms: 84 }, { pso: '3f18b20c7d91e4a56012c9f481b70d2e', ms: 39 }],
    } : null,
    cache_dir: CACHE,
    last_run: st.running ? { ago: 'Now', end: 'End not recorded', crashed: false } : { ago: '2 h ago', end: 'Clean exit', crashed: false },
    built: st.filled ? '2 h ago' : null,
    rebuild: { can: st.filled && free, why_not: st.filled ? 'Close the game (and wait for the copy) first.' : 'The cache has no pipelines: the next start compiles them all anyway.' },
    import: {
      folder: st.install, check, problem: null, can: check.ok && free, into: CACHE,
      recording: check.ok && !st.running && !st.prep.active && !st.filled ? { files: 4, bytes: 248430246, size_text: '248.4 MB' } : null,
    },
    copy: st.copy,
    ...(q.includes('noprep') ? {} : {
      prep: {
        available: st.filled && free,
        ...(!st.prep.active && !(st.filled && free) ? {
          blocked: st.shaderPack.active ? 'Wait for shader pack compilation to finish, or cancel it.'
            : st.running || copying ? 'Close the game and wait for any file copy to finish.'
              : 'No recorded pipelines yet. Import a cache below or play once to record them.',
        } : {}),
        ...st.prep,
      },
      shader_pack: {
        job_id: st.shaderPack.job_id,
        active: st.shaderPack.active,
        phase: st.shaderPack.phase,
        message: st.shaderPack.message,
        done: st.shaderPack.done,
        total: st.shaderPack.total,
        ...(st.shaderPack.phase === 'done' && st.shaderPack.stats ? { stats: st.shaderPack.stats } : {}),
        ...(st.shaderPack.phase === 'done' && st.shaderPack.output_path ? { output_path: st.shaderPack.output_path } : {}),
        present: st.shaderPack.present,
        valid: st.shaderPack.valid,
        bytes: st.shaderPack.bytes,
        size_text: st.shaderPack.valid ? `${(st.shaderPack.bytes / 1e6).toFixed(1)} MB` : '0 B',
        entries: st.shaderPack.entries,
        cache_dir: CACHE,
        has_shaders: st.filled,
        dxc_available: dxcAvailable,
        dxc_path: dxcPath,
        available: packAvailable,
        ...(packBlocked ? { blocked: packBlocked } : {}),
      },
    }),
  };
}

let timer = 0;
let prepTimer = 0;
let packTimer = 0;
const endPrep = (phase, message) => {
  clearInterval(prepTimer);
  shellState.preparing = false;
  Object.assign(st.prep, { active: false, phase, message });
};
const endPack = (phase, message) => {
  clearInterval(packTimer);
  shellState.preparing = false;
  Object.assign(st.shaderPack, { active: false, phase, message });
};
export default {
  warmup_view: () => view(),
  warmup_open_cache: (_, m) => { m.toast(`(preview) Opens ${CACHE}`, 'info'); return null; },
  warmup_rebuild: (_, m) => {
    clearInterval(packTimer);
    st.playJob = null;
    st.filled = false;
    st.compiledBlobs = 0;
    Object.assign(st.shaderPack, {
      present: false, valid: false, bytes: 0, entries: null,
      active: false, phase: 'idle', message: '', done: 0, total: 0, stats: null, output_path: null,
    });
    m.toast("Pipelines deleted: the next start compiles them all again (5-15 min, the counter at the top of the game's window).", 'ok');
    return view();
  },
  prepare_pipelines: (args, m) => {
    if (!view().prep?.available) return view();
    const drawnOnly = args?.drawnOnly === true;
    const total = drawnOnly ? 1850 : 4127;
    const job_id = st.prep.job_id + 1;
    st.playJob = args?.playAfter ? job_id : null;
    shellState.preparing = true;
    st.prep = { job_id, active: true, drawn_only: drawnOnly, phase: 'running', message: 'Reading the known pipelines…', done: 0, total: 0 };
    let k = 0;
    clearInterval(prepTimer);
    prepTimer = setInterval(() => {
      k += 1;
      if (k > 3) {
        const done = Math.min(total, (k - 3) * 260);
        Object.assign(st.prep, { message: 'Building for this graphics card and driver.', total, done });
        if (done >= 256) st.compiledBlobs = Math.max(st.compiledBlobs, done - (done % 256));
      }
      if (q.includes('preperror') && k > 9) endPrep('error', 'The graphics device stopped responding.');
      else if (st.prep.total && st.prep.done >= st.prep.total) {
        st.compiledBlobs = Math.max(st.compiledBlobs, total);
        st.prep.stats = {
          elapsed_ms: k * 400, loaded: drawnOnly ? 1640 : 3061, made: drawnOnly ? 210 : 352,
          passed: drawnOnly ? 0 : 714, link_hits: 132, link_misses: 22, link_shared: 18,
        };
        endPrep('done', `${total} pipelines prepared.`);
      }
      m.emit('wake');
    }, 400);
    return st.playJob ? { ...view(), play_job_id: st.playJob } : view();
  },
  play_prepared: ({ jobId }, m) => {
    if (!jobId || st.playJob !== jobId || st.prep.phase !== 'done' || !view().prep?.available) {
      throw new Error('Prepared session unavailable.');
    }
    st.playJob = null;
    shellState.running = true;
    m.emit('wake');
    return view();
  },
  cancel_preparation: () => {
    st.playJob = null;
    if (st.prep.active) endPrep('cancelled', 'What was already built stays in the cache.');
    if (st.shaderPack.active) endPack('cancelled', 'Shader pack build stopped.');
    return view();
  },
  warmup_compile_shader_pack: (_, m) => {
    if (!view().shader_pack?.available) return view();
    const total = 342;
    const job_id = st.shaderPack.job_id + 1;
    shellState.preparing = true;
    Object.assign(st.shaderPack, {
      job_id, active: true, phase: 'running', message: 'Scanning recorded shaders…',
      done: 0, total: 0, stats: null, output_path: null,
    });
    let k = 0;
    clearInterval(packTimer);
    packTimer = setInterval(() => {
      k += 1;
      if (k > 2) {
        const done = Math.min(total, (k - 2) * 68);
        Object.assign(st.shaderPack, { message: 'Compiling shader pack with DXC…', total, done });
      }
      if (st.shaderPack.total && st.shaderPack.done >= st.shaderPack.total) {
        Object.assign(st.shaderPack, {
          present: true,
          valid: true,
          bytes: 18400000,
          entries: total,
          stats: { elapsed_ms: k * 350, packed: total, skipped: 118, refused: 3, bytes: 18400000 },
          output_path: `${CACHE}\\shader-pack.bin`,
        });
        endPack('done', `${total} shaders packed.`);
      }
      m.emit('wake');
    }, 350);
    return view();
  },
  warmup_cancel_shader_pack: () => {
    if (st.shaderPack.active) endPack('cancelled', 'Shader pack build stopped.');
    return view();
  },
  warmup_pick_install: () => { st.install = 'C:\\Users\\u\\Downloads\\larp-2026.11'; return view(); },
  warmup_set_install: ({ path }) => { st.install = path.trim(); return view(); },
  warmup_import_recording: ({ path }, m) => {
    const offer = view().import;
    if (!offer.recording || path !== offer.folder) return view();
    st.playJob = null;
    st.copy = { what: 'Pipeline recording', counting: false, fraction: 0, text: '0 / 4', current: '', done: false };
    let k = 0;
    clearInterval(timer);
    timer = setInterval(() => {
      k += 1;
      Object.assign(st.copy, { fraction: k / 4, text: `Pipeline recording · ${k} / 4` });
      if (k === 4) {
        clearInterval(timer);
        st.copy = null;
        st.filled = true;
        m.toast('Pipeline recording imported. Choose Prepare now.', 'ok');
      }
      m.emit('wake');
    }, 350);
    return view();
  },
  warmup_import: ({ path, destination }, m) => {
    if (!view().import.can || path !== st.install || destination !== CACHE) return view();
    st.playJob = null;
    st.copy = { what: 'the cache', counting: false, fraction: 0, text: '', current: '', done: false };
    let k = 0;
    clearInterval(timer);
    timer = setInterval(() => {
      k += 0.08;
      const f = Math.min(1, k);
      Object.assign(st.copy, { fraction: f, text: `the cache: ${Math.round(f * 3920)} of 3920 files, ${(f * 1.1).toFixed(1)} of 1.1 GB`, current: `${st.install}\\Larp\\cache\\pipelines\\${Math.round(f * 3920)}.bin` });
      if (f >= 1) {
        clearInterval(timer);
        st.copy = null;
        st.filled = true;
        m.toast('the cache imported: 3920 files, 1.1 GB.', 'ok');
      }
      m.emit('wake');
    }, 400);
    return view();
  },
  warmup_cancel_copy: (_, m) => {
    clearInterval(timer);
    const quick = st.copy?.what === 'Pipeline recording';
    st.copy = null;
    m.toast(quick ? 'Cancelled. No recording installed.' : 'Cancelled. Files already copied stay in place.', 'attn');
    return view();
  },
  fix_nvidia_heap: ({ mb } = {}, m) => {
    const target = mb || 2048;
    m.state.nvHeapMb = target;
    m.toast(`NVIDIA shader heap set to ${target} MiB.`, 'ok');
    return {
      nv_profile: {
        applicable: true,
        configured: true,
        mb: target,
        recommended_mb: target,
        can_fix: false,
        shader_cache_disabled: false,
        shader_cache_warning: null,
        tone: 'ok',
        label: `${target} MiB active`,
        detail: 'ReVIve driver profile active (prevents 0x887A0005 / 0x887A0006 shader-heap crashes)',
        command: null,
      },
    };
  },
  open_power_settings: (_, m) => {
    m.toast('(preview) Opens Windows Power & sleep settings.', 'info');
    return null;
  },
};
