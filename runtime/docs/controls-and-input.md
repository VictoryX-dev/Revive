# Controls, Mouse & Keyboard, DualSense & Trainer Guide

---

## 1. Mouse & Keyboard (`REVIVE_CONTROLS=auto|mnk|pad`)

Stock `revive-runtime` only supported keyboard-as-gamepad buttons with no mouse input. Our **Enhanced Fork (v2+)** adds Raw Input (`WM_INPUT`) mouse camera look, mouse triggers, scroll-wheel cycling, PC keyboard key-cap prompts, and customizable `controls.ini` keybinds.

### Capturing & Releasing the Mouse
- In `auto`, an active physical controller takes priority. Keyboard/mouse mapping returns after the last active pad has been idle for 300 ms, or immediately when it disconnects. `mnk` keeps the configured bindings available regardless of past controller input.
- While captured, a sampled short button/trigger press remains available to the next current pad reading for up to 100 ms. This does not change key bindings, extend mouse movement or generate repeated presses.
- **Capture mouse:** Wait for startup shader compilation to finish, then **left-click inside the game window** (when no controller is active, or anytime when `REVIVE_CONTROLS=mnk`).
- **Release mouse:** Press **`F10`** (opens the settings overlay) or **`Alt+Tab`** out of the window.

### Default PC Keyboard & Mouse Bindings

| Action | Default Key / Mouse Button | Xbox Equivalent |
|---|---|---|
| **Move / Steer** | `W` `A` `S` `D` | Left Stick |
| **Camera Look / Aim** | **Mouse Movement** | Right Stick |
| **Shoot / Accelerate (Gas)** | **Left Mouse Button** *(or `X`)* | Right Trigger (`RT`) |
| **Aim / Brake / Reverse** | **Right Mouse Button** *(or `Z`)* | Left Trigger (`LT`) |
| **Sprint** | `Shift` | `L3` |
| **Confirm / Accept** | `Enter` | `A` |
| **Jump / Handbrake** | `Space` | `A` |
| **Crouch / Back** | `Ctrl` / `Backspace` | `B` |
| **Melee** | `B` | `X` |
| **Interact / Enter or Exit Vehicle** | `F` or `E` | `Y` |
| **Weapon / Item Wheel** | Hold `Tab` | Left Bumper (`LB`) |
| **Next Inventory Panel** | Middle click while holding `Tab` | `LB` + `RB` |
| **Take Cover** | `Q` or middle click | Right Bumper (`RB`) |
| **Cycle Weapons / D-Pad Left-Right** | **Mouse Scroll Wheel** | D-Pad Left / Right |
| **Look Behind** | `C` | Right Stick Click (`R3`) |
| **Focus / Special** | `CapsLock` *(default; configurable as `focus` in `controls.ini`)* | Left + Right Stick Click (`LS+RS`) |
| **Phone / D-Pad** | `T` for phone, arrow keys for D-pad | D-Pad Up / Down / Left / Right |
| **Map** | `M` or `V` | View |
| **Pause** | `Esc` or `P` | Menu |
| **ReVIve Settings Menu** | **F10** | While paused or on the map, click both sticks together (L3 + R3 or LS + RS). |
| **ReVIve Performance Overlay** | **`F9`** | — |
| **Borderless Window Toggle** | **`Alt + Enter`** | — |

### Controls profiles
`F10` → Controls starts with a **Controls profile** row. **Classic PC** is the default above and uses the game's **Default** controller scheme. **Modern PC** is the previous built-in layout. Picking a preset replaces the bindings and keeps the mouse options. Editing a binding saves the layout as **Custom**.

Use `profile = classic`, `profile = modern` or `profile = custom` in `controls.ini`. A file with an older or unknown profile name is recognised by its layout: the Classic PC layout loads as Classic PC, anything else as Custom. Existing Classic PC preset files pick up the inventory and puzzle shortcuts automatically. Edited layouts retain their bindings. Some INI names predate the game's Default layout. For example, `sprint` sends Xbox A, `crouch` sends L3, and `reload` sends Xbox B. The table above lists what those buttons do in the game.

### Sharing `F10` settings (export / import)
`F10` → Picture → **Export settings** writes every `F10` setting to `victoryx-settings-export.ini` beside `settings.ini` and shows it in Explorer; **Import settings** (same tab; `F10` → Display → Menu in the new look) reads such a file chosen in the Windows file dialog and applies it through the menu's own save. The file has `[victoryx-settings]` (`format`, `version = 1`), `[settings]` (the `settings.ini` options), `[menu]` (the menu's own options and start options) and `[controls]` (profile, mouse options, keyboard driving and, for a Custom profile, every binding). Unknown keys are ignored; invalid values are skipped, and the result line says how many were applied, skipped and ignored and whether some wait for the next start. Never exported or imported: folders and paths (`pipeline_cache_dir`, anything `*_dir` / path / DLL / device-like), and the memory budgets (`stream_budget`, `card_budget`), which depend on the machine. An option fixed by an environment variable or the command line is skipped.

### Vehicle Controls
- **Keyboard driving** (on by default in Classic PC, configurable with `keyboard_driving` in `controls.ini`). At the wheel, `W` / `S` are gas / brake, `A` / `D` steer, `Space` is the handbrake, and `Shift` / `Ctrl` lean.
- **No vehicle camera auto-center** (`vehicle_auto_center = 0`, or `REVIVE_VEHICLE_AUTO_CENTER=0`): in a vehicle the camera stays where you left it.

- **Horn / radio / headlights** (Classic PC binds `G`, `Q` and `H`). With keyboard driving enabled, these keys sound the horn, open the radio / vehicle menu, and toggle headlights.

- **Pilot-seat flight keys** (`flight_throttle_up/down`, `flight_yaw_left/right`, `flight_pitch_down/up`, `flight_roll_left/right`, `flight_fire`, `flight_gear`; unbound by default, the **Classic PC** profile binds the keys below): in the pilot's seat of a plane or helicopter the keys send the pad inputs of the game's aircraft scheme: throttle / climb `RT`, brake / descend `LT`, yaw left / right `X` / `B`, pitch and roll on the left stick, fire `RB`, landing gear `L3`. Classic PC profile defaults (the keys of upstream PRs #482 / #794 plus the numpad as alternates): `W` or `Num8` nose down, `S` or `Num5` nose up, `A` or `Num4` roll left, `D` or `Num6` roll right, `Q` or `Num7` yaw left, `E` or `Num9` yaw right, `Num+` / `Num-` throttle up / down (`LMB` / `RMB` are `RT` / `LT` as always), `Space` or `Num0` fire, `G` landing gear. NumLock must be on for the numpad keys. A key bound to flying does only that while flying; `LMB` / `RMB` stay `RT` / `LT`. `flight_mouse = 1` (or `REVIVE_FLIGHT_MOUSE=1`, off by default) flies pitch / roll with the mouse instead of turning the camera. Not yet verified in game: the aircraft pad mapping follows the scheme described in upstream PRs #482 and #794.

These need build 1.0.2.1 (checked at start) and change nothing when left off.

### Puzzle drag (swipe / drag / turn minigames)
When a puzzle shows the **R** stick icon, hold **R** or **Mouse5** and move the mouse in the indicated direction. You can keep the mouse still to hold the angle, or trace a circle to turn the stick. Release the button to center it.

Classic PC uses **Mouse4** for left-stick puzzles. Both drag bindings are editable in F10 or with `left_stick_drag` and `right_stick_drag`. The camera pauses during a drag. `stick_drag_range` (default 400 mouse counts) sets how far you move the mouse to reach the edge of the stick's range.

### Customizing Keybinds & Sensitivity (`controls.ini`)
`controls.ini` is **optional** (defaults work automatically without creating it). To customize bindings or sensitivity:
1. Copy [`docs/controls.example.ini`](controls.example.ini) into your main **`ReVIve\`** folder and rename it to **`controls.ini`** (next to `options.ini`).
2. Edit any key or sensitivity value and restart the game.

### Showing PC Key-Cap Button Prompts In-Game
With `REVIVE_PROMPTS=auto` (the default) key caps are chosen at start when `REVIVE_CONTROLS=mnk` is set or no controller is connected. To force them anyway (for example with a pad plugged in), set in `ReVIve\bin\launch.ps1`:
```powershell
$env:REVIVE_PROMPTS = 'keys'
```

---

## 2. PlayStation DualSense / DualSense Edge / DualShock 4

Enhanced `revive-runtime.exe` includes **native HID support** over **both USB and Bluetooth** — no third-party remappers needed!

1. **Close DS4Windows and Steam completely** before launching! Both tools intercept or create virtual Xbox controllers that conflict with native HID polling.
2. Connect your DualSense or DualShock 4 via USB or Bluetooth and launch `series-s.cmd` or `series-x.cmd`.
3. **PlayStation Prompts** (`Cross`, `Circle`, `Square`, `Triangle`, `L1`–`R2`, `Touchpad`) activate **automatically** when `REVIVE_PROMPTS=auto` detects a PlayStation controller.
4. **Full PS5 DualSense Features** activate **automatically** whenever a PlayStation pad is connected — including pads woken from sleep or plugged in **after** `revive-runtime` starts (build `1.0.2.1`; Xbox controllers keep stock Xbox rumble and trigger behavior while no PlayStation pad is connected, and `REVIVE_PROMPTS=auto` is still chosen once at start):
   - **Adaptive Triggers** (`REVIVE_DS_TRIGGERS=1`, default auto): byte-accurate PS5 trigger effects (`Weapon`, `Feedback`, `MultiFeedback`, `Slope`, `Vibration`, `MultiVibration`) on L2 & R2 over USB and Bluetooth. Active triggers are automatically released (`0x05`) and rumble motors stopped when the game exits so triggers do not stay stiff.
   - **R2 Vehicle Throttle Notch** & **PS5 Rumble Curve**: authentic PS5 70% R2 car throttle bump and PS5 dual-motor rumble split.
   - **Dynamic Light Bar**: follows the title's live PS5 light bar effects (e.g. flashing red/blue police lights) unless overridden via `REVIVE_DS_LIGHTBAR`.
   - **DualSense audio and haptics**. On the recognized 1.0.2.1 build with `REVIVE_DS_HAPTICS` on or automatic, ReVIve routes phone calls and police scanner audio to the controller speaker when its audio path is ready. On USB, channels 1–2 carry speech and 3–4 carry haptics. USB needs a four-channel 48 kHz float32 or PCM16 endpoint. Bluetooth uses separate Opus and actuator data over the existing HID connection. Conventional rumble reports pause while Bluetooth audio carries actuator effects and resume when streaming stops. If the controller disconnects or the mixer is incompatible, speech falls back to the main output. Set `REVIVE_DS_SPEAKER=0` to keep speech on the main output while retaining haptics. Use `REVIVE_DS_SPEAKER_GAIN_DB=6` to raise controller speech by 6 dB on USB and Bluetooth. The runtime defaults to 0 dB. It accepts −24 to +12 dB and falls back to 0 for invalid values. Restart the game to change this setting. Positive gain gently limits peaks above 80% of full scale. Actuator strength and the main output are unchanged.
   - **Controller speaker volume**. Choose **Settings → Controls** in the launcher or **Controls → Controller speaker volume** in the game. Change it in 10% steps. Zero mutes calls and radio while keeping vibration active. Auto restores the full USB level or the Bluetooth preset. In the classic menu press X or Space while editing the volume to restore Auto. The setting is saved in `menu_style.ini`. `REVIVE_DS_BT_SPEAKER_VOLUME` from 1 to 100 sets the Bluetooth preset only.
   - **ReVIve pause menu**. Release both sticks, then click L3 and R3 (LS and RS on Xbox) together while the ReVIve badge is visible. Use the D-pad to select a category, Cross or A to enter and Circle or B to go back. The badge is an overlay on supported pause and map screens. If map hooks are disabled, the shortcut needs the game’s pause signal. Use F10 on the keyboard when the badge is absent. On a controller the Windows pointer stays hidden until intentional mouse use.
   - **Controller audio diagnostics**. `REVIVE_HAPTICS_LOG=1` logs USB voice frames or Bluetooth packet counts. `speaker_input_peak` and `speaker_output_peak` measure speech before and after the gain stage, with 1.0 at full scale. `speaker_limited` counts channel samples softened by the limiter and `speaker_over_full_scale` counts samples that would exceed full scale before limiting. These values are measured before USB conversion or Bluetooth encoding.
   - **Capacitive Touchpad** (`REVIVE_DS_TOUCHPAD`, default `auto`/`on`, USB and Bluetooth): on the world map (build `1.0.2.1`), **1-finger drag** pans the map and **2-finger pinch** zooms smoothly around the center reticle; during gameplay, deliberate **4-direction 1-finger swipes** emit D-pad taps (up/down/left/right) with deadzone and duration filtering to ignore accidental thumb brushes. Set `REVIVE_DS_TOUCHPAD=map` for map pan/pinch only, `split` to also split right-half clicks to `Menu` (left half stays `View`), or `0`/`off` to disable capacitive gestures (physical click stays `View`).
   - **With `SDL3.dll` too:** ReVIve manages adaptive triggers, the light bar and Bluetooth audio through its HID reader. USB audio uses WASAPI. When `SDL3.dll` is there and starts, SDL reads the other pads and is told to leave PlayStation pads alone (`SDL_GAMECONTROLLER_IGNORE_DEVICES`, its PS4/PS5 HID drivers off), so a DualShock 4 or DualSense is still read by the HID reader, in a slot SDL leaves empty, with all of the above. `play.log` tells which path a pad is on: `host pads: connected: <name>` is SDL, `PlayStation pad connected` and `PlayStation pad active: ...` the HID reader. With `REVIVE_DUALSENSE=0` the HID reader is off and SDL reads PlayStation pads as plain gamepads, without these effects.
5. **Optional Customization** (live in **`F10 → Controls → Pad`**, or via `ReVIve\bin\launch.ps1`):
   - **DualSense trigger intensity** (`REVIVE_DS_TRIGGER_STRENGTH`): scale adaptive trigger strength live between `Strong` (default), `Medium`, `Weak`, or `Off`
   - **DualSense light bar** (`REVIVE_DS_LIGHTBAR`): switch live between `Dynamic (game)`, `Off`, `Blue`, `Red`, `Amber`, `Magenta`, `White` (or set any `#RRGGBB` hex color in env)
   - **DualSense audio & haptic gain** (`REVIVE_DS_HAPTICS`, `REVIVE_HAPTICS_GAIN_DB`): toggle controller audio and adjust actuator gain (`0` to `+14 dB`, default `+8 dB`) live in `F10 → Controls`
   - `$env:REVIVE_DS_TRIGGER_RUMBLE = 'wall'` (use rigid wall instead of 28–80 Hz vibration for scalar trigger rumble fallback)
   - `$env:REVIVE_PROMPTS = 'xbox'` (if you prefer Xbox ABXY icons on a PlayStation pad)

---

## 3. Other Controllers via SDL3 (Switch Pro, 8BitDo, Generic Bluetooth/USB Pads)

Without extra files, `revive-runtime.exe` reads pads through **XInput**, which only sees Xbox controllers (and pads that pretend to be one). A Nintendo Switch Pro Controller, 8BitDo pads in Switch/Android mode, or a generic Bluetooth gamepad can work everywhere else in Windows and still do nothing in the game.

`revive-runtime.exe` reads those through **SDL3**'s gamepad API, loading `SDL3.dll` at startup when present. Official ReVIve release packages (`.msi` and `.zip`) bundle `SDL3.dll` (`3.4.22`) beside `revive-runtime.exe`, and the launcher also offers a one-click SHA-256-verified SDL3 download for unbundled developer builds.

If you built from source without `SDL3.dll` beside `revive-runtime.exe`:
1. Use **Tools → Advanced** in `revive.exe` to click **Install SDL3**, or download the official Windows build from [SDL releases](https://github.com/libsdl-org/SDL/releases): `SDL3-<version>-win32-x64.zip` (ReVIve is built against SDL 3.4's headers; take a 3.4.x or newer release).
2. Place **`SDL3.dll`** next to `revive-runtime.exe` (or set `$env:REVIVE_SDL_PATH` to another folder).
3. Start the game as usual. `ReVIve\logs\play.log` says which reader is in use:
   - without the DLL: `host pads: from XInput, which sees no DualShock 4 or DualSense: SDL3.dll not loaded from …`
   - with it, when a pad connects: `host pads: connected: <pad name>`
4. As with the DualSense, close Steam (Steam Input) and remappers such as DS4Windows / BetterJoy, so the pad isn't seen twice.

Notes:
- **Button prompts are chosen once at start.** If the pad is connected after the game has picked its prompts, `REVIVE_PROMPTS=auto` can show keyboard key caps. Force the style you want in `launch.ps1`: `$env:REVIVE_PROMPTS = 'xbox'`. Also make sure `REVIVE_CONTROLS` is not `mnk`.
- **Input starts once pipeline compilation reaches 100 %**, the same as for any pad.
- **PlayStation pads stay with ReVIve's HID reader** while `SDL3.dll` is there (see section 2), so they keep the adaptive triggers, light bar and haptics.

### Nintendo Layout: Buttons by Printed Letter Instead of Position

SDL reports face buttons **by position**: the bottom button is Xbox **A**, which on a Nintendo pad is printed **B**. So when the game shows "A", you press the button labelled B (and X/Y are swapped the same way). The shoulders, triggers, `+`/`−` and stick clicks already line up (L/R = LB/RB, ZL/ZR = LT/RT, `+` = Menu, `−` = View).

To have the printed letters match the on-screen Xbox letters instead, give SDL a mapping with A↔B and X↔Y swapped. SDL reads `SDL_GAMECONTROLLERCONFIG` from the environment when it starts, and `launch.ps1` only clears `REVIVE_*` variables, so add this line to `ReVIve\bin\launch.ps1` next to the other `$env:` lines. It covers the **Nintendo Switch Pro Controller** over Bluetooth (`0500…`) and USB (`0300…`):

```powershell
$env:SDL_GAMECONTROLLERCONFIG = "0500b7e67e0500000920000000006803,Nintendo Switch Pro Controller,a:b1,b:b0,back:b4,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b5,leftshoulder:b9,leftstick:b7,lefttrigger:a4,leftx:a0,lefty:a1,rightshoulder:b10,rightstick:b8,righttrigger:a5,rightx:a2,righty:a3,start:b6,x:b3,y:b2,misc1:b11,`n0300b7e67e0500000920000000006803,Nintendo Switch Pro Controller,a:b1,b:b0,back:b4,dpdown:h0.4,dpleft:h0.8,dpright:h0.2,dpup:h0.1,guide:b5,leftshoulder:b9,leftstick:b7,lefttrigger:a4,leftx:a0,lefty:a1,rightshoulder:b10,rightstick:b8,righttrigger:a5,rightx:a2,righty:a3,start:b6,x:b3,y:b2,misc1:b11,"
```

- The mapping is SDL's own default for this pad with only `a`/`b` and `x`/`y` exchanged; `` `n `` separates the two lines.
- Other pads have their own GUID (the first field). Take that pad's default SDL mapping and swap the same four entries.
- Remove the line to go back to positional buttons. It is read only at startup.
- Updating ReVIve replaces `launch.ps1`, so add the line again after an update.

---

## 4. Native `mods\` Loader & Trainers (WorldSmith / Z-ROX / Kerosene)

Enhanced `revive-runtime.exe` loads `.dll` and `.asi` mods natively at startup — no `xinput1_4.dll` proxy needed:

1. Add `.dll` or `.asi` mods through the launcher's **Mods** page (drag & drop or file picker, which installs them into isolated **`%LOCALAPPDATA%\ReVIve\mods`** and lets you toggle each on or off), or drop them into a **`mods\`** folder beside `revive-runtime.exe` (set `REVIVE_LEGACY_MODS=1` only if you also want the legacy `%LOCALAPPDATA%\VictoryX\mods` folder scanned).
2. **Z-ROX Controller Hold (`REVIVE_TRAINER=1`):** When `REVIVE_TRAINER=1` is set (default on via `revive.exe`), `revive-runtime.exe` maps the shared Z-ROX memory page (`0x5A52_4F58_0000`) so navigating the Z-ROX menu on a gamepad pauses D-Pad / A / B / LB / RB inputs in-game automatically.
3. Set `$env:REVIVE_NO_MODS = '1'` if you want to temporarily boot with all mods disabled.
