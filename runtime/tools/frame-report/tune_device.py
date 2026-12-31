"""Bind a runtime log's selected GPU to one local Windows driver and PCI instance."""
import hashlib
import json
from pathlib import Path
import re
import subprocess


# The queue policy reports both IDs from the created device's adapter LUID.
# Candidate adapters and the AMD generation message are not selection records.
POLICY = re.compile(
    r"(?:\S+\s+INFO\s+)?(?:vx_gpu::queues:\s+)?host device: title compute queue policy\b(.*)")
PCI = re.compile(r"PCI\\VEN_([0-9a-f]{4})&DEV_([0-9a-f]{4})(?:&[a-z0-9_]+)*\\[^\\\s]+", re.I)
QUERY = """
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$cards = @(Get-CimInstance -ClassName Win32_VideoController |
    Select-Object Name, DriverVersion, PNPDeviceID)
ConvertTo-Json -InputObject $cards -Compress
"""


def _selected(log):
    selected = None
    with log.open(encoding="utf-8-sig", errors="replace") as stream:
        for raw in stream:
            if "title compute queue policy" not in raw:
                continue
            event = POLICY.fullmatch(re.sub(r"\x1b\[[0-9;]*m", "", raw).strip())
            if not event:
                continue
            if selected is not None:
                raise ValueError("ambiguous host adapter, expected one launch")
            fields = {}
            for token in event[1].split():
                key, _, value = token.partition("=")
                if key not in ("vendor_id", "device_id"):
                    continue
                if key in fields or not re.fullmatch(r"0x[0-9a-f]{4}", value, re.I):
                    raise ValueError(f"invalid or duplicate host {key}")
                fields[key] = value[2:].lower()
            if len(fields) != 2 or "0000" in fields.values():
                raise ValueError("incomplete host adapter IDs")
            selected = fields["vendor_id"], fields["device_id"]
    if selected is None:
        raise ValueError("missing host adapter queue policy")
    return selected


def _controllers():
    try:
        result = subprocess.run(
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", QUERY],
            check=True, capture_output=True, encoding="utf-8-sig", timeout=15)
        cards = json.loads(result.stdout)
    except (OSError, subprocess.SubprocessError, ValueError):
        raise ValueError("could not query local Windows video controllers") from None
    if not isinstance(cards, list) or not all(isinstance(card, dict) for card in cards):
        raise ValueError("invalid Windows video controller list")
    return cards


def identify(log: Path) -> dict:
    """Return local GPU identity, refusing to guess between same-model cards."""
    vendor, device = _selected(log)
    matches = []
    for card in _controllers():
        pnp = card.get("PNPDeviceID")
        if not isinstance(pnp, str) or not pnp.strip():
            raise ValueError("missing video controller instance ID")
        if not pnp.upper().startswith("PCI\\"):
            continue
        match = PCI.fullmatch(pnp)
        if not match:
            raise ValueError("incomplete PCI video controller identity")
        if (match[1].lower(), match[2].lower()) == (vendor, device):
            matches.append(card)
    if len(matches) != 1:
        raise ValueError(f"expected one local video controller for {vendor}:{device}, found {len(matches)}")
    card = matches[0]
    name, driver = card.get("Name"), card.get("DriverVersion")
    if not isinstance(name, str) or not name.strip() or "\\" in name:
        raise ValueError("missing or invalid video controller name")
    if not isinstance(driver, str) or not re.fullmatch(r"[0-9]+(?:\.[0-9]+)+", driver):
        raise ValueError("missing or invalid video driver version")
    hardware = hashlib.sha256(card["PNPDeviceID"].encode("utf-8")).hexdigest()
    return dict(vendor=vendor, device=device, name=name.strip(), driver=driver, hardware=hardware)
