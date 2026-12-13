// Play: the state at a glance, the first-run steps (or one "You're all set" line once done),
// three figures from the run logs, why these settings, and the launch options.
// Commands: src/commands/play.rs.

export function mount(el, api) {
  const { ui, icon } = api;
  const { esc } = ui;
  let v = null;
  let outputOpen = false;
  let lines = [];

  const step = (n, title, desc, done, next, action) => `
    <div class="step${done ? ' done' : ''}${next ? ' next' : ''}" data-key="step-${n}">
      <div class="num">${done ? icon('check', 18) : n}</div>
      <div class="grow"><div class="h3">${esc(title)}</div><div class="sub">${esc(desc)}</div></div>
      <div class="hstack">${done ? ui.badge('Done', 'green') : ''}${action}</div>
    </div>`;

  const steps = () => {
    const s = v.steps;
    const a1 = s.found && !s.ready
      ? ui.btn('Check the paths', { act: 'paths' })
      : !s.ready ? ui.btn('Choose game file…', { kind: 'slant', act: 'pick' }) : ui.link('Change', { act: 'pick' });
    const a2 = s.detected ? ui.link('Run again', { act: 'detect' }) : ui.btn('Detect settings', { kind: 'slant', act: 'detect', disabled: !s.ready });
    return ui.card(`<div class="h2">Get started</div><div class="sub">Three steps, once. Each one says what to do.</div>
      <div class="steps">${step(1, 'Find your game', s.desc1, s.ready, s.next === 0, a1)}
      ${step(2, 'Set up for this PC', 'Reads your graphics card, processor, memory and screen, and picks settings that suit them.', s.detected, s.next === 1, a2)}
      ${step(3, 'Play', 'Press PLAY at the bottom (or F5). The first start builds pipelines once: 5-15 minutes.', s.played, s.next === 2, '')}</div>`, { accent: true, key: 'steps' });
  };

  const allSet = () => `<div class="glass all-set" data-key="allset">${icon('check', 18)}<b>You're all set</b><span class="muted">Game found, set up for this PC, played once. Press PLAY to start.</span><span class="spacer"></span>${ui.link('Set up again', { act: 'detect', title: 'Read this PC again and apply the settings recommended for it.' })}</div>`;

  const tile = (ic, label, value, note, dot, title) => `<div class="glass card tight tile" title="${esc(title || '')}">
      <div class="tile-label">${icon(ic, 15)}${esc(label)}</div>
      <div class="tile-value">${dot ? `<span class="dot ${dot}"></span>` : ''}<span data-count="${esc(value)}">${esc(value)}</span>${note ? `<span class="tile-note ${dot === 'err' ? 'err' : ''}">${esc(note)}</span>` : ''}</div></div>`;

  const stats = () => {
    const s = v.stats;
    const last = s.last;
    return `<div class="grid3" data-key="stats">
      ${tile('clock', 'Played', s.played, '', null, 'Time in the game, from the run logs the launcher keeps.')}
      ${last ? tile('history', 'Last played', last.value, last.note, last.crash ? 'err' : null, last.hover) : tile('history', 'Last played', 'Never', '', null, '')}
      ${s.first_start ? tile('bolt', 'Pipelines', 'First start', '5-15 min once', 'warn', 'The first start builds every pipeline for your graphics card. See Warm-up.') : tile('bolt', 'Pipelines', 'Ready', '', 'ok', 'Built for this graphics card: the game loads them at once.')}
    </div>`;
  };

  const why = () => {
    const w = v.why;
    const rows = w.rows.map(([what, found, decision, ok]) => `<div class="why-row"><span class="dot ${ok ? 'ok' : 'attn'}"></span><span class="what">${esc(what)}</span><div><div class="found">${esc(found)}</div><div class="lilac">→ ${esc(decision)}</div></div></div>`).join('');
    return ui.card(`${ui.cardHead('Why these settings', `The ${w.profile} profile suits this PC · ${w.detected}`, 'scan')}
      <div class="why">${rows}</div>
      <div class="hstack" style="margin-top:14px">${ui.btn('Detect again', { act: 'detect', disabled: v.running, title: v.running ? 'Close the game first.' : w.explain })}</div>`, { accent: true, key: 'why' });
  };

  const launch = () => {
    const l = v.launch;
    const consoleRow = ui.row({
      key: 'console', title: 'Console', help: 'Auto picks it from your card\'s memory.', marks: { restart: true },
      control: ui.seg('console', l.console, [{ v: 'auto', label: 'Auto' }, { v: 'series-x', label: 'Series X' }, { v: 'series-s', label: 'Series S' }]),
      rec: l.rec_console ? { label: l.rec_console, act: 'rec', data: { what: 'console', value: 'auto' } } : null,
    });
    const capRow = ui.row({
      key: 'cap', title: 'Frame-rate cap', help: 'A steady cap feels smoother than a high one.',
      control: ui.select('frame_rate', l.frame_rate, l.frame_rates, { width: 200 }),
      rec: l.rec_cap ? { label: l.rec_cap, act: 'rec', data: { what: 'frame_rate', value: '60' } } : null,
    });
    const winRow = ui.row({ key: 'window', title: 'Window', help: 'Alt+Enter switches it in the game too.', control: ui.select('window', l.window, l.windows, { width: 200 }) });
    const scRow = ui.row({ key: 'shortcut', title: 'Desktop shortcut', help: 'Starts the game straight away, without this window.', control: ui.btn('Create', { act: 'shortcut', disabled: !l.can_shortcut, title: l.can_shortcut ? '' : 'Find your game first (step 1).' }) });
    return ui.card(`${ui.cardHead('Launch options', 'Used at every start. More in Settings.', 'play')}${consoleRow}${capRow}${winRow}${scRow}`, { accent: true, key: 'launch' });
  };

  const output = () => {
    if (!v.output.lines && !v.output.exit) return '';
    const exit = v.output.exit ? `<span class="${v.output.exit.ok ? 'ok' : 'attn'}">Last exit ${esc(v.output.exit.text)}</span>` : '';
    const log = outputOpen ? `<div class="log selectable" data-keep style="margin-top:10px;max-height:240px"></div>` : '';
    return ui.card(`<div class="hstack">${ui.link(`${outputOpen ? '▾' : '▸'} Game output · ${v.output.lines} lines`, { act: 'output' })}${exit}<span class="spacer"></span>${ui.btn('Copy', { kind: 'sm', act: 'copy-output' })}</div>${log}`, { key: 'output' });
  };

  const draw = async () => {
    v = await api.invoke('play_view');
    const warn = v.warnings.map((w) => `<div title="${esc(w.full)}">${ui.infoLine(w.short, 'attn')}</div>`).join('');
    api.render(el, `
      <div class="page-head" data-key="head"><div><h1 class="h1">${esc(v.title)}</h1>
        ${v.game_line ? ui.infoLine(v.game_line) : ui.infoLine('Your game was not found yet: step 1 below.', 'attn')}${warn}</div></div>
      ${v.setup_done ? allSet() : steps()}
      ${stats()}
      <div class="grid2 collapse" data-key="cards">${why()}${launch()}</div>
      ${output()}`);
    const log = el.querySelector('.log[data-keep]');
    if (log && outputOpen) {
      lines = await api.invoke('game_output');
      const atEnd = log.scrollTop + log.clientHeight >= log.scrollHeight - 4;
      log.innerHTML = lines.slice(-2000).map((l) => {
        const low = l.toLowerCase();
        const c = /error|panicked|failed/.test(low) ? 'e' : low.includes(' warn') ? 'w' : l.startsWith('>') ? 'c' : '';
        return c ? `<span class="${c}">${esc(l)}</span>` : esc(l);
      }).join('\n');
      if (atEnd) log.scrollTop = log.scrollHeight;
    }
  };

  const act = async (a, d) => {
    switch (a) {
      case 'pick': await api.call('pick_game_exe'); break;
      case 'detect': await api.call('detect_settings'); break;
      case 'paths': api.go('tools', { tab: 'advanced', reveal: 'paths' }); return;
      case 'shortcut': await api.call('create_shortcut'); break;
      case 'rec': await api.call('set_launch_option', { what: d.what, value: d.value }); break;
      case 'output': outputOpen = !outputOpen; break;
      case 'copy-output': api.copy((await api.invoke('game_output')).join('\n'), 'Game output copied.'); return;
      default: return;
    }
    draw();
  };

  const onClick = (e) => {
    const b = e.target.closest('[data-act]');
    if (b && el.contains(b) && !b.disabled) act(b.dataset.act, b.dataset).catch(() => {});
  };
  const onChange = (e) => {
    const { name, value } = e.detail;
    if (['console', 'frame_rate', 'window'].includes(name)) api.call('set_launch_option', { what: name, value }).then(draw).catch(draw);
  };
  el.addEventListener('click', onClick);
  el.addEventListener('ui-change', onChange);
  draw();
  return { refresh: draw };
}
