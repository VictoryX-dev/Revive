import '../mock.js';

const $ = (s) => document.querySelector(s);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const ok = (v, m) => { if (!v) throw new Error(m); };
async function until(f, what) {
  for (let i = 0; i < 150; i++) { const v = f(); if (v) return v; await sleep(20); }
  throw new Error(`timed out: ${what}`);
}

const backend = window.__REVIVE_MOCK__;
const origInvoke = backend.invoke;
let overridePlay = null;
let overrideTools = null;
const invoked = [];

backend.invoke = async (cmd, args) => {
  invoked.push([cmd, args]);
  const res = await origInvoke(cmd, args);
  if (cmd === 'play_view' && overridePlay) return overridePlay(structuredClone(res));
  if (cmd === 'tools_view' && overrideTools) return overrideTools(structuredClone(res));
  return res;
};

const tests = {
  async 'Play renders Effective hardware & optimizations card and captured pipeline seed banner'() {
    const card = await until(() => $('[data-key="hw-ready"]'), 'hw-ready card');
    const text = card.textContent;
    for (const word of [
      'AMD RDNA 4', 'AMD Radeon RX 9070 XT', '15.8 GB', 'Series X · 6,236 MB stream budget',
      'FSR 4.1.2 · Native', 'Warm', '4,127 compiled blobs cached', 'Not needed (AMD)', 'Ready',
    ]) ok(text.includes(word), `missing "${word}" in Play hardware card`);
    const banner = $('[data-key="play-seeds"]');
    ok(banner && banner.textContent.includes('6 new pipelines') && banner.textContent.includes('2 stalls > 25 ms'), 'seed banner counts');
  },

  async 'Play flags NVIDIA default 512 MiB shader heap and Cold cache with actionable controls'() {
    let heapFixed = false;
    overridePlay = (v) => {
      v.hardware = {
        ...v.hardware,
        gpu_name: 'NVIDIA GeForce RTX 3080 Ti',
        arch_tier: 'NVIDIA RTX 30 · Ampere',
        upscaler: { active: 'DLSS · Quality', dll: 'nvngx_dlss.dll v310.2.1', fg: 'Frame generation 2x', tone: 'ok' },
        cache: { status: 'Cold (recorded)', tone: 'warn', compiled_blobs: 0, manifest_entries: 0, drawn_pipelines: 1850, detail: 'Catalogue recorded · run Warm-up to compile for this driver' },
        nv_profile: heapFixed
          ? {
              applicable: true, configured: true, mb: 2048, recommended_mb: 2048, can_fix: false,
              shader_cache_disabled: false, shader_cache_warning: null, tone: 'ok',
              label: '2048 MiB active',
              detail: 'ReVIve driver profile active (prevents 0x887A0005 / 0x887A0006 shader-heap crashes)',
              command: null,
            }
          : {
              applicable: true, configured: false, mb: 512, recommended_mb: 2048, can_fix: true,
              shader_cache_disabled: false, shader_cache_warning: null, tone: 'warn',
              label: '512 MiB (driver default)',
              detail: 'Run `revive-runtime.exe nv-profile --mb 2048` as Administrator to prevent 0x887A0005 / 0x887A0006 crashes',
              command: 'revive-runtime.exe nv-profile --mb 2048',
            },
      };
      v.seeds = { ...v.seeds, new_pipelines: 0, waited_pipelines: 0 };
      return v;
    };
    const { api } = await import('../../frontend/js/main.js');
    api.go('help');
    await until(() => $('.page-help'), 'Help');
    api.go('play');
    const card = await until(() => $('[data-key="hw-ready"]'), 'NVIDIA hw-ready card');
    const banner = await until(() => $('[data-key="nv-heap-banner"]'), 'pre-launch NVIDIA 512 MiB warning banner');
    ok(banner.textContent.includes('NVIDIA 512 MiB shader heap limit detected'), 'banner 512 MiB headline');
    ok(banner.textContent.includes('Fix NVIDIA Profile (2048 MB + DXCache)'), 'one-click 2048 MB + DXCache fix CTA');
    ok(card.textContent.includes('Action advised'), 'warn badge when nv-profile/cache need attention');
    ok(card.textContent.includes('NVIDIA RTX 30 · Ampere') && card.textContent.includes('nvngx_dlss.dll v310.2.1'), 'NVIDIA arch & DLSS DLL version');
    ok(card.querySelector('[data-act="copy-nvprofile"]'), 'nv-profile copy command button');
    ok(card.querySelector('[data-act="fix-nvprofile"]'), 'inline nv-profile fix button');
    ok(card.querySelector('[data-act="warmup"]'), 'Warm-up quick link on cold cache');
    ok(!$('[data-key="play-seeds"]'), 'seed banner hidden when 0 new/stalled pipelines');

    invoked.length = 0;
    heapFixed = true;
    banner.querySelector('[data-act="fix-nvprofile"]').click();
    await until(() => invoked.some(([c, a]) => c === 'fix_nvidia_heap' && a?.mb === 2048), 'fix_nvidia_heap invoked with 2048 MB');
    await until(() => !$('[data-key="nv-heap-banner"]') && $('[data-key="hw-ready"]')?.textContent.includes('2048 MiB active'), 'banner dismissed after 2048 MiB profile applied');
    overridePlay = null;
  },

  async 'Export in Tools navigates to Fix problems and shows new_pipelines & waited_pipelines'() {
    const { api } = await import('../../frontend/js/main.js');
    api.go('help');
    await until(() => $('.page-help'), 'Help');
    api.go('play');
    const btn = await until(() => $('[data-key="play-seeds"] [data-act="tools-fix"]'), 'Export in Tools button');
    btn.click();
    const seedsCard = await until(() => $('[data-key="fix-seeds"]'), 'Tools fix-seeds card');
    const text = seedsCard.textContent;
    for (const word of ['new_pipelines', 'waited_pipelines (> 25 ms)', '6', '2', '84 ms', '9a4c1e02f8b1']) {
      ok(text.includes(word), `missing "${word}" in Tools fix-seeds`);
    }
    invoked.length = 0;
    seedsCard.querySelector('[data-act="zip"]').click();
    await until(() => invoked.some(([c]) => c === 'tools_zip_report'), 'zip report invoked');
  },

  async 'Tools > This PC shows Effective hardware & optimizations matrix'() {
    $('[data-tab="pc"]').click();
    const pcOpt = await until(() => $('[data-key="pc-opt"]'), 'Tools pc-opt card');
    for (const word of ['AMD RDNA 4', 'FSR 4.1.2 · Native', 'Warm', '4,127 compiled blobs cached', 'Not needed (AMD)']) {
      ok(pcOpt.textContent.includes(word), `missing "${word}" in This PC optimizations`);
    }
  },

  async 'Warm-up displays checkpoint durability during preparation and retains saved blob count on cancel'() {
    const { api } = await import('../../frontend/js/main.js');
    api.go('warmup');
    const wuSeeds = await until(() => $('[data-key="wu-seeds"]'), 'Warm-up new pipelines callout');
    ok(wuSeeds.textContent.includes('6 new pipelines captured'), 'Warm-up shows newly captured seed count');
    ok($('[data-key="figs"]').textContent.includes('4,127') && $('[data-key="figs"]').textContent.includes('Compiled blobs'), 'Compiled blobs figure');

    $('[data-act="prepare"]').click();
    const activeNote = await until(() => $('[data-key="prep-checkpoint"]'), 'active checkpoint banner');
    ok(activeNote.textContent.includes('Incremental checkpoints active'), 'active checkpoint message');

    $('[data-act="cancel-prep"]').click();
    await until(() => $('.prep-title')?.textContent.includes('cancelled'), 'cancelled title');
    const savedNote = await until(() => $('[data-key="prep-checkpoint"].ok'), 'saved checkpoint resume message');
    ok(savedNote.textContent.includes('4,127 blobs') && savedNote.textContent.includes('Prepare again to resume'), 'resume reassurance with saved blob count');
  },

  async 'Play and Tools surface plugged-in Windows Energy Saver, disabled NVIDIA shader cache, and background VRAM hogs'() {
    const preflightPatch = {
      nv_profile: {
        applicable: true, configured: false, mb: 512, recommended_mb: 2048, can_fix: true,
        shader_cache_disabled: true,
        shader_cache_warning: 'NVIDIA Shader Cache Size is Disabled in NVIDIA Control Panel — every start recompiles all shaders from scratch.',
        tone: 'warn', label: '512 MiB (driver default)',
        detail: 'Run `revive-runtime.exe nv-profile --mb 2048` as Administrator to prevent 0x887A0005 / 0x887A0006 crashes',
        command: 'revive-runtime.exe nv-profile --mb 2048',
      },
      power: {
        throttled: true, kind: 'energy_saver', effective_mode: 0, on_battery: false, tone: 'warn',
        label: 'Windows Energy Saver on',
        detail: 'Holds CPU clocks down even while plugged in — turn off in Settings > System > Power > Energy saver',
      },
      vram_usage: {
        available: true, tone: 'warn', used_mb: 3120, total_mb: 12288, background_mb: 1380,
        label: '3.0 of 12.0 GB in use',
        detail: 'Close heavy GPU apps before launch: chrome.exe (960 MB), discord.exe (420 MB)',
        apps: [
          { name: 'chrome.exe', mb: 960, processes: 4 },
          { name: 'discord.exe', mb: 420, processes: 2 },
        ],
      },
    };
    overridePlay = (v) => ({ ...v, hardware: { ...v.hardware, ...preflightPatch } });
    overrideTools = (v) => {
      if (v.fix?.optimizations) Object.assign(v.fix.optimizations, preflightPatch);
      if (v.pc?.optimizations) Object.assign(v.pc.optimizations, preflightPatch);
      return v;
    };

    const { api } = await import('../../frontend/js/main.js');
    api.go('play');
    const playCard = await until(() => $('[data-key="hw-ready"]'), 'Play preflight hardware card');
    ok(playCard.textContent.includes('Windows Energy Saver on'), 'Play shows plugged-in Energy Saver throttling');
    ok($('[data-key="play-vram-apps"]')?.textContent.includes('chrome.exe · 960 MB') && $('[data-key="play-vram-apps"]')?.textContent.includes('discord.exe · 420 MB'), 'Play lists top VRAM-holding background apps');
    ok($('[data-key="nv-cache-off"]')?.textContent.includes('NVIDIA global shader cache disabled'), 'Play warns when NVIDIA global shader cache is Disabled');
    invoked.length = 0;
    playCard.querySelector('[data-act="power-settings"]').click();
    await until(() => invoked.some(([c]) => c === 'open_power_settings'), 'Power settings shortcut invoked from Play');

    api.go('tools', { tab: 'fix' });
    const toolsBanner = await until(() => $('.page-tools [data-key="nv-heap-banner"]'), 'Tools Fix problems NVIDIA 512 MiB banner');
    invoked.length = 0;
    toolsBanner.querySelector('[data-act="fix-nvprofile"]').click();
    await until(() => invoked.some(([c, a]) => c === 'fix_nvidia_heap' && a?.mb === 2048), 'Tools Fix problems one-click NVIDIA heap fix');

    $('[data-tab="pc"]').click();
    const pcOpt = await until(() => $('[data-key="pc-opt"]'), 'Tools This PC preflight matrix');
    ok(pcOpt.textContent.includes('Windows Energy Saver on'), 'Tools This PC shows Energy Saver throttling');
    ok($('[data-key="pc-vram-apps"]')?.textContent.includes('chrome.exe · 960 MB'), 'Tools This PC shows VRAM hog chips');
    ok($('[data-key="pc-nv-cache-off"]')?.textContent.includes('NVIDIA global shader cache disabled'), 'Tools This PC warns about disabled NVIDIA shader cache');
    ok(pcOpt.querySelector('[data-act="power-settings"]'), 'Tools This PC exposes Power settings button');
  },

  async 'Tools > Advanced isolates default REVIVE_CACHE_DIR and REVIVE_DATA_DIR to ReVIve and warns on shared VictoryX folders'() {
    const { api } = await import('../../frontend/js/main.js');
    api.go('tools', { tab: 'advanced', paths: true });
    const cacheRow = await until(() => $('[data-key="path-game_cache_dir"]'), 'Tools Advanced cache path row');
    cacheRow.querySelector('[data-act="auto"]').click();
    await until(() => cacheRow.querySelector('input').value === '', 'cache path reset to auto');
    const autoAttr = $('[data-key="path-game_cache_dir"] input').getAttribute('placeholder');
    ok(autoAttr.includes('ReVIve\\cache') && !autoAttr.endsWith('VictoryX\\game\\cache'), 'auto cache path isolated to ReVIve\\cache');
    const dataAttr = $('[data-key="path-game_data_dir"] input').getAttribute('placeholder');
    ok(dataAttr.includes('ReVIve\\data') && !dataAttr.endsWith('VictoryX\\game\\data'), 'auto data folder isolated to ReVIve\\data');

    const varsFold = $('[data-key="fold-vars"] .fold-head');
    if (varsFold.getAttribute('aria-expanded') !== 'true') varsFold.click();
    const expandBtn = await until(() => $('[data-act="vexpand"]'), 'expand variables button');
    expandBtn.click();
    const varsText = await until(() => {
      const t = $('[data-key="vg-paths"]')?.textContent || '';
      return t.includes('REVIVE_CACHE_DIR') ? t : null;
    }, 'paths variable group');
    ok(varsText.includes('ReVIve\\cache'), 'REVIVE_CACHE_DIR resolves to ReVIve\\cache');
    ok(varsText.includes('ReVIve\\data'), 'REVIVE_DATA_DIR resolves to isolated ReVIve\\data folder');

    const cacheInput = $('[data-key="path-game_cache_dir"] input');
    cacheInput.value = 'C:\\Users\\u\\AppData\\Local\\VictoryX\\game\\cache';
    cacheInput.dispatchEvent(new Event('change', { bubbles: true }));
    await until(() => $('[data-key="path-game_cache_dir"] .tl-check.warn')?.textContent.includes('shared with other forks'), 'warns if legacy shared VictoryX\\game\\cache is manually configured');

    const dataInput = $('[data-key="path-game_data_dir"] input');
    dataInput.value = 'C:\\Users\\u\\AppData\\Local\\VictoryX\\game\\data';
    dataInput.dispatchEvent(new Event('change', { bubbles: true }));
    await until(() => $('[data-key="path-game_data_dir"] .tl-check.warn')?.textContent.includes('Shared legacy VictoryX data folder'), 'warns if legacy shared VictoryX\\game\\data is manually configured');
  },

  async 'Play nudges when recorded shaders exist with an empty 0-entry shader-pack.bin and launches 1-click build'() {
    overridePlay = (v) => ({
      ...v,
      shader_pack_nudge: { show: true, dxc_ready: true },
      hardware: {
        ...v.hardware,
        shader_pack: { present: true, valid: true, entries: 0, size_text: '128 B', dxc_available: true },
      },
    });
    const { api } = await import('../../frontend/js/main.js');
    api.go('play');
    const nudge = await until(() => $('[data-key="shader-pack-nudge"]'), 'Play empty shader-pack nudge banner');
    ok(nudge.textContent.includes('AOT DXC Shader Pack not built yet'), 'nudge headline');
    ok(nudge.textContent.includes('dxc -O3') && nudge.textContent.includes('lower GPU register pressure'), 'nudge explanation');
    const hwCard = $('[data-key="hw-ready"]');
    ok(hwCard && hwCard.textContent.includes('Not built yet') && hwCard.textContent.includes('Action advised'), 'empty 0-entry pack marks hardware card as Not built yet / Action advised');

    invoked.length = 0;
    nudge.querySelector('[data-act="build-shader-pack"]').click();
    await until(() => invoked.some(([c]) => c === 'warmup_compile_shader_pack'), '1-click Build shader pack triggers warmup_compile_shader_pack');
    await until(() => $('.page-warmup'), 'navigates to Warm-up to show live build progress');
    await origInvoke('warmup_cancel_shader_pack');

    // When DXC is missing, 1-click Build shader pack chains warmup_install_dxc({ buildAfter: true }),
    // and AMD Radeon GPUs surface the optional 1-click AMD GPU Services (AGS 6.3.1) installer.
    let agsInstalled = false;
    overridePlay = (v) => ({
      ...v,
      shader_pack_nudge: { show: true, dxc_ready: false },
      sdk_downloads: {
        gpu_vendor: 'amd',
        busy: false,
        job: { active: false, kind: null, phase: 'idle' },
        bundles: [
          {
            kind: 'ags',
            name: 'AMD GPU Services (AGS)',
            version: 'v6.3.1',
            vendor: 'amd',
            source: 'GPUOpen AGS_SDK (v6.3.1)',
            installed: agsInstalled,
            can_install: true,
          },
        ],
      },
    });
    api.go('play');
    const nudgeNoDxc = await until(() => $('[data-key="shader-pack-nudge"]'), 'Play shader-pack nudge without DXC');
    ok(nudgeNoDxc.textContent.includes('DXC 1.8.2502'), 'nudge notes automatic DXC 1.8.2502 fetch');
    const agsBtn = await until(() => $('[data-key="hw-ready"] [data-act="sdk-install"][data-kind="ags"]'), 'Install AMD AGS button');
    invoked.length = 0;
    agsInstalled = true;
    agsBtn.click();
    await until(() => invoked.some(([c, a]) => c === 'set_launch_option' && a?.what === 'sdk_install' && a?.value === 'ags'), '1-click Install AMD AGS invoked');
    await until(() => $('[data-key="hw-ready"]')?.textContent.includes('Ready · v6.3.1'), 'AMD AGS shows Ready · v6.3.1 once installed');

    invoked.length = 0;
    $('[data-key="shader-pack-nudge"] [data-act="build-shader-pack"]').click();
    await until(() => invoked.some(([c, a]) => c === 'warmup_install_dxc' && a?.buildAfter === true), '1-click Build shader pack triggers warmup_install_dxc with buildAfter: true');
    await until(() => $('.page-warmup'), 'navigates to Warm-up after chaining DXC install');
    overridePlay = null;
  },
};

async function run() {
  location.hash = '#play';
  await import('../../frontend/js/main.js');
  await until(() => !$('#splash'), 'splash');
  const lines = [];
  let failed = 0;
  for (const [name, fn] of Object.entries(tests)) {
    try { await fn(); lines.push(`ok    ${name}`); }
    catch (e) { failed++; lines.push(`FAIL  ${name}: ${e.message}`); }
    overridePlay = null;
    overrideTools = null;
  }
  lines.push(`${failed ? 'FAILED' : 'PASSED'} ${lines.length - failed} of ${lines.length}`);
  return lines;
}

const out = document.createElement('pre');
out.id = 'test-results';
out.textContent = (await run().catch((e) => [`FAIL  start: ${e.message}`, 'FAILED'])).join('\n');
document.body.replaceChildren(out);
