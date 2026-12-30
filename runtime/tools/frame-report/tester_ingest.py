"""Ingest ReVIve tester log bundles (.zip) and run Carbon V4 A/B regression gates."""
from __future__ import annotations

import argparse
import csv
from dataclasses import asdict, dataclass, field
import io
import json
import math
from pathlib import Path
import re
import statistics
import sys
import zipfile
import zlib

from frame_report import windows as parse_frame_windows
from triage import classify as classify_run_log

ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
MAX_ZIP_SCAN_BYTES = 512 * 1024 * 1024
MAX_TEXT_LINE_BYTES = 1024 * 1024
VENDOR_ORDER = ("AMD", "NVIDIA", "Intel", "Unknown")

BENCH_FRAMES_RE = re.compile(
    r"\bBENCH_FRAMES\s+spot=(?P<spot>\S+)\s+frames=(?P<frames>\d+)\s+"
    r"avg_fps=(?P<avg_fps>[\d.]+)\s+low1_fps=(?P<low1_fps>[\d.]+)\s+"
    r"low01_fps=(?P<low01_fps>[\d.]+)\s+p50_ms=(?P<p50_ms>[\d.]+)\s+"
    r"p95_ms=(?P<p95_ms>[\d.]+)\s+p99_ms=(?P<p99_ms>[\d.]+)\s+"
    r"max_ms=(?P<max_ms>[\d.]+)"
)
DISPATCH_RES_RE = re.compile(r"first upscaler dispatch.*?\brender=(\d+x\d+)\s+upscale=(\d+x\d+)\b")
CARD_MEM_RE = re.compile(
    r"card memory, the system's count: the card's own in use (\d+)\s*MB of a budget of (\d+)\s*MB"
)
ADAPTER_LINE_RE = re.compile(
    r"(?:selected high-performance adapter|host device:.*?adapter=|GPU:|Adapter:)",
    re.IGNORECASE,
)
ADAPTER_KV_RE = re.compile(r'\badapter=(?:"([^"]+)"|(.+?)(?=\s+\w+=|\s*$))')
VENDOR_ID_RE = re.compile(r"\bvendor=(0x[0-9a-f]+)\b", re.IGNORECASE)
DRIVER_KV_RE = re.compile(r'\bdriver(?:_version(?:_detected)?)?=(?:"([^"]+)"|([0-9][0-9A-Za-z._-]+))')
DRIVER_TEXT_RE = re.compile(
    r"(?:D3D12 driver version|driver(?:\s+package)?\s+version|Adrenalin(?:\s+Edition)?)\s*(?:[:=]\s*|\s+)([0-9][0-9A-Za-z._-]+)",
    re.IGNORECASE,
)
PSO_WAIT_MS_RE = re.compile(r"\bms=([\d.]+)\b")
PSO_WAIT_S_RE = re.compile(r"\bs=([\d.]+)\b")
PSO_KEY_RE = re.compile(r"\bpso=([^\s,;]+)")
SHADERS_FIELD_RE = re.compile(r"shaders=(\[[^\]]*\]|\S+)")
HASH_TOKEN_RE = re.compile(r"\b(?:0x[0-9a-fA-F]{8,32}|[0-9a-fA-F]{8,32})\b")
DEVICE_REMOVED_CODE_RE = re.compile(r"\b0x(887a00(?:05|06|07|20))\b", re.IGNORECASE)
EXIT_CODE_RE = re.compile(r"^exit code:\s*Some\((-?\d{1,10})\)$")
CARD_REPORT_RE = re.compile(r"^#\s*report\s+\d+\s*,\s*([\d.]+)\s+frames\b")

ABOUT_GPU_RE = re.compile(r"^\s*(?P<picked>\*)?\s*GPU\s+\d+\s*:\s*(?P<desc>.+)$", re.IGNORECASE)
ABOUT_GPU_NAME_VID_RE = re.compile(r"^(.+?)\s*\[([0-9a-fA-F]{4}):([0-9a-fA-F]{4})\]")
ABOUT_GPU_DRIVER_RE = re.compile(r"\bdriver\s+([0-9][0-9A-Za-z._-]+)", re.IGNORECASE)
ABOUT_NV_HEAP_RE = re.compile(r"nv-profile shader heap:\s*(\d+)\s*MiB", re.IGNORECASE)
CONSOLE_ARG_RE = re.compile(r"(?:--console\s+|console\s*[:=]\s*)(series-[xs])\b", re.IGNORECASE)
CONSOLE_XBOX_RE = re.compile(r"^\s*console\s+Xbox\s+Series\s+([XS])\b", re.IGNORECASE)
DLSS_PRESET_KV_RE = re.compile(r'\bpreset\s*=\s*"?([A-Za-z0-9_.-]+)"?', re.IGNORECASE)
DLSS_PRESET_WORD_RE = re.compile(r"\bDLSS:.*?\bpreset\s+([A-Z])\b")
GI_QUALITY_RE = re.compile(r"\bglobal_illumination_quality\s*=\s*([^\s,;]+)", re.IGNORECASE)

ALIAS_POOL_RE = re.compile(
    r"\balias pool:\s*(\d+)\s+members,\s*(\d+)\s*MB\s+with memory of their own each\s*"
    r"\((\d+)%\s+of the card's budget of\s*(\d+)\s*MB\):\s*(.+)$",
    re.IGNORECASE,
)
ALIAS_SHARED_RE = re.compile(r"^shared in\s*(\d+)\s*MB of\s*(\d+)\s*heap", re.IGNORECASE)

ADVISOR_NV_HEAP_RE = re.compile(
    r"\[advisor\]\s*NVIDIA shader heap is at default\s+(\d+)\s*MiB", re.IGNORECASE
)
CROSS_FORK_RE = re.compile(
    r"(?<![A-Za-z0-9])(LarpMoreBetter(?:-[0-9A-Za-z._-]+)?|larpcity|ravana|tequila|jaxe|pengvin)(?![A-Za-z0-9])",
    re.IGNORECASE,
)
PATH_VALUE_RE = re.compile(r'(?:[A-Za-z]:[/\\]|\\\\|\.\.?[/\\]|%LOCALAPPDATA%[/\\])[^\r\n"\'<>|;]+', re.IGNORECASE)
ENV_KV_RE = re.compile(r"\b((?:REVIVE|VICTORYX)_[A-Z0-9_]+)\s*=\s*(.+)$", re.IGNORECASE)
SHARED_VX_PATH_RE = re.compile(
    r"(?<![A-Za-z0-9_-])victoryx[/\\](?:(game)[/\\])?(cache|data)(?![A-Za-z0-9_-])",
    re.IGNORECASE,
)
ISOLATED_REVIVE_PATH_RE = re.compile(
    r"(?<![A-Za-z0-9_-])revive[/\\](cache|data)(?![A-Za-z0-9_-])",
    re.IGNORECASE,
)
UNKNOWN_SETTINGS_KEY_RE = re.compile(
    r"settings:\s*.*settings\.ini\s+line\s+\d+:\s*unknown key\s+`([^`]+)`",
    re.IGNORECASE,
)

RELAY_HEADER_RE = re.compile(
    r"held by the relay at the removal:\s*\d+\s+flights,\s*oldest first",
    re.IGNORECASE,
)
RELAY_LIST_RE = re.compile(
    r"(?:held by the relay at the removal,\s*(submission\s+\d+\s*\([^)]+\),\s*list\s+\d+\s*\([^)]+\))|"
    r"the submission at the removal,\s*(list\s+\d+\s+of\s+\d+)):\s*"
    r"(?:\d+\s+commands noted,\s*)?pipelines\s*\{([^}]*)\}",
    re.IGNORECASE,
)
BREADCRUMBS_RE = re.compile(r"breadcrumbs\s*\(done/count,\s*list\)\s*\[([^\]]*)\]", re.IGNORECASE)
BREADCRUMB_ITEM_RE = re.compile(r'"(\d+)/(\d+)\s+(Some\((\d+)\)|None)"')
STOPPED_LIST_RE = re.compile(
    r"a list stopped at command\s+(\d+)\s+of\s+(\d+)\s*\(op\s+(\d+)\)(.*?)"
    r"(?=;\s*(?:a list stopped|device removed:|no debug layer|$))",
    re.IGNORECASE,
)
STOPPED_CMD_RE = re.compile(r"command\s+(\d+)\s*\(op\s+(\d+)\):\s*([^;]+)", re.IGNORECASE)
PIPELINE_ENTRY_RE = re.compile(r'"([^"]+)"')

WDDM_MOVED_OUT_KV_RE = re.compile(
    r"\b(?:wddm_)?moved_out(?:_(mib|mb|gib|gb))?\s*[:=]\s*([\d.]+)\s*(MiB|MB|GiB|GB)?\b",
    re.IGNORECASE,
)
WDDM_MOVED_OUT_BYTES_RE = re.compile(r"\b(?:wddm_)?moved_out_bytes\s*[:=]\s*(\d+)\b", re.IGNORECASE)
WDDM_MOVED_OUT_TEXT_RE = re.compile(
    r"\b(?:wddm\b[^;\n]*?\bmoved[_ ]out\b|\bmoved[_ ]out\b[^;\n]*?\bwddm\b)[^;\n]*?\b([\d.]+)\s*(MiB|MB|GiB|GB)\b",
    re.IGNORECASE,
)

STUCK_EXPOSURE_RE = re.compile(
    r"\b(?:stuck[\s_-]+(?:auto[\s_-]*)?exposure|exposure[\s_-]+(?:appears[\s_-]+|is[\s_-]+)?stuck|"
    r"white[\s_-]*out|exposure[\s_-]+frozen|frozen[\s_-]+exposure|"
    r"exposure[\s_-]+(?:clamp(?:ed)?|saturated|pegged|nan|inf|overflow))\b",
    re.IGNORECASE,
)
BAD_PRE_EXPOSURE_COUNT_RE = re.compile(
    r"\bpre[-_ ]exposure\s+passed\b[^;\n]*?\b([1-9]\d*)\s+not\s+finite\b",
    re.IGNORECASE,
)
BAD_PRE_EXPOSURE_KV_RE = re.compile(
    r"\bpre_exposure\s*=\s*(?:0(?:\.0+)?|-[\d.]+|nan|inf|-inf)\b",
    re.IGNORECASE,
)
EXPOSURE_WARN_LINE_RE = re.compile(
    r"\b(?:WARN|ERROR)\b[^;\n]*?\bexposure\b[^;\n]*?\b"
    r"(?:white|stuck|clamp|invalid|nan|inf|frozen|overexpos|guard|dropped|zero)\b",
    re.IGNORECASE,
)


@dataclass
class PsoWaitSummary:
    count: int = 0
    total_ms: float = 0.0
    max_ms: float = 0.0
    hashes: list[str] = field(default_factory=list)


@dataclass
class IngestRecord:
    bundle: str
    vendor: str
    adapter: str
    driver_version: str
    resolution: str
    preset: str
    upscaler: str
    fg_state: str
    avg_fps: float | None
    low1_fps: float | None
    low01_fps: float | None
    p50_ms: float | None
    p95_ms: float | None
    p99_ms: float | None
    max_ms: float | None
    dropped_per_frame: float | None
    pso_wait_count: int
    pso_wait_total_ms: float
    pso_wait_max_ms: float
    pso_wait_hashes: list[str]
    vram_peak_used_mb: int | None
    vram_peak_budget_mb: int | None
    shader_replace_refused_count: int
    shader_replace_refused_details: list[str]
    device_removed_codes: list[str]
    d3d12_error_count: int
    d3d12_errors: list[str]
    exit_status: str
    source_log: str = ""
    frames: int = 0
    console_mode: str = ""
    dlss_preset: str = ""
    alias_pool_members: int | None = None
    alias_pool_own_mb: int | None = None
    alias_pool_budget_pct: int | None = None
    alias_pool_shared: bool | None = None
    alias_pool_shared_mb: int | None = None
    alias_pool_summary: str = ""
    dred_stalled_breadcrumbs: list[str] = field(default_factory=list)
    advisor_warnings: list[str] = field(default_factory=list)
    cross_fork_warnings: list[str] = field(default_factory=list)
    wddm_moved_out_mb: float | None = None
    exposure_warnings: list[str] = field(default_factory=list)


def decode_text(raw: bytes) -> str:
    """Decode UTF-8/UTF-16 log or INI bytes cleanly without raising on corrupt bytes."""
    if raw.startswith(b"\xff\xfe"):
        return raw[2:].decode("utf-16-le", errors="replace")
    if raw.startswith(b"\xfe\xff"):
        return raw[2:].decode("utf-16-be", errors="replace")
    if raw.startswith(b"\xef\xbb\xbf"):
        return raw[3:].decode("utf-8", errors="replace")
    return raw.decode("utf-8", errors="replace")


def strip_ansi(line: str) -> str:
    return ANSI_RE.sub("", line).rstrip("\r\n")


def infer_vendor(adapter: str, vendor_id: str | None = None, hint_text: str = "") -> str:
    if vendor_id:
        vid = vendor_id.lower()
        if vid == "0x1002":
            return "AMD"
        if vid == "0x10de":
            return "NVIDIA"
        if vid == "0x8086":
            return "Intel"
    combined = f"{adapter} {hint_text}".lower()
    if any(tok in combined for tok in ("amd", "radeon", "amdxc64", "rdna")):
        return "AMD"
    if any(tok in combined for tok in ("nvidia", "geforce", "rtx", "gtx", "quadro", "nvapi", "dlss")):
        return "NVIDIA"
    if any(tok in combined for tok in ("intel", "arc", "uhd", "iris", "xess")):
        return "Intel"
    return "Unknown"


def parse_ini_text(text: str) -> dict[str, str]:
    values: dict[str, str] = {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith(("#", ";", "[")):
            continue
        if "=" not in line:
            continue
        key, val = line.split("=", 1)
        key = key.strip().lower()
        val = val.strip()
        if key:
            values[key] = val
    return values


def parse_toml_flat(text: str) -> dict[str, str]:
    """Parse simple key=value pairs from `launcher.toml` without external dependencies."""
    values: dict[str, str] = {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith(("#", "[")):
            continue
        if "=" not in line:
            continue
        key, val = line.split("=", 1)
        key = key.strip().lower()
        val = val.strip()
        if not val:
            continue
        if val[0] in ("'", '"') and len(val) >= 2:
            quote = val[0]
            end_idx = val.find(quote, 1)
            val = val[1:end_idx] if end_idx != -1 else val.strip(quote)
        else:
            val = val.split("#", 1)[0].strip()
        if key:
            values[key] = val
    return values


def _record_cross_fork(
    hits: dict[str, list[str]],
    text: str,
    source: str,
    *,
    require_path: bool = False,
) -> None:
    """Record detected cross-fork paths/markers grouped by canonical fork token."""
    candidates = PATH_VALUE_RE.findall(text) if require_path else [text]
    for cand in candidates:
        for match in CROSS_FORK_RE.finditer(cand):
            token = match.group(1)
            canonical = next((k for k in hits if k.lower() == token.lower()), token)
            sources = hits.setdefault(canonical, [])
            _add_unique(sources, source, limit=10)


def _merge_cross_fork(dst: dict[str, list[str]], src: dict[str, list[str]]) -> None:
    """Merge cross-fork source mappings in order without duplicating keys or sources."""
    for token, sources in src.items():
        canonical = next((k for k in dst if k.lower() == token.lower()), token)
        bucket = dst.setdefault(canonical, [])
        for src_label in sources:
            _add_unique(bucket, src_label, limit=10)


def _format_shared_vx_path(match: re.Match[str]) -> str:
    leaf = match.group(2).lower()
    if match.group(1):
        return f"VictoryX\\game\\{leaf}"
    return f"VictoryX\\{leaf}"


def _env_lookup(env: dict[str, str], suffix: str) -> str:
    return (env.get(f"REVIVE_{suffix}") or env.get(f"VICTORYX_{suffix}") or "").strip()


def _format_nv_heap_advisor(mb: int) -> str:
    return (
        f"[advisor] NVIDIA shader heap is at default {mb} MiB "
        "(can cause 0x887A0005 Device Lost crashes; fix: revive-runtime.exe nv-profile --mb 2048)"
    )


def _parse_about_txt(text: str) -> dict[str, object]:
    """Extract GPU adapter/driver rows, env vars, console target, and warnings from `about.txt`."""
    gpus: list[dict[str, str | bool | None]] = []
    env: dict[str, str] = {}
    console_mode = ""
    advisor_warnings: list[str] = []
    cross_fork_hits: dict[str, list[str]] = {}
    shared_vx_paths: list[str] = []

    for raw in text.splitlines():
        line = raw.strip()
        if not line:
            continue
        if match := ABOUT_GPU_RE.match(raw):
            desc = match.group("desc").strip()
            picked = bool(match.group("picked"))
            name = desc.split(",", 1)[0].strip()
            vendor_id: str | None = None
            if nv := ABOUT_GPU_NAME_VID_RE.match(desc):
                name = nv.group(1).strip()
                vendor_id = f"0x{nv.group(2).lower()}"
            drv_match = ABOUT_GPU_DRIVER_RE.search(desc)
            gpus.append(
                {
                    "picked": picked,
                    "name": name,
                    "vendor_id": vendor_id,
                    "driver": drv_match.group(1) if drv_match else None,
                }
            )
            continue

        if (env_m := ENV_KV_RE.search(line)) and line.upper().startswith(
            ("REVIVE_", "VICTORYX_", "SET ", "$ENV:")
        ):
            k_up = env_m.group(1).strip().upper()
            v_str = env_m.group(2).strip().strip("\"'")
            env[k_up] = v_str
            _record_cross_fork(cross_fork_hits, v_str, k_up)
            if not ISOLATED_REVIVE_PATH_RE.search(v_str):
                if sv := SHARED_VX_PATH_RE.search(v_str):
                    _add_unique(shared_vx_paths, _format_shared_vx_path(sv))

        if not console_mode:
            if cm := CONSOLE_ARG_RE.search(line):
                console_mode = cm.group(1).lower()

        if hm := ABOUT_NV_HEAP_RE.search(line):
            mb = int(hm.group(1))
            if mb < 1024:
                _add_unique(advisor_warnings, _format_nv_heap_advisor(mb))

    return {
        "gpus": gpus,
        "env": env,
        "console_mode": console_mode,
        "advisor_warnings": advisor_warnings,
        "cross_fork_hits": cross_fork_hits,
        "shared_vx_paths": shared_vx_paths,
    }


def _match_about_gpu(
    gpus: list[dict[str, str | bool | None]],
    adapter: str,
) -> dict[str, str | bool | None] | None:
    if not gpus:
        return None
    if adapter and adapter.lower() != "unknown":
        ad_low = adapter.lower()
        for gpu in gpus:
            name = str(gpu.get("name") or "").lower()
            if name and (name == ad_low or name in ad_low or ad_low in name):
                return gpu
    for gpu in gpus:
        if gpu.get("picked"):
            return gpu
    return gpus[0]


def _parse_wddm_moved_out_mb(line: str) -> float | None:
    def _scale(val: float, unit: str | None) -> float:
        if unit and unit.lower() in ("gb", "gib"):
            return val * 1024.0
        return val

    if match := WDDM_MOVED_OUT_BYTES_RE.search(line):
        return round(int(match.group(1)) / (1024.0 * 1024.0), 2)
    if match := WDDM_MOVED_OUT_KV_RE.search(line):
        unit = match.group(1) or match.group(3)
        return round(_scale(float(match.group(2)), unit), 2)
    if match := WDDM_MOVED_OUT_TEXT_RE.search(line):
        return round(_scale(float(match.group(1)), match.group(2)), 2)
    return None


def _is_exposure_warning_line(line: str) -> bool:
    if STUCK_EXPOSURE_RE.search(line):
        return True
    if BAD_PRE_EXPOSURE_COUNT_RE.search(line):
        return True
    if BAD_PRE_EXPOSURE_KV_RE.search(line):
        return True
    return bool(EXPOSURE_WARN_LINE_RE.search(line))


def _extract_dred_stalled_for_log(log_name: str, lines: list[str]) -> list[str]:
    """Correlate stalled mid-list DRED breadcrumbs (`0 < done < count`) to relay pipeline lists."""
    relay_lists: list[tuple[str, list[str]]] = []
    results: list[str] = []
    seen_keys: set[tuple[str, str, str]] = set()

    for raw in lines:
        line = strip_ansi(raw)
        if RELAY_HEADER_RE.search(line):
            relay_lists = []
            continue
        if rmatch := RELAY_LIST_RE.search(line):
            loc = (rmatch.group(1) or rmatch.group(2) or "").strip()
            pipes_raw = rmatch.group(3)
            pipes = PIPELINE_ENTRY_RE.findall(pipes_raw)
            if not pipes and pipes_raw.strip():
                pipes = [p.strip() for p in pipes_raw.split(",") if p.strip()]
            relay_lists.append((loc, pipes))
            continue

        if "breadcrumbs" not in line.lower():
            continue
        bmatch = BREADCRUMBS_RE.search(line)
        if not bmatch:
            continue

        stopped_by_count: dict[tuple[str, str], str] = {}
        for sm in STOPPED_LIST_RE.finditer(line):
            s_done, s_count, s_op, s_tail = sm.groups()
            cmd_match = None
            for cm in STOPPED_CMD_RE.finditer(s_tail):
                if cm.group(1) == s_done:
                    cmd_match = cm
                    break
            if cmd_match:
                stopped_by_count[(s_done, s_count)] = (
                    f"command {cmd_match.group(1)}/{s_count} (op {cmd_match.group(2)}): {cmd_match.group(3).strip()}"
                )
            else:
                stopped_by_count[(s_done, s_count)] = f"command {s_done}/{s_count} (op {s_op})"

        for item in BREADCRUMB_ITEM_RE.finditer(bmatch.group(1)):
            done_str, count_str, list_ref, idx_str = item.groups()
            done_i, count_i = int(done_str), int(count_str)
            if not (0 < done_i < count_i):
                continue
            dedupe_key = (done_str, count_str, list_ref)
            if dedupe_key in seen_keys:
                continue
            seen_keys.add(dedupe_key)

            parts = [f"{log_name}: {done_str}/{count_str} {list_ref}"]
            if idx_str is not None:
                idx = int(idx_str)
                if 0 <= idx < len(relay_lists):
                    loc, pipes = relay_lists[idx]
                    pipe_text = ", ".join(pipes[:12])
                    if len(pipes) > 12:
                        pipe_text += f" (+{len(pipes) - 12} more)"
                    if not pipe_text:
                        pipe_text = "{}"
                    parts.append(f"({loc}) -> {pipe_text}")
            if (done_str, count_str) in stopped_by_count:
                parts.append(f"| stopped at {stopped_by_count[(done_str, count_str)]}")
            _add_unique(results, " ".join(parts), limit=20)

    return results


def _add_unique(items: list[str], value: str, *, limit: int | None = None) -> None:
    if value and value not in items:
        if limit is None or len(items) < limit:
            items.append(value)


def _extract_hashes(text: str, *, allow_bare_digits: bool = False) -> list[str]:
    found: list[str] = []
    for match in HASH_TOKEN_RE.finditer(text):
        token = match.group(0)
        # Skip pure decimal frame numbers on general log lines unless explicitly inside pso=/shaders=.
        if not allow_bare_digits and not token.lower().startswith("0x") and token.isdigit():
            continue
        norm = "0x" + token.lower().removeprefix("0x")
        _add_unique(found, norm)
    return found


def _extract_config_fields(settings: dict[str, str], options: dict[str, str]) -> dict[str, str]:
    resolution = ""
    if settings.get("resolution") and settings["resolution"].lower() != "default":
        resolution = settings["resolution"]
    elif options.get("resolution"):
        resolution = options["resolution"]

    preset = ""
    for src in (options, settings):
        for key in ("preset", "graphics_preset", "quality_preset", "hud_preset"):
            val = src.get(key, "")
            if val and val.lower() != "default":
                preset = val
                break
        if preset:
            break

    upscaler = ""
    up = settings.get("upscaler", "")
    up_mode = settings.get("upscaler_mode", "")
    if up and up.lower() != "default":
        upscaler = f"{up} ({up_mode})" if up_mode and up_mode.lower() != "default" else up
    elif up_mode and up_mode.lower() != "default":
        upscaler = up_mode

    fg_state = ""
    fg = settings.get("frame_generation", "")
    fg_impl = settings.get("frame_generator", "")
    if fg and fg.lower() != "default":
        if fg.lower() == "off":
            fg_state = "off"
        elif fg_impl and fg_impl.lower() != "default":
            fg_state = f"{fg} ({fg_impl})"
        else:
            fg_state = fg
    elif fg_impl and fg_impl.lower() != "default":
        fg_state = fg_impl

    return {
        "resolution": resolution,
        "preset": preset,
        "upscaler": upscaler,
        "fg_state": fg_state,
    }


def _parse_bench_spots(lines: list[str]) -> dict[str, float | int] | None:
    spots: list[dict[str, float]] = []
    for line in lines:
        if "BENCH_FRAMES " not in line:
            continue
        match = BENCH_FRAMES_RE.search(line)
        if not match:
            continue
        frames = int(match.group("frames"))
        avg_fps = float(match.group("avg_fps"))
        if frames <= 0 or avg_fps <= 0:
            continue
        spots.append(
            {
                "frames": frames,
                "avg_fps": avg_fps,
                "low1_fps": float(match.group("low1_fps")),
                "low01_fps": float(match.group("low01_fps")),
                "p50_ms": float(match.group("p50_ms")),
                "p95_ms": float(match.group("p95_ms")),
                "p99_ms": float(match.group("p99_ms")),
                "max_ms": float(match.group("max_ms")),
            }
        )
    if not spots:
        return None
    total_frames = sum(int(s["frames"]) for s in spots)
    total_time_s = sum(s["frames"] / s["avg_fps"] for s in spots)
    avg_fps = round(total_frames / total_time_s, 2)
    low1_time = sum(s["frames"] / s["low1_fps"] for s in spots if s["low1_fps"] > 0)
    low01_time = sum(s["frames"] / s["low01_fps"] for s in spots if s["low01_fps"] > 0)
    low1_frames = sum(s["frames"] for s in spots if s["low1_fps"] > 0)
    low01_frames = sum(s["frames"] for s in spots if s["low01_fps"] > 0)
    return {
        "frames": total_frames,
        "avg_fps": avg_fps,
        "low1_fps": round(low1_frames / low1_time, 2) if low1_time > 0 else None,
        "low01_fps": round(low01_frames / low01_time, 2) if low01_time > 0 else None,
        "p50_ms": round(sum(s["p50_ms"] * s["frames"] for s in spots) / total_frames, 3),
        "p95_ms": round(sum(s["p95_ms"] * s["frames"] for s in spots) / total_frames, 3),
        "p99_ms": round(sum(s["p99_ms"] * s["frames"] for s in spots) / total_frames, 3),
        "max_ms": round(max(s["max_ms"] for s in spots), 3),
    }


def _parse_window_perf(lines: list[str]) -> dict[str, float | int | None] | None:
    try:
        rows = list(parse_frame_windows(lines, details=True))
    except ValueError:
        return None
    if not rows:
        return None
    total_frames = sum(r["frames"] for r in rows)
    avg_ms = sum(r["ms"] * r["frames"] for r in rows) / total_frames
    p50_ms = sum(r["p50"] * r["frames"] for r in rows) / total_frames
    p95_ms = statistics.median(r["p95"] for r in rows)
    p99_vals = [r["p99"] for r in rows if r.get("p99") is not None]
    p99_ms = statistics.median(p99_vals) if p99_vals else None
    max_ms = max(r["worst"] for r in rows)
    dropped_vals = [(r["dropped"], r["frames"]) for r in rows if r.get("dropped") is not None]
    dropped = (
        round(sum(d * f for d, f in dropped_vals) / sum(f for _, f in dropped_vals), 4)
        if dropped_vals
        else None
    )
    return {
        "frames": total_frames,
        "avg_fps": round(1000.0 / avg_ms, 2) if avg_ms > 0 else None,
        "low1_fps": round(1000.0 / p99_ms, 2) if p99_ms and p99_ms > 0 else None,
        "low01_fps": None,
        "p50_ms": round(p50_ms, 3),
        "p95_ms": round(p95_ms, 3),
        "p99_ms": round(p99_ms, 3) if p99_ms is not None else None,
        "max_ms": round(max_ms, 3),
        "dropped_per_frame": dropped,
    }


def _scan_log_metadata_and_events(
    lines: list[str],
    state: dict[str, object],
) -> None:
    pso: PsoWaitSummary = state["pso"]  # type: ignore[assignment]
    refused: list[str] = state["refused"]  # type: ignore[assignment]
    dev_codes: list[str] = state["dev_codes"]  # type: ignore[assignment]
    d3d12_errors: list[str] = state["d3d12_errors"]  # type: ignore[assignment]

    for raw in lines:
        line = strip_ansi(raw)
        low = line.lower()

        # Adapter & vendor
        if ADAPTER_LINE_RE.search(line):
            if match := ADAPTER_KV_RE.search(line):
                name = (match.group(1) or match.group(2) or "").strip()
                if name:
                    state["adapter"] = name
            elif ":" in line:
                tail = line.split(":", 1)[1].strip()
                if tail and not state["adapter"]:
                    state["adapter"] = tail
        if match := VENDOR_ID_RE.search(line):
            state["vendor_id"] = match.group(1).lower()
        if "identified amd gpu generation" in low:
            state["vendor_hint"] = "AMD"

        # Driver version (avoid `pipeline wait: where its time went` which has `driver=<ms>`!)
        if "pipeline wait:" not in low and "waited for its pipeline" not in low and "pipeline:" not in low:
            if match := DRIVER_KV_RE.search(line):
                drv = match.group(1) or match.group(2)
                if drv and not state["driver_version"]:
                    state["driver_version"] = drv
            elif match := DRIVER_TEXT_RE.search(line):
                if not state["driver_version"]:
                    state["driver_version"] = match.group(1)

        # Resolution / upscaler / preset / console / GI hints from log lines
        if "first upscaler dispatch" in low:
            if match := DISPATCH_RES_RE.search(line):
                render_res, upscale_res = match.groups()
                state["log_resolution"] = f"{upscale_res} (render {render_res})"
        if "upscaler: xess ready" in low and not state["log_upscaler"]:
            state["log_upscaler"] = "xess"
        elif ("layer: dlss upscaling" in low or "dlss: feature made" in low) and not state["log_upscaler"]:
            state["log_upscaler"] = "dlss"
        elif "layer: fsr upscaling" in low and not state["log_upscaler"]:
            state["log_upscaler"] = "fsr"
        elif "layer: dittosr upscaling" in low and not state["log_upscaler"]:
            state["log_upscaler"] = "dittosr"

        # Distinguish DLSS model preset (e.g. preset="K") from game graphics preset.
        if "vx_gpu::dlss" in low or low.startswith("dlss") or " dlss:" in low:
            if match := DLSS_PRESET_KV_RE.search(line):
                state["dlss_preset"] = match.group(1).strip("\"'")
            elif match := DLSS_PRESET_WORD_RE.search(line):
                if not state["dlss_preset"]:
                    state["dlss_preset"] = match.group(1)
        elif "preset=" in low and not state["log_preset"]:
            if match := re.search(r'\bpreset="?([^\s,;"]+)"?', line):
                state["log_preset"] = match.group(1)

        if not state["log_console"]:
            if cm := CONSOLE_ARG_RE.search(line):
                state["log_console"] = cm.group(1).lower()
            elif xm := CONSOLE_XBOX_RE.match(line):
                state["log_console"] = f"series-{xm.group(1).lower()}"
        if not state["log_gi_quality"]:
            if gm := GI_QUALITY_RE.search(line):
                val = gm.group(1).strip()
                if val.lower() != "default":
                    state["log_gi_quality"] = val

        if "dropped per frame:" in low:
            if match := re.search(r"dropped per frame:\s*([\d.]+)", low):
                val = float(match.group(1))
                prev = state["max_dropped"]
                state["max_dropped"] = val if prev is None else max(float(prev), val)

        # VRAM usage/budget peak & alias pool status
        if "card memory, the system's count:" in low:
            if match := CARD_MEM_RE.search(line):
                used_mb, budget_mb = int(match.group(1)), int(match.group(2))
                peak_used = state["vram_peak_used_mb"]
                if peak_used is None or used_mb > int(peak_used):
                    state["vram_peak_used_mb"] = used_mb
                    state["vram_peak_budget_mb"] = budget_mb
        if "alias pool:" in low:
            if match := ALIAS_POOL_RE.search(line):
                members, own_mb, pct, budget_mb, tail = match.groups()
                state["alias_pool_members"] = int(members)
                state["alias_pool_own_mb"] = int(own_mb)
                state["alias_pool_budget_pct"] = int(pct)
                tail_low = tail.strip().lower()
                if tail_low.startswith("not shared"):
                    state["alias_pool_shared"] = False
                    state["alias_pool_shared_mb"] = None
                    state["alias_pool_summary"] = (
                        f"{members} members, {own_mb} MB ({pct}% of {budget_mb} MB budget): not shared"
                    )
                elif sm := ALIAS_SHARED_RE.match(tail.strip()):
                    shared_mb, heaps_n = sm.groups()
                    state["alias_pool_shared"] = True
                    state["alias_pool_shared_mb"] = int(shared_mb)
                    state["alias_pool_summary"] = (
                        f"{members} members, {own_mb} MB own -> shared in {shared_mb} MB ({heaps_n} heap(s))"
                    )
            elif "alias pool: no heap for its host copies" in low and not state["alias_pool_summary"]:
                state["alias_pool_shared"] = False
                state["alias_pool_summary"] = "alias pool: no shared heap created (each member allocated individually)"

        # WDDM moved_out telemetry
        if "moved_out" in low or ("wddm" in low and "moved" in low):
            moved_mb = _parse_wddm_moved_out_mb(line)
            if moved_mb is not None:
                prev_moved = state["wddm_moved_out_mb"]
                state["wddm_moved_out_mb"] = moved_mb if prev_moved is None else max(float(prev_moved), moved_mb)

        # Stuck exposure / white-out warnings
        if _is_exposure_warning_line(line):
            _add_unique(state["exposure_warnings"], line.strip(), limit=20)  # type: ignore[arg-type]

        # Extract REVIVE_* and legacy VICTORYX_* environment lines in run-*.log headers
        if (hdr_env := ENV_KV_RE.search(line)) and line.strip().upper().startswith(
            ("REVIVE_", "VICTORYX_", "SET ", "$ENV:")
        ):
            ek = hdr_env.group(1).strip().upper()
            ev = hdr_env.group(2).strip().strip("\"'")
            state["log_env"][ek] = ev  # type: ignore[index]

        # Cross-fork path & unknown settings.ini key warnings (require filesystem path context)
        if any(
            tok in low
            for tok in (
                "revive_",
                "victoryx_",
                "dlss",
                "xess",
                "fsr",
                "shader replacements",
                "dstorage",
                "settings",
                "cache",
                "data",
            )
        ):
            env_m = ENV_KV_RE.search(line)
            source = env_m.group(1).upper() if env_m else "runtime log"
            _record_cross_fork(
                state["cross_fork_hits"],  # type: ignore[arg-type]
                line,
                source,
                require_path=not bool(env_m),
            )
            check_target = env_m.group(2) if env_m else line
            if not ISOLATED_REVIVE_PATH_RE.search(check_target):
                if sv := SHARED_VX_PATH_RE.search(check_target):
                    _add_unique(state["shared_vx_paths"], _format_shared_vx_path(sv), limit=10)  # type: ignore[arg-type]
        if um := UNKNOWN_SETTINGS_KEY_RE.search(line):
            _add_unique(state["unknown_settings_keys"], um.group(1), limit=50)  # type: ignore[arg-type]

        # Startup advisor lines (do NOT treat "[advisor] ... can cause 0x887A0005" as a D3D12 error!)
        if "[advisor]" in low:
            if hm := ADVISOR_NV_HEAP_RE.search(line):
                _add_unique(
                    state["advisor_warnings"],  # type: ignore[arg-type]
                    _format_nv_heap_advisor(int(hm.group(1))),
                    limit=20,
                )
            elif "fix once from an administrator powershell" in low:
                pass
            else:
                _add_unique(state["advisor_warnings"], line.strip(), limit=20)  # type: ignore[arg-type]
            continue

        # PSO wait stalls
        is_pso_wait = (
            "waited for its pipeline" in low
            or "pipeline wait:" in low
            or "still waiting for it" in low
            or ("waited" in low and ("pipeline" in low or "pso=" in low))
        )
        if is_pso_wait:
            ms_val = 0.0
            if match := PSO_WAIT_MS_RE.search(line):
                ms_val = float(match.group(1))
            elif match := PSO_WAIT_S_RE.search(line):
                ms_val = float(match.group(1)) * 1000.0
            pso.count += 1
            pso.total_ms = round(pso.total_ms + ms_val, 3)
            pso.max_ms = round(max(pso.max_ms, ms_val), 3)
            if match := PSO_KEY_RE.search(line):
                for h in _extract_hashes(match.group(1), allow_bare_digits=True):
                    _add_unique(pso.hashes, h)
            if match := SHADERS_FIELD_RE.search(line):
                for h in _extract_hashes(match.group(1), allow_bare_digits=True):
                    _add_unique(pso.hashes, h)
            for h in _extract_hashes(line):
                if re.search(rf"\b{re.escape(h)}\b", line, re.IGNORECASE):
                    _add_unique(pso.hashes, h)

        # Shader replacement refused
        if "shader replacement refused" in low:
            state["refused_count"] = int(state["refused_count"]) + 1
            _add_unique(refused, line.strip(), limit=20)

        # D3D12 errors & Device Removed
        for code_match in DEVICE_REMOVED_CODE_RE.finditer(line):
            _add_unique(dev_codes, f"0x{code_match.group(1).upper()}")
        if match := EXIT_CODE_RE.fullmatch(line.strip()):
            num = int(match.group(1))
            if num != 0 and -(2**31) <= num < 2**32:
                code_hex = f"0x{num & 0xFFFFFFFF:08X}"
                if code_hex in ("0x887A0005", "0x887A0006", "0x887A0007", "0x887A0020"):
                    _add_unique(dev_codes, code_hex)
        is_d3d_error = (
            "device removed:" in low
            or "device removal:" in low
            or "host gpu failure" in low
            or "d3d12 error" in low
            or "d3d12createdevice failed" in low
            or "dxgi_error_device_" in low
            or "command recording failed" in low
            or "aftermath: the card driver's dump" in low
            or bool(DEVICE_REMOVED_CODE_RE.search(line))
        )
        if is_d3d_error:
            state["d3d12_error_count"] = int(state["d3d12_error_count"]) + 1
            _add_unique(d3d12_errors, line.strip(), limit=20)


def ingest_zip(path: Path) -> IngestRecord:
    """Parse one `revive-runtime zip-logs` archive into a structured IngestRecord."""
    settings_ini: dict[str, str] = {}
    options_ini: dict[str, str] = {}
    launcher_toml: dict[str, str] = {}
    about_texts: list[str] = []
    run_logs: list[tuple[str, bytes, list[str]]] = []
    other_logs: list[tuple[str, bytes, list[str]]] = []

    with zipfile.ZipFile(path) as archive:
        remaining = MAX_ZIP_SCAN_BYTES
        for info in sorted(archive.infolist(), key=lambda i: (i.date_time, i.filename.replace("\\", "/").lower())):
            if info.is_dir():
                continue
            if info.file_size > remaining:
                raise ValueError(f"{path.name}: report exceeds scan limit")
            remaining -= info.file_size
            norm = info.filename.replace("\\", "/").lstrip("/")
            low = norm.lower()
            base = low.rsplit("/", 1)[-1]
            with archive.open(info) as stream:
                raw = stream.read(MAX_ZIP_SCAN_BYTES)
            text = decode_text(raw)
            if base == "settings.ini":
                settings_ini.update(parse_ini_text(text))
            elif base == "options.ini":
                options_ini.update(parse_ini_text(text))
            elif base == "launcher.toml":
                launcher_toml.update(parse_toml_flat(text))
            elif base == "about.txt":
                about_texts.append(text)
            elif base.endswith(".log"):
                lines = text.splitlines()
                if low.startswith(("logs/", "bin/logs/")) and base != "crashes.log":
                    run_logs.append((norm, raw, lines))
                else:
                    other_logs.append((norm, raw, lines))

    if not run_logs and not other_logs:
        raise ValueError(f"{path.name}: no .log entries found in archive")

    about_info = _parse_about_txt("\n".join(about_texts)) if about_texts else {
        "gpus": [],
        "env": {},
        "console_mode": "",
        "advisor_warnings": [],
        "cross_fork_hits": {},
        "shared_vx_paths": [],
    }

    cfg = _extract_config_fields(settings_ini, options_ini)
    state: dict[str, object] = {
        "adapter": "",
        "vendor_id": None,
        "vendor_hint": "",
        "driver_version": "",
        "log_resolution": "",
        "log_upscaler": "",
        "log_preset": "",
        "dlss_preset": "",
        "log_console": "",
        "log_gi_quality": "",
        "max_dropped": None,
        "pso": PsoWaitSummary(),
        "refused_count": 0,
        "refused": [],
        "dev_codes": [],
        "d3d12_error_count": 0,
        "d3d12_errors": [],
        "vram_peak_used_mb": None,
        "vram_peak_budget_mb": None,
        "alias_pool_members": None,
        "alias_pool_own_mb": None,
        "alias_pool_budget_pct": None,
        "alias_pool_shared": None,
        "alias_pool_shared_mb": None,
        "alias_pool_summary": "",
        "wddm_moved_out_mb": None,
        "exposure_warnings": [],
        "advisor_warnings": list(about_info["advisor_warnings"]),  # type: ignore[arg-type]
        "cross_fork_hits": {},
        "shared_vx_paths": list(about_info["shared_vx_paths"]),  # type: ignore[arg-type]
        "unknown_settings_keys": [],
        "log_env": {},
    }
    _merge_cross_fork(state["cross_fork_hits"], about_info["cross_fork_hits"])  # type: ignore[arg-type]

    for _, _, lines in [*run_logs, *other_logs]:
        _scan_log_metadata_and_events(lines, state)

    # Check launcher.toml for cross-fork DLL dirs too.
    for key, val in launcher_toml.items():
        if val and (key.endswith("_dir") or "path" in key or "cache" in key or "data" in key):
            _record_cross_fork(state["cross_fork_hits"], val, f"launcher.toml:{key}")  # type: ignore[arg-type]
            if not ISOLATED_REVIVE_PATH_RE.search(val):
                if sv := SHARED_VX_PATH_RE.search(val):
                    _add_unique(state["shared_vx_paths"], _format_shared_vx_path(sv), limit=10)  # type: ignore[arg-type]

    # Extract stalled DRED mid-list breadcrumbs newest run first.
    dred_stalled: list[str] = []
    for name, _, lines in [*reversed(run_logs), *other_logs]:
        for entry in _extract_dred_stalled_for_log(name, lines):
            _add_unique(dred_stalled, entry, limit=20)

    # Pick the latest run log that carries performance data, else the latest run log.
    chosen_perf: dict[str, float | int | None] | None = None
    source_log = run_logs[-1][0] if run_logs else other_logs[-1][0]
    exit_status = "no exit recorded"
    if run_logs:
        exit_status = classify_run_log(io.BytesIO(run_logs[-1][1]))
        for name, raw_bytes, lines in reversed(run_logs):
            bench = _parse_bench_spots(lines)
            if bench is not None:
                chosen_perf = bench
                source_log = name
                exit_status = classify_run_log(io.BytesIO(raw_bytes))
                break
            win = _parse_window_perf(lines)
            if win is not None:
                chosen_perf = win
                source_log = name
                exit_status = classify_run_log(io.BytesIO(raw_bytes))
                break

    about_gpu = _match_about_gpu(about_info["gpus"], str(state["adapter"]))  # type: ignore[arg-type]
    adapter = str(state["adapter"]) or (str(about_gpu["name"]) if about_gpu and about_gpu.get("name") else "") or "Unknown"
    vendor_id = state["vendor_id"] or (about_gpu.get("vendor_id") if about_gpu else None)
    driver_version = str(state["driver_version"]) or (
        str(about_gpu["driver"]) if about_gpu and about_gpu.get("driver") else ""
    ) or "n/a"

    console_mode = (
        str(about_info["console_mode"])
        or launcher_toml.get("console", "").strip().lower()
        or str(state["log_console"])
    )
    gi_quality = settings_ini.get("global_illumination_quality", "").strip()
    if gi_quality.lower() == "default":
        gi_quality = ""
    if not gi_quality:
        gi_quality = str(state["log_gi_quality"])

    preset = cfg["preset"] or str(state["log_preset"])
    if not preset:
        if console_mode and gi_quality:
            preset = f"{console_mode} (gi={gi_quality})"
        elif console_mode:
            preset = console_mode
        elif gi_quality:
            preset = f"gi={gi_quality}"
        else:
            preset = "default"

    merged_env: dict[str, str] = {
        **state["log_env"],  # type: ignore[dict-item]
        **about_info["env"],  # type: ignore[dict-item]
    }
    env_resolution = (
        _env_lookup(merged_env, "NATIVE_OUTPUT")
        or _env_lookup(merged_env, "NATIVE_SIZE")
        or _env_lookup(merged_env, "RESOLUTION")
    )
    env_up = _env_lookup(merged_env, "UPSCALER")
    env_up_scale = _env_lookup(merged_env, "UPSCALER_SCALE")
    env_upscaler = f"{env_up} ({env_up_scale})" if env_up and env_up_scale else env_up
    env_fg = _env_lookup(merged_env, "FRAME_GENERATION")
    env_fg_gen = _env_lookup(merged_env, "FRAME_GENERATOR")
    env_fg_state = (
        "off"
        if env_fg.lower() in ("0", "off")
        else (f"{env_fg} ({env_fg_gen})" if env_fg and env_fg_gen else env_fg)
    )

    dlss_preset = str(state["dlss_preset"]) or _env_lookup(merged_env, "DLSS_PRESET")
    upscaler = cfg["upscaler"] or env_upscaler or str(state["log_upscaler"]) or "default"
    if dlss_preset and upscaler.lower().startswith("dlss") and f"preset {dlss_preset}".lower() not in upscaler.lower():
        if upscaler.endswith(")"):
            upscaler = f"{upscaler[:-1]}, preset {dlss_preset})"
        else:
            upscaler = f"{upscaler} (preset {dlss_preset})"

    vendor = infer_vendor(
        adapter,
        vendor_id,  # type: ignore[arg-type]
        f"{state['vendor_hint']} {upscaler} {state['log_upscaler']}",
    )
    dropped = None
    if chosen_perf and "dropped_per_frame" in chosen_perf:
        dropped = chosen_perf["dropped_per_frame"]  # type: ignore[assignment]
    if dropped is None and state["max_dropped"] is not None:
        dropped = float(state["max_dropped"])  # type: ignore[arg-type]

    cross_fork_warnings: list[str] = []
    cross_fork_hits: dict[str, list[str]] = state["cross_fork_hits"]  # type: ignore[assignment]
    unknown_keys: list[str] = state["unknown_settings_keys"]  # type: ignore[assignment]
    shared_vx_paths: list[str] = state["shared_vx_paths"]  # type: ignore[assignment]
    if cross_fork_hits:
        formatted = [
            f"{tok} ({', '.join(srcs)})" if srcs else tok
            for tok, srcs in cross_fork_hits.items()
        ]
        cross_fork_warnings.append(f"Cross-fork DLL/model path: {', '.join(formatted)}")
    if unknown_keys:
        preview = ", ".join(unknown_keys[:6]) + (", ..." if len(unknown_keys) > 6 else "")
        cross_fork_warnings.append(f"Foreign settings.ini keys ignored ({len(unknown_keys)}): {preview}")
    if shared_vx_paths and (cross_fork_hits or unknown_keys):
        cross_fork_warnings.append(
            f"Shared {' & '.join(shared_vx_paths)} with cross-fork paths/settings (stale pipeline cache risk)"
        )
    elif shared_vx_paths:
        cross_fork_warnings.append(
            f"Shared legacy {' & '.join(shared_vx_paths)} path (not isolated under %LOCALAPPDATA%\\ReVIve)"
        )

    pso: PsoWaitSummary = state["pso"]  # type: ignore[assignment]
    return IngestRecord(
        bundle=path.name,
        vendor=vendor,
        adapter=adapter,
        driver_version=driver_version,
        resolution=cfg["resolution"] or env_resolution or str(state["log_resolution"]) or "default",
        preset=preset,
        upscaler=upscaler,
        fg_state=cfg["fg_state"] or env_fg_state or "off",
        avg_fps=chosen_perf.get("avg_fps") if chosen_perf else None,  # type: ignore[arg-type]
        low1_fps=chosen_perf.get("low1_fps") if chosen_perf else None,  # type: ignore[arg-type]
        low01_fps=chosen_perf.get("low01_fps") if chosen_perf else None,  # type: ignore[arg-type]
        p50_ms=chosen_perf.get("p50_ms") if chosen_perf else None,  # type: ignore[arg-type]
        p95_ms=chosen_perf.get("p95_ms") if chosen_perf else None,  # type: ignore[arg-type]
        p99_ms=chosen_perf.get("p99_ms") if chosen_perf else None,  # type: ignore[arg-type]
        max_ms=chosen_perf.get("max_ms") if chosen_perf else None,  # type: ignore[arg-type]
        dropped_per_frame=dropped,  # type: ignore[arg-type]
        pso_wait_count=pso.count,
        pso_wait_total_ms=pso.total_ms,
        pso_wait_max_ms=pso.max_ms,
        pso_wait_hashes=pso.hashes,
        vram_peak_used_mb=state["vram_peak_used_mb"],  # type: ignore[arg-type]
        vram_peak_budget_mb=state["vram_peak_budget_mb"],  # type: ignore[arg-type]
        shader_replace_refused_count=int(state["refused_count"]),
        shader_replace_refused_details=state["refused"],  # type: ignore[arg-type]
        device_removed_codes=state["dev_codes"],  # type: ignore[arg-type]
        d3d12_error_count=int(state["d3d12_error_count"]),
        d3d12_errors=state["d3d12_errors"],  # type: ignore[arg-type]
        exit_status=exit_status,
        source_log=source_log,
        frames=int(chosen_perf.get("frames") or 0) if chosen_perf else 0,
        console_mode=console_mode,
        dlss_preset=dlss_preset,
        alias_pool_members=state["alias_pool_members"],  # type: ignore[arg-type]
        alias_pool_own_mb=state["alias_pool_own_mb"],  # type: ignore[arg-type]
        alias_pool_budget_pct=state["alias_pool_budget_pct"],  # type: ignore[arg-type]
        alias_pool_shared=state["alias_pool_shared"],  # type: ignore[arg-type]
        alias_pool_shared_mb=state["alias_pool_shared_mb"],  # type: ignore[arg-type]
        alias_pool_summary=str(state["alias_pool_summary"]),
        dred_stalled_breadcrumbs=dred_stalled,
        advisor_warnings=state["advisor_warnings"],  # type: ignore[arg-type]
        cross_fork_warnings=cross_fork_warnings,
        wddm_moved_out_mb=state["wddm_moved_out_mb"],  # type: ignore[arg-type]
        exposure_warnings=state["exposure_warnings"],  # type: ignore[arg-type]
    )


def collect_zip_paths(sources: list[Path]) -> list[Path]:
    found: dict[Path, Path] = {}
    for src in sources:
        if src.is_dir():
            for p in sorted(src.rglob("*")):
                if p.is_file() and p.suffix.lower() == ".zip":
                    found.setdefault(p.resolve(), p)
        elif src.is_file():
            if src.suffix.lower() != ".zip":
                raise ValueError(f"{src}: expected a .zip archive or directory")
            found.setdefault(src.resolve(), src)
        else:
            raise ValueError(f"{src}: path does not exist")
    return sorted(found.values(), key=lambda p: p.name.lower())


def group_by_vendor(records: list[IngestRecord]) -> dict[str, list[IngestRecord]]:
    grouped: dict[str, list[IngestRecord]] = {}
    order = {v: i for i, v in enumerate(VENDOR_ORDER)}
    for rec in sorted(records, key=lambda r: (order.get(r.vendor, 99), r.bundle.lower())):
        grouped.setdefault(rec.vendor, []).append(rec)
    return grouped


def _fmt_num(val: float | int | None, fmt: str = "{:.2f}") -> str:
    if val is None:
        return "n/a"
    return fmt.format(val)


def _truncate_snippet(text: str, limit: int = 320) -> str:
    if len(text) <= limit:
        return text
    return text[: limit - 3] + "..."


def render_ingest_markdown(records: list[IngestRecord]) -> str:
    grouped = group_by_vendor(records)
    lines: list[str] = ["# ReVIve Tester Log Ingest Summary", ""]
    lines.append(
        f"Bundles scanned: **{len(records)}** across **{len(grouped)}** vendor(s) "
        f"({', '.join(f'{v}: {len(rs)}' for v, rs in grouped.items())})."
    )
    lines.append("")

    for vendor, rows in grouped.items():
        lines.append(f"## {vendor} ({len(rows)})")
        lines.append("")
        lines.append(
            "| Bundle | Adapter | Driver | Res | Preset | Upscaler | FG | Avg FPS | 1% Low | 0.1% Low | "
            "p50 ms | p95 ms | p99 ms | Max ms | Dropped | PSO Waits | VRAM Peak | Refused | Device Removed / Errors |"
        )
        lines.append(
            "| :--- | :--- | :--- | :--- | :--- | :--- | :--- | ---: | ---: | ---: | "
            "---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- |"
        )
        for r in rows:
            pso_text = f"{r.pso_wait_count} ({r.pso_wait_max_ms:.1f} ms)" if r.pso_wait_count else "0"
            vram_text = (
                f"{r.vram_peak_used_mb}/{r.vram_peak_budget_mb} MB"
                if r.vram_peak_used_mb is not None and r.vram_peak_budget_mb is not None
                else "n/a"
            )
            if r.alias_pool_own_mb is not None and r.alias_pool_shared is False:
                vram_text += f" (alias {r.alias_pool_own_mb} MB not shared)"
            elif r.alias_pool_shared_mb is not None and r.alias_pool_shared is True:
                vram_text += f" (alias {r.alias_pool_shared_mb} MB shared)"
            if r.wddm_moved_out_mb is not None and r.wddm_moved_out_mb > 0:
                vram_text += f" [moved_out {r.wddm_moved_out_mb:g} MiB]"
            err_text = ", ".join(r.device_removed_codes) if r.device_removed_codes else (
                f"{r.d3d12_error_count} error(s)" if r.d3d12_error_count else "ok"
            )
            lines.append(
                f"| {r.bundle} | {r.adapter} | {r.driver_version} | {r.resolution} | {r.preset} | "
                f"{r.upscaler} | {r.fg_state} | {_fmt_num(r.avg_fps)} | {_fmt_num(r.low1_fps)} | "
                f"{_fmt_num(r.low01_fps)} | {_fmt_num(r.p50_ms, '{:.3f}')} | {_fmt_num(r.p95_ms, '{:.3f}')} | "
                f"{_fmt_num(r.p99_ms, '{:.3f}')} | {_fmt_num(r.max_ms, '{:.3f}')} | "
                f"{_fmt_num(r.dropped_per_frame, '{:g}')} | {pso_text} | {vram_text} | "
                f"{r.shader_replace_refused_count} | {err_text} |"
            )
        lines.append("")

        details: list[str] = []
        for r in rows:
            if r.advisor_warnings:
                details.append(
                    f"- **{r.bundle}** Advisor: " + "; ".join(f"`{w}`" for w in r.advisor_warnings)
                )
            if r.cross_fork_warnings:
                details.append(
                    f"- **{r.bundle}** Cross-fork / cache warnings: " + "; ".join(f"`{w}`" for w in r.cross_fork_warnings)
                )
            if r.alias_pool_summary:
                details.append(f"- **{r.bundle}** Alias pool: `{r.alias_pool_summary}`")
            if r.wddm_moved_out_mb is not None and r.wddm_moved_out_mb > 0:
                details.append(f"- **{r.bundle}** WDDM moved_out peak: `{r.wddm_moved_out_mb:g} MiB`")
            if r.exposure_warnings:
                details.append(
                    f"- **{r.bundle}** Exposure / white-out warnings ({len(r.exposure_warnings)}): "
                    + "; ".join(f"`{_truncate_snippet(e)}`" for e in r.exposure_warnings[:5])
                )
            if r.dred_stalled_breadcrumbs:
                details.append(
                    f"- **{r.bundle}** DRED stalled mid-list breadcrumb(s): "
                    + "; ".join(f"`{b}`" for b in r.dred_stalled_breadcrumbs[:5])
                )
            if r.pso_wait_hashes:
                details.append(f"- **{r.bundle}** PSO wait hashes: `{', '.join(r.pso_wait_hashes)}`")
            if r.shader_replace_refused_details:
                details.append(
                    f"- **{r.bundle}** shader replacement refused ({r.shader_replace_refused_count}): "
                    + "; ".join(f"`{_truncate_snippet(d)}`" for d in r.shader_replace_refused_details[:5])
                )
            if r.d3d12_errors or r.device_removed_codes:
                details.append(
                    f"- **{r.bundle}** exit `{r.exit_status}` | errors ({r.d3d12_error_count}): "
                    + "; ".join(f"`{_truncate_snippet(e)}`" for e in r.d3d12_errors[:5])
                )
        if details:
            lines.append(f"### {vendor} Diagnostics")
            lines.extend(details)
            lines.append("")

    return "\n".join(lines).rstrip() + "\n"


def write_ingest_csv(path: Path, records: list[IngestRecord]) -> None:
    grouped = group_by_vendor(records)
    ordered = [r for rows in grouped.values() for r in rows]
    fieldnames = [
        "vendor",
        "bundle",
        "adapter",
        "driver_version",
        "resolution",
        "preset",
        "console_mode",
        "upscaler",
        "dlss_preset",
        "fg_state",
        "frames",
        "avg_fps",
        "low1_fps",
        "low01_fps",
        "p50_ms",
        "p95_ms",
        "p99_ms",
        "max_ms",
        "dropped_per_frame",
        "pso_wait_count",
        "pso_wait_total_ms",
        "pso_wait_max_ms",
        "pso_wait_hashes",
        "vram_peak_used_mb",
        "vram_peak_budget_mb",
        "alias_pool_members",
        "alias_pool_own_mb",
        "alias_pool_budget_pct",
        "alias_pool_shared",
        "alias_pool_shared_mb",
        "alias_pool_summary",
        "wddm_moved_out_mb",
        "shader_replace_refused_count",
        "shader_replace_refused_details",
        "device_removed_codes",
        "d3d12_error_count",
        "d3d12_errors",
        "dred_stalled_breadcrumbs",
        "advisor_warnings",
        "cross_fork_warnings",
        "exposure_warnings",
        "exit_status",
        "source_log",
    ]
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", newline="", encoding="utf-8") as dest:
        writer = csv.DictWriter(dest, fieldnames=fieldnames, lineterminator="\n")
        writer.writeheader()
        for r in ordered:
            row = asdict(r)
            for list_key in (
                "pso_wait_hashes",
                "shader_replace_refused_details",
                "device_removed_codes",
                "d3d12_errors",
                "dred_stalled_breadcrumbs",
                "advisor_warnings",
                "cross_fork_warnings",
                "exposure_warnings",
            ):
                row[list_key] = "; ".join(row[list_key])
            writer.writerow({k: row[k] for k in fieldnames})


def write_ingest_json(path: Path, records: list[IngestRecord]) -> None:
    grouped = group_by_vendor(records)
    payload = {
        "bundle_count": len(records),
        "vendors": {
            vendor: {
                "count": len(rows),
                "device_removed_bundles": sum(1 for r in rows if r.device_removed_codes),
                "pso_wait_bundles": sum(1 for r in rows if r.pso_wait_count > 0),
                "reports": [asdict(r) for r in rows],
            }
            for vendor, rows in grouped.items()
        },
    }
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(payload, indent=2, allow_nan=False) + "\n", encoding="utf-8")


# --- Carbon V4 A/B Regression Gate ---


def _opt_float(row: dict[str, str], *keys: str) -> float | None:
    for key in keys:
        raw = row.get(key)
        if raw is not None and raw.strip() != "":
            val = float(raw)
            if not math.isfinite(val):
                raise ValueError(f"non-finite value for {key}: {raw!r}")
            return val
    return None


def summarize_gate_csv(path: Path) -> dict[str, float | int | None]:
    """Summarize a `frame_report.py` CSV, a `tester_ingest.py` / `spots.py` CSV, or a raw `REVIVE_BENCH_CSV` / `VICTORYX_BENCH_CSV`."""
    with path.open(encoding="utf-8-sig", newline="") as src:
        rows = list(csv.DictReader(src))
    if not rows:
        raise ValueError(f"{path}: CSV has no data rows")

    headers = set(rows[0].keys())
    is_frame_report = "p50" in headers and "ms" in headers
    is_summary = "p50_ms" in headers
    is_raw_bench = "frame_ms" in headers and "segment" in headers

    if not is_frame_report and not is_summary and not is_raw_bench:
        raise ValueError(
            f"{path}: unrecognized CSV schema (expected `p50`+`ms`, `p50_ms`, or raw `frame_ms`+`segment`)"
        )

    if is_raw_bench:
        measured = [r for r in rows if (r.get("segment") or "").strip().lower() != "free"]
        active_rows = measured if measured else rows
        ms_vals = sorted(
            v for r in active_rows if (v := _opt_float(r, "frame_ms")) is not None and v > 0
        )
        if not ms_vals:
            raise ValueError(f"{path}: no positive frame_ms rows found")
        n = len(ms_vals)
        avg_ms = sum(ms_vals) / n
        avg_fps = 1000.0 / avg_ms
        tail_count = max(1, math.ceil(n / 100))
        low1_ms = sum(ms_vals[-tail_count:]) / tail_count
        low1_fps = 1000.0 / low1_ms
        p50_ms = ms_vals[n // 2]
        p95_ms = ms_vals[max(0, math.ceil(0.95 * n) - 1)]
        p99_ms = ms_vals[max(0, math.ceil(0.99 * n) - 1)]
        max_ms = ms_vals[-1]
        dropped_vals = [
            _opt_float(r, "dropped_draws", "dropped") for r in active_rows
        ]
        dropped_present = [d for d in dropped_vals if d is not None]
        dropped = max(dropped_present) if dropped_present else 0.0
        return {
            "frames": n,
            "avg_fps": round(avg_fps, 2),
            "low1_fps": round(low1_fps, 2),
            "low1_ms": round(low1_ms, 3),
            "p50_ms": round(p50_ms, 3),
            "p95_ms": round(p95_ms, 3),
            "p99_ms": round(p99_ms, 3),
            "max_ms": round(max_ms, 3),
            "dropped": round(dropped, 4),
        }

    def weighted_avg(key: str) -> float | None:
        pairs: list[tuple[float, float]] = []
        for r in rows:
            val = _opt_float(r, key)
            if val is not None:
                w = _opt_float(r, "frames") or 1.0
                pairs.append((val, w))
        if not pairs:
            return None
        return sum(v * w for v, w in pairs) / sum(w for _, w in pairs)

    def weighted_harmonic_fps(key: str) -> float | None:
        pairs: list[tuple[float, float]] = []
        for r in rows:
            val = _opt_float(r, key)
            if val is not None and val > 0:
                w = _opt_float(r, "frames") or 1.0
                pairs.append((val, w))
        if not pairs:
            return None
        return sum(w for _, w in pairs) / sum(w / v for v, w in pairs)

    frames = int(sum(_opt_float(r, "frames") or 0.0 for r in rows))

    if is_frame_report:
        avg_ms = weighted_avg("ms")
        avg_fps = (1000.0 / avg_ms) if avg_ms and avg_ms > 0 else None
        p50_ms = weighted_avg("p50")
        p95_ms = weighted_avg("p95")
        p99_ms = weighted_avg("p99")
        worst_vals = [v for r in rows if (v := _opt_float(r, "worst")) is not None]
        max_ms = max(worst_vals) if worst_vals else None
        low1_fps = (1000.0 / p99_ms) if p99_ms and p99_ms > 0 else None
        dropped_vals = [_opt_float(r, "dropped") for r in rows]
        dropped_present = [d for d in dropped_vals if d is not None]
        dropped = max(dropped_present) if dropped_present else 0.0
    else:
        p50_ms = weighted_avg("p50_ms")
        p95_ms = weighted_avg("p95_ms")
        p99_ms = weighted_avg("p99_ms")
        max_vals = [v for r in rows if (v := _opt_float(r, "max_ms")) is not None]
        max_ms = max(max_vals) if max_vals else None
        avg_fps = weighted_harmonic_fps("avg_fps")
        low1_fps = weighted_harmonic_fps("low1_fps")
        if low1_fps is None and p99_ms and p99_ms > 0:
            low1_fps = 1000.0 / p99_ms
        dropped_vals = [
            _opt_float(r, "dropped_per_frame", "dropped", "dropped_total") for r in rows
        ]
        dropped_present = [d for d in dropped_vals if d is not None]
        dropped = max(dropped_present) if dropped_present else 0.0

    if p50_ms is None:
        raise ValueError(f"{path}: no valid p50 frame-time rows found")
    low1_ms = (1000.0 / low1_fps) if low1_fps and low1_fps > 0 else p99_ms
    return {
        "frames": frames,
        "avg_fps": round(avg_fps, 2) if avg_fps is not None else None,
        "low1_fps": round(low1_fps, 2) if low1_fps is not None else None,
        "low1_ms": round(low1_ms, 3) if low1_ms is not None else None,
        "p50_ms": round(p50_ms, 3) if p50_ms is not None else None,
        "p95_ms": round(p95_ms, 3) if p95_ms is not None else None,
        "p99_ms": round(p99_ms, 3) if p99_ms is not None else None,
        "max_ms": round(max_ms, 3) if max_ms is not None else None,
        "dropped": round(dropped, 4),
    }


def _is_between_lists_zone(name: str) -> bool:
    low = name.strip().lower()
    return low == "between lists" or low.startswith(("between lists ", "between lists:"))


def _is_upscaler_zone(name: str) -> bool:
    low = name.strip().lower()
    return (
        "upscale:" in low
        or "upscaler" in low
        or "dlss ray reconstruction" in low
        or low.startswith(("layer: fsr", "layer: dlss", "layer: xess", "layer: dittosr"))
    )


def _active_gpu_ms(zones: dict[str, float]) -> float:
    return sum(ms for name, ms in zones.items() if not _is_between_lists_zone(name))


def _sum_between_lists_non_overlapping(zones: dict[str, float]) -> float:
    """Sum `between lists*` zones per queue without double-counting parents and sub-zones."""
    by_queue: dict[str, dict[str, float]] = {}
    for name, ms in zones.items():
        if not _is_between_lists_zone(name):
            continue
        suffix = " (compute queue)" if name.endswith(" (compute queue)") else ""
        base = name[: -len(suffix)].strip().lower() if suffix else name.strip().lower()
        by_queue.setdefault(suffix, {})[base] = by_queue.setdefault(suffix, {}).get(base, 0.0) + ms

    total = 0.0
    for qzones in by_queue.values():
        if "between lists" in qzones:
            total += qzones["between lists"]
            continue
        direct_keys = (
            "between lists: lists of one submission",
            "between lists: a submission not yet sent",
            "between lists: when a submission was sent not read",
        )
        added = False
        for dk in direct_keys:
            if dk in qzones:
                total += qzones[dk]
                added = True
        sent_parent = "between lists: a submission sent and not begun"
        if sent_parent in qzones:
            total += qzones[sent_parent]
            added = True
        else:
            for k, v in qzones.items():
                if k.startswith("between lists: a submission sent and not begun,"):
                    total += v
                    added = True
        if not added:
            total += sum(qzones.values())
    return total


def _sum_non_overlapping_card_ms(zones: dict[str, float]) -> float:
    """Total GPU ms across active leaf zones plus non-overlapping `between lists` per queue."""
    return _active_gpu_ms(zones) + _sum_between_lists_non_overlapping(zones)


def _is_gameplay_card_block(zones: dict[str, float]) -> bool:
    return _active_gpu_ms(zones) >= 2.0 or any(_is_upscaler_zone(name) for name in zones)


def _is_menu_idle_card_block(zones: dict[str, float]) -> bool:
    if _is_gameplay_card_block(zones):
        return False
    between_ms = _sum_between_lists_non_overlapping(zones)
    active_ms = _active_gpu_ms(zones)
    return between_ms >= 5.0 or (between_ms > 2.0 and between_ms >= 4.0 * max(active_ms, 0.05))


def _parse_card_time_blocks(path: Path) -> list[tuple[float, dict[str, float]]]:
    blocks: list[tuple[float, dict[str, float]]] = []
    current_weight = 1.0
    current_zones: dict[str, float] | None = None

    with path.open(encoding="utf-8-sig", errors="replace") as src:
        for lineno, raw in enumerate(src, 1):
            line = raw.rstrip("\r\n")
            if not line.strip():
                continue
            if line.startswith("#"):
                if match := CARD_REPORT_RE.match(line):
                    if current_zones:
                        blocks.append((current_weight, current_zones))
                    w = float(match.group(1))
                    current_weight = w if w > 0 else 1.0
                    current_zones = {}
                continue
            parts = line.split("\t")
            if len(parts) < 4:
                raise ValueError(f"{path}:{lineno}: expected 4 tab-separated columns in card-times.tsv")
            ms = float(parts[0])
            name = parts[3].strip()
            if current_zones is None:
                current_zones = {}
            current_zones[name] = current_zones.get(name, 0.0) + ms

    if current_zones:
        blocks.append((current_weight, current_zones))
    if not blocks:
        raise ValueError(f"{path}: no card-times.tsv rows found")
    return blocks


def parse_card_times_tsv(path: Path, gameplay_only: bool = True) -> dict[str, float]:
    """Parse `REVIVE_CARD_TIMES_FILE` (`card-times.tsv`) into frame-weighted ms per zone/shader.

    When `gameplay_only` is True, menu/loading report blocks whose active GPU work is
    below the gameplay threshold are filtered out (falling back to all blocks only on
    tiny synthetic fixtures that contain no explicit menu-idle blocks).
    """
    blocks = _parse_card_time_blocks(path)
    if gameplay_only:
        selected = [(w, z) for w, z in blocks if _is_gameplay_card_block(z)]
        if not selected:
            if any(_is_menu_idle_card_block(z) for _, z in blocks):
                selected = [(w, z) for w, z in blocks if not _is_menu_idle_card_block(z)]
            else:
                selected = blocks
    else:
        selected = blocks

    if not selected:
        return {}
    total_weight = sum(w for w, _ in selected)
    totals: dict[str, float] = {}
    for w, zones in selected:
        for name, ms in zones.items():
            totals[name] = totals.get(name, 0.0) + ms * w
    return {name: round(totals[name] / total_weight, 5) for name in totals}


def diff_card_times(
    baseline: dict[str, float],
    candidate: dict[str, float],
    *,
    top_n: int = 10,
    gameplay_only: bool | None = None,
) -> dict[str, object]:
    diffs: list[dict[str, object]] = []
    for name in sorted(set(baseline) | set(candidate)):
        b_ms = baseline.get(name, 0.0)
        c_ms = candidate.get(name, 0.0)
        delta_ms = round(c_ms - b_ms, 5)
        pct = round((delta_ms / b_ms) * 100.0, 2) if b_ms > 0 else None
        diffs.append(
            {
                "name": name,
                "baseline_ms": round(b_ms, 5),
                "candidate_ms": round(c_ms, 5),
                "delta_ms": delta_ms,
                "pct_change": pct,
            }
        )
    improved = sorted((d for d in diffs if float(d["delta_ms"]) < -1e-6), key=lambda d: float(d["delta_ms"]))[:top_n]
    regressed = sorted(
        (d for d in diffs if float(d["delta_ms"]) > 1e-6), key=lambda d: float(d["delta_ms"]), reverse=True
    )[:top_n]
    base_total = round(_sum_non_overlapping_card_ms(baseline), 4)
    cand_total = round(_sum_non_overlapping_card_ms(candidate), 4)
    base_active = round(_active_gpu_ms(baseline), 4)
    cand_active = round(_active_gpu_ms(candidate), 4)
    out: dict[str, object] = {
        "zone_count": len(diffs),
        "baseline_total_ms": base_total,
        "candidate_total_ms": cand_total,
        "delta_total_ms": round(cand_total - base_total, 4),
        "baseline_active_ms": base_active,
        "candidate_active_ms": cand_active,
        "delta_active_ms": round(cand_active - base_active, 4),
        "top_improved": improved,
        "top_regressed": regressed,
    }
    if gameplay_only is not None:
        out["gameplay_only"] = gameplay_only
    return out


def evaluate_gate(
    baseline: dict[str, float | int | None],
    candidate: dict[str, float | int | None],
    *,
    max_ms_regression: float = 0.25,
    approve_p50: bool = False,
    approve_low1: bool = False,
    card_diff: dict[str, object] | None = None,
) -> dict[str, object]:
    checks: list[dict[str, object]] = []

    cand_dropped = float(candidate["dropped"] or 0.0)
    dropped_pass = cand_dropped == 0.0
    checks.append(
        {
            "check": "dropped == 0",
            "baseline": baseline["dropped"],
            "candidate": candidate["dropped"],
            "delta": round(cand_dropped - float(baseline["dropped"] or 0.0), 4),
            "limit": "0",
            "status": "PASS" if dropped_pass else "FAIL",
        }
    )

    def ms_check(label: str, key: str, approved: bool) -> None:
        b_val = baseline.get(key)
        c_val = candidate.get(key)
        if b_val is None or c_val is None:
            checks.append(
                {
                    "check": label,
                    "baseline": b_val,
                    "candidate": c_val,
                    "delta": None,
                    "limit": f"+{max_ms_regression:.3f} ms",
                    "status": "SKIP (n/a)",
                }
            )
            return
        delta = round(float(c_val) - float(b_val), 3)
        within = delta <= max_ms_regression + 1e-9
        status = "PASS" if within else ("APPROVED" if approved else "FAIL")
        checks.append(
            {
                "check": label,
                "baseline": round(float(b_val), 3),
                "candidate": round(float(c_val), 3),
                "delta": delta,
                "limit": f"+{max_ms_regression:.3f} ms",
                "status": status,
            }
        )

    ms_check("p50 frame time (ms)", "p50_ms", approve_p50)
    ms_check("1% low frame time (ms)", "low1_ms", approve_low1)

    passed = all(c["status"] in ("PASS", "APPROVED", "SKIP (n/a)") for c in checks)
    return {
        "passed": passed,
        "verdict": "PASS" if passed else "FAIL",
        "max_ms_regression": max_ms_regression,
        "baseline": baseline,
        "candidate": candidate,
        "checks": checks,
        "card_diff": card_diff,
    }


def render_gate_markdown(result: dict[str, object]) -> str:
    lines = [f"# Carbon V4 A/B Regression Gate: **{result['verdict']}**", ""]
    lines.append(f"Noise tolerance: `+{result['max_ms_regression']:.3f} ms`")
    lines.append("")
    lines.append("| Gate Check | Baseline (V3) | Candidate (V4) | Delta | Limit | Status |")
    lines.append("| :--- | ---: | ---: | ---: | ---: | :--- |")
    for c in result["checks"]:  # type: ignore[attr-defined]
        b = "n/a" if c["baseline"] is None else f"{c['baseline']}"
        cand = "n/a" if c["candidate"] is None else f"{c['candidate']}"
        delta = "n/a" if c["delta"] is None else f"{c['delta']:+}"
        lines.append(f"| {c['check']} | {b} | {cand} | {delta} | {c['limit']} | {c['status']} |")
    lines.append("")

    base: dict[str, object] = result["baseline"]  # type: ignore[assignment]
    cand: dict[str, object] = result["candidate"]  # type: ignore[assignment]
    lines.append("## Summary Metrics")
    lines.append("")
    lines.append("| Metric | Baseline (V3) | Candidate (V4) |")
    lines.append("| :--- | ---: | ---: |")
    for label, key in (
        ("Average FPS", "avg_fps"),
        ("1% Low FPS", "low1_fps"),
        ("p50 ms", "p50_ms"),
        ("p95 ms", "p95_ms"),
        ("p99 ms", "p99_ms"),
        ("Max ms", "max_ms"),
        ("Dropped/frame", "dropped"),
    ):
        lines.append(
            f"| {label} | {base.get(key) if base.get(key) is not None else 'n/a'} | "
            f"{cand.get(key) if cand.get(key) is not None else 'n/a'} |"
        )
    lines.append("")

    card_diff = result.get("card_diff")
    if isinstance(card_diff, dict):
        scope_note = ""
        if "gameplay_only" in card_diff:
            scope_note = ", gameplay windows only" if card_diff["gameplay_only"] else ", all windows incl. menu"
        lines.append(
            f"## Shader / GPU Zone Deltas (`card-times.tsv`{scope_note}: "
            f"{card_diff['baseline_total_ms']:.4f} ms -> {card_diff['candidate_total_ms']:.4f} ms, "
            f"delta `{card_diff['delta_total_ms']:+.4f} ms`; "
            f"active GPU: {card_diff['baseline_active_ms']:.4f} -> {card_diff['candidate_active_ms']:.4f} ms, "
            f"delta `{card_diff['delta_active_ms']:+.4f} ms`)"
        )
        lines.append("")
        for heading, items in (
            ("Top Improved Shaders / Zones", card_diff["top_improved"]),
            ("Top Regressed Shaders / Zones", card_diff["top_regressed"]),
        ):
            lines.append(f"### {heading}")
            if not items:
                lines.append("_None._")
            else:
                lines.append("| Shader / Zone | Baseline ms | Candidate ms | Delta ms | Change |")
                lines.append("| :--- | ---: | ---: | ---: | ---: |")
                for d in items:
                    pct = f"{d['pct_change']:+.2f}%" if d["pct_change"] is not None else "new"
                    lines.append(
                        f"| `{d['name']}` | {d['baseline_ms']:.5f} | {d['candidate_ms']:.5f} | "
                        f"{d['delta_ms']:+.5f} | {pct} |"
                    )
            lines.append("")

    return "\n".join(lines).rstrip() + "\n"


def _cmd_ingest(args: argparse.Namespace) -> int:
    try:
        zips = collect_zip_paths(args.sources)
    except ValueError as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2
    if not zips:
        print("error: no .zip archives found.", file=sys.stderr)
        return 2

    records: list[IngestRecord] = []
    failures = 0
    for zpath in zips:
        try:
            records.append(ingest_zip(zpath))
        except (OSError, EOFError, RuntimeError, ValueError, zipfile.BadZipFile, zlib.error) as exc:
            failures += 1
            print(f"warning: skipped {zpath.name}: {exc}", file=sys.stderr)

    if not records:
        print("error: no valid tester bundles could be ingested.", file=sys.stderr)
        return 2

    md = render_ingest_markdown(records)
    print(md, end="")
    if args.markdown:
        args.markdown.parent.mkdir(parents=True, exist_ok=True)
        args.markdown.write_text(md, encoding="utf-8")
    if args.csv:
        write_ingest_csv(args.csv, records)
    if args.json:
        write_ingest_json(args.json, records)
    return 1 if failures else 0


def _cmd_gate(args: argparse.Namespace) -> int:
    if bool(args.baseline_cards) != bool(args.candidate_cards):
        print("error: --baseline-cards and --candidate-cards must be provided together", file=sys.stderr)
        return 2
    if not math.isfinite(args.max_ms_regression) or args.max_ms_regression < 0:
        print("error: --max-ms-regression must be a finite non-negative number", file=sys.stderr)
        return 2
    try:
        baseline = summarize_gate_csv(args.baseline_csv)
        candidate = summarize_gate_csv(args.candidate_csv)
        card_diff = None
        if args.baseline_cards and args.candidate_cards:
            gameplay_only = not args.include_menu_cards
            b_cards = parse_card_times_tsv(args.baseline_cards, gameplay_only=gameplay_only)
            c_cards = parse_card_times_tsv(args.candidate_cards, gameplay_only=gameplay_only)
            card_diff = diff_card_times(b_cards, c_cards, top_n=args.top_shaders, gameplay_only=gameplay_only)
    except (OSError, ValueError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2

    result = evaluate_gate(
        baseline,
        candidate,
        max_ms_regression=args.max_ms_regression,
        approve_p50=args.approve_p50,
        approve_low1=args.approve_low1,
        card_diff=card_diff,
    )
    md = render_gate_markdown(result)
    print(md, end="")
    if args.markdown:
        args.markdown.parent.mkdir(parents=True, exist_ok=True)
        args.markdown.write_text(md, encoding="utf-8")
    if args.json:
        args.json.parent.mkdir(parents=True, exist_ok=True)
        args.json.write_text(json.dumps(result, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    return 0 if result["passed"] else 1


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    p_ingest = sub.add_parser("ingest", help="Scan tester zip-logs archives and generate vendor-grouped reports")
    p_ingest.add_argument("sources", nargs="+", type=Path, help="One or more .zip archives or directories")
    p_ingest.add_argument("--markdown", type=Path, help="Write vendor-grouped Markdown summary to this path")
    p_ingest.add_argument("--json", type=Path, help="Write structured JSON report to this path")
    p_ingest.add_argument("--csv", type=Path, help="Write flat CSV summary to this path")

    p_gate = sub.add_parser("gate", help="Run automated Carbon V4 A/B regression gate")
    p_gate.add_argument("--baseline-csv", required=True, type=Path, help="Baseline (V3) frame_report/ingest CSV")
    p_gate.add_argument("--candidate-csv", required=True, type=Path, help="Candidate (V4) frame_report/ingest CSV")
    p_gate.add_argument("--baseline-cards", type=Path, help="Baseline (V3) card-times.tsv")
    p_gate.add_argument("--candidate-cards", type=Path, help="Candidate (V4) card-times.tsv")
    p_gate.add_argument(
        "--include-menu-cards",
        action="store_true",
        help="Include early menu/loading report blocks in card-times.tsv instead of filtering to gameplay windows",
    )
    p_gate.add_argument(
        "--max-ms-regression",
        type=float,
        default=0.25,
        help="Noise tolerance in ms for p50 and 1%%-low frame time regressions (default: 0.25)",
    )
    p_gate.add_argument("--top-shaders", type=int, default=10, help="Number of top improved/regressed shaders to list")
    p_gate.add_argument("--approve-p50", action="store_true", help="Mark a p50 regression beyond tolerance as approved")
    p_gate.add_argument("--approve-low1", action="store_true", help="Mark a 1%%-low regression beyond tolerance as approved")
    p_gate.add_argument("--markdown", type=Path, help="Write gate Markdown report to this path")
    p_gate.add_argument("--json", type=Path, help="Write gate JSON report to this path")

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    if args.command == "ingest":
        return _cmd_ingest(args)
    return _cmd_gate(args)


if __name__ == "__main__":
    raise SystemExit(main())
