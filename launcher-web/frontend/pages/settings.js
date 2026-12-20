// Settings: the two profiles, one category at a time (the list on the left with how many of each
// differ from the defaults), its everyday rows, then "More options". The performance overlay's
// category also shows the HUD. Search is the command palette (Ctrl+K): every setting is in it,
// and picking one opens it here, scrolled to and outlined. Commands: src/commands/settings.rs.

let cat = 0;
const openMore = new Set();

export function mount(el, api, opts = {}) {
  const { ui, icon } = api;
  const { esc } = ui;
  let v = null;
  let jump = null;

  const control = (key, c) => {
    switch (c.type) {
      case 'seg': return ui.seg(key, c.value, c.options);
      case 'select': return ui.select(key, c.value, c.options, { width: 220, label: c.label || undefined });
      case 'toggle': return ui.toggle(key, c.value);
      case 'slider': {
        const i = Math.max(0, c.options.findIndex((o) => String(o.v) === String(c.value)));
        return `<div class="stepper" data-key="sl-${esc(key)}"><input type="range" class="range" min="0" max="${c.options.length - 1}" step="1" value="${i}" data-slider="${esc(key)}" data-options="${esc(JSON.stringify(c.options.map((o) => o.v)))}" style="--fill:${(i / Math.max(1, c.options.length - 1)) * 100}%"><span class="stepper-label">${esc(c.options[i]?.label ?? c.value)}</span></div>`;
      }
      case 'budget':
        return `${c.value === 'custom' ? `<input class="field num" type="number" min="${c.min}" max="${c.max}" step="50" value="${c.mb}" data-number="${esc(key)}"><span class="muted">MB</span>` : ''}${ui.seg(key, c.value, c.options)}`;
      default: return '';
    }
  };

  const settingRow = (r) => ui.row({
    key: r.key, title: r.title, help: r.help, tip: r.tip, marks: r.marks,
    control: control(r.key, r.control),
    rec: r.rec ? { label: r.rec.label, act: 'rec', data: { key: r.key, value: r.rec.value } } : null,
  });

  const reduceRow = () => ui.row({
    key: 'web:reduce', title: 'Reduce effects',
    help: 'Fewer animations: no moving picture, glows, light sweeps or highlights. Saved for this window only.',
    control: ui.toggle('web:reduce', api.prefs.reduce),
  });

  const hudRow = (r) => {
    let ctl = '';
    switch (r.kind) {
      case 'choice': ctl = ui.select(r.key, r.value, r.options, { width: 220 }); break;
      case 'switch': ctl = ui.toggle(r.key, r.value === '1'); break;
      case 'number':
        ctl = `${r.value !== r.default ? ui.link('Reset', { act: 'hud-reset', data: { key: r.key, value: r.default } }) : ''}<input class="field num" type="number" min="${r.min}" max="${r.max}" value="${esc(r.value)}" data-number="${esc(r.key)}"><span class="muted unit">${esc(r.unit)}</span>`;
        break;
      case 'warn':
        ctl = `${r.auto ? '' : `<input class="field num" type="number" min="5" max="1000" value="${r.number}" data-number="${esc(r.key)}"><span class="muted unit">FPS</span>`}<span class="muted">Auto</span>${ui.toggle(`${r.key}:auto`, r.auto)}`;
        break;
      case 'accent':
        ctl = `<span class="swatch" style="background:${esc(r.color)}"></span><input class="field hex" value="${esc(r.color)}" placeholder="#RRGGBB" data-hex="${esc(r.key)}" spellcheck="false">${ui.select(r.key, r.value, r.options, { width: 170, label: r.options.some((o) => o.v === r.value) ? undefined : r.value })}`;
        break;
      case 'widgets': ctl = `<span class="muted">${r.list.length} widgets (${r.custom ? 'active' : 'custom preset'})</span>`; break;
    }
    let out = ui.row({ key: r.key, title: r.title, help: r.help, tip: r.tip, marks: r.marks, control: ctl });
    if (r.kind === 'widgets') {
      const list = r.list.map((w, i) => `<div class="w-item" data-key="w-${w.key}"><span class="n">${i + 1}.</span><span class="grow">${esc(w.name)}</span>
        ${ui.btn('Up', { kind: 'sm ghost', act: 'w-move', data: { i, d: -1 }, disabled: i === 0 })}${ui.btn('Down', { kind: 'sm ghost', act: 'w-move', data: { i, d: 1 }, disabled: i === r.list.length - 1 })}${ui.btn('Remove', { kind: 'sm ghost', act: 'w-remove', data: { i }, disabled: r.list.length < 2 })}</div>`).join('');
      const add = r.missing.map((w) => ui.btn(`+ ${w.name}`, { kind: 'sm', act: 'w-add', data: { w: w.key } })).join('');
      const presets = r.presets.map((p) => ui.btn(`Start from ${p.name}`, { kind: 'sm ghost', act: 'w-preset', data: { list: p.list } })).join('');
      out += ui.fold('hud-widgets', '<span class="semi">Edit the custom list</span>', `<div class="widgets">${list}</div><div class="hstack w-add">${add}</div><div class="hstack">${presets}</div>`, openMore.has('hud-widgets') || r.custom);
    }
    return out;
  };

  const hudPreview = (p) => {
    const cells = ['top-left', 'top', 'top-right', 'left', 'center', 'right', 'bottom-left', 'bottom', 'bottom-right']
      .map((a) => `<button class="cell${a === p.anchor ? ' on' : ''}" data-act="hud-anchor" data-anchor="${a}" title="Hold it ${a.replace('-', ' ')}"></button>`).join('');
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
    return `<div class="hud-block" data-key="hud"><div class="divider"></div><div class="h3">Performance HUD</div>
      <div class="sub">The in-game overlay: F9 shows or hides it, Shift+F9 goes through the presets.</div>
      ${hudPreview(h.preview)}${core}
      ${ui.fold('hud-extra', `<span class="semi">Appearance &amp; metrics</span><span class="faint">${h.custom ? 'Custom preset' : 'Offsets, opacity, accent, FPS targets, widgets'}</span>`, `<div class="faint mono path">${esc(h.path)}</div>${extra}`, open)}</div>`;
  };

  const profiles = () => {
    const p = v.profiles;
    const cards = p.items.map((it) => {
      const on = p.matching === it.name;
      return `<button class="glass profile${on ? ' on' : ''}" data-key="prof-${it.name}" data-act="profile" data-name="${it.name}"${v.running ? ' disabled title="Close the game first."' : ` title="${on ? 'Your settings match this profile.' : 'Click to use this profile: its settings change as unsaved until Save or Play.'}"`}>
        <div class="hstack"><span class="pname">${esc(it.name)}</span>${p.recommended === it.name ? ui.badge('Recommended', 'rec') : ''}${on ? `<span class="spacer"></span>${icon('check', 18)}` : ''}</div>
        <div class="sub">${esc(it.desc)}</div></button>`;
    }).join('');
    const line = p.matching
      ? `<b>${esc(p.matching)}</b><span class="muted">· every setting as the profile sets it</span>`
      : `<span class="dot err"></span><b>Custom</b><span class="muted">· ${p.differ} setting${p.differ === 1 ? '' : 's'} differ from ${esc(p.base)}</span>${ui.link(`Back to ${p.base}`, { act: 'profile', red: true, data: { name: p.base } })}`;
    return `<div class="profiles" data-key="profiles"><div><div class="h2">Profile</div><div class="sub">Sets several settings at once. Each one stays yours to change.</div></div>
      <div><div class="grid3">${cards}</div><div class="hstack pline">${line}</div></div></div>`;
  };

  const catList = () => v.categories.map((c, i) => `<button class="cat${i === cat ? ' on' : ''}" data-key="cat-${i}" data-act="cat" data-i="${i}" title="${esc(c.about)}${c.changes ? `\n${c.changes} changed from the defaults.` : ''}">${icon(c.icon, 16)}<span>${esc(c.name)}</span>${c.changes ? `<span class="n">${c.changes}</span>` : ''}</button>`).join('');

  const body = () => {
    const c = v.categories[cat];
    let rows = c.main.map(settingRow).join('');
    if (cat === v.categories.length - 1) rows += reduceRow();
    let more = '';
    if (c.more.length) {
      const head = `<span class="semi">More options (${c.more.length})</span>${c.more_changed ? `<span class="faint">· ${c.more_changed} changed</span>` : ''}`;
      const warn = c.untested ? ui.infoLine('Untested: read by the game, but their effect on PC is not checked. Leave them on Auto unless you are testing.', 'attn') : '';
      more = ui.fold(`more-${cat}`, head, `${warn}${c.more.map(settingRow).join('')}`, openMore.has(`more-${cat}`));
    }
    return ui.card(`<div class="h2 cat-title">${esc(c.name)}</div><div class="sub">${esc(c.about)}</div><div class="rows">${rows}</div>${c.hud ? hudBlock() : ''}${more}`, { accent: true, key: `body-${cat}`, cls: 'cat-body' });
  };

  const draw = async () => {
    v = await api.invoke('settings_view');
    cat = Math.min(cat, v.categories.length - 1);
    const save = ui.btn('Save', { kind: 'slant', act: 'save', disabled: !v.dirty || v.running, title: v.running ? 'Close the game first, or change them in the game\'s menu (F10).' : v.dirty ? 'Write the changed game settings (Ctrl+S).' : 'Nothing to save.' });
    api.render(el, `
      <div class="page-head" data-key="head"><div><h1 class="h1">Settings</h1>${ui.infoLine('Game settings are kept when you press Save or Play. Launcher options save at once.')}</div>
        <div class="hstack">${ui.btn('Export…', { kind: 'ghost', act: 'export', title: 'Save your settings to a file, for another PC or as a copy.' })}${ui.btn('Import…', { kind: 'ghost', act: 'import', title: 'Read settings from a file made with Export.' })}${ui.btn('Reset all…', { kind: 'ghost', act: 'reset', title: 'Every setting back to its default (asks first).' })}${v.dirty ? ui.btn('Revert', { act: 'revert', title: 'Drop the unsaved changes.' }) : ''}${save}</div></div>
      ${profiles()}
      <div class="settings-grid" data-key="grid"><div class="glass card tight cats" data-key="cats">${catList()}<div class="divider"></div><div class="sub">Changed from the defaults: <b>${v.total_changes}</b></div><div class="faint small">A red square marks each one.</div></div>${body()}</div>`);
    for (const r of el.querySelectorAll('input[type=range]')) paintRange(r);
    if (jump) doJump();
  };

  const paintRange = (r) => r.style.setProperty('--fill', `${(r.value / Math.max(1, r.max)) * 100}%`);

  const doJump = () => {
    const row = el.querySelector(`[data-row="${CSS.escape(jump)}"]`);
    jump = null;
    if (!row) return;
    row.scrollIntoView({ block: 'center', behavior: api.fx.live() ? 'smooth' : 'auto' });
    row.classList.remove('flash');
    void row.offsetWidth;
    row.classList.add('flash');
  };

  const set = async (key, value) => {
    if (key === 'web:reduce') { api.prefs.reduce = value; return; }
    try { await api.call('set_setting', { key, value: String(value) }); } catch { /* toast shown */ }
    draw();
  };

  const hudList = () => (v.hud.rows.find((r) => r.kind === 'widgets')?.list || []).map((w) => w.key);

  const act = async (a, d) => {
    switch (a) {
      case 'cat': cat = Number(d.i); el.querySelector('.cat-body')?.classList.add('swap'); draw(); el.querySelector('#scroller'); return;
      case 'fold': openMore.has(d.fold) ? openMore.delete(d.fold) : openMore.add(d.fold); draw(); return;
      case 'rec': return set(d.key, d.value);
      case 'hud-reset': return set(d.key, d.value);
      case 'hud-anchor': return set('h:hud_anchor', d.anchor);
      case 'w-move': { const l = hudList(); const i = Number(d.i); const j = i + Number(d.d); [l[i], l[j]] = [l[j], l[i]]; return set('h:hud_widgets', l.join(',')); }
      case 'w-remove': { const l = hudList(); l.splice(Number(d.i), 1); return set('h:hud_widgets', l.join(',')); }
      case 'w-add': return set('h:hud_widgets', [...hudList(), d.w].join(','));
      case 'w-preset': return set('h:hud_widgets', d.list);
      case 'profile': await api.call('apply_profile', { name: d.name }).catch(() => {}); break;
      case 'save': await api.call('save_settings').catch(() => {}); break;
      case 'revert': await api.call('revert_settings').catch(() => {}); break;
      case 'export': await api.call('export_settings').catch(() => {}); break;
      case 'import': await api.call('import_settings').catch(() => {}); break;
      case 'reset':
        if (await api.confirm({ title: 'Reset every setting?', text: 'Every setting goes back to its default. Game settings change when you press Save; the launcher\'s own options change at once. Paths and test switches stay.', yes: 'Reset', danger: true })) {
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
  el.addEventListener('ui-change', (e) => {
    const { name, value } = e.detail;
    if (name.endsWith(':auto')) {
      const key = name.slice(0, -5);
      const r = v.hud.rows.find((x) => x.key === key);
      return set(key, value ? 'auto' : String(Math.max(5, r?.number || 30)));
    }
    if (name.startsWith('h:') && typeof value === 'boolean') return set(name, value ? '1' : '0');
    set(name, value);
  });
  el.addEventListener('input', (e) => {
    const r = e.target.closest('input[type=range]');
    if (!r) return;
    paintRange(r);
    const opts = JSON.parse(r.dataset.options);
    const lab = r.parentElement.querySelector('.stepper-label');
    const row = v.categories.flatMap((c) => [...c.main, ...c.more]).find((x) => x.key === r.dataset.slider);
    if (lab && row) lab.textContent = row.control.options[r.value]?.label ?? '';
    void opts;
  });
  el.addEventListener('change', (e) => {
    const t = e.target;
    if (t.matches('input[type=range]')) set(t.dataset.slider, JSON.parse(t.dataset.options)[t.value]);
    else if (t.dataset.number) set(t.dataset.number, t.value);
    else if (t.dataset.hex) set(t.dataset.hex, t.value.trim());
  });

  if (opts.jump) { jump = opts.jump; if (opts.cat != null) cat = opts.cat; if (opts.more) openMore.add(opts.cat === 4 && opts.jump.startsWith('h:') ? 'hud-extra' : `more-${opts.cat}`); }
  draw();
  return {
    refresh: draw,
    open(o) {
      if (!o?.jump) return;
      jump = o.jump;
      if (o.cat != null) cat = o.cat;
      if (o.more) openMore.add(o.cat === 4 && o.jump.startsWith('h:') ? 'hud-extra' : `more-${o.cat}`);
      draw();
    },
  };
}

/** Every setting in the command palette: picking one opens it here. */
export function global(api) {
  let cache = null;
  let at = 0;
  api.addPaletteItems(async () => {
    if (!cache || Date.now() - at > 5000) { cache = await api.invoke('search_index'); at = Date.now(); }
    return cache.map((s) => ({
      title: s.title, desc: s.help, where: `Settings › ${s.where}${s.more ? ' › More' : ''}`, icon: 'sliders', words: s.words, group: 'Settings',
      run: () => api.go('settings', { jump: s.key, cat: s.cat, more: s.more }),
    }));
  });
}
