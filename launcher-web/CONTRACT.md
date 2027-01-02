# launcher-web: conventions for working on it

`launcher-web/` is the ReVIve launcher with a web page for its window: Tauri 2 (Rust) +
WebView2, plain static HTML/CSS/JS (ES modules, no bundler, no npm). Its executable is
`revive.exe`, like the egui launcher's. **All logic is the egui launcher's own** (`launcher/src/*.rs`,
compiled here through `#[path]` in `src/main.rs`): never re-implement it in JS, and write exactly
what the egui launcher writes (launcher.toml, settings.ini, menu_style.ini, env, args) for the
same choice. Port each egui page's behaviour from `launcher/src/app/*.rs`.

**This is the launcher that ships.** Release packages (zip and msi) carry this crate's
`revive.exe` (`scripts/package.ps1` builds `launcher-web/`); the egui launcher in `launcher/` stays
in the source as a fallback, built and tested by CI, not shipped. The page needs Microsoft's Edge
WebView2 Runtime: `src/window.rs` checks for it at the start and, when it is missing, says so with
Microsoft's download page (WebView2 itself is never bundled or auto-downloaded). Optional vendor
SDKs (NVIDIA DLSS 4, Intel XeSS 3, AMD FidelityFX 2.4.0, AMD AGS 6.3.1, Microsoft D3D12 Agility SDK
1.620.2, SDL3 3.4.22) and pinned Microsoft DirectXShaderCompiler `1.8.2502` are downloaded only on
explicit user click (`src/sdk_install.rs`, `src/preparation.rs`), verified against pinned FIPS 180-4
SHA-256 digests before atomic installation into `<runtime_dir>\<subdir>` or
`%LOCALAPPDATA%\ReVIve\sdk\{dlss,xess,fidelityfx,ags,dxc}`. On NVIDIA RTX 20 and RTX 30 cards only,
Settings (Upscaling & frames) also offers MFG Unlocker v1.8.2 (MIT, an unofficial third-party mod) with NVIDIA
Streamline v2.14.16 (MIT), from their own GitHub releases and with the same checks, into
`<runtime_dir>\mfg` and `<runtime_dir>\streamline`. Nothing of them is bundled.

## Design system: Nordic Slate & Cherry

Every colour is a token of `frontend/css/base.css`'s `:root`; nothing else is hard-coded (no pure
black, no pure white for text, no `#FF0000`/`#FF1A27`):

- Surfaces: `--bg-canvas` `#0B0F14`, `--bg-canvas-elevated` `#10151D`, `--bg-sidebar`, `--bg-card`
  (cards, the PLAY dock), `--bg-card-hover` (also the active nav item), `--bg-input` (search,
  key caps, drop-downs, fields), `--glass-blur` (`blur(18px) saturate(125%)`).
- Borders: `--border-subtle`, `--border-default`, `--border-strong`, `--divider-sidebar`.
- Accent (Alizarin Cherry): `--accent` `#F42A42` (card top bars, the active page, links),
  `--accent-hover`, `--accent-muted`, `--accent-surface` / `--accent-border` (red icon boxes),
  `--accent-glow` (restrained; use sparingly).
- Text: `--text-primary`, `--text-secondary`, `--text-muted` (labels, paths, numbers, footer).
- The primary call to action (PLAY, Detect settings, the chosen segment, the next step):
  `--cta-bg` (solid, opaque), `--cta-bg-hover`, `--cta-text`.
- Status: `--status-ok`, `--status-ok-surface`, `--status-ok-border` (Ready, Done, ticks);
  `--status-warn` and `--status-attn` for unsaved and attention.
- Themes (`css/themes.css`, `js/themes.js`): `<html data-theme>` sets the tokens again; the values
  above are the default, ReVIve Red. Never use `--accent` for something wrong: errors, crashes and
  removing are `--danger` (`-hover`, `-surface`, `-border`, `-glow`, `-rgb`), red in every theme.
  Text on a solid `--accent` is `--on-accent`. The emblem is `logo()` with `data-logo` on the `<img>`.
- A tint of a token: `rgba(var(--ink-rgb), a)` (text), `--accent-rgb`, `--canvas-rgb`,
  `--shade-rgb` (shadows), `--ok-rgb`, `--warn-rgb`, `--attn-rgb`.
- The background is a still, matte wallpaper (`assets/background.jpg`); Plain background is the
  solid `--bg-canvas`. The sidebar's header is the emblem alone (`assets/emblem.png`); the splash
  and Help show the emblem with the text wordmark (`.wordmark`, its VI in `--accent`).
- The game's own art: Play's hero banner and the icon beside the game's name, and a blurred,
  darkened copy of its splash behind the page (`#bg .art`, made small in Rust: no live blur), are
  read at run time from the user's game folder (`game_art`, gameinfo.rs) and kept in memory only.
  No game's art ever goes into the repository, the mocks or the package: the preview uses
  generated gradients.

## Layout

```
launcher-web/
  Cargo.toml, build.rs, tauri.conf.json, capabilities/default.json
  src/main.rs            the CLI (cli.rs: --play, --print-profile, --launch) and the shared modules
  src/window.rs          the frameless window and WebView2 presence check
  src/core.rs            Core: the state behind the page (isolated %LOCALAPPDATA%\ReVIve paths, migration, settings.ini schema-1 guard)
  src/preparation.rs     offline `prepare-pipelines`, `compile-shader-pack` (`shader-pack.bin` / `VICPACK1`), and one-click DXC 1.8.2502 installer
  src/sdk_install.rs     one-click SHA-256-verified vendor SDK downloader (DLSS 4, XeSS 3, FidelityFX 2.4.0, AMD AGS 6.3.1, Agility SDK 1.620.2, SDL3 3.4.22)
  src/commands/mod.rs    App, with(), the invoke_handler list
  src/commands/<page>.rs one module per page: shell, play, settings, warmup (+ preflight/recording), mods (+ mods_trash), keys (+ keys_file), tools, help
  frontend/              built into the exe (tauri.conf.json frontendDist)
    index.html, css/base.css (tokens, components), css/shell.css (shell)
    js/main.js (shell, router, keys), js/api.js, js/ui.js, js/fx.js, js/morph.js, js/palette.js, js/icons.js
    pages/registry.js    ONE line per page
    pages/pages.css      ONE @import line per page
    pages/<page>.js + <page>.css
  dev/preview.html       the page in a normal browser, on mock data (not built into the exe)
  dev/mock.js            ONE import line per page
  dev/mock/<page>.js     the mock handlers of that page's commands
```

Pages: `play`, `warmup`, `mods`, `settings`, `keys`, `tools`, `help` (sidebar order, keys 1-7).

Isolated user data lives under `%LOCALAPPDATA%\ReVIve\{data,cache,logs,backups,mods,sdk}` (with safe
first-launch migration of saves and ReVIve-only `revive-cache` from `%LOCALAPPDATA%\VictoryX`, per-GPU
`; Project ReVIve settings (schema = 1)` seeding, and automatic one-time `settings.before-revive.bak`
backup + sanitization of unstamped copied `settings.ini` files). Warm-up drives both
`revive-runtime.exe prepare-pipelines` and `revive-runtime.exe compile-shader-pack` (plus one-click
NVIDIA `2048 MiB` shader heap + `--isolate-dxcache` setup).

## Ownership

Each page's files are its owner's: `frontend/pages/<page>.{js,css}`, `src/commands/<page>.rs`
(plus helper modules named `src/commands/<page>_*.rs`), `dev/mock/<page>.js`. Shared files
(`core.rs`, `commands/mod.rs`, `main.js`, `base.css`, `shell.css`, the registries): small,
additive changes only (a field, a method, a registry line), never reformat them.

## Backend: commands

- A page's commands live in `src/commands/<page>.rs`, registered by ONE `pub mod <page>;` line in
  `src/commands/mod.rs` and its group of names in `handler()`'s `generate_handler!` list there.
- Every command is `#[tauri::command(async)]` (runs off the main thread) and reaches the state
  through `with(&app, &h, |c: &mut Core| ...)`:
  ```rust
  #[tauri::command(async)]
  pub fn mods_view(app: State<App>, h: AppHandle) -> Value { with(&app, &h, view) }
  ```
  `with` makes the Core at the first call, saves `launcher.toml` after `f` when it changed (as the
  egui window does each frame: `Core::persist`) and sends the messages said in `f` as toasts.
- A page has one `<page>_view` command returning its data as JSON (`serde_json::json!`), and one
  command per action that returns the new view (or `Result<Value, String>`; an `Err` becomes a red
  toast on the page).
- Messages: `c.say(text, kind)` with kind `ok`, `info`, `warn`, `attn` (orange) or `err` (stays
  until dismissed); use the egui launcher's wording and colour (GREEN ok, YELLOW warn, ORANGE attn,
  RED err).
- Long work (copies, counts, the game) runs on threads with `c.wake` (as in the egui launcher);
  the page gets a `wake` event, calls `poll` once, and every page's `refresh()` runs.
- File dialogs: `rfd::FileDialog` called *outside* `with` (do not hold the lock while a dialog is
  open), then `with` again to apply the pick (see `play::pick_game_exe`).
- Core already has the egui app's fields (runs, mods, saves, cache_stats, copy, install_folder,
  import_offer, updater, ...) and helpers (open_folder, open_link, start_copy, zip_report,
  cache_figures, mods_list, runs, last_run_crashed). Add what is missing to Core additively.

## Frontend: pages

`pages/registry.js` has one entry per page:
`{ id, name, icon, tip, global?, load: () => import('./<id>.js') }`.

A page module exports:

```js
export function mount(el, api, opts) {   // el: the page's container (empty, shows a skeleton)
  const draw = async () => api.render(el, `...html...`);   // first render staggers the cards in
  draw();
  return {
    refresh: draw,          // called after a wake/poll and after shell actions (PLAY, Save)
    open(opts) {},          // optional: api.go(<this page>, opts) while it is shown (e.g. a tab)
    escape() {},            // optional: Esc pressed outside a text field
    unmount() {},           // optional: clean up timers (listeners on el go with it)
  };
}
export function global(api) {}  // optional, with `global: true` in the registry: called once at start
```

`api` (js/main.js):

| member | what |
| --- | --- |
| `api.invoke(cmd, args)` | raw Tauri invoke (views) |
| `api.call(cmd, args)` | an action: errors become a red toast, the shell (sidebar badges, launch bar) is read again |
| `api.render(el, html)` | morphs `el` to `html` in place (focus, scroll, toggles' transitions survive); wires segments and counters |
| `api.go(page, opts)` | opens a page (opts go to `mount`/`open`) |
| `api.shell` | the last shell view (running, can_play, unsaved, first_start, update, ...) |
| `api.on('refresh' \| 'drop' \| 'shell', fn)` | `drop`: `fn(paths)` when files are dropped on the window (mods); returns an unsubscribe |
| `api.toast(text, kind)` | a toast from the page itself |
| `api.confirm({title, text, yes, danger})` | promise of true/false; ask before anything that cannot be undone |
| `api.copy(text, message)` | clipboard + toast |
| `api.ui`, `api.icon(name, size)` | the components below; the line icons (js/icons.js) |
| `api.addPaletteItems(fn)` | Ctrl+K palette: `fn()` returns `[{ title, desc, where, icon, group, words, run }]` |
| `api.prefs.reduce` | the web-only "Reduce effects" preference |

Events from controls: toggles, segmented controls and selects dispatch a bubbling `ui-change`
event with `{ name, value }` in `e.detail`; buttons carry `data-act` (plus `data-*`), handle them
with one delegated click listener on `el`. Keep any page-local UI state (open folds, tab) in the
module's closure.

## Shared components (frontend/js/ui.js, css/base.css)

| markup helper | class | notes |
| --- | --- | --- |
| `ui.card(body, {accent, key, tight})` | `.glass.card(.accent)` | frosted glass panel (`--bg-card`); `.accent`: the accent bar on its top edge |
| `ui.cardHead(title, sub, icon, right)` | `.card-head`, `.icon-tile` | a card's title with its accent icon tile (`--accent-surface`, `--accent-border`) |
| `ui.row({key, title, help, tip, marks:{changed,unsaved,restart}, control, rec:{label, act, data}})` | `.row` | one setting: title, one line of what it does, marks, its control, "Recommended: X Use it" |
| `ui.toggle(name, on, {disabled})` | `.toggle` | animated switch, `ui-change` value `true`/`false` |
| `ui.seg(name, value, [{v,label,title}])` | `.seg`, `.seg-ind` | segmented control with a sliding pill |
| `ui.select(name, value, [{v,label}], {width})` | `.select`, `.select-menu` | glass drop-down with keyboard support |
| `ui.btn(label, {kind, act, icon, disabled, title, data})` | `.btn` + `primary` / `slant` / `ghost` / `danger` / `sm` | `slant` is the brand's leaning primary |
| `ui.link(label, {act, red})` | `.link(.red)` | text button |
| `ui.badge(text, kind)` | `.badge` + `green` / `rec` / `yellow` / `red` / `white` | slanted tag ("Recommended", "Done", "Crash") |
| `ui.kbd(text)` | `.kbd` | a key cap |
| `ui.infoLine(text, kind)` | `.info-line(.attn)` | a line with an info (or warning) icon |
| `ui.fold(id, headHtml, bodyHtml, open)` | `.fold`, `.fold-head`, `.fold-body` | collapsible ("More options"); its click is `data-act="fold" data-fold=id` |
| `ui.skeleton(n)` | `.skel` | shimmer placeholder while data loads |
| `ui.toast(text, kind)` | `.toast` | (via `api.toast`) |
| | `.log` (`.e` `.w` `.c` spans) | monospace log view; add `data-keep` to fill it yourself |
| | `.grid2(.collapse)`, `.grid3`, `.stack`, `.hstack`, `.spacer`, `.divider` | layout |
| | `.h1` `.h2` `.h3` `.sub` `.muted` `.faint` `.lilac` `.ok` `.warn` `.attn` `.err` `.eyebrow` `.mono` | type |
| | `.page-head` | the page's title row (h1 left, actions right) |

Give list rows and cards `data-key` (stable ids) so re-renders patch instead of rebuilding them.
Page-specific CSS goes in `pages/<page>.css`, scoped under `.page-<id>` (the container's class).

## Mock data and the browser preview

- `dev/mock/<page>.js` default-exports `{ <command>: (args, mock) => result }`; `mock.toast(text,
  kind)` and `mock.emit(event, payload)` imitate the backend. Register a new file with ONE import
  line in `dev/mock.js`. Keep the mock's JSON shape the same as the Rust view's.
- Preview: serve launcher-web over http (ES modules do not load from file://):
  `powershell -File dev\serve.ps1 -Root <launcher-web> -Port <free port>`
  then open `http://127.0.0.1:<port>/dev/preview.html#<page>` in Edge or Chrome (the hash picks
  the page). `dev\bundle.ps1 -Root <launcher-web> -Out preview.html` writes the whole preview into
  one self-contained HTML file that opens from disk, for sharing the design.
- Animations: pausing (game running, minimised, unfocused, idle) stops only the endless ones
  (the PLAY sweep, shimmer, indeterminate bars, and anything with the `.ambient` class); entrances
  (page-in, stagger, toasts) always finish, so content never stays hidden. Give your own endless
  animations the `.ambient` class.

## Build and test

- `cargo build --release --locked` (exe: `target\release\revive.exe`), `cargo clippy --release`,
  `cargo test --release`, in `launcher-web/`. The egui launcher must keep building and passing its
  tests (`launcher/`): this crate compiles its modules.
- Do not build or benchmark while the game runs on the same PC: it skews the game's frame times.
- Do not run `cargo fmt` over shared files you are not changing.
