// Mock data for the help page's commands (src/commands/help.rs), in the same JSON shape.
import { shellState } from './shell.js';

const TEXT = {
  available: (u) => `${u.full} is ready to install`,
  uptodate: () => 'Up to date',
  checking: () => 'Checking…',
  failed: (u) => `Check failed: ${u.why}`,
  developer: () => 'Developer build: no update check',
  downloading: (u) => `Downloading ${u.full}`,
  started: () => 'Updating…',
  idle: () => 'Not checked yet',
};

export default {
  help_view: () => {
    const u = shellState.update || { state: 'idle' };
    return {
      launcher: 'build 2026.12.09-r8 (0a1b2c3)',
      runtime: 'revive-runtime 0.1.0 (2026.12.09-r8)',
      update: u,
      update_text: (TEXT[u.state] || TEXT.idle)(u),
      running: shellState.running,
      releases: 'https://github.com/VictoryX-dev/Revive/releases',
      links: [
        { id: 'fluxer', what: 'Community chat (Fluxer)', url: 'https://fluxer.gg/yTRJDFQ7' },
        { id: 'telegram', what: 'Updates channel (Telegram)', url: 'https://t.me/victoryx_updates' },
      ],
      cache_filled: true,
      can_play: shellState.can_play,
      game_found: true,
      detected: true,
      played: false,
    };
  },
  help_open_link: ({ which }, m) => { m.toast(`(preview) The browser opens the ${which} link.`, 'info'); return null; },
  help_zip_report: (_, m) => { m.toast('Report zip written: C:\\Users\\you\\AppData\\Local\\VictoryX\\reports\\revive-report-20261213T104000Z.zip'); return null; },
  help_show_guide: () => { shellState.guide = true; return null; },
};
