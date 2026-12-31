"""Cache one accepted group of shader overrides per exact gameplay scope."""
import hashlib
import json
from pathlib import Path
import re
from tempfile import TemporaryDirectory

from tune_profiles import profiles


def _digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True).encode()).hexdigest()


def _text(value):
    return isinstance(value, str) and bool(value.strip())


def _key(scope):
    hashes = ("runtime", "bundle", "game", "route")
    if not isinstance(scope, dict) or scope.keys() != {*hashes, "device", "settings", "console"}:
        raise ValueError("incomplete tuning scope")
    device, settings = scope["device"], scope["settings"]
    if (not isinstance(device, dict)
            or device.keys() != {"vendor", "device", "name", "driver", "hardware"}
            or not all(_text(v) for v in device.values())
            or any(not re.fullmatch(r"[0-9a-f]{4}", v) or v == "0000"
                   for v in (device["vendor"], device["device"]))
            or "\\" in device["name"] or not re.fullmatch(r"[0-9]+(?:\.[0-9]+)+", device["driver"])):
        raise ValueError("invalid device identity")
    for value in [device["hardware"]] + [scope[k] for k in hashes]:
        if not isinstance(value, str) or not re.fullmatch(r"[0-9a-f]{64}", value):
            raise ValueError("invalid tuning fingerprint")
    if (not _text(scope["console"]) or not isinstance(settings, dict) or not settings
            or not all(_text(k) and _text(v) for k, v in settings.items())):
        raise ValueError("missing console or tuning settings")
    return _digest(scope)


def _record(key, overrides):
    if (not isinstance(overrides, dict) or not overrides
            or any(token not in profiles(shader) for shader, token in overrides.items())):
        raise ValueError("expected a nonempty group of supported shader profiles")
    # Bind every token to the same trial group, even if an edit leaves valid profiles.
    record = dict(version=1, overrides=overrides, checksum=_digest([key, overrides]))
    return json.dumps(record, sort_keys=True).encode()


def save(folder: Path, scope: dict, overrides: dict[str, str], results: dict[str, dict]) -> Path:
    """Replace the entire group. The caller supplies scores from one joint trial."""
    key = _key(scope)
    record = _record(key, overrides)
    if (not isinstance(results, dict) or results.keys() != overrides.keys()
            or any(not isinstance(r, dict) or r.get("accepted") is not True for r in results.values())):
        raise ValueError("every override must have an accepted score from the same trial")
    folder.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=folder) as temp:
        path = Path(temp) / "group.json"
        path.write_bytes(record)
        return path.replace(folder / f"{key}.json")


def lookup(folder: Path, scope: dict) -> dict[str, str]:
    """Treat stale, partial or unreadable groups as cache misses."""
    try:
        key = _key(scope)
        raw = (folder / f"{key}.json").read_bytes()
        overrides = json.loads(raw)["overrides"]
        # Require canonical JSON too, so duplicate keys cannot hide an edited group.
        if raw == _record(key, overrides):
            return overrides
    except (OSError, ValueError, TypeError, KeyError, RecursionError):
        pass
    return {}


def invalidate(folder: Path, scope: dict, overrides: dict[str, str]) -> bool:
    """Retire only the exact group that failed a completed gameplay retest."""
    key = _key(scope)
    path = folder / f"{key}.json"
    try:
        if path.read_bytes() != _record(key, overrides):
            return False
        path.unlink()
    except FileNotFoundError:
        return False
    return True
