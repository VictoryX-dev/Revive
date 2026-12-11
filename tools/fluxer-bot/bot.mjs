// Project ReVIve — Fluxer Community & Clean-Room Guardrail Bot
//
// Features:
//   - Support quick-replies: !help, !quickstart, !reqs, !logs, !hud, !latest, !ping
//   - Self-service notification roles: !notify releases | !notify dev
//   - Clean-room attachment guardrail: removes forbidden binary/dump/cache uploads
//     (.exe, .dll, .dmp, .mdmp, .iso, .img, .bin, .cache) in public channels,
//     posts a safe-reporting reminder, and writes an entry to #mod-logs.
//
// Configuration (environment variables):
//   FLUXER_BOT_TOKEN   Required. Bot token from https://web.fluxer.app Developer Portal.
//   GITHUB_REPO        Optional. Defaults to "VictoryX-dev/Revive".
//   COMMAND_PREFIX     Optional. Defaults to "!".

import { Client, Events } from '@fluxerjs/core';

const token = process.env.FLUXER_BOT_TOKEN;
if (!token) {
  console.error('Missing FLUXER_BOT_TOKEN environment variable.');
  process.exit(1);
}

const GITHUB_REPO = process.env.GITHUB_REPO || 'VictoryX-dev/Revive';
const PREFIX = process.env.COMMAND_PREFIX || '!';

// Restricted attachment extensions that must never be shared in community chat.
const FORBIDDEN_EXTENSIONS = /\.(?:exe|dll|sys|dmp|mdmp|iso|img|xvd|xvc|bin|cache|pdb|pfx|key)$/i;

const COLOR_RED = 0xff1a27;
const COLOR_GREEN = 0x22a06b;
const COLOR_AMBER = 0xf59e0b;

const client = new Client({ intents: 0 });

async function fetchLatestRelease() {
  const res = await fetch(`https://api.github.com/repos/${GITHUB_REPO}/releases?per_page=5`, {
    headers: {
      Accept: 'application/vnd.github+json',
      'User-Agent': 'ProjectReVIve-FluxerBot/0.1'
    }
  });
  if (!res.ok) throw new Error(`GitHub API HTTP ${res.status}`);
  const releases = await res.json();
  if (!Array.isArray(releases) || releases.length === 0) return null;
  const stable = releases.find((r) => !r.draft && !r.prerelease);
  const newest = releases.find((r) => !r.draft);
  return { stable, newest };
}

async function logModerationEvent(guild, embed) {
  try {
    const channels = guild?.channels?.cache ?? guild?.channels;
    if (!channels) return;
    const list = typeof channels.values === 'function' ? [...channels.values()] : [];
    const modLogs = list.find((c) => c?.name === 'mod-logs');
    if (modLogs && typeof modLogs.send === 'function') {
      await modLogs.send({ embeds: [embed] });
    }
  } catch (err) {
    console.warn('Could not write to #mod-logs:', err?.message || err);
  }
}

client.on(Events.Ready, () => {
  console.log(`ReVIve Fluxer Bot online as ${client.user?.username ?? 'bot'}`);
});

client.on(Events.MessageCreate, async (message) => {
  try {
    if (!message || message.author?.bot) return;

    const guild = typeof message.resolveGuild === 'function'
      ? await message.resolveGuild()
      : message.guild;

    // 1. Clean-room attachment guardrail
    const attachments = message.attachments
      ? (typeof message.attachments.values === 'function'
          ? [...message.attachments.values()]
          : Array.isArray(message.attachments) ? message.attachments : [])
      : [];

    const badFile = attachments.find((a) => FORBIDDEN_EXTENSIONS.test(a?.name || a?.filename || ''));
    if (badFile) {
      const badName = badFile.name || badFile.filename || 'restricted-file';
      if (typeof message.delete === 'function') {
        await message.delete().catch(() => {});
      }
      if (message.channel && typeof message.channel.send === 'function') {
        await message.channel.send({
          embeds: [
            {
              title: 'Restricted Attachment Removed',
              color: COLOR_AMBER,
              description:
                `<@${message.author.id}>, attachments ending in executable, crash-dump, image, or shader-cache extensions are automatically blocked to keep **Project ReVIve** strictly clean-room.\n\n` +
                '**How to share diagnostics safely:** open the ReVIve launcher → **Fix Problems** → **Zip logs for a report** (which scrubs your PC and user names), or attach `run-….log` and screenshots.'
            }
          ]
        });
      }
      if (guild) {
        await logModerationEvent(guild, {
          title: 'Blocked Restricted Attachment',
          color: COLOR_AMBER,
          fields: [
            { name: 'Author', value: `<@${message.author.id}> (${message.author.username || message.author.id})`, inline: true },
            { name: 'Channel', value: `<#${message.channelId || message.channel?.id}>`, inline: true },
            { name: 'Filename', value: `\`${badName}\``, inline: false }
          ],
          timestamp: new Date().toISOString()
        });
      }
      return;
    }

    // 2. Prefix commands
    const content = (message.content || '').trim();
    if (!content.startsWith(PREFIX)) return;

    const [rawCmd, ...args] = content.slice(PREFIX.length).trim().split(/\s+/);
    const cmd = (rawCmd || '').toLowerCase();

    if (cmd === 'ping') {
      await message.reply('Pong! Project ReVIve bot is online.');
      return;
    }

    if (cmd === 'help') {
      await message.reply({
        embeds: [
          {
            title: 'Project ReVIve Bot Commands',
            color: COLOR_RED,
            description:
              `- \`${PREFIX}quickstart\` — Installation & 6–15 min first-start pipeline compile guide\n` +
              `- \`${PREFIX}reqs\` — Minimum & recommended Windows PC hardware requirements\n` +
              `- \`${PREFIX}logs\` — How to generate an anonymized launcher diagnostic zip\n` +
              `- \`${PREFIX}hud\` — In-game \`F9\` performance overlay & \`F10\` menu shortcuts\n` +
              `- \`${PREFIX}latest\` — Fetch the newest ReVIve release & \`.msi\` installer link\n` +
              `- \`${PREFIX}notify releases\` / \`${PREFIX}notify dev\` — Toggle release ping roles`
          }
        ]
      });
      return;
    }

    if (cmd === 'quickstart' || cmd === 'install') {
      await message.reply({
        embeds: [
          {
            title: 'Project ReVIve — Quickstart',
            color: COLOR_GREEN,
            description:
              `1. Download the newest **\`ReVIve-AMD-….msi\`** from https://github.com/${GITHUB_REPO}/releases and run it (per-user install, no admin required).\n` +
              '2. Launch **ReVIve**, choose your local dump executable in the walkthrough, and click **★ Best preset** → **PLAY GAME**.\n' +
              '3. **First start compiles ~76,000 pipelines up front (~6–15 minutes)** into `%LOCALAPPDATA%\\VictoryX\\game\\cache` so gameplay has zero shader-compile stutters. Subsequent starts take seconds!'
          }
        ]
      });
      return;
    }

    if (cmd === 'reqs' || cmd === 'specs') {
      await message.reply({
        embeds: [
          {
            title: 'System Requirements',
            color: COLOR_RED,
            fields: [
              { name: 'OS & CPU', value: 'Windows 10 (1909+) / Windows 11 x64 · AVX2 (`x86-64-v3`) CPU', inline: false },
              { name: 'GPU', value: 'Direct3D 12 with **Shader Model 6.6** & **mesh shaders** (DXR 1.1 for ray tracing)', inline: false },
              { name: 'Memory & Storage', value: '16 GB RAM min (**32 GB** recommended) · 16 GB+ VRAM (Series X) or 8–12 GB VRAM (Series S) · SSD + ~6 GB free on `C:`', inline: false }
            ]
          }
        ]
      });
      return;
    }

    if (cmd === 'logs' || cmd === 'report') {
      await message.reply({
        embeds: [
          {
            title: 'How to Share Logs Safely',
            color: COLOR_GREEN,
            description:
              '1. Open `revive.exe` → **Fix Problems** tab → click **Zip logs for a report**.\n' +
              '2. That bundle automatically scrubs your Windows user and computer names and includes the newest `run-….log` and settings.\n' +
              '3. Attach that `.zip` along with your GPU, driver version, CPU, and ReVIve build version.\n\n' +
              '*Never upload `.dmp`/`.mdmp` crash dumps, game executables, or shader caches.*'
          }
        ]
      });
      return;
    }

    if (cmd === 'hud' || cmd === 'shortcuts') {
      await message.reply({
        embeds: [
          {
            title: 'In-Game Controls & Overlay',
            color: COLOR_RED,
            description:
              '- **`F9`** — Toggle Performance HUD (FPS, frame-time graph, hitches/min, pacing quality, VRAM warnings)\n' +
              '- **`Shift+F9`** — Cycle HUD presets (`minimal`, `compact`, `standard`, `detailed`, `benchmark`, `custom`)\n' +
              '- **`F10`** — Toggle in-game ReVIve settings menu'
          }
        ]
      });
      return;
    }

    if (cmd === 'latest' || cmd === 'release') {
      const data = await fetchLatestRelease();
      if (!data?.newest) {
        await message.reply(`Releases page: https://github.com/${GITHUB_REPO}/releases`);
        return;
      }
      const r = data.newest;
      const msi = (r.assets || []).find((a) => a.name?.endsWith('.msi') && !a.name.includes('diagnostic'));
      const lines = [`**Newest Build:** [${r.name || r.tag_name}](${r.html_url})`];
      if (msi) lines.push(`**Windows Installer (\`.msi\`):** [${msi.name}](${msi.browser_download_url})`);
      if (data.stable && data.stable.tag_name !== r.tag_name) {
        lines.push(`**Latest Stable:** [${data.stable.tag_name}](${data.stable.html_url})`);
      }
      await message.reply({
        embeds: [
          {
            title: 'Latest Project ReVIve Builds',
            color: r.prerelease ? COLOR_RED : COLOR_GREEN,
            description: lines.join('\n')
          }
        ]
      });
      return;
    }

    if (cmd === 'notify' && guild) {
      const target = (args[0] || '').toLowerCase();
      const roleName = target === 'releases' || target === 'stable'
        ? 'Release Ping'
        : target === 'dev' || target === 'prerelease'
          ? 'Dev Build Ping'
          : null;

      if (!roleName) {
        await message.reply(`Usage: \`${PREFIX}notify releases\` or \`${PREFIX}notify dev\``);
        return;
      }

      const roles = guild?.roles?.cache ?? guild?.roles;
      const roleList = roles && typeof roles.values === 'function' ? [...roles.values()] : [];
      const role = roleList.find((r) => r?.name?.toLowerCase() === roleName.toLowerCase());
      const member = message.member || (typeof guild.members?.fetch === 'function' ? await guild.members.fetch(message.author.id) : null);

      if (!role || !member?.roles) {
        await message.reply(`Role **${roleName}** is not configured yet. Run \`scripts/fluxer-setup.ps1\` first.`);
        return;
      }

      const hasRole = typeof member.roles.cache?.has === 'function'
        ? member.roles.cache.has(role.id)
        : Array.isArray(member.roles) && member.roles.includes(role.id);

      if (hasRole && typeof member.roles.remove === 'function') {
        await member.roles.remove(role.id);
        await message.reply(`Removed **${roleName}** notifications.`);
      } else if (!hasRole && typeof member.roles.add === 'function') {
        await member.roles.add(role.id);
        await message.reply(`Subscribed to **${roleName}** notifications!`);
      }
    }
  } catch (err) {
    console.error('Message handler error:', err?.message || err);
  }
});

await client.login(token);
