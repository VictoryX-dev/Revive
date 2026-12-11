# ReVIve Fluxer Bot (`tools/fluxer-bot`)

Lightweight community helper, release-ping role manager, and clean-room attachment guardrail bot for the **Project ReVIve** server on [Fluxer](https://fluxer.app) (`@fluxerjs/core`).

## Capabilities

- **Quick-support embeds:** `!help`, `!quickstart` (`!install`), `!reqs`, `!logs`, `!hud`, `!latest`, `!ping`
- **Opt-in notification roles:** `!notify releases` (`Release Ping`) and `!notify dev` (`Dev Build Ping`)
- **Clean-room attachment guardrail:** Automatically deletes public messages containing executable, crash-dump, disk-image, or shader-cache attachments (`.exe`, `.dll`, `.dmp`, `.mdmp`, `.iso`, `.xvd`, `.bin`, `.cache`), reminds the author to use the launcher's **Fix Problems → Zip logs for a report**, and posts an audit entry to `#mod-logs`.

## Running

Requires **Node.js 22.13+**:

```powershell
cd tools\fluxer-bot
npm install
$env:FLUXER_BOT_TOKEN = "<your-bot-token>"
npm start
```

> **Security:** Never commit tokens or `.env` files to the repository (`scripts/check-restricted.ps1` enforces this in CI).
