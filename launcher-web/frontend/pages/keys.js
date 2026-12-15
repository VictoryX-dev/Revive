// Key bindings: the runtime's mouse & keyboard file (controls.ini) as a keyboard and a mouse,
// the actions by tab with two key slots each, rebinding by pressing a key or mouse button,
// conflicts with Swap / Keep both, the profile, and the mouse's options.
// Commands: src/commands/keys.rs (the file's rules: src/commands/keys_file.rs).

// The keyboard: [id, legend, width, height, names that light it] at (x, y) in key units.
const KB = [];
const row = (y, x0, keys) => {
  let x = x0;
  for (const [id, l, w = 1, h = 1, names] of keys) {
    if (id) KB.push({ id, l, w, h, x, y, names: names || [id] });
    x += w;
  }
};
const gap = (w) => [null, '', w];
row(0, 0, [['Esc', 'Esc'], gap(1), ['F1', 'F1'], ['F2', 'F2'], ['F3', 'F3'], ['F4', 'F4'], gap(0.5), ['F5', 'F5'], ['F6', 'F6'], ['F7', 'F7'], ['F8', 'F8'], gap(0.5), ['F9', 'F9'], ['F10', 'F10'], ['F11', 'F11'], ['F12', 'F12'], gap(0.4), ['PrtSc', 'PrtSc', 1, 1, []], ['ScrLk', 'ScrLk', 1, 1, []], ['Pause', 'Pause', 1, 1, []]]);
row(1.4, 0, [['Grave', '`'], ['1', '1'], ['2', '2'], ['3', '3'], ['4', '4'], ['5', '5'], ['6', '6'], ['7', '7'], ['8', '8'], ['9', '9'], ['0', '0'], ['Minus', '-'], ['Equals', '='], ['Backspace', 'Bksp', 2], gap(0.4), ['Insert', 'Ins'], ['Home', 'Home'], ['PageUp', 'PgUp'], gap(0.4), ['NumLock', 'Num', 1, 1, []], ['NumDivide', '/'], ['NumMultiply', '*'], ['NumSubtract', '-']]);
row(2.4, 0, [['Tab', 'Tab', 1.5], ['Q', 'Q'], ['W', 'W'], ['E', 'E'], ['R', 'R'], ['T', 'T'], ['Y', 'Y'], ['U', 'U'], ['I', 'I'], ['O', 'O'], ['P', 'P'], ['LBracket', '['], ['RBracket', ']'], ['Backslash', '\\', 1.5], gap(0.4), ['Delete', 'Del'], ['End', 'End'], ['PageDown', 'PgDn'], gap(0.4), ['Num7', '7'], ['Num8', '8'], ['Num9', '9'], ['NumAdd', '+', 1, 2]]);
row(3.4, 0, [['CapsLock', 'Caps', 1.75], ['A', 'A'], ['S', 'S'], ['D', 'D'], ['F', 'F'], ['G', 'G'], ['H', 'H'], ['J', 'J'], ['K', 'K'], ['L', 'L'], ['Semicolon', ';'], ['Quote', "'"], ['Enter', 'Enter', 2.25], gap(3.8), ['Num4', '4'], ['Num5', '5'], ['Num6', '6']]);
row(4.4, 0, [['LShiftKey', 'Shift', 2.25, 1, ['Shift', 'LShift']], ['Z', 'Z'], ['X', 'X'], ['C', 'C'], ['V', 'V'], ['B', 'B'], ['N', 'N'], ['M', 'M'], ['Comma', ','], ['Period', '.'], ['Slash', '/'], ['RShiftKey', 'Shift', 2.75, 1, ['Shift', 'RShift']], gap(1.4), ['Up', '↑'], gap(1.4), ['Num1', '1'], ['Num2', '2'], ['Num3', '3'], ['NumEnter', 'Ent', 1, 2, ['Enter']]]);
row(5.4, 0, [['LCtrlKey', 'Ctrl', 1.25, 1, ['Ctrl', 'LCtrl']], ['LWin', 'Win', 1.25, 1, []], ['LAltKey', 'Alt', 1.25, 1, ['Alt', 'LAlt']], ['Space', 'Space', 6.25], ['RAltKey', 'Alt', 1.25, 1, ['Alt', 'RAlt']], ['RWin', 'Win', 1.25, 1, []], ['Apps', 'Menu', 1.25, 1, []], ['RCtrlKey', 'Ctrl', 1.25, 1, ['Ctrl', 'RCtrl']], gap(0.4), ['Left', '←'], ['Down', '↓'], ['Right', '→'], gap(0.4), ['Num0', '0', 2], ['NumDecimal', '.']]);
const KB_W = 22.2;
const KB_H = 6.4;

// The fixed keys of ReVIve and the mouse, shown for reference.
const FIXED = [
  { id: 'revive_menu', label: 'ReVIve menu (F10)', keys: ['F10'], note: 'Also lets the mouse go.' },
  { id: 'revive_overlay', label: 'Performance overlay', keys: ['F9'], note: 'Shift+F9 goes through its presets.' },
  { id: 'revive_window', label: 'Borderless window', keys: ['Alt', 'Enter'], note: 'Alt + Enter switches window and fullscreen.' },
  { id: 'mouse_left', label: 'Shoot / accelerate', keys: ['Mouse1'], note: 'RT, unless a trigger is bound to a mouse button.' },
  { id: 'mouse_right', label: 'Aim / brake', keys: ['Mouse2'], note: 'LT, unless a trigger is bound to a mouse button.' },
  { id: 'mouse_wheel', label: 'Cycle weapons', keys: ['Wheel'], note: 'The wheel is D-pad left and right.' },
];
const TABS = [
  { id: 'foot', name: 'On foot' }, { id: 'vehicle', name: 'Vehicle' }, { id: 'flight', name: 'Flight' },
  { id: 'menus', name: 'Menus' }, { id: 'revive', name: 'ReVIve keys' }, { id: 'mouse', name: 'Mouse & sensitivity' },
];
// Which controls are live together: a key used twice in one is a conflict.
const CONTEXT = { foot: 'foot', menus: 'foot', vehicle: 'vehicle', flight: 'flight', revive: 'foot', mouse: 'foot' };

const PRETTY = {
  Mouse1: 'Left button', Mouse2: 'Right button', Mouse3: 'Wheel click', Mouse4: 'Mouse 4', Mouse5: 'Mouse 5', Wheel: 'Wheel',
  CapsLock: 'Caps Lock', Backspace: 'Backspace', Up: '↑', Down: '↓', Left: '←', Right: '→', Grave: '`', Minus: '-', Equals: '=',
  LBracket: '[', RBracket: ']', Backslash: '\\', Semicolon: ';', Quote: "'", Comma: ',', Period: '.', Slash: '/',
  NumAdd: 'Num +', NumSubtract: 'Num −', NumMultiply: 'Num *', NumDivide: 'Num /', NumDecimal: 'Num .', PageUp: 'Page Up', PageDown: 'Page Down',
  LShift: 'Left Shift', RShift: 'Right Shift', LCtrl: 'Left Ctrl', RCtrl: 'Right Ctrl', LAlt: 'Left Alt', RAlt: 'Right Alt',
};
const pretty = (k) => PRETTY[k] || (/^Num\d$/.test(k) ? `Num ${k[3]}` : k);

// A pressed key as the runtime names it (left and right modifiers are one, as F10 binds them).
const CODE = {
  Space: 'Space', ShiftLeft: 'Shift', ShiftRight: 'Shift', ControlLeft: 'Ctrl', ControlRight: 'Ctrl', AltLeft: 'Alt', AltRight: 'Alt',
  Tab: 'Tab', CapsLock: 'CapsLock', Enter: 'Enter', NumpadEnter: 'Enter', Escape: 'Esc', ArrowUp: 'Up', ArrowDown: 'Down', ArrowLeft: 'Left', ArrowRight: 'Right',
  NumpadAdd: 'NumAdd', NumpadSubtract: 'NumSubtract', NumpadMultiply: 'NumMultiply', NumpadDivide: 'NumDivide', NumpadDecimal: 'NumDecimal',
  Backquote: 'Grave', Minus: 'Minus', Equal: 'Equals', BracketLeft: 'LBracket', BracketRight: 'RBracket', Backslash: 'Backslash',
  Semicolon: 'Semicolon', Quote: 'Quote', Comma: 'Comma', Period: 'Period', Slash: 'Slash',
  Insert: 'Insert', Delete: 'Delete', Home: 'Home', End: 'End', PageUp: 'PageUp', PageDown: 'PageDown', Backspace: 'Backspace',
};
const keyName = (e) => CODE[e.code]
  || (/^Key[A-Z]$/.test(e.code) ? e.code.slice(3) : /^Digit\d$/.test(e.code) ? e.code.slice(5)
  : /^Numpad\d$/.test(e.code) ? `Num${e.code.slice(6)}` : /^F([1-9]|1[0-2])$/.test(e.code) ? e.code : null);
const MOUSE_BUTTON = ['Mouse1', 'Mouse3', 'Mouse2', 'Mouse4', 'Mouse5'];

let tab = 'foot';
let query = '';

export function mount(el, api, opts = {}) {
  const { ui, icon } = api;
  const { esc } = ui;
  let v = null; // keys_view
  let base = null; // what is saved, to tell unsaved changes
  let listening = null; // { id, slot, old }
  let conflict = null; // { a, b, key, old }
  let hover = null; // a control or fixed key's id
  let hint = '';

  const controls = () => v.controls;
  const control = (id) => v.controls.find((c) => c.id === id);
  const bindsOf = (id) => v.binds[id] || [];
  const snapshot = () => JSON.stringify({ p: v.profile, b: v.binds, o: v.options });
  const dirty = () => base !== snapshot();

  /** The controls of a context bound to each key name. */
  const byName = (context) => {
    const m = new Map();
    for (const c of controls()) {
      if (context && CONTEXT[c.group] !== context) continue;
      for (const k of bindsOf(c.id)) { if (!m.has(k)) m.set(k, []); m.get(k).push(c); }
    }
    return m;
  };
  const lightsOf = (key, map) => key.names.flatMap((n) => map.get(n) || []);

  const keyboard = () => {
    const here = byName(CONTEXT[tab]);
    const all = byName(null);
    const fixedHere = tab === 'revive' ? new Set(FIXED.flatMap((f) => f.keys)) : new Set();
    const hl = new Set(hover ? (control(hover) ? bindsOf(hover) : FIXED.find((f) => f.id === hover)?.keys || []) : []);
    return `<div class="kb" style="--cols:${KB_W};--rows:${KB_H}">${KB.map((k) => {
      const on = lightsOf(k, here).length || k.names.some((n) => fixedHere.has(n));
      const other = !on && lightsOf(k, all).length;
      const cls = on ? ' on' : other ? ' other' : k.names.length ? '' : ' dead';
      return `<div class="kb-key${cls}${(k.w < 1.2 && k.l.length > 3) || (k.w < 1.5 && k.l.length > 4) || k.id === 'NumLock' ? ' long' : ''}${k.names.some((n) => hl.has(n)) ? ' hl' : ''}${!on && !other ? ' dim' : ''}" data-key="k-${k.id}" data-k="${k.id}" style="left:calc(var(--u)*${k.x});top:calc(var(--u)*${k.y});width:calc(var(--u)*${k.w} - 4px);height:calc(var(--u)*${k.h} - 4px)"><span>${esc(k.l)}</span></div>`;
    }).join('')}</div>`;
  };

  /** What a mouse button does on this tab: its control here, else the runtime's fixed use. */
  const mouseUse = (btn) => {
    const here = byName(CONTEXT[tab]).get(btn);
    if (here?.length) return here.map((c) => c.label).join(' · ');
    return { Mouse1: 'Shoot / accelerate', Mouse2: 'Aim / brake', Mouse3: 'Look behind', Mouse4: 'Not bound', Mouse5: 'Not bound' }[btn];
  };

  const mouse = () => {
    const here = byName(CONTEXT[tab]);
    const lit = (b) => (here.get(b)?.length || b === 'Mouse1' || b === 'Mouse2' ? ' on' : '');
    const legend = [['LMB', 'Mouse1'], ['RMB', 'Mouse2'], ['MMB', 'Mouse3'], ['M5', 'Mouse5'], ['M4', 'Mouse4']]
      .map(([chip, b]) => `<div class="ms-row${here.get(b)?.length ? ' on' : ''}" data-key="ms-${b}"><span class="ms-chip">${chip}</span><span>${esc(mouseUse(b))}</span></div>`).join('');
    return `<div class="ms">
      <svg class="ms-pic" viewBox="0 0 120 200" aria-hidden="true">
        <path class="ms-body" d="M60 8 C28 8 14 30 14 70 L14 130 C14 170 32 192 60 192 C88 192 106 170 106 130 L106 70 C106 30 92 8 60 8 Z"/>
        <path class="ms-btn${lit('Mouse1')}" d="M57 9 C30 11 16 32 15 70 L57 70 Z"/>
        <path class="ms-btn${lit('Mouse2')}" d="M63 9 C90 11 104 32 105 70 L63 70 Z"/>
        <rect class="ms-wheel${lit('Mouse3')}" x="54" y="24" width="12" height="26" rx="6"/>
        <path class="ms-side${lit('Mouse5')}" d="M11 92 L11 112"/><path class="ms-side${lit('Mouse4')}" d="M11 120 L11 140"/>
        <text x="36" y="56" class="ms-t">L</text><text x="78" y="56" class="ms-t">R</text>
        <text x="2" y="106" class="ms-n">5</text><text x="2" y="134" class="ms-n">4</text>
      </svg>
      <div class="ms-legend">${legend}</div></div>`;
  };

  const slot = (c, i) => {
    const k = bindsOf(c.id)[i];
    if (listening && listening.id === c.id && listening.slot === i) {
      return `<button class="slot listening" data-act="slot" data-id="${c.id}" data-i="${i}"><span class="ambient pulse"></span>Press a key or mouse button…</button>`;
    }
    return `<button class="slot${k ? '' : ' empty'}" data-act="slot" data-id="${c.id}" data-i="${i}" title="Click, then press a key or mouse button. Backspace clears it, Esc cancels.">${k ? esc(pretty(k)) : '—'}</button>`;
  };

  const actionRow = (c) => {
    const mine = conflict && (conflict.a === c.id || conflict.b === c.id);
    const chip = mine
      ? `<div class="chip"><span>${icon('warn', 13)} ${esc(pretty(conflict.key))} is also <b>${esc(control(conflict.a === c.id ? conflict.b : conflict.a).label)}</b></span>${conflict.a === c.id ? `${ui.link('Swap', { act: 'swap' })}${ui.link('Keep both', { act: 'keep' })}` : ''}</div>`
      : '';
    return `<div class="act${hover === c.id ? ' hov' : ''}${mine ? ' warnrow' : ''}" data-key="a-${c.id}" data-hover="${c.id}">
      <div class="an"><div class="al">${esc(c.label)}</div><div class="ap">${esc(c.pad)} · <span class="mono">${c.id}</span></div></div>
      <div class="slots">${slot(c, 0)}${slot(c, 1)}</div>${chip}</div>`;
  };

  const fixedRow = (f) => `<div class="act ro" data-key="f-${f.id}" data-hover="${f.id}"><div class="an"><div class="al">${esc(f.label)}</div><div class="ap">${esc(f.note)}</div></div>
    <div class="slots">${f.keys.map((k) => `<span class="slot fixed">${esc(pretty(k))}</span>`).join('<span class="plus">+</span>')}<span class="lock">${icon('info', 13)} Fixed</span></div></div>`;

  const actions = () => {
    const q = query.trim().toLowerCase();
    const list = tab === 'revive'
      ? FIXED.filter((f) => !q || f.label.toLowerCase().includes(q)).map(fixedRow)
      : controls().filter((c) => c.group === tab && (!q || `${c.label} ${c.id} ${c.pad} ${bindsOf(c.id).map(pretty).join(' ')}`.toLowerCase().includes(q))).map(actionRow);
    return list.length ? list.join('') : `<div class="muted empty-list">No action matches “${esc(query)}”.</div>`;
  };

  // ---- Mouse & sensitivity ----------------------------------------------------------------
  const slider = (key, title, help, min, max, step, fmt, def) => {
    const val = Number(v.options[key]);
    return ui.row({
      key: `o-${key}`, title, help, marks: { changed: Math.abs(val - def) > 1e-9 },
      control: `<div class="stepper"><input type="range" class="range" min="${min}" max="${max}" step="${step}" value="${val}" data-opt="${key}"><span class="stepper-label">${fmt(val)}</span></div>`,
    });
  };
  const toggleRow = (key, title, help, def, restart) => ui.row({ key: `o-${key}`, title, help, marks: { changed: !!v.options[key] !== def, restart }, control: ui.toggle(`opt:${key}`, !!v.options[key]) });

  const preview = () => {
    const o = v.options;
    const look = Number(o.sensitivity);
    const aim = look * Number(o.ads_sensitivity);
    const len = (s) => Math.round(Math.min(78, 22 + s * 30));
    const dir = o.invert_y ? 1 : -1;
    return `<div class="look-preview" data-key="lp"><svg viewBox="0 0 260 200">
        <defs><marker id="kah" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="6" markerHeight="6" orient="auto-start-reverse"><path d="M0 0L10 5L0 10z" class="ahd"/></marker></defs>
        <rect x="1" y="1" width="258" height="198" rx="10" class="lp-bg"/>
        <circle cx="130" cy="100" r="58" class="lp-ring"/><circle cx="130" cy="100" r="3" class="lp-dot"/>
        <path d="M130 84 V70 M130 116 V130 M114 100 H100 M146 100 H160" class="lp-cross"/>
        <line x1="130" y1="100" x2="${130 + len(look)}" y2="100" class="lp-arrow" marker-end="url(#kah)"/>
        <line x1="130" y1="100" x2="130" y2="${100 + dir * len(look)}" class="lp-arrow" marker-end="url(#kah)"/>
        <line x1="130" y1="100" x2="${130 - len(aim) * 0.7}" y2="${100 + dir * len(aim) * 0.7}" class="lp-aim" marker-end="url(#kah)"/>
        <text x="14" y="24" class="lp-t">Mouse up turns the view ${o.invert_y ? 'down' : 'up'}</text>
        <text x="14" y="186" class="lp-t">Look ×${look.toFixed(2)} · aiming ×${aim.toFixed(2)}</text>
      </svg></div>`;
  };

  const mousePanel = () => `<div class="grid-mouse" data-key="mouse-panel">
      ${ui.card(`${ui.cardHead('Mouse & sensitivity', 'How the mouse turns the camera and aims.', 'gauge')}
        ${slider('sensitivity', 'Look sensitivity', 'How fast the mouse turns the camera. 1.0 is the default.', 0.1, 3, 0.05, (x) => `×${x.toFixed(2)}`, 1)}
        ${slider('ads_sensitivity', 'While aiming', 'Look speed while aiming a weapon, as a share of the above.', 0.1, 2, 0.05, (x) => `×${x.toFixed(2)}`, 1)}
        ${ui.row({ key: 'o-cam', title: 'Mouse camera', help: 'Direct: the mouse turns the camera itself, one to one (the default). Stick: it moves the right stick, as a pad does.', marks: { changed: v.options.mouse_camera !== 'direct', restart: true }, control: ui.seg('opt:mouse_camera', v.options.mouse_camera, [{ v: 'direct', label: 'Direct' }, { v: 'stick', label: 'Stick' }]) })}
        ${toggleRow('invert_y', 'Invert up and down', 'Mouse up looks down.', false)}
        ${toggleRow('wheel_invert', 'Invert the wheel', 'Scrolling the other way cycles the other way.', false)}
        ${toggleRow('lmb_melee', 'Left button punches', 'Unarmed on foot, the left mouse button also punches.', false, true)}`, { accent: true, key: 'ms-card' })}
      <div class="stack">
        ${ui.card(`<div class="h3">Preview</div><div class="sub">The arrows grow with the look speed; the red one is aiming.</div>${preview()}`, { key: 'pv' })}
        ${ui.card(`${ui.cardHead('Movement & vehicles', 'Walking, puzzle drags, driving and flying.', 'pad')}
          ${slider('walk_scale', 'Walk speed', 'How far the stick goes while Walk is held.', 0.1, 0.95, 0.05, (x) => `${Math.round(x * 100)}%`, 0.4)}
          ${slider('stick_drag_range', 'Puzzle drag distance', 'Mouse movement for a full stick in drag puzzles (Mouse 4, R, Mouse 5).', 50, 5000, 50, (x) => `${Math.round(x)}`, 400)}
          ${toggleRow('keyboard_driving', 'Keyboard driving', 'At the wheel: W and S gas and brake, A and D steer, Space handbrake.', v.profile === 'classic', true)}
          ${toggleRow('vehicle_auto_center', 'Vehicle camera re-centres', 'Off: the camera stays where you left it.', true)}
          ${toggleRow('flight_mouse', 'Fly with the mouse', 'In the pilot\'s seat the mouse pitches and rolls instead of turning the camera.', false, true)}`, { key: 'mv' })}
      </div></div>`;

  const draw = async () => {
    if (!v) {
      v = await api.invoke('keys_view');
      base = snapshot();
    }
    const changed = dirty();
    const file = v.path ? `${v.exists ? '' : 'New file, made at the first save: '}${v.path}` : 'No runtime found yet: the file\'s place is not known.';
    const save = ui.btn('Save', { kind: 'slant', act: 'save', disabled: !changed || v.running || !v.path, title: v.running ? 'Close the game first, or change the keys in F10 › Controls.' : changed ? 'Write controls.ini: the keys apply at the next start.' : 'Nothing to save.' });
    const tabs = TABS.map((t) => `<button class="ktab${t.id === tab ? ' on' : ''}" data-act="tab" data-tab="${t.id}" data-key="t-${t.id}">${esc(t.name)}${t.id === 'revive' ? icon('info', 12) : ''}</button>`).join('');
    const body = tab === 'mouse'
      ? mousePanel()
      : `<section class="glass card kb-card" data-key="kb-card"><div class="kb-row"><div class="kb-box">${keyboard()}</div>${mouse()}</div>
          <div class="kb-legend"><span><i class="lg on"></i>Bound in ${esc(TABS.find((t) => t.id === tab).name)}</span><span><i class="lg other"></i>Bound elsewhere</span><span class="spacer"></span><span class="kb-hint">${esc(hint || 'Point at a key to see what it does.')}</span></div></section>
        <section class="glass card acts-card" data-key="acts-card"><div class="acts">${actions()}</div></section>`;
    api.render(el, `
      <div class="page-head" data-key="head"><div><h1 class="h1">Key bindings</h1>${ui.infoLine('Mouse & keyboard, saved to controls.ini. Changes are live in F10 › Controls too; Save keeps them for the next start.')}
          <div class="faint mono kfile selectable">${esc(file)}</div></div>
        <div class="hstack">${changed ? ui.badge('Unsaved', 'yellow') : ''}${save}</div></div>
      <section class="glass card tight ktool" data-key="tool">
        <span class="eyebrow">Profile</span>${ui.seg('profile', v.profile, [{ v: 'classic', label: 'Classic PC' }, { v: 'modern', label: 'Modern PC' }, { v: 'custom', label: 'Custom' }])}
        ${ui.btn('Reset to profile', { kind: 'ghost sm', act: 'reset', disabled: v.profile === 'custom', title: 'Every key back to the profile\'s.' })}
        <span class="spacer"></span>
        <label class="ksearch">${icon('search', 15)}<input class="kq" placeholder="Filter actions…" value="${esc(query)}" spellcheck="false"></label>
      </section>
      <div class="ktabs" data-key="tabs">${tabs}</div>
      ${body}`);
    for (const r of el.querySelectorAll('input[type=range]')) r.style.setProperty('--fill', `${((r.value - r.min) / (r.max - r.min)) * 100}%`);
  };

  // ---- Rebinding ------------------------------------------------------------------------------
  const assign = (id, i, key) => {
    const list = [...bindsOf(id)];
    if (key == null) list.splice(i, 1);
    else if (i < list.length) list[i] = key;
    else list.push(key);
    const old = listening?.old;
    v.binds[id] = [...new Set(list.filter(Boolean))].slice(0, 2);
    v.profile = 'custom';
    conflict = null;
    listening = null;
    if (key) {
      const ctx = CONTEXT[control(id).group];
      const other = controls().find((c) => c.id !== id && CONTEXT[c.group] === ctx && bindsOf(c.id).includes(key));
      if (other) conflict = { a: id, b: other.id, key, old };
    }
    draw();
  };

  const onKey = (e) => {
    if (!listening) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    if (e.key === 'Escape') { listening = null; draw(); return; }
    if (e.key === 'Backspace') { assign(listening.id, listening.slot, null); return; }
    const k = keyName(e);
    if (k) assign(listening.id, listening.slot, k);
  };
  const onMouse = (e) => {
    if (!listening || e.target.closest('[data-act="slot"]')) return;
    e.preventDefault();
    e.stopImmediatePropagation();
    assign(listening.id, listening.slot, MOUSE_BUTTON[e.button] || 'Mouse1');
  };
  const noMenu = (e) => { if (listening) e.preventDefault(); };
  document.addEventListener('keydown', onKey, true);
  document.addEventListener('mousedown', onMouse, true);
  document.addEventListener('contextmenu', noMenu, true);

  el.addEventListener('click', async (e) => {
    const b = e.target.closest('[data-act]');
    if (!b || !el.contains(b) || b.disabled) return;
    const d = b.dataset;
    switch (d.act) {
      case 'tab': tab = d.tab; listening = null; draw(); break;
      case 'slot': {
        const i = Number(d.i);
        const same = listening && listening.id === d.id && listening.slot === i;
        listening = same ? null : { id: d.id, slot: i, old: bindsOf(d.id)[i] };
        draw();
        break;
      }
      case 'swap': {
        const { a, b: other, key, old } = conflict;
        const list = [...bindsOf(other)];
        const j = list.indexOf(key);
        if (old && !list.includes(old)) list[j] = old;
        else list.splice(j, 1);
        v.binds[other] = list;
        conflict = null;
        api.toast(`${pretty(key)} is ${control(a).label} now${old ? `, ${pretty(old)} ${control(other).label}` : ''}.`, 'ok');
        draw();
        break;
      }
      case 'keep': conflict = null; draw(); break;
      case 'reset': v.binds = structuredClone(v.presets[v.profile]); conflict = null; draw(); break;
      case 'save':
        try {
          v = await api.call('keys_save', { profile: v.profile, binds: v.binds, options: v.options });
          base = snapshot();
          conflict = null;
        } catch { /* the toast says why */ }
        draw();
        break;
    }
  });
  el.addEventListener('ui-change', (e) => {
    const { name, value } = e.detail;
    if (name === 'profile') {
      v.profile = value;
      if (value !== 'custom') v.binds = structuredClone(v.presets[value]);
      conflict = null;
    } else if (name.startsWith('opt:')) v.options[name.slice(4)] = value;
    draw();
  });
  el.addEventListener('input', (e) => {
    if (e.target.matches('.kq')) { query = e.target.value; draw(); return; }
    const r = e.target.closest('input[data-opt]');
    if (r) { v.options[r.dataset.opt] = Number(r.value); draw(); }
  });
  el.addEventListener('mouseover', (e) => {
    const h = e.target.closest('[data-hover]')?.dataset.hover || null;
    const k = e.target.closest('.kb-key');
    let text = '';
    if (k) {
      const key = KB.find((x) => x.id === k.dataset.k);
      const uses = lightsOf(key, byName(null));
      text = `${key.l}: ${uses.length ? uses.map((c) => `${c.label} (${TABS.find((t) => t.id === c.group).name.toLowerCase()})`).join(' · ') : key.names.length ? 'not bound' : 'not a key the game reads'}`;
    }
    if (h !== hover || text !== hint) { hover = h; hint = text; draw(); }
  });

  // --screenshot states: keys:listening, keys:conflict, keys:mouse.
  (async () => {
    await draw();
    const show = (id) => setTimeout(() => el.querySelector(`[data-key="a-${id}"]`)?.scrollIntoView({ block: 'center' }), 700);
    if (opts.state === 'listening') { listening = { id: 'crouch', slot: 1 }; hover = 'crouch'; draw(); show('crouch'); }
    if (opts.state === 'conflict') { listening = { id: 'crouch', slot: 0, old: bindsOf('crouch')[0] }; assign('crouch', 0, 'C'); show('crouch'); }
    if (opts.state === 'mouse') { tab = 'mouse'; draw(); }
  })();

  return {
    refresh() {},
    escape() { if (listening) { listening = null; draw(); } },
    unmount() {
      document.removeEventListener('keydown', onKey, true);
      document.removeEventListener('mousedown', onMouse, true);
      document.removeEventListener('contextmenu', noMenu, true);
    },
  };
}
