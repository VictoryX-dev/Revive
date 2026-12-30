//! Per-program dynamic view-heap `NonUniformResourceIndex` override
//! (`REVIVE_HEAP_NONUNIFORM`).
//!
//! Adapted from `VGLALALA/vodka-rdna` (`20b03d5`, GPL-3.0-or-later) and
//! ButterCream's Radeon rain finding (GPL-3.0-or-later).
//! - On every AMD Radeon GPU (`amd == true`, RDNA 1/2/3/4), the three falling-rain
//!   programs ([`RAIN_PROGRAMS`]) pick per-drop view indices by lane: scalarizing
//!   them to the first lane or telling the compiler they are wave-uniform draws
//!   green and blue streaks on falling rain.
//! - On RDNA 2 (`amd && rdna2`), two additional programs ([`RDNA2_PROGRAMS`]:
//!   projected decals and bounced light) compute view indices behind a per-lane
//!   branch where inactive lanes hold 0.
//! Forcing every dynamic index non-uniform across all programs can crash the
//! driver on Radeon hardware, so only these targeted sets are enabled by default.

use super::super::{bitcode::V, by_hash, lower};
use std::sync::OnceLock;

/// Programs whose view-heap index comes from behind a per-lane branch (projected
/// decals and bounced light): enabled by default on RDNA 2 (`amd && rdna2`).
const RDNA2_PROGRAMS: [u64; 2] = [0x3e28_ebd6_128b_d351, 0x3e7c_51f5_a390_d0f0];

/// The three programs of falling rain: each drop selects its views per lane.
/// Enabled by default on every AMD Radeon GPU (`amd == true`).
const RAIN_PROGRAMS: [u64; 3] = [
    0x175b_7bea_0cfc_9a9c,
    0x6497_4027_a11d_aa59,
    0x89e9_ab13_95b5_d1c9,
];

struct Policy {
    include_default: bool,
    hashes: Vec<u64>,
}

impl Policy {
    fn parse(value: &str) -> Self {
        let value = value.trim().to_ascii_lowercase();
        let mut hashes = Vec::new();
        let mut include_default = false;
        match value.as_str() {
            "off" | "0" | "none" | "false" | "no" => {}
            "on" | "1" | "true" | "yes" => {
                hashes.extend_from_slice(&RDNA2_PROGRAMS);
                hashes.extend_from_slice(&RAIN_PROGRAMS);
            }
            list => {
                for item in list.split(',').map(str::trim) {
                    if item == "default" {
                        include_default = true;
                    } else {
                        let digits = item.strip_prefix("0x").unwrap_or(item);
                        if digits.len() == 16
                            && digits.bytes().all(|b| b.is_ascii_hexdigit())
                            && let Ok(hash) = u64::from_str_radix(digits, 16)
                        {
                            hashes.push(hash);
                        }
                    }
                }
                // An empty or misspelled override keeps the host's conservative default.
                include_default |= hashes.is_empty();
            }
        }
        Self {
            include_default,
            hashes,
        }
    }

    fn applies(&self, hash: u64, amd: bool, rdna2: bool) -> bool {
        hash != 0
            && ((self.include_default
                && amd
                && (RAIN_PROGRAMS.contains(&hash)
                    || (rdna2 && RDNA2_PROGRAMS.contains(&hash))))
                || self.hashes.contains(&hash))
    }
}

fn active_policy() -> &'static Policy {
    static POLICY: OnceLock<Policy> = OnceLock::new();
    POLICY.get_or_init(|| {
        Policy::parse(&std::env::var("REVIVE_HEAP_NONUNIFORM").unwrap_or_default())
    })
}

pub(super) fn applies_to_current_program() -> bool {
    active_policy().applies(
        by_hash::current_hash(),
        lower::host_is_amd(),
        lower::host_is_rdna2(),
    )
}

pub(super) fn for_index(index: V, per_lane: bool) -> bool {
    if per_lane || matches!(index, V::Const(_)) {
        return per_lane;
    }
    applies_to_current_program()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RDNA2_DECAL: u64 = RDNA2_PROGRAMS[0];
    const RDNA2_BOUNCE: u64 = RDNA2_PROGRAMS[1];
    const UNLISTED: u64 = 0x1122_3344_5566_7788;

    #[test]
    fn constant_indices_and_explicit_lane_flags_are_preserved() {
        let _guard = by_hash::enter_hash(RAIN_PROGRAMS[0]);
        assert!(!for_index(V::Const(0), false));
        assert!(for_index(V::Const(0), true));
        assert!(for_index(V::Inst(0), true));
    }

    #[test]
    fn defaults_apply_rain_on_all_amd_and_branch_indices_on_rdna2() {
        for value in ["", " Default ", "all", "3e28ebd6", "invalid"] {
            let policy = Policy::parse(value);
            for &rain in &RAIN_PROGRAMS {
                assert!(policy.applies(rain, true, false), "RDNA 3/4 rain {rain:#x}");
                assert!(policy.applies(rain, true, true), "RDNA 2 rain {rain:#x}");
                assert!(!policy.applies(rain, false, true), "non-AMD rain {rain:#x}");
            }
            for &prog in &RDNA2_PROGRAMS {
                assert!(policy.applies(prog, true, true), "RDNA 2 {prog:#x}");
                assert!(!policy.applies(prog, true, false), "non-RDNA 2 {prog:#x}");
                assert!(!policy.applies(prog, false, true), "non-AMD {prog:#x}");
            }
            assert!(!policy.applies(UNLISTED, true, true));
        }
    }

    #[test]
    fn explicit_programs_replace_or_extend_the_default() {
        let off = Policy::parse("OFF");
        assert!(!off.applies(RDNA2_DECAL, true, true));
        assert!(!off.applies(RAIN_PROGRAMS[0], true, false));

        let forced = Policy::parse("1");
        for &prog in RDNA2_PROGRAMS.iter().chain(&RAIN_PROGRAMS) {
            assert!(forced.applies(prog, false, false), "forced {prog:#x}");
        }
        assert!(!forced.applies(UNLISTED, true, true));

        let one = Policy::parse("0X1122334455667788, garbage");
        assert!(one.applies(UNLISTED, false, false));
        assert!(!one.applies(RDNA2_DECAL, true, true));
        assert!(!one.applies(RAIN_PROGRAMS[0], true, false));

        let both = Policy::parse("default, 1122334455667788, 0000000000000000");
        assert!(both.applies(RDNA2_DECAL, true, true));
        assert!(both.applies(RDNA2_BOUNCE, true, true));
        assert!(!both.applies(RDNA2_DECAL, false, false));
        assert!(both.applies(RAIN_PROGRAMS[1], true, false));
        assert!(both.applies(UNLISTED, false, false));
        assert!(!both.applies(0, true, true));
    }
}
