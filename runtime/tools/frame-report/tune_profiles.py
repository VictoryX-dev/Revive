"""Rank exact OptProfile trials for one RDNA4 compute shader."""
from functools import cache
from pathlib import Path
import re


PINS = Path(__file__).resolve().parents[2] / "crates/vx-shader/src/emit/by_hash/profiles.rs"

# One representative per CSE/LICM policy in bitcode/opt/pressure.rs.
# Try preserving cross-block reuse first, then progressively localize it.
# Wide loads and rematerialization alone can be no-ops on a given module.
STRATEGIES = (
    ("nohoist", "nohoistwide"),                 # keep reuse but stop loop hoisting
    ("nofixed", "nofixed"),                     # local fixed reads, full loop hoisting
    ("balanced", "balancedrematwide"),          # local pressure ops, capped hoisting
    ("aggressive", "aggressivesinkrematwide"),  # block-local reuse, no hoisting
)

# Fourth trial only: keep the pin's CSE, LICM and descriptor policy. These
# exact OptProfile pairs differ only in wide_shifted_loads or sink_remat.
PIN_ALTERNATIVES = {
    "standard": "wideloads",
    "wideloads": "standard",
    "nohoist": "nohoistwide",
    "nohoistwide": "nohoist",
    "balancedremat": "balancedrematwide",
    "balancedrematwide": "balancedremat",
    "balancedsinkremat": "balancedsinkrematwide",
    "aggressivesinkremat": "aggressivesinkrematwide",
    "aggressivesinkrematwide": "aggressivesinkremat",
    "looponlydescwide": "looponlydesc",
    "nofixed": "nofixedremat",
    "aggressive": "aggressiveremat",
    "aggressiveremat": "aggressive",
    "rematonly": "standard",
}


@cache
def _defaults():
    """Read the checked-in table, failing if a pin could be silently missed."""
    pins = {}
    for number, line in enumerate(PINS.read_text(encoding="utf-8").splitlines(), 1):
        line = line.partition("//")[0].strip()
        if line in ("", "&[", "]"):
            continue
        match = re.fullmatch(r"\(0x([0-9a-f]{16}),\s*OptProfile::([A-Za-z]+)\),", line)
        if not match or match[1] in pins:
            raise ValueError(f"invalid or duplicate shader pin in {PINS.name} at line {number}")
        pins[match[1]] = match[2].lower()
    return pins


def profiles(shader: str) -> list[str]:
    """Return canonical override tokens in trial order for a nonzero program hash."""
    if (not isinstance(shader, str) or not re.fullmatch(r"[0-9a-f]{16}", shader)
            or shader == "0000000000000000"):
        raise ValueError("expected a nonzero 16-digit lowercase shader hash")
    default = _defaults().get(shader, "auto")
    # Auto can already select Standard, WideLoads or Balanced. Avoid those
    # policies when pressure is unknown and respect explicit Standard guards
    # against Auto's Balanced choice on hot loops.
    skip = "balanced" if default in ("auto", "standard") else default
    ranked = [token for family, token in STRATEGIES if not skip.startswith(family)]
    # On a NoHoist pin, try Aggressive first. Both disable LICM and keep
    # preserve_vgpr_pressure set for the subsequent DXC optimizer.
    if default.startswith("nohoist"):
        ranked.reverse()
    trials = ranked[:3]
    alternative = PIN_ALTERNATIVES.get(default)
    if alternative and alternative != default and alternative not in trials:
        trials.append(alternative)
    return trials
