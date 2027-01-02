// Settings: the two profiles, then Quick setup (the few settings that decide speed and smoothness,
// the same rows as in their categories) or one category at a time (the list on the left with how many of each
// differ from the defaults), its everyday rows, then "More options". The performance overlay's
// category also shows the HUD. Search is the command palette (Ctrl+K): every setting is in it,
// and picking one opens it here, scrolled to and outlined. Commands: src/commands/settings.rs.

import { t, tb, localizeSettings } from '../js/i18n.js';

const QUICK = 'quick';
/** Quick setup's rows, by key. Which exist, and their choices, is the backend's: one it does not
 *  send (overridden, or not for this card) is not shown. A pair is the launcher's option and the
 *  in-game menu's own, which the backend shows when the launcher leaves the choice to it. */
const QUICK_KEYS = new Set([
  'g:resolution', 'o:frame_rate', 'g:frame_rate',
  'g:upscaler', 'g:upscaler_mode', 'g:frame_generation',
  'o:perf_overlay', 's:perf_overlay',
]);

/** Quick setup's groups from the settings view: [{ i, name, rows }], one per category with a row in it. */
export function quickGroups(categories) {
  return categories
    .map((c, i) => ({ i, name: c.name, rows: [...c.main, ...c.more].filter((r) => QUICK_KEYS.has(r.key)) }))
    .filter((g) => g.rows.length);
}

let cat = QUICK; // or a category's index
const openMore = new Set();

// Mirrors dlss::lit_scale and scaled_size. Auto and unsupported choices
// depend on the machine, so show only what the controls actually specify.
export function quickSummary(groups, providerReady = true) {
  const rows = new Map(groups.flatMap((g) => g.rows.map((r) => [r.key, r.control])));
  const value = (key) => {
    const c = rows.get(key);
    return c?.options?.some((o) => o.v === c.value) ? c.value : null;
  };
  const parts = [];
  const res = /^(\d+)x(\d+)$/i.exec(value('g:resolution'));
  if (res) {
    const w = Number(res[1]), h = Number(res[2]);
    const scales = { native: 1, 'ultra quality': 0.77, quality: 2 / 3, balanced: 0.58, performance: 0.5, 'ultra performance': 1 / 3 };
    const provider = value('g:upscaler');
    let requested = Math.fround(scales[value('g:upscaler_mode')]);
    if (provider === 'xess' && w >= 16 && h >= 16) {
      // XeSS needs both grid-rounded sides to reach one third of the output.
      const minimum = (n) => (Math.ceil(n / 48) * 16 - 7.5) / n;
      requested = Math.max(requested, minimum(w), minimum(h));
    }
    const scale = Math.min(requested, 4096 / Math.max(w, h));
    const output = `${w} × ${h}`;
    const active = providerReady && ['fsr', 'dlss', 'dittosr', 'xess'].includes(provider);
    if (active && scale === 1) {
      parts.push(t('Native {size}', { size: output }));
    } else if (active && scale > 0 && scale < 1) {
      const side = (n) => 16 * Math.max(1, Math.min(Math.round(n * scale / 16), Math.floor(n / 16)));
      parts.push(t('Render {size}', { size: `${side(w)} × ${side(h)}` }) + ' → ' + output);
    } else {
      parts.push(t('Output {size}', { size: output }));
    }
  }
  const fps = Number(value('o:frame_rate'));
  if (fps > 0) parts.push(t('{fps} FPS cap · {ms} ms per frame', { fps, ms: (1000 / fps).toFixed(2) }));
  return parts.join('   ·   ');
}

export function mount(el, api, opts = {}) {
  const { ui, icon } = api;
  const { esc } = ui;
  let v = null;
  let jump = null;

  const control = (key, c, aria) => {
    switch (c.type) {
      case 'seg': return ui.seg(key, c.value, c.options, { aria });
      case 'select': return ui.select(key, c.value, c.options, { width: 220, label: c.label || undefined, aria });
      case 'toggle': return ui.toggle(key, c.value, { aria });
      case 'slider': {
        const i = Math.max(0, c.options.findIndex((o) => String(o.v) === String(c.value)));
        return `<div class="stepper" data-key="sl-${esc(key)}"><input type="range" class="range" aria-label="${esc(aria)}" aria-valuetext="${esc(c.options[i]?.label ?? c.value)}" min="0" max="${c.options.length - 1}" step="1" value="${i}" data-slider="${esc(key)}" data-options="${esc(JSON.stringify(c.options.map((o) => o.v)))}" style="--fill:${(i / Math.max(1, c.options.length - 1)) * 100}%"><span class="stepper-label">${esc(c.options[i]?.label ?? c.value)}</span></div>`;
      }
      case 'budget':
        return `${c.value === 'custom' ? `<input class="field num" type="number" min="${c.min}" max="${c.max}" step="50" value="${c.mb}" data-number="${esc(key)}" aria-label="${esc(aria)}, MB"><span class="muted">MB</span>` : ''}${ui.seg(key, c.value, c.options, { aria })}`;
      default: return '';
    }
  };

  const rowSdkNote = (r) => {
    if (!r.sdk || !r.sdk.kind || !r.sdk.dll) return '';
    const sdks = v?.sdk_downloads;
    const job = sdks?.job || {};
    const b = (sdks?.bundles || []).find((x) => x.kind === r.sdk.kind);
    if (r.sdk.ready) {
      return `<div class="row-sdk ok" data-key="row-sdk-${esc(r.key)}">${ui.badge(t('{sdk} ready', { sdk: r.sdk.name || b?.name || r.sdk.kind }), 'green')}<span class="mono faint">${esc(r.sdk.dll)}</span></div>`;
    }
    const cta = b && !job.active
      ? ui.link(t(b.install_label), { act: 'sdk-install', red: true, disabled: !b.can_install || v.running, data: { kind: b.kind }, aria: t(b.install_label) })
      : '';
    return `<div class="row-sdk warn" data-key="row-sdk-${esc(r.key)}">${ui.badge(t('Missing {dll}', { dll: r.sdk.dll }), 'yellow')}${cta}</div>`;
  };

  const settingRow = (r) => ui.row({
    key: r.key, title: r.title, help: r.help, tip: r.tip, marks: r.marks,
    sub: rowSdkNote(r) + (r.warn ? ui.infoLine(t(r.warn), 'attn') : ''),
    control: control(r.key, r.control, r.title),
    rec: r.rec ? { label: r.rec.label, act: 'rec', data: { key: r.key, value: r.rec.value } } : null,
  });

  const reduceRow = () => ui.row({
    key: 'web:reduce', title: t('Reduce effects'),
    help: t('Fewer animations: no moving picture, glows, light sweeps or highlights. Saved for this window only.'),
    control: ui.toggle('web:reduce', api.prefs.reduce, { aria: t('Reduce effects') }),
  });

  const themeRow = () => `<div class="theme-row" data-key="row-web:theme" data-row="web:theme" role="group" aria-label="${esc(t('Launcher theme'))}">
      <div class="row-title">${esc(t('Launcher theme'))}</div><div class="row-help">${esc(t('The colours of this launcher and its logo. Saves at once; the in-game menus take them when the game next starts.'))}</div>
      <div class="theme-grid">${api.prefs.themes.map((x) => `<button class="theme-tile" data-key="theme-${esc(x.id)}" data-act="theme" data-id="${esc(x.id)}" aria-pressed="${x.id === api.prefs.theme}"><img src="${esc(x.logo)}" alt="" draggable="false">${esc(x.name)}</button>`).join('')}</div></div>`;

  const languageRow = () => ui.row({
    key: 'web:language', title: t('Launcher language'),
    help: t('This launcher only: its menus, launch bar and Settings. Other pages are in English for now. The game and its F10 menu have their own language.'),
    control: ui.select('web:language', api.prefs.language, api.prefs.languages, { width: 220, aria: t('Launcher language') }),
  });

  const hudRow = (r) => {
    let ctl = '';
    switch (r.kind) {
      case 'choice': ctl = ui.select(r.key, r.value, r.options, { width: 220, aria: r.title }); break;
      case 'switch': ctl = ui.toggle(r.key, r.value === '1', { aria: r.title }); break;
      case 'number':
        ctl = `${r.value !== r.default ? ui.link('Reset', { act: 'hud-reset', data: { key: r.key, value: r.default } }) : ''}<input class="field num" type="number" min="${r.min}" max="${r.max}" value="${esc(r.value)}" data-number="${esc(r.key)}" aria-label="${esc(r.title)}, ${esc(r.unit)}"><span class="muted unit">${esc(r.unit)}</span>`;
        break;
      case 'warn':
        ctl = `${r.auto ? '' : `<input class="field num" type="number" min="5" max="1000" value="${r.number}" data-number="${esc(r.key)}" aria-label="${esc(r.title)}, FPS"><span class="muted unit">FPS</span>`}<span class="muted">Auto</span>${ui.toggle(`${r.key}:auto`, r.auto, { aria: `${r.title}: Auto` })}`;
        break;
      case 'accent':
        ctl = `<span class="swatch" style="background:${esc(r.color)}"></span><input class="field hex" value="${esc(r.color)}" placeholder="#RRGGBB" data-hex="${esc(r.key)}" aria-label="${esc(r.title)}, #RRGGBB" spellcheck="false">${ui.select(r.key, r.value, r.options, { width: 170, aria: r.title, label: r.options.some((o) => o.v === r.value) ? undefined : r.value })}`;
        break;
      case 'widgets': ctl = `<span class="muted">${r.list.length} widgets (${r.custom ? 'active' : 'custom preset'})</span>`; break;
    }
    let out = ui.row({ key: r.key, title: r.title, help: r.help, tip: r.tip, marks: r.marks, control: ctl });
    if (r.kind === 'widgets') {
      const list = r.list.map((w, i) => `<div class="w-item" data-key="w-${w.key}"><span class="n">${i + 1}.</span><span class="grow">${esc(w.name)}</span>
        ${ui.btn('Up', { kind: 'sm ghost', act: 'w-move', aria: `Up: ${w.name}`, data: { i, d: -1 }, disabled: i === 0 })}${ui.btn('Down', { kind: 'sm ghost', act: 'w-move', aria: `Down: ${w.name}`, data: { i, d: 1 }, disabled: i === r.list.length - 1 })}${ui.btn('Remove', { kind: 'sm ghost', act: 'w-remove', aria: `Remove: ${w.name}`, data: { i }, disabled: r.list.length < 2 })}</div>`).join('');
      const add = r.missing.map((w) => ui.btn(`+ ${w.name}`, { kind: 'sm', act: 'w-add', data: { w: w.key } })).join('');
      const presets = r.presets.map((p) => ui.btn(`Start from ${p.name}`, { kind: 'sm ghost', act: 'w-preset', data: { list: p.list } })).join('');
      out += ui.fold('hud-widgets', '<span class="semi">Edit the custom list</span>', `<div class="widgets">${list}</div><div class="hstack w-add">${add}</div><div class="hstack">${presets}</div>`, openMore.has('hud-widgets') || r.custom);
    }
    return out;
  };

  const hudPreview = (p) => {
    const cells = ['top-left', 'top', 'top-right', 'left', 'center', 'right', 'bottom-left', 'bottom', 'bottom-right']
      .map((a) => `<button class="cell${a === p.anchor ? ' on' : ''}" data-act="hud-anchor" data-anchor="${a}" title="Hold it ${a.replace('-', ' ')}" aria-label="Hold it ${a.replace('-', ' ')}" aria-pressed="${a === p.anchor}"></button>`).join('');
    const pct = (n, of) => `${(n / of) * 100}%`;
    const widgets = p.widgets.slice(0, 8).map((w) => `<span>${esc(w)}</span>`).join('');
    return `<div class="hud-preview" data-key="hud-preview"><div class="screen">
      <div class="hud${p.bar ? ' bar' : ''}" style="left:${pct(p.x, 1920)};top:${pct(p.y, 1080)};width:${pct(p.w, 1920)};height:${pct(p.h, 1080)};--acc:${p.accent};--op:${p.opacity}">
        ${p.accent_bar ? '<i class="acc"></i>' : ''}${p.header ? '<b>REVIVE</b>' : ''}<div class="hw">${widgets}</div></div>
      <div class="grid9">${cells}</div></div><div class="faint hint">Click a spot to hold the HUD there. Its size follows the preset and Size.</div></div>`;
  };

  const hudBlock = () => {
    const h = v.hud;
    const core = h.rows.filter((r) => r.core).map(hudRow).join('');
    const extra = h.rows.filter((r) => !r.core).map(hudRow).join('');
    const extraUnsaved = h.rows.filter((r) => !r.core && r.marks.unsaved).length;
    const open = openMore.has('hud-extra') || h.custom || extraUnsaved > 0;
    return `<div class="hud-block" data-key="hud" lang="en"><div class="divider"></div><div class="h3">Performance HUD</div>
      <div class="sub">The in-game overlay: F9 shows or hides it, Shift+F9 goes through the presets.</div>
      ${hudPreview(h.preview)}${core}
      ${ui.fold('hud-extra', `<span class="semi">Appearance &amp; metrics</span><span class="faint">${h.custom ? 'Custom preset' : 'Offsets, opacity, accent, FPS targets, widgets'}</span>`, `<div class="faint mono path">${esc(h.path)}</div>${extra}`, open)}</div>`;
  };

  const profiles = () => {
    const p = v.profiles;
    const cards = p.items.map((it) => {
      const on = p.matching === it.name;
      return `<button class="glass profile${on ? ' on' : ''}" data-key="prof-${it.name}" data-act="profile" data-name="${it.name}" aria-pressed="${on}"${v.running ? ` disabled title="${esc(t('Close the game first.'))}"` : ` title="${esc(t(on ? 'Your settings match this profile.' : 'Click to use this profile: its settings change as unsaved until Save or Play.'))}"`}>
        <div class="hstack"><span class="pname">${esc(tb(it.name))}</span>${p.recommended === it.name ? ui.badge(t('Recommended'), 'rec') : ''}${on ? `<span class="spacer"></span>${icon('check', 18)}` : ''}</div>
        <div class="sub">${esc(it.desc)}</div></button>`;
    }).join('');
    const tuned = v.tune && !v.tune.blocked && !v.tune.changes.length;
    const line = tuned ? `<b>${esc(t('Tuned for this PC'))}</b>` : p.matching
      ? `<b>${esc(tb(p.matching))}</b><span class="muted">· ${esc(t('every setting as the profile sets it'))}</span>`
      : `<b>${esc(t('Custom'))}</b><span class="muted">· ${esc(t(p.differ === 1 ? '{n} setting differs from {profile}' : '{n} settings differ from {profile}', { n: p.differ, profile: tb(p.base) }))}</span>${ui.link(t('Back to {profile}', { profile: tb(p.base) }), { act: 'profile', red: true, data: { name: p.base } })}`;
    return `<div class="profiles" data-key="profiles"><div><div class="h2">${esc(t('Profile'))}</div><div class="sub">${esc(t('Sets several settings at once. Each one stays yours to change.'))}</div></div>
      <div><div class="grid2">${cards}</div><div class="hstack pline">${line}</div></div></div>`;
  };

  const quickItem = () => `<button class="cat${cat === QUICK ? ' on' : ''}" data-key="cat-${QUICK}" data-act="cat" data-i="${QUICK}"${cat === QUICK ? ' aria-current="true"' : ''} title="${esc(t('The settings that decide speed and smoothness, in one place.'))}">${icon('bolt', 16)}<span>${esc(t('Quick setup'))}</span></button><div class="divider" data-key="cat-line"></div>`;

  const catList = () => (quickGroups(v.categories).length ? quickItem() : '') + v.categories.map((c, i) => `<button class="cat${i === cat ? ' on' : ''}" data-key="cat-${i}" data-act="cat" data-i="${i}"${i === cat ? ' aria-current="true"' : ''} title="${esc(c.about)}${c.changes ? `\n${esc(t('{n} changed from the defaults.', { n: c.changes }))}` : ''}">${icon(c.icon, 16)}<span>${esc(c.name)}</span>${c.changes ? `<span class="n">${c.changes}</span>` : ''}</button>`).join('');

  /** "Tune for this PC": what it would change and why, then what is left to save. */
  const tuneCard = () => {
    const p = v.tune;
    if (!p) return '';
    const done = !p.changes.length;
    const list = (instant, head) => {
      const rows = p.changes.filter((c) => c.instant === instant);
      return rows.length ? `<div class="tune-part"><div class="muted">${esc(t(head))}</div><ul>${rows.map((c) => `<li><span>${esc(tb(c.title))}</span><span class="muted">${esc(tb(c.from))} →</span> <b>${esc(tb(c.to))}</b></li>`).join('')}</ul></div>` : '';
    };
    const lower = [
      p.lower_output && t('The suggested resolution is lower than your screen\'s.'),
      p.lower_scale && t('The game draws below the output resolution, then upscales. This is softer than Native.'),
    ].filter(Boolean).join(' ');
    const status = p.blocked ? tb(p.blocked)
      : !done ? t('A starting point for your hardware. Actual FPS varies by scene.')
        : t('Your settings match the suggestion for this PC.');
    return `<section class="tune" data-key="tune" aria-label="${esc(t('Tune for this PC'))}">
      <div class="hstack tune-head"><div class="grow"><div class="h3">${esc(t('Tune for this PC'))}</div>${p.gpu ? `<div class="muted">${esc(p.gpu)}</div>` : ''}</div>
        ${ui.btn(t(done ? 'Tuned' : 'Tune and save'), { kind: done ? '' : 'primary', icon: done ? 'check' : 'bolt', act: 'profile', data: { name: 'auto-tune' }, disabled: done || !!p.blocked, aria: t(done ? 'Tuned for this PC' : 'Tune and save') })}</div>
      <div class="sub" role="status" data-key="tune-status">${esc(status)}</div>
      ${done ? '' : `<div class="tune-changes">${list(true, 'Launcher settings')}${list(false, 'Game settings')}</div>`}
      ${lower ? ui.infoLine(lower) : ''}
      ${p.reasons.length ? ui.fold('tune-why', `<span class="semi">${esc(t('Why these settings'))}</span>`, `<ul class="tune-why">${p.reasons.map((r) => `<li>${esc(tb(r))}</li>`).join('')}</ul>`, openMore.has('tune-why')) : ''}</section>`;
  };

  const fmtMb = (n) => `${(Number(n || 0) / 1048576).toFixed(1)} MB`;

  /** One-click official vendor Upscaler & Frame-Gen SDK bar (Quick setup and Upscaling & frames). */
  const sdkCard = () => {
    const sdks = v.sdk_downloads;
    if (!sdks || !Array.isArray(sdks.bundles)) return '';
    const job = sdks.job || {};
    const list = sdks.bundles
      .filter((b) => b.upscaler && (b.relevant || job.kind === b.kind))
      .sort((a, b) => Number(!!b.recommended) - Number(!!a.recommended));
    if (!list.length) return '';
    const allReady = list.every((b) => b.installed);
    const rows = list.map((b) => {
      const active = !!(job.active && job.kind === b.kind);
      const failed = !job.active && job.phase === 'failed' && job.kind === b.kind && job.error;
      const pct = typeof job.pct === 'number' ? Math.max(0, Math.min(100, job.pct)) : null;
      const bytesText = job.bytes_total > 0
        ? `${fmtMb(job.bytes_done)} / ${fmtMb(job.bytes_total)}${pct != null ? ` · ${Math.round(pct)}%` : ''}`
        : job.bytes_done > 0
          ? `${fmtMb(job.bytes_done)}${pct != null ? ` · ${Math.round(pct)}%` : ''}`
          : pct != null ? `${Math.round(pct)}%` : '';
      const right = active
        ? ui.btn(t('Cancel'), { kind: 'sm danger', icon: 'cross', act: 'sdk-cancel', aria: t('Cancel {name} download', { name: b.name }) })
        : b.installed
          ? `<span class="sdk-badge ok" data-key="sdk-ok-${esc(b.kind)}">${icon('check', 13)}<span>${esc(t('Installed'))}</span></span>`
          : ui.btn(t(b.install_label), {
              kind: b.recommended ? 'sm primary' : 'sm',
              icon: 'download',
              act: 'sdk-install',
              data: { kind: b.kind },
              disabled: !b.can_install || !!job.active || v.running,
              title: b.blocked_reason || sdks.blocked || t('Download official {name} ({version}) and verify SHA-256 digests.', { name: b.name, version: b.version }),
            });
      const note = active ? ''
        : failed ? `<div class="sdk-note err">${esc(job.error)}</div>`
          : b.partial && Array.isArray(b.missing_dlls) && b.missing_dlls.length
            ? `<div class="sdk-note warn">${esc(t('Missing {files} — click {btn} to install the complete bundle.', { files: b.missing_dlls.join(', '), btn: t(b.install_label) }))}</div>`
            : '';
      const prog = active
        ? `<div class="sdk-prog-wrap" data-key="sdk-prog-${esc(b.kind)}">
             <div class="sdk-bar" role="progressbar" aria-label="${esc(b.name)}" aria-valuemin="0" aria-valuemax="100"${pct != null ? ` aria-valuenow="${Math.round(pct)}"` : ''}><i class="${pct == null ? 'indet ambient' : ''}" style="${pct != null ? `width:${pct.toFixed(1)}%` : ''}"></i></div>
             <div class="hstack sdk-meta"><span class="faint">${esc(job.step_label || t('Downloading…'))}</span><span class="spacer"></span>${bytesText ? `<span class="mono faint">${esc(bytesText)}</span>` : ''}</div>
           </div>`
        : '';
      return `<div class="sdk-item${b.installed ? ' is-ok' : ''}${active ? ' is-active' : ''}" data-key="sdk-item-${esc(b.kind)}">
        <div class="hstack sdk-row">
          <div class="sdk-info">
            <div class="hstack sdk-title-line">
              <span class="sdk-name">${esc(b.name)}</span>
              <span class="mono sdk-ver">${esc(b.version)}</span>
              <span class="muted sdk-feat">(${esc(tb(b.features))})</span>
              ${b.recommended && !b.installed ? ui.badge(t('For this GPU'), 'rec') : ''}
            </div>
            ${note}
          </div>
          <div class="sdk-ctl">${right}</div>
        </div>
        ${prog}
      </div>`;
    }).join('');
    return `<section class="sdk-card" data-key="sdk-downloads" aria-label="${esc(t('Upscaler & Frame-Gen SDKs'))}">
      <div class="hstack sdk-head">
        <div class="grow">
          <div class="h3">${esc(t('Upscaler & Frame-Gen SDKs'))}</div>
          <div class="faint sdk-sub">${esc(t('One-click official vendor downloads, verified by pinned SHA-256 digests.'))}</div>
        </div>
        ${allReady ? `<span class="sdk-badge ok">${icon('check', 13)}<span>${esc(t('All ready'))}</span></span>` : ''}
      </div>
      <div class="sdk-list">${rows}</div>
    </section>`;
  };

  /** The top of Fixes & tweaks: the risk to saves, and their backup. */
  const savesCard = () => `<section class="saves-card" data-key="saves-card">
      ${ui.infoLine(t("A mission fix changes how the game's missions run, and that can end up in your save. There is a risk of a broken save or a mission that cannot be finished. Back up your saves before you turn anything on."), 'attn')}
      <div class="hstack">${ui.btn(t('Back up saves…'), { kind: 'primary', icon: 'download', act: 'saves-backup', disabled: v.running, title: t(v.running ? 'Close the game first.' : 'Saves them as one zip file where you want it.') })}${ui.btn(t('Restore saves…'), { icon: 'history', act: 'saves-restore', disabled: v.running, title: t(v.running ? 'Close the game first.' : 'Choose a backup zip to put back. Asks before anything is replaced.') })}</div>
    </section>`;

  const quickBody = () => {
    const available = quickGroups(v.categories);
    const summary = quickSummary(available, v.provider_ready);
    const byKey = new Map(available.flatMap((g) => g.rows.map((r) => [r.key, r.control])));
    const has = (key, value) => byKey.get(key)?.options?.some((o) => o.v === value);
    const provider = byKey.get('g:upscaler')?.value;
    const direct = v.provider_ready && has('g:upscaler', provider);
    const sizes = [['2560x1440', '1440p'], ['3840x2160', '2160p']].filter(([size]) => has('g:resolution', size));
    const native = v.native_controls && byKey.has('g:upscaler') && sizes.length && has('g:upscaler_mode', 'native') && has('g:frame_generation', 'off')
      ? `<div class="hstack native-choices" data-key="native-choices">
          ${sizes.map(([size, id]) => ui.btn(t('Native {size}', { size: id === '2160p' ? '4K' : '1440p' }), { kind: 'sm', act: 'profile', data: { name: 'native-' + id }, disabled: v.running || !direct, title: size })).join('')}
          <span class="muted">${esc(t(direct ? 'Uses native AA and turns off frame generation. Keeps your FPS cap.' : 'Choose an installed upscaler supported by your GPU first.'))}</span>
        </div>` : '';
    const groups = available.map((g) => `<div class="quick-group" data-key="quick-${g.i}">
      <div class="hstack quick-head"><div class="h3">${esc(g.name)}</div><span class="spacer"></span>${ui.link(t('All options'), { act: 'cat', title: t('Open {name}', { name: g.name }), aria: `${t('All options')}: ${g.name}`, data: { i: g.i, focus: 1 } })}</div>
      <div class="rows">${g.rows.map(settingRow).join('')}</div></div>`).join('');
    return ui.card(`<div class="h2 cat-title">${esc(t('Quick setup'))}</div>
      <div class="sub" aria-live="polite" data-key="quick-summary">${esc(summary || t('Adjust display, upscaling and frame rate here.'))}</div>${tuneCard()}${sdkCard()}${native}${groups}`, { accent: true, key: `body-${QUICK}`, cls: 'cat-body' });
  };

  const body = () => {
    if (cat === QUICK) return quickBody();
    const c = v.categories[cat];
    let rows = c.main.map(settingRow).join('');
    if (cat === v.categories.length - 1) rows = themeRow() + rows + languageRow() + reduceRow();
    let more = '';
    if (c.more.length) {
      const head = `<span class="semi">${esc(t('More options ({n})', { n: c.more.length }))}</span>${c.more_changed ? `<span class="faint">· ${esc(t('{n} changed', { n: c.more_changed }))}</span>` : ''}`;
      const warn = c.saves ? ui.infoLine(t('The game may mean these to be as they are, or they are less certain to help. Turn on only what you miss.'), 'attn') : c.untested ? ui.infoLine(t('Untested: read by the game, but their effect on PC is not checked. Leave them on Auto unless you are testing.'), 'attn') : '';
      more = ui.fold(`more-${cat}`, head, `${warn}${c.more.map(settingRow).join('')}`, openMore.has(`more-${cat}`));
    }
    return ui.card(`<div class="h2 cat-title">${esc(c.name)}</div><div class="sub">${esc(c.about)}</div>${cat === 1 ? sdkCard() : ''}${c.saves ? savesCard() : ''}<div class="rows">${rows}</div>${c.hud ? hudBlock() : ''}${more}`, { accent: true, key: `body-${cat}`, cls: 'cat-body' });
  };

  const draw = async () => {
    v = localizeSettings(await api.invoke('settings_view'));
    if (cat === QUICK ? !quickGroups(v.categories).length : !v.categories[cat]) cat = 0;
    const save = ui.btn(t('Save'), { kind: 'slant', act: 'save', disabled: !v.dirty || v.running, title: t(v.running ? 'Close the game first, or change them in the game\'s menu (F10).' : v.dirty ? 'Write the changed game settings (Ctrl+S).' : 'Nothing to save.') });
    api.render(el, `
      <div class="page-head" data-key="head"><div><h1 class="h1">${esc(t('Settings'))}</h1>${ui.infoLine(t('Game settings are kept when you press Save or Play. Launcher options save at once.'))}</div>
        <div class="hstack">${ui.btn(t('Export…'), { kind: 'ghost', act: 'export', title: t('Save your settings to a file, for another PC or as a copy.') })}${ui.btn(t('Import…'), { kind: 'ghost', act: 'import', title: t('Read settings from a file made with Export.') })}${ui.btn(t('Reset all…'), { kind: 'ghost', act: 'reset', title: t('Every setting back to its default (asks first).') })}${v.dirty ? ui.btn(t('Revert'), { act: 'revert', title: t('Drop the unsaved changes.') }) : ''}${save}</div></div>
      ${profiles()}
      <div class="settings-grid" data-key="grid"><nav class="glass card tight cats" data-key="cats" aria-label="${esc(t('Settings categories'))}">${catList()}<div class="divider"></div><div class="sub">${esc(t('Changed from the defaults:'))} <b>${v.total_changes}</b></div><div class="faint small">${esc(t('A coloured square marks each one.'))}</div></nav>${body()}</div>`);
    for (const r of el.querySelectorAll('input[type=range]')) paintRange(r);
    if (jump) doJump();
  };

  const paintRange = (r) => r.style.setProperty('--fill', `${(r.value / Math.max(1, r.max)) * 100}%`);

  /** Focuses a row's control: its chosen segment, else the first control that can be used. */
  const focusRow = (key) => {
    const ctl = el.querySelector(`[data-row="${CSS.escape(key)}"] .row-ctl`);
    (ctl?.querySelector('button[aria-pressed="true"]') || ctl?.querySelector('button:not(:disabled), input'))?.focus({ preventScroll: true });
  };

  /** After a render took the used button away (or disabled it): keeps the keyboard's place. */
  const lostFocus = () => { const a = document.activeElement; return !a || a === document.body || a.disabled; };

  const doJump = () => {
    const row = el.querySelector(`[data-row="${CSS.escape(jump)}"]`);
    if (row) focusRow(jump);
    jump = null;
    if (!row) return;
    row.scrollIntoView({ block: 'center', behavior: api.fx.live() ? 'smooth' : 'auto' });
    row.classList.remove('flash');
    void row.offsetWidth;
    row.classList.add('flash');
  };

  const set = async (key, value) => {
    if (key === 'web:reduce') { api.prefs.reduce = value; return; }
    if (key === 'web:language') { api.prefs.language = value; return; }
    try { await api.call('set_setting', { key, value: String(value) }); } catch { /* toast shown */ }
    await draw();
  };

  const hudList = () => (v.hud.rows.find((r) => r.kind === 'widgets')?.list || []).map((w) => w.key);

  /** The widget list's buttons at place `i`: the first of `acts` that can be used. */
  const focusWidget = (i, acts) => {
    if (!lostFocus()) return;
    const at = el.querySelectorAll('.w-item')[Math.min(i, el.querySelectorAll('.w-item').length - 1)];
    for (const a of acts) {
      const b = at?.querySelector(`${a}:not(:disabled)`);
      if (b) { b.focus(); return; }
    }
  };

  const act = async (a, d) => {
    switch (a) {
      case 'theme': api.prefs.theme = d.id; return;
      case 'cat':
        cat = d.i === QUICK ? QUICK : Number(d.i);
        await draw();
        if (d.focus) el.querySelector(`[data-key="cat-${cat}"]`)?.focus();
        return;
      case 'fold': openMore.has(d.fold) ? openMore.delete(d.fold) : openMore.add(d.fold); draw(); return;
      case 'rec':
      case 'hud-reset':
        await set(d.key, d.value);
        if (lostFocus()) focusRow(d.key);
        return;
      case 'hud-anchor': return set('h:hud_anchor', d.anchor);
      case 'w-move': { const l = hudList(); const i = Number(d.i); const j = i + Number(d.d); [l[i], l[j]] = [l[j], l[i]]; await set('h:hud_widgets', l.join(',')); focusWidget(j, ['[data-d="-1"]', '[data-d="1"]']); return; }
      case 'w-remove': { const l = hudList(); l.splice(Number(d.i), 1); await set('h:hud_widgets', l.join(',')); focusWidget(Number(d.i), ['[data-act="w-remove"]']); return; }
      case 'w-add': return set('h:hud_widgets', [...hudList(), d.w].join(','));
      case 'w-preset': return set('h:hud_widgets', d.list);
      case 'sdk-install':
        {
          const ask = v.sdk_downloads?.bundles?.find((b) => b.kind === d.kind)?.confirm;
          if (ask && !await api.confirm({ title: t(ask.title), text: t(ask.text), yes: t(ask.yes) })) return;
        }
        await set('sdk:install', d.kind);
        if (lostFocus()) (el.querySelector('[data-act="sdk-cancel"]') || el.querySelector(`[data-key="cat-${cat}"]`))?.focus();
        return;
      case 'sdk-cancel':
        await set('sdk:cancel', '');
        if (lostFocus()) el.querySelector(`[data-key="cat-${cat}"]`)?.focus();
        return;
      case 'profile':
        await api.call('apply_profile', { name: d.name }).catch(() => {});
        if (d.name !== 'auto-tune') break;
        await draw();
        if (lostFocus()) (el.querySelector('.tune [data-act="save"]') || el.querySelector(`[data-key="cat-${cat}"]`))?.focus();
        return;
      case 'save': await api.call('save_settings').catch(() => {}); break;
      case 'revert': await api.call('revert_settings').catch(() => {}); break;
      case 'export': await api.call('export_settings').catch(() => {}); break;
      case 'import': await api.call('import_settings').catch(() => {}); break;
      case 'saves-backup': await api.call('saves_backup_zip').catch(() => {}); break;
      case 'saves-restore': {
        const z = await api.call('saves_pick_zip').catch(() => null);
        if (z && await api.confirm({ title: t('Replace your saves?'), text: t('Every save of the game is replaced by the ones in {name} ({n} files, {size}). Progress made since that backup is gone from the game. The saves there now are backed up first.', { name: z.name, n: z.files, size: z.size }), yes: t('Replace'), danger: true })) {
          await api.call('saves_restore_zip', { path: z.path }).catch(() => {});
        }
        break;
      }
      case 'reset':
        if (await api.confirm({ title: t('Reset every setting?'), text: t('Every setting goes back to its default. Game settings change when you press Save; the launcher\'s own options change at once. Paths and test switches stay.'), yes: t('Reset'), danger: true })) {
          await api.call('reset_all_settings').catch(() => {});
        }
        break;
      default: return;
    }
    draw();
  };

  el.addEventListener('click', (e) => {
    const b = e.target.closest('[data-act]');
    if (b && el.contains(b) && !b.disabled) act(b.dataset.act, b.dataset);
  });
  el.addEventListener('keydown', (e) => {
    if (e.target.closest('.cat')) ui.moveFocus(e, Array.from(el.querySelectorAll('.cat')), ['ArrowUp', 'ArrowDown']);
  });
  el.addEventListener('ui-change', (e) => {
    const { name, value } = e.detail;
    if (name.endsWith(':auto')) {
      const key = name.slice(0, -5);
      const r = v.hud.rows.find((x) => x.key === key);
      return set(key, value ? 'auto' : String(Math.max(5, r?.number || 30)));
    }
    if (/^[hs]:/.test(name) && typeof value === 'boolean') return set(name, value ? '1' : '0');
    set(name, value);
  });
  el.addEventListener('input', (e) => {
    const r = e.target.closest('input[type=range]');
    if (!r) return;
    paintRange(r);
    const lab = r.parentElement.querySelector('.stepper-label');
    const row = v.categories.flatMap((c) => [...c.main, ...c.more]).find((x) => x.key === r.dataset.slider);
    if (lab && row) { lab.textContent = row.control.options[r.value]?.label ?? ''; r.setAttribute('aria-valuetext', lab.textContent); }
  });
  el.addEventListener('change', (e) => {
    const t = e.target;
    if (t.matches('input[type=range]')) set(t.dataset.slider, JSON.parse(t.dataset.options)[t.value]);
    else if (t.dataset.number) set(t.dataset.number, t.value);
    else if (t.dataset.hex) set(t.dataset.hex, t.value.trim());
  });

  /** Where to open: `{ quick: true }`, or a setting `{ jump: key, cat, more }`. */
  const aim = (o) => {
    if (o?.quick) { cat = QUICK; return true; }
    if (!o?.jump) return false;
    jump = o.jump;
    if (o.cat != null) cat = o.cat;
    if (o.more) openMore.add(o.cat === 4 && o.jump.startsWith('h:') ? 'hud-extra' : `more-${o.cat}`);
    return true;
  };

  aim(opts);
  draw();
  return {
    refresh: draw,
    open(o) { if (aim(o)) draw(); },
  };
}

/** Quick setup and every setting in the command palette: picking one opens it here. */
export function global(api) {
  let cache = null;
  let at = 0;
  api.addPaletteItems(() => [{
    title: t('Quick setup'), desc: t('Resolution, frame-rate cap, upscaling, frame generation and the FPS overlay.'), where: t('Settings'), icon: 'bolt',
    words: 'quick setup graphics performance speed smoothness', group: t('Settings'), top: true, run: () => api.go('settings', { quick: true }),
  }]);
  api.addPaletteItems(async () => {
    if (!cache || Date.now() - at > 5000) { cache = await api.invoke('search_index'); at = Date.now(); }
    return cache.map((s) => ({
      title: tb(s.title), desc: tb(s.help), where: `${t('Settings')} › ${tb(s.where)}${s.more ? ` › ${t('More')}` : ''}`, icon: 'sliders', words: `${s.title} ${s.words}`, group: t('Settings'),
      run: () => api.go('settings', { jump: s.key, cat: s.cat, more: s.more }),
    }));
  });
}
