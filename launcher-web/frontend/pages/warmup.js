// Offline pipeline preparation and cache management (src/commands/warmup.rs).

import { language, t, tb } from '../js/i18n.js';

const STEPS = [
  'Reads the pipelines recorded while you played.',
  'Reuses matching files and builds the rest for this graphics card and driver.',
  'Saves the results for future starts. The game still loads them when you play.',
];

const PREP = {
  idle: ['Prepare before you play', ''],
  running: ['Preparing pipelines', ''],
  done: ['Preparation finished', 'ok'],
  error: ['Preparation failed', 'err'],
  cancelled: ['Preparation cancelled', 'warn'],
};
const PLAY_HINT = 'Stay on this page to start the game when preparation finishes.';

// Use only observed advances. The first report can include thousands of skipped jobs.
// A restart, a stall or a new total invalidates the recent pace.
export function remainingSeconds(samples, p, now) {
  const last = samples.at(-1);
  if (!p?.active || !(p.total > p.done)) {
    samples.length = 0;
    return null;
  }
  if (last && (p.total !== last.total || p.done < last.done || now - last.at > 5000)) samples.length = 0;
  if (samples.at(-1)?.done !== p.done) samples.push({ done: p.done, total: p.total, at: now });
  while (samples.length > 1 && samples[0].at < now - 8000) samples.shift();
  if (samples.length < 3) return null;
  const from = samples[0];
  const elapsed = samples.at(-1).at - from.at;
  if (elapsed < 1500) return null;
  return Math.max(1, Math.round((p.total - p.done) * elapsed / (p.done - from.done) / 1000));
}

function progress(api, p, seconds) {
  const { esc } = api.ui;
  const total = Math.max(0, p.total || 0);
  const done = Math.min(total, Math.max(0, p.done || 0));
  const count = t('{done} of {total} processed', { done: done.toLocaleString(language()), total: total.toLocaleString(language()) });
  if (!p.active) return total && p.phase !== 'done' ? `<div class="prep-count">${esc(count)}</div>` : '';
  const label = `role="progressbar" aria-label="${esc(t('Preparing pipelines'))}"`;
  if (!total) return `<div class="prep-bar indet" data-key="prep-scan" ${label}><i class="ambient"></i></div>`;
  const pct = Math.floor(done * 100 / total);
  const eta = !seconds ? '' : seconds < 60 ? t('About {n} s left', { n: seconds }) : t('About {n} min left', { n: Math.round(seconds / 60) });
  const text = [count, `${pct}%`, eta].filter(Boolean).join(' · ');
  return `<div class="prep-bar" data-key="prep-bar" ${label} aria-valuemin="0" aria-valuemax="${total}" aria-valuenow="${done}" aria-valuetext="${esc(text)}">
      <i style="transform:scaleX(${done / total})"></i></div>
    <div class="prep-count" data-key="prep-count" aria-hidden="true"><span>${esc(count)}</span>
      ${eta ? `<span class="prep-eta">${api.icon('clock', 14)}${esc(eta)}</span>` : ''}<b>${pct}%</b></div>`;
}

function scopePicker(ui, drawnOnly, disabled) {
  const options = [{ v: 'full', label: t('Full') }, { v: 'drawn', label: t('Drawn only') }];
  const detail = drawnOnly ? 'Compute pipelines, previously drawn graphics pipelines and their quad variants.' : 'All recorded graphics and compute pipelines.';
  return `<div class="prep-scope" data-key="prep-scope">
    ${ui.seg('prep-scope', drawnOnly ? 'drawn' : 'full', options, { disabled, aria: t('Pipelines to prepare') })}
    <span class="muted">${ui.esc(t(detail))}</span></div>`;
}

function duration(ms) {
  if (!Number.isSafeInteger(ms) || ms <= 0) return '';
  if (ms < 1000) return t('{n} ms', { n: ms });
  if (ms < 60000) return t('{n} s', { n: (ms / 1000).toLocaleString(language(), { maximumFractionDigits: 1 }) });
  const seconds = Math.round(ms / 1000);
  return t('{m} min {s} s', { m: Math.floor(seconds / 60).toLocaleString(language()), s: seconds % 60 });
}

// These are operations within one preparation. Neither group is a share of the jobs processed.
function prepResults({ esc }, stats) {
  if (!stats) return '';
  const valid = (n) => Number.isSafeInteger(n) && n >= 0;
  const group = (title, items) => {
    const counts = items.filter(([, n]) => valid(n));
    if (!counts.some(([, n]) => n > 0)) return '';
    const rows = counts.map(([label, n]) => `<div><dt>${esc(t(label))}</dt><dd>${esc(n.toLocaleString(language()))}</dd></div>`);
    return `<div class="prep-group"><h3>${esc(t(title))}</h3><dl>${rows.join('')}</dl></div>`;
  };
  const pipelines = [['Loaded from cache', stats.loaded], ['Built from scratch', stats.made], ['Already on disk', stats.passed || null]];
  const reused = valid(stats.link_hits) && valid(stats.link_shared) ? stats.link_hits + stats.link_shared : null;
  const links = [['Reused', reused || null], ['Translation attempts', stats.link_misses || null]];
  const body = group('Pipeline operations', pipelines) + group('Linked shader stages', links);
  return body ? `<div class="prep-results selectable" lang="${language()}" data-key="prep-results">${body}</div>` : '';
}

function packSizeText(bytes) {
  if (!Number.isSafeInteger(bytes) || bytes < 0) return '';
  if (bytes >= 1e9) return `${(bytes / 1e9).toLocaleString(language(), { maximumFractionDigits: 1 })} GB`;
  if (bytes >= 1e6) return `${(bytes / 1e6).toLocaleString(language(), { maximumFractionDigits: 1 })} MB`;
  if (bytes >= 1e3) return `${Math.round(bytes / 1e3).toLocaleString(language())} KB`;
  return `${bytes.toLocaleString(language())} B`;
}

function dxcMbText(bytes) {
  if (!Number.isFinite(bytes) || bytes < 0) return '0.0';
  return (bytes / (1024 * 1024)).toLocaleString(language(), {
    minimumFractionDigits: 1,
    maximumFractionDigits: 1,
  });
}

function dxcStageText(sp) {
  const stage = sp.dxc_stage || 'downloading';
  const doneBytes = Math.max(0, sp.dxc_done_bytes || 0);
  const totalBytes = Math.max(0, sp.dxc_total_bytes || 0);
  if (stage === 'verifying') return t('Verifying SHA-256…');
  if (stage === 'extracting') return t('Extracting DXC 1.8.2502…');
  if (stage === 'installing') return t('Installing DXC 1.8.2502…');
  if (totalBytes > 0) {
    const clamped = Math.min(totalBytes, doneBytes);
    return t('Downloading DXC 1.8.2502… {done} / {total} MB', {
      done: dxcMbText(clamped),
      total: dxcMbText(totalBytes),
    });
  }
  if (doneBytes > 0) {
    return t('Downloading DXC 1.8.2502… {done} MB', { done: dxcMbText(doneBytes) });
  }
  return tb(sp.message || 'Downloading DXC 1.8.2502…');
}

function packProgress(api, sp) {
  const { esc } = api.ui;
  if (!sp.active) return '';
  if (sp.dxc_installing) {
    const stage = sp.dxc_stage || 'downloading';
    const doneBytes = Math.max(0, sp.dxc_done_bytes || 0);
    const totalBytes = Math.max(0, sp.dxc_total_bytes || 0);
    const labelText = dxcStageText(sp);
    const aria = `role="progressbar" aria-label="${esc(t('Installing DirectXShaderCompiler 1.8.2502'))}"`;
    if (stage === 'downloading' && totalBytes > 0) {
      const clamped = Math.min(totalBytes, doneBytes);
      const pct = Math.floor(clamped * 100 / totalBytes);
      const valText = `${labelText} · ${pct}%`;
      return `<div class="pack-bar dxc" data-key="pack-bar" ${aria} aria-valuemin="0" aria-valuemax="${totalBytes}" aria-valuenow="${clamped}" aria-valuetext="${esc(valText)}">
          <i style="transform:scaleX(${clamped / totalBytes})"></i></div>
        <div class="pack-count" data-key="pack-count" aria-hidden="true"><span>${esc(labelText)}</span><b>${pct}%</b></div>`;
    }
    return `<div class="pack-bar dxc indet" data-key="pack-scan" ${aria} aria-valuetext="${esc(labelText)}"><i class="ambient"></i></div>
      <div class="pack-count" data-key="pack-count" aria-hidden="true"><span>${esc(labelText)}</span></div>`;
  }
  const total = Math.max(0, sp.total || 0);
  const done = Math.min(total, Math.max(0, sp.done || 0));
  const count = t('{done} / {total} shaders', { done: done.toLocaleString(language()), total: total.toLocaleString(language()) });
  const label = `role="progressbar" aria-label="${esc(t('Building AOT DXC Shader Pack'))}"`;
  if (!total) return `<div class="pack-bar indet" data-key="pack-scan" ${label}><i class="ambient"></i></div>`;
  const pct = Math.floor(done * 100 / total);
  const text = `${count} · ${pct}%`;
  return `<div class="pack-bar" data-key="pack-bar" ${label} aria-valuemin="0" aria-valuemax="${total}" aria-valuenow="${done}" aria-valuetext="${esc(text)}">
      <i style="transform:scaleX(${done / total})"></i></div>
    <div class="pack-count" data-key="pack-count" aria-hidden="true"><span>${esc(count)}</span><b>${pct}%</b></div>`;
}

function packResults({ esc }, stats) {
  if (!stats) return '';
  const valid = (n) => Number.isSafeInteger(n) && n >= 0;
  const rows = [];
  if (valid(stats.packed)) rows.push(['Packed', stats.packed.toLocaleString(language())]);
  if (valid(stats.skipped) && stats.skipped > 0) rows.push(['Skipped', stats.skipped.toLocaleString(language())]);
  if (valid(stats.refused) && stats.refused > 0) rows.push(['Refused', stats.refused.toLocaleString(language())]);
  if (valid(stats.bytes) && stats.bytes > 0) rows.push(['Pack size', packSizeText(stats.bytes)]);
  if (!rows.length) return '';
  return `<dl class="pack-results selectable" lang="${language()}" data-key="pack-results">${rows.map(([label, val]) => `<div><dt>${esc(t(label))}</dt><dd>${esc(val)}</dd></div>`).join('')}</dl>`;
}

function shaderPackCard(api, v, { pending }) {
  const { ui } = api;
  const sp = v.shader_pack;
  if (!sp) return '';
  const stopping = sp.active && pending === 'cancel-pack';
  const phase = sp.active ? 'running' : ['idle', 'done', 'error', 'cancelled'].includes(sp.phase) ? sp.phase : 'idle';
  const busyReason = v.running ? 'Close the game first.'
    : v.copying ? 'Wait for the copy to finish first.'
      : v.prep?.active ? 'Wait for pipeline preparation to finish first.'
        : '';
  const blocked = sp.active ? ''
    : busyReason || (sp.available ? '' : sp.blocked || 'Shader pack compilation is not available right now.');
  const sizeLabel = sp.size_text || packSizeText(sp.bytes);
  let badge;
  let titleTone = '';
  let tileTone = '';
  let iconName = 'cube';
  if (sp.active && sp.dxc_installing) {
    badge = ui.badge(t(sp.dxc_stage === 'verifying' ? 'Verifying' : 'Installing DXC'), 'yellow');
    titleTone = 'warn';
    tileTone = 'warn';
    iconName = 'download';
  } else if (sp.active) {
    badge = ui.badge(t('Building'), 'yellow');
    titleTone = 'warn';
  } else if (phase === 'error') {
    badge = ui.badge(t('Failed'), 'red');
    titleTone = 'err';
    iconName = 'warn';
  } else if (sp.valid) {
    badge = ui.badge(t('Ready · {size}', { size: sizeLabel }), 'green');
    if (phase === 'done') titleTone = 'ok';
    tileTone = 'ok';
    iconName = 'check';
  } else if (phase === 'cancelled') {
    badge = ui.badge(t('Cancelled'), 'yellow');
    titleTone = 'warn';
  } else if (!sp.dxc_available) {
    badge = ui.badge(t('DXC missing'), 'yellow');
  } else if (!sp.has_shaders) {
    badge = ui.badge(t('DXC ready'), 'green');
    if (phase === 'done') {
      titleTone = 'ok';
      tileTone = 'ok';
      iconName = 'check';
    }
  } else {
    badge = ui.badge(t('Not built yet'), 'yellow');
  }
  let statusText;
  if (stopping) {
    statusText = t(sp.dxc_installing ? 'Stopping DXC installation…' : 'Stopping shader pack compilation…');
  } else if (sp.active && sp.dxc_installing) {
    statusText = dxcStageText(sp);
  } else if (sp.active) {
    statusText = tb(sp.message || (sp.total > 0 ? 'Compiling shader pack with DXC…' : 'Scanning recorded shaders…'));
  } else if (phase === 'error') {
    statusText = tb(sp.message || 'Shader pack compilation is not available right now.');
  } else if (phase === 'cancelled') {
    statusText = tb(sp.message || 'Shader pack build stopped.');
  } else if (phase === 'done' && sp.message) {
    statusText = tb(sp.message);
  } else if (sp.valid) {
    statusText = Number.isSafeInteger(sp.entries) && sp.entries > 0
      ? t('Ready · {n} shaders packed in shader-pack.bin ({size}).', { n: sp.entries.toLocaleString(language()), size: sizeLabel })
      : t('Ready · shader-pack.bin ({size}) on disk.', { size: sizeLabel });
  } else if (!sp.dxc_available) {
    statusText = sp.has_shaders
      ? t('Not built yet · install DXC 1.8.2502 and build in one click.')
      : t('DirectXShaderCompiler v1.8.2502 not installed yet.');
  } else if (!sp.has_shaders) {
    statusText = t('DXC ready · play once or import a cache to record shaders.');
  } else {
    statusText = t('Not built yet · build locally from recorded shaders.');
  }

  let button;
  if (sp.active) {
    button = ui.btn(t(stopping ? 'Cancelling…' : 'Cancel'), {
      cls: 'prep-btn', act: 'cancel-pack', kind: 'danger', disabled: stopping, data: { key: 'pack-action' },
    });
  } else if (!sp.dxc_available && sp.has_shaders) {
    const canInstallAndBuild = !v.running && !v.copying && !v.prep?.active && Boolean(sp.runtime_ready) && sp.can_install_dxc !== false;
    const whyNot = busyReason || (!sp.runtime_ready ? 'revive-runtime.exe was not found. Check Tools > Advanced > Paths.' : sp.blocked || '');
    button = ui.btn(t(pending === 'start-pack' ? 'Starting…' : 'Install DXC & build'), {
      cls: 'prep-btn',
      act: 'install-dxc-build',
      kind: 'primary',
      icon: 'bolt',
      disabled: !canInstallAndBuild || !!pending,
      title: canInstallAndBuild
        ? t('Fetches and SHA-256-verifies Microsoft DirectXShaderCompiler v1.8.2502, then builds shader-pack.bin.')
        : tb(whyNot) || null,
      data: { key: 'pack-action' },
    });
  } else if (!sp.dxc_available) {
    const canInstallOnly = !v.running && !v.copying && !v.prep?.active && sp.can_install_dxc !== false;
    const whyNot = busyReason || (sp.can_install_dxc === false ? sp.blocked || '' : '');
    button = ui.btn(t(pending === 'start-pack' ? 'Starting…' : 'Install DXC'), {
      cls: 'prep-btn',
      act: 'install-dxc',
      icon: 'download',
      disabled: !canInstallOnly || !!pending,
      title: canInstallOnly
        ? t('Fetches and SHA-256-verifies Microsoft DirectXShaderCompiler v1.8.2502.')
        : tb(whyNot) || null,
      data: { key: 'pack-action' },
    });
  } else {
    button = ui.btn(t(pending === 'start-pack' ? 'Starting…' : 'Build shader pack'), {
      cls: 'prep-btn',
      act: 'build-pack',
      kind: sp.valid ? '' : 'primary',
      disabled: !!blocked || !!pending,
      title: tb(blocked) || null,
      data: { key: 'pack-action' },
    });
  }

  const stats = phase === 'done' && !pending && !v.running ? sp.stats : null;
  const elapsed = duration(stats?.elapsed_ms);
  const time = elapsed ? `<span class="pack-time" lang="${language()}">${api.icon('clock', 14)}${ui.esc(elapsed)}</span>` : '';
  let hintText = '';
  let hintWarn = false;
  if (sp.active && sp.dxc_installing) {
    hintText = t('Pinned to Microsoft DirectXShaderCompiler v1.8.2502 with mandatory SHA-256 verification before install.');
  } else if (!sp.active) {
    if (!sp.has_shaders && !sp.dxc_available) {
      hintText = t('Clicking Install DXC fetches and SHA-256-verifies Microsoft\'s official DirectXShaderCompiler v1.8.2502 automatically. Play once or import a cache to record created-shaders.bin.');
    } else if (!sp.dxc_available) {
      hintText = t('Clicking Install DXC & build fetches and SHA-256-verifies Microsoft\'s official DirectXShaderCompiler v1.8.2502 automatically, then compiles shader-pack.bin.');
    } else if (!sp.has_shaders) {
      hintText = t('Needs created-shaders.bin — play once or import a cache to record shaders first.');
    } else if (sp.present && !sp.valid) {
      hintText = t('Existing shader-pack.bin has an unrecognised header and will be replaced.');
      hintWarn = true;
    } else if (phase === 'error' && sp.valid) {
      hintText = t('Previous shader-pack.bin ({size}) remains on disk.', { size: sizeLabel });
    } else if (blocked && blocked !== statusText) {
      hintText = tb(blocked);
    }
  }
  const hint = hintText
    ? `<div class="pack-hint${hintWarn ? ' warn' : ''}" data-key="pack-hint">${api.icon(hintWarn ? 'warn' : 'info', 14)}<span>${ui.esc(hintText)}</span></div>`
    : '';
  return ui.card(`<div class="pack-head" data-key="pack-head"><div class="icon-tile ${tileTone}">${api.icon(iconName, 18)}</div>
      <div class="grow"><div aria-live="polite" data-key="pack-status"><h2 class="h2 pack-title ${titleTone}">${ui.esc(t('AOT DXC Shader Pack'))}${badge}${time}</h2>
        <div class="sub selectable">${ui.esc(statusText)}</div></div></div>
      <div class="hstack">${button}</div></div>
    <p class="pack-desc" data-key="pack-desc">${ui.esc(t('Offline AOT compilation runs heavy shaders through dxc -O3 into a single local shader-pack.bin to lower GPU register pressure while keeping 100% identical visuals.'))}</p>
    ${packResults(ui, stats)}
    ${packProgress(api, sp)}
    ${hint}`, { accent: true, key: 'shader-pack' });
}

function prepCard(api, v, { pending, drawnOnly, seconds, playJob }) {
  const { ui } = api;
  const p = v.prep;
  if (!p) return '';
  const empty = !v.filled && !v.running && !v.copying && !p.active;
  const phase = p.active ? 'running' : !empty && p.phase !== 'running' && Object.hasOwn(PREP, p.phase) ? p.phase : 'idle';
  const [heading, tone] = PREP[phase];
  const canChoose = typeof p.drawn_only === 'boolean' && !empty;
  const canPlayAfter = canChoose && Number.isSafeInteger(p.job_id);
  const stopping = p.active && pending === 'cancel';
  const title = stopping ? 'Cancelling…' : empty ? 'No recorded pipelines yet' : heading;
  const blocked = p.active || empty ? '' : v.running ? 'Close the game first.'
    : v.copying ? 'Wait for the copy to finish first.'
      : v.shader_pack?.dxc_installing ? 'Wait for DXC installation to finish first.'
        : v.shader_pack?.active ? 'Wait for shader pack compilation to finish first.'
          : p.available ? ''
            : p.blocked || 'Preparation is not available right now.';
  const idleMessage = canPlayAfter ? 'Prepare now builds pipelines without starting the game.'
    : 'Builds the pipelines ReVIve already knows, without starting the game.';
  let message = p.message || blocked || idleMessage;
  if (empty) message = v.custom ? 'Play once to record pipelines in your custom folder.' : 'Import an earlier cache or play once to record pipelines.';
  else if (stopping) message = 'Waiting for work already in progress to finish.';
  else if (p.active) {
    if (p.total && p.done >= p.total) message = 'Finishing preparation…';
    else if (!playJob && (!p.message || p.message === 'Preparing pipelines…')) message = 'Keep the launcher open. You can use other pages while preparation runs.';
  }
  const hint = playJob ? `<div class="sub prep-hint">${ui.esc(t(PLAY_HINT))}</div>` : '';
  // Keep the original Prepare / Cancel button in place for keyboard users.
  const action = { cls: 'prep-btn', data: { key: 'prep-action' } };
  let buttons;
  if (empty) {
    buttons = ui.btn(t('Open Play'), { act: 'open-play' }) + (v.custom ? '' : ui.btn(t('Import cache'), { act: 'show-import', kind: 'primary', icon: 'folder' }));
  } else if (p.active) {
    buttons = ui.btn(t(stopping ? 'Cancelling…' : 'Cancel'), { ...action, act: 'cancel-prep', kind: 'danger' });
  } else {
    const startingPlay = pending === 'start-play' || pending === 'play';
    const packBusy = pending === 'start-pack' || pending === 'cancel-pack';
    buttons = ui.btn(t(pending === 'start' ? 'Starting…' : phase === 'idle' ? 'Prepare now' : 'Prepare again'), {
      ...action, act: 'prepare', kind: 'primary', disabled: !!blocked || startingPlay || packBusy, title: tb(blocked) || null,
    });
    if (canPlayAfter) buttons += ui.btn(t(startingPlay ? 'Starting…' : 'Prepare and play'), {
      act: 'prepare-play', cls: 'prep-btn', icon: 'play', data: { key: 'prep-play' },
      disabled: !!blocked || pending === 'start' || pending === 'play' || packBusy, title: tb(blocked) || t(PLAY_HINT),
    });
  }
  const why = blocked && blocked !== message ? `<div class="sub">${ui.esc(tb(blocked))}</div>` : '';
  const result = canChoose && !p.active && phase !== 'idle' ? t(p.drawn_only ? 'Drawn only' : 'Full') + ' · ' : '';
  const icon = phase === 'done' ? 'check' : phase === 'error' ? 'warn' : 'bolt';
  const stats = phase === 'done' && !pending && !v.running ? p.stats : null;
  const elapsed = duration(stats?.elapsed_ms);
  const time = elapsed ? `<span class="prep-time" lang="${language()}">${api.icon('clock', 14)}${ui.esc(elapsed)}</span>` : '';
  const checkpointNote = p.active && v.cache_ready
    ? `<div class="prep-checkpoint" data-key="prep-checkpoint">${api.icon('check', 14)}<span>${ui.esc(t('Incremental checkpoints active — safe to resume if interrupted.'))}</span></div>`
    : (phase === 'cancelled' || phase === 'error') && v.cache_ready?.compiled_blobs > 0
      ? `<div class="prep-checkpoint ok" data-key="prep-checkpoint">${api.icon('check', 14)}<span>${ui.esc(t('Checkpointed progress ({n} blobs) stays saved on disk. Prepare again to resume.', { n: v.cache_ready.compiled_blobs.toLocaleString(language()) }))}</span></div>`
      : '';
  // Only announce stage changes, leaving rapidly changing counts on the progress bar.
  return ui.card(`<div class="prep-head" data-key="prep-head"><div class="icon-tile ${tone}">${api.icon(icon, 18)}</div>
      <div class="grow"><div role="status" data-key="prep-status"><h2 class="h2 prep-title ${tone}">${ui.esc(t(title))}${time}</h2>
        <div class="sub selectable">${ui.esc(result + tb(message))}</div>${hint}</div>${why}</div>
      <div class="hstack">${buttons}${phase === 'error' ? ui.link(t('Tools'), { act: 'open-tools' }) : ''}</div></div>
    ${prepResults(ui, stats)}
    ${canChoose ? scopePicker(ui, drawnOnly, !!pending || p.active) : ''}
    ${phase === 'idle' ? '' : progress(api, p, stopping ? null : seconds)}
    ${checkpointNote}`, { accent: true, key: 'prep' });
}

function statusCard(api, v, counted) {
  const { ui } = api;
  const s = v.stats;
  // Counted up once (fx.countUp); later renders carry data-counted so they do not count again.
  const fig = (value, what, count = true) => {
    const c = count ? ` data-count="${ui.esc(value)}"${counted ? ` data-counted="${ui.esc(value)}"` : ''}` : '';
    return `<div class="fig"><div class="fig-v"${c}>${ui.esc(value)}</div><div class="fig-k">${ui.esc(what)}</div></div>`;
  };
  const figures = s
    ? fig(String(s.pipeline_files), 'pipeline files') + fig(String(s.shader_files), 'shader files') + fig(s.size_text, 'cache size')
    : `<div class="fig"><div class="fig-v counting">Counting…</div><div class="fig-k">the cache</div></div>`;
  const blobsFig = v.cache_ready?.compiled_blobs > 0
    ? fig(v.cache_ready.compiled_blobs.toLocaleString(language()), t('Compiled blobs'), false)
    : '';
  const last = v.last_run
    ? fig(v.last_run.ago, v.last_run.crashed ? `last run · ${v.last_run.end}` : 'last run', false)
    : fig('Not yet', 'last run', false);
  const built = v.built ? fig(v.built, 'pipeline folder changed', false) : '';
  const seedNotice = !v.running && !v.prep?.active && v.seeds?.new_pipelines > 0
    ? `<div class="wu-seed-note" data-key="wu-seeds">${api.icon('bolt', 14)}<span>${ui.esc(t('{n} new pipelines captured in your last session — prepare now to compile them.', { n: v.seeds.new_pipelines.toLocaleString(language()) }))}</span></div>`
    : '';
  // The runtime reports no exact share: a bar that moves while the game builds.
  const bar = v.running && !v.filled
    ? '<div class="wu-bar" data-key="bar" role="progressbar" aria-label="Building pipelines in the game"><i></i></div>'
    : '';
  const showGameState = !v.prep || v.running;
  const tone = showGameState ? v.tone : v.filled ? 'ok' : 'warn';
  const path = v.custom ? v.pipeline_dir : v.cache_dir;
  return ui.card(`<div class="wu-state ${tone}" data-key="state">
      <span class="sq"></span><div class="grow"><div class="h2">${ui.esc(showGameState ? tb(v.state) : t('Graphics cache'))}</div>
      ${showGameState ? `<div class="sub">${ui.esc(tb(v.sub))}</div>` : ''}</div>
      ${v.filled ? ui.badge(t('Cache found'), 'green') : ui.badge(t(v.running ? 'Building' : 'First start'), 'yellow')}</div>
    ${bar}
    ${seedNotice}
    ${v.custom ? '<p class="muted">Using a custom pipeline folder. File counts cover the default cache.</p>' : ''}
    <div class="figs" data-key="figs">${figures}${blobsFig}${last}${built}</div>
    <div class="hstack folder-line" data-key="folder">${ui.btn(t('Open cache folder'), { act: 'open-cache', icon: 'folder' })}
      <span class="faint mono path selectable" title="${ui.esc(path)}">${ui.esc(path)}</span></div>`, { key: 'status' });
}

function explainCards(api) {
  const { ui } = api;
  const steps = STEPS.map((t, i) => `<li><span class="n">${i + 1}</span><span>${ui.esc(t)}</span></li>`).join('');
  return `<div class="grid2 collapse" data-key="explain">
    ${ui.card(`${ui.cardHead('What it does', null, 'flame')}<ol class="steps">${steps}</ol>`, { key: 'what' })}
    ${ui.card(`${ui.cardHead('When to prepare again', null, 'history')}
      <p class="lilac para">Run warm-up again after changing your graphics card, driver, shader settings or ReVIve version. A large recording can take several minutes.</p>
      <p class="muted para">New areas and effects can still stutter the first time you see them.</p>`, { key: 'when' })}
  </div>`;
}

function copyBlock(api, c) {
  const { ui } = api;
  if (!c) return '';
  const pct = Math.round((c.fraction || 0) * 100);
  return `<div class="copy" data-key="copy">
    <div class="copy-bar${c.counting ? ' indet ambient' : ''}"><i style="width:${c.counting ? 35 : pct}%"></i><span>${ui.esc(c.text)}</span></div>
    <div class="hstack">${c.done ? '' : ui.btn('Cancel', { act: 'cancel-copy', kind: 'danger sm' })}<span class="faint mono path">${ui.esc(c.current)}</span></div></div>`;
}

function toolsFold(api, v, open) {
  const { ui } = api;
  // The cache is being written: nothing else may change it.
  const busy = v.prep?.active ? 'Wait for the preparation to finish, or cancel it.'
    : v.shader_pack?.dxc_installing ? 'Wait for DXC installation to finish, or cancel it.'
      : v.shader_pack?.active ? 'Wait for shader pack compilation to finish, or cancel it.' : '';
  const rebuild = `<div class="tool" data-key="rebuild">
    <div class="h3">Clear the graphics cache</div>
    <p class="muted para">Use this only to recover from a broken cache. It deletes the pipeline recording and compiled shaders. Play again or import a cache to replace the recording. Saves, settings and the streaming cache stay in place.</p>
    ${ui.btn(t('Clear graphics cache…'), { act: 'rebuild', disabled: !!busy || !v.rebuild.can, title: busy || (v.rebuild.can ? 'Asks once more before anything is deleted.' : v.rebuild.why_not) })}</div>`;
  const im = v.import;
  const check = im.folder || im.check.ok
    ? `<div class="check ${im.check.ok ? 'ok' : 'warn'}">${api.icon(im.check.ok ? 'check' : 'warn', 14)}<span>${ui.esc(im.check.text)}</span></div>`
    : '';
  const problem = im.problem ? `<div class="check err">${api.icon('cross', 14)}<span>${ui.esc(im.problem)}</span></div>` : '';
  const rec = !v.custom && !v.filled && im.check.ok && !im.problem ? im.recording : null;
  const quick = rec?.files > 0 && rec.bytes > 0;
  const notice = quick ? `<div class="recording-note" data-key="recording-note" role="status">
    <strong>${ui.esc(t('Recording found'))} · ${ui.esc(t('{n} files', { n: rec.files }))} · ${ui.esc(rec.size_text)}</strong>
    <div class="muted">${ui.esc(t('Skip the old driver cache. After import, choose Prepare now to build for this PC.'))}</div></div>`
    : rec?.reason ? `<p class="muted para">${ui.esc(tb(rec.reason))}</p>` : '';
  const imp = `<div class="tool" data-key="import">
    <div class="h3">${ui.esc(t('Import an existing cache'))}</div>
    <p class="muted para">${ui.esc(t('Choose an earlier install you trust. A full import replaces matching cache files.'))}</p>
    <label class="muted lbl" for="wu-install">Earlier install (the folder with bin\\ and data\\)</label>
    <div class="pick"><input id="wu-install" class="field" spellcheck="false" placeholder="pick its folder with Browse, or paste its path" value="${ui.esc(im.folder)}">${ui.btn('Browse…', { act: 'browse' })}</div>
    ${check}${problem}${notice}
    <div class="hstack go">
      ${quick ? ui.btn(t('Import recording only'), { act: 'import-recording', kind: 'primary', disabled: !!busy || !im.can || v.running || v.copying }) : ''}
      ${ui.btn(t('Import full cache…'), { act: 'import', kind: quick ? '' : 'primary', disabled: !!busy || !im.can, title: busy || (im.can ? `Copies its cache\\ into ${im.into}` : 'Pick an earlier install that has a cache folder, and close the game.') })}</div>
    ${copyBlock(api, v.copy)}</div>`;
  const head = `<div class="grow"><div class="h3">Fix or import the cache</div><div class="sub">Bring a cache from an earlier install or clear a broken cache</div></div>`;
  return `<div class="glass card fold-card" data-key="tools">${ui.fold('cache-tools', head, `${imp}<hr class="divider">${rebuild}`, open)}</div>`;
}

function html(api, v, open, counted, prepState) {
  const { ui } = api;
  return `<div class="page-head" data-key="head"><div><h1 class="h1">${ui.esc(t('Warm-up'))}</h1>
      <div class="sub">Prepare recorded pipelines for this PC to reduce stutter while you play.</div></div></div>
    ${prepCard(api, v, prepState)}
    ${shaderPackCard(api, v, prepState)}
    ${statusCard(api, v, counted)}
    ${toolsFold(api, v, open)}
    ${explainCards(api)}`;
}

export function mount(el, api) {
  let view = null;
  let open = false; // the fold, opened by hand or while a copy runs
  let counted = false; // the figures were shown (and counted up) once
  // Only the mount that requested this particular job may follow it with Play.
  const prepState = { pending: '', drawnOnly: false, seconds: null, playJob: 0 };
  let mounted = true;
  const live = () => mounted && el.isConnected && !el.closest('#page.leave');
  const samples = [];
  let asked = 0; // requests are numbered: an answer older than the one shown is not drawn
  let shown = 0;
  const paint = () => {
    if (!view || !live()) return;
    const focusCancel = view.prep?.active && document.activeElement === el.querySelector('[data-act="prepare-play"]');
    api.render(el, html(api, view, open, counted, prepState));
    if (focusCancel) el.querySelector('[data-act="cancel-prep"]')?.focus({ preventScroll: true });
  };
  const draw = (v, n) => {
    if (!live() || !v || n < shown || (prepState.playJob && n < asked)) return false;
    shown = n;
    const jobId = prepState.playJob;
    const sameJob = jobId && v.prep?.job_id === jobId && v.prep.drawn_only === prepState.drawnOnly
      && v.filled && !v.running && !v.copying && v.pipeline_dir === view.pipeline_dir;
    if (!sameJob || !v.prep.active || v.prep.phase !== 'running') prepState.playJob = 0;
    if (!v.prep?.active && prepState.pending === 'cancel') prepState.pending = '';
    if (!v.shader_pack?.active && prepState.pending === 'cancel-pack') prepState.pending = '';
    if (!view || v.prep?.active || v.prep?.phase !== view.prep?.phase) prepState.drawnOnly = !!v.prep?.drawn_only;
    prepState.seconds = remainingSeconds(samples, v.prep, performance.now());
    if ((v.copying && !view?.copying) || (!view && !v.filled && !v.running && !v.custom)) open = true;
    view = v;
    if (sameJob && v.prep.active === false && v.prep.phase === 'done' && v.prep.available) {
      // The one-time request is already consumed, even if the command fails or another wake arrives.
      prep('play', 'play_prepared', { jobId });
    } else paint();
    if (v.stats) counted = true;
    return true;
  };
  const load = async () => {
    // Let the start response establish ownership before processing progress wakes.
    if (!live() || prepState.pending === 'start-play') return;
    const n = ++asked;
    draw(await api.invoke('warmup_view'), n);
  };
  // A refresh may have been drawn meanwhile (the folder dialog stays open for long): read again then.
  const act = async (cmd, args) => {
    const n = ++asked;
    try { if (!draw(await api.call(cmd, args), n)) await load(); } catch { await load(); }
  };
  const prep = async (what, cmd, args) => {
    if (!live() || prepState.pending) return;
    const previousId = view.prep?.job_id;
    prepState.playJob = 0; // A cancel request wins even if the child has just finished.
    prepState.pending = what;
    paint();
    const n = ++asked;
    shown = n; // A pre-click refresh must not replace the pending action.
    try {
      const v = await api.call(cmd, args);
      if (!live()) return;
      if (what !== 'cancel') prepState.pending = '';
      // A refused start can return a view of another job, including a previous success.
      if (what === 'start-play' && n >= shown && Number.isSafeInteger(v?.play_job_id) && v.play_job_id > previousId) {
        prepState.playJob = v.play_job_id;
      }
      if (!draw(v, n)) { paint(); await load(); }
    } catch {
      prepState.playJob = 0;
      prepState.pending = '';
      paint();
      await load();
    }
  };
  const runPack = async (what, cmd, args) => {
    if (!live() || prepState.pending) return;
    prepState.pending = what;
    paint();
    const n = ++asked;
    shown = n;
    try {
      const v = await api.call(cmd, args);
      if (!live()) return;
      if (what !== 'cancel-pack') prepState.pending = '';
      if (!draw(v, n)) { paint(); await load(); }
    } catch {
      prepState.pending = '';
      paint();
      await load();
    }
  };

  // The moving bar costs a little drawing: it moves only while the window is in front.
  const sync = () => el.classList.toggle('wu-still', !(document.hasFocus() && !document.hidden));
  window.addEventListener('focus', sync);
  window.addEventListener('blur', sync);
  document.addEventListener('visibilitychange', sync);
  sync();

  // Counting the figures and preparing run on threads that wake the page; read again meanwhile, just in case.
  let timer = setInterval(() => { if (view && (!view.stats || view.prep?.active || view.shader_pack?.active)) load(); }, 2000);

  el.addEventListener('click', async (e) => {
    const b = e.target.closest('[data-act]');
    if (!b || !el.contains(b) || b.disabled) return;
    switch (b.dataset.act) {
      case 'open-play': api.go('play'); break;
      case 'open-tools': api.go('tools', { tab: 'fix' }); break;
      case 'show-import': {
        open = true;
        api.ui.setFold(el.querySelector('.fold'), true);
        el.querySelector('#wu-install').focus({ preventScroll: true });
        el.querySelector('[data-key="tools"]').scrollIntoView({ block: 'start', behavior: api.fx.live() ? 'smooth' : 'auto' });
        break;
      }
      case 'fold': {
        open = !open;
        api.ui.setFold(b.closest('.fold'), open);
        break;
      }
      case 'open-cache': api.invoke('warmup_open_cache').catch((err) => api.toast(String(err), 'err')); break;
      case 'rebuild': {
        const ok = await api.confirm({
          title: 'Clear the graphics cache?',
          text: 'This permanently deletes the pipeline recording and compiled shaders. Play again or import a cache before preparing pipelines.',
          yes: 'Clear graphics cache', danger: true,
        });
        if (ok && !view?.prep?.active) act('warmup_rebuild');
        break;
      }
      case 'prepare': {
        const choose = typeof view.prep?.drawn_only === 'boolean';
        prep('start', 'prepare_pipelines', choose ? { drawnOnly: prepState.drawnOnly } : undefined);
        break;
      }
      case 'prepare-play': prep('start-play', 'prepare_pipelines', { drawnOnly: prepState.drawnOnly, playAfter: true }); break;
      case 'cancel-prep': prep('cancel', 'cancel_preparation'); break;
      case 'build-pack': runPack('start-pack', 'warmup_compile_shader_pack'); break;
      case 'install-dxc-build': runPack('start-pack', 'warmup_install_dxc', { buildAfter: true }); break;
      case 'install-dxc': runPack('start-pack', 'warmup_install_dxc', { buildAfter: false }); break;
      case 'cancel-pack': runPack('cancel-pack', 'warmup_cancel_shader_pack'); break;
      case 'browse': act('warmup_pick_install'); break;
      case 'import-recording': {
        const path = view.import.folder;
        if (path && path === el.querySelector('#wu-install').value.trim()) act('warmup_import_recording', { path });
        break;
      }
      case 'import': {
        const { folder, into } = view.import;
        if (folder !== el.querySelector('#wu-install').value.trim()) break;
        const ok = await api.confirm({
          title: t('Import the full cache?'),
          text: t('Matching files in {path} will be replaced. Prepare again after importing.', { path: into }),
          yes: t('Import full cache'), danger: true,
        });
        if (ok && live() && view.import.can && view.import.folder === folder && view.import.into === into) {
          act('warmup_import', { path: folder, destination: into });
        }
        break;
      }
      case 'cancel-copy': act('warmup_cancel_copy'); break;
    }
  });
  el.addEventListener('ui-change', ({ detail }) => {
    if (detail.name !== 'prep-scope' || view?.prep?.active || prepState.pending) return;
    prepState.drawnOnly = detail.value === 'drawn';
    paint();
  });
  el.addEventListener('change', (e) => {
    if (e.target.id === 'wu-install') act('warmup_set_install', { path: e.target.value });
  });
  el.addEventListener('keydown', (e) => {
    if (e.target.id === 'wu-install' && e.key === 'Enter') e.target.blur();
  });

  load();
  return {
    refresh: load,
    unmount() {
      mounted = false;
      prepState.playJob = 0;
      clearInterval(timer);
      timer = 0;
      window.removeEventListener('focus', sync);
      window.removeEventListener('blur', sync);
      document.removeEventListener('visibilitychange', sync);
    },
  };
}
