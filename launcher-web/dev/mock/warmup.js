// Mock data for the warm-up page's commands (src/commands/warmup.rs), the same JSON shape.
// `?first` in the URL: an empty cache (first start ahead); `?building`: the game builds now
// (preview.html?building#warmup).
const CACHE = 'C:\\Users\\Player\\AppData\\Local\\VictoryX\\cache';
const q = location.search;
const st = {
  filled: !q.includes('first') && !q.includes('building'),
  running: q.includes('building'),
  install: '',
  copy: null,
};

function installCheck() {
  if (!st.install) return { ok: false, text: 'no folder chosen' };
  if (/larp/i.test(st.install)) return { ok: true, text: `earlier install at ${st.install}\\Larp` };
  return { ok: false, text: `${st.install} is not an earlier install (no runtime in bin\\, no data\\7952987A)` };
}

function view() {
  const check = installCheck();
  const copying = !!st.copy && !st.copy.done;
  const state = st.filled
    ? ['Pipelines ready', 'Built for this graphics card and driver: the game loads them at once.', 'ok']
    : st.running
      ? ['Building in the game', "A counter runs at the top of the game's window. Leave it running: 5-15 minutes, once.", 'warn']
      : ['First start ahead', 'The next start builds every pipeline before you can play: 5-15 minutes, once.', 'warn'];
  return {
    filled: st.filled, running: st.running, copying,
    state: state[0], sub: state[1], tone: state[2],
    stats: st.filled ? { pipeline_files: 4127, shader_files: 9860, bytes: 1288490188, size_text: '1.2 GB' } : { pipeline_files: 0, shader_files: 212, bytes: 3355443, size_text: '3.2 MB' },
    cache_dir: CACHE,
    last_run: st.running ? { ago: 'Now', end: 'End not recorded', crashed: false } : { ago: '2 h ago', end: 'Clean exit', crashed: false },
    built: st.filled ? '2 h ago' : null,
    rebuild: { can: st.filled && !copying && !st.running, why_not: st.filled ? 'Close the game (and wait for the copy) first.' : 'The cache has no pipelines: the next start compiles them all anyway.' },
    import: { folder: st.install, check, problem: null, can: check.ok && !copying && !st.running, into: CACHE },
    copy: st.copy,
  };
}

let timer = 0;
export default {
  warmup_view: () => view(),
  warmup_open_cache: (_, m) => { m.toast(`(preview) Opens ${CACHE}`, 'info'); return null; },
  warmup_rebuild: (_, m) => {
    st.filled = false;
    m.toast("Pipelines deleted: the next start compiles them all again (5-15 min, the counter at the top of the game's window).", 'ok');
    return view();
  },
  warmup_pick_install: () => { st.install = 'C:\\Users\\Player\\Downloads\\larp-2026.11'; return view(); },
  warmup_set_install: ({ path }) => { st.install = path.trim(); return view(); },
  warmup_import: (_, m) => {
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
    st.copy = null;
    m.toast('the cache not imported: cancelled: the files copied so far stay', 'attn');
    return view();
  },
};
