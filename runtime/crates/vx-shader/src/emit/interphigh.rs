//! `VICTORYX_INTERP_HIGH_HALF`: 16-bit pixel interpolation (`v_interp_p2_f16`)
//! into the HIGH half of its destination register.
//!
//! Adapted from `iceboerg00/larp-amd` (GPL-3.0-or-later).
//!
//! The VOP3 form carries op_sel in bits 11 to 14 of its first dword; bit 14
//! (op_sel[3]) is the destination half of a 16-bit result, as for every
//! other 16-bit VOP3 operation (`write_half`). Distinct from the attribute
//! half the instruction reads (`high`, bit 8 of its first source field,
//! `Operand::Attr::high`), which the lowering already honours. Until this
//! switch the lowering wrote the low half whatever op_sel said, and ignored
//! the instruction's clamp and output modifier.
//!
//! Modes (unset, `1`, `on`: live by default; `0`, `off`: legacy behavior):
//! - `report`: translation unchanged; each program translated this run is
//!   scanned once and its `v_interp_p2_f16` counted (with op_sel[3], with
//!   clamp, with an output modifier, reading the attribute's high half),
//!   by stage, with the programs that have any high-half write ([`summary`]).
//! - `1` (default): the same count, and the f16 interpolation is lowered as
//!   the instruction says: the output modifier, then clamp, then one rounding
//!   to 16 bits, written into the op_sel[3] half with the other kept.

use std::collections::{BTreeMap, HashSet};
use std::sync::Mutex;

use crate::gfx10::Fields;
use crate::ir::Program;
use crate::native::HwStage;

/// The mode of [`interp_high_half`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterpHigh {
    Off,
    Report,
    Live,
}

impl InterpHigh {
    /// The switch's value for this mode.
    pub fn name(self) -> &'static str {
        match self {
            InterpHigh::Off => "0",
            InterpHigh::Report => "report",
            InterpHigh::Live => "1",
        }
    }
}

/// The mode of a switch value (`None`: unset -> ON by default); the second is
/// the value when it is none of the known ones (then off).
fn parse(v: Option<&str>) -> (InterpHigh, Option<String>) {
    let Some(v) = v else {
        return (InterpHigh::Live, None);
    };
    let v = v.trim().to_ascii_lowercase();
    match v.as_str() {
        "0" | "off" => (InterpHigh::Off, None),
        "report" => (InterpHigh::Report, None),
        "" | "1" | "on" => (InterpHigh::Live, None),
        _ => (InterpHigh::Off, Some(v)),
    }
}

/// The switch as set (read once), and the value it was set to when that is
/// none of the known ones (then off).
pub fn interp_high_half_setting() -> (InterpHigh, Option<&'static str>) {
    static SET: std::sync::OnceLock<(InterpHigh, Option<&'static str>)> = std::sync::OnceLock::new();
    *SET.get_or_init(|| {
        let v = std::env::var_os("VICTORYX_INTERP_HIGH_HALF");
        let (mode, unknown) = parse(v.as_ref().map(|v| v.to_string_lossy()).as_deref());
        (mode, unknown.map(|u| &*Box::leak(u.into_boxed_str())))
    })
}

/// The mode translations run in (`VICTORYX_INTERP_HIGH_HALF`, part of the
/// shader cache's key, `crate::SWITCHES`).
pub fn interp_high_half() -> InterpHigh {
    interp_high_half_setting().0
}

/// Counts by stage: f16 second halves, with op_sel[3], with clamp, with an
/// output modifier, reading the attribute's high half; programs scanned,
/// programs with a high-half write.
#[derive(Default, Clone, Copy)]
struct Counts {
    p2_f16: u64,
    dst_high: u64,
    clamp: u64,
    omod: u64,
    attr_high: u64,
    programs: u64,
    programs_high: u64,
}

struct Tally {
    by_stage: BTreeMap<HwStage, Counts>,
    /// The programs scanned (by hash): a program translated twice (its
    /// quad mask variant, another form) is counted once.
    seen: HashSet<u64>,
}

static TALLY: Mutex<Option<Tally>> = Mutex::new(None);

/// Scans program `p` (hash `hash`, of `stage`) once, with the switch on.
pub(super) fn scan(hash: u64, stage: HwStage, p: &Program) {
    if interp_high_half() == InterpHigh::Off {
        return;
    }
    let mut t = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    let t = t.get_or_insert_with(|| Tally {
        by_stage: BTreeMap::new(),
        seen: HashSet::new(),
    });
    if !t.seen.insert(hash) {
        return;
    }
    let mut c = Counts {
        programs: 1,
        ..Counts::default()
    };
    for inst in p.blocks.iter().flat_map(|b| &b.insts) {
        if inst.name() != "v_interp_p2_f16" {
            continue;
        }
        let Fields::Valu(v) = &inst.fields else { continue };
        c.p2_f16 += 1;
        c.dst_high += u64::from(v.opsel >> 3 & 1 != 0);
        c.clamp += u64::from(v.clamp);
        c.omod += u64::from(v.omod != 0);
        c.attr_high += u64::from(matches!(
            v.src.first(),
            Some(crate::gfx10::Operand::Attr { high: true, .. })
        ));
    }
    c.programs_high = u64::from(c.dst_high > 0);
    let s = t.by_stage.entry(stage).or_default();
    s.p2_f16 += c.p2_f16;
    s.dst_high += c.dst_high;
    s.clamp += c.clamp;
    s.omod += c.omod;
    s.attr_high += c.attr_high;
    s.programs += c.programs;
    s.programs_high += c.programs_high;
}

/// The tally as one line (`None` with the switch off).
pub fn summary() -> Option<String> {
    let mode = interp_high_half();
    if mode == InterpHigh::Off {
        return None;
    }
    let t = TALLY.lock().unwrap_or_else(|e| e.into_inner());
    let stages: Vec<String> = t
        .as_ref()
        .map(|t| {
            t.by_stage
                .iter()
                .map(|(stage, c)| {
                    format!(
                        "{stage:?}: programs {} (with a high-half write {}), v_interp_p2_f16 {}: op_sel[3] high half {}, \
                         clamp {}, omod {}, attribute high half read {}",
                        c.programs, c.programs_high, c.p2_f16, c.dst_high, c.clamp, c.omod, c.attr_high
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    Some(format!(
        "interp high half (VICTORYX_INTERP_HIGH_HALF={}, {}): programs translated this run by stage: {}",
        mode.name(),
        if mode == InterpHigh::Live {
            "lowered into the op_sel half with clamp and omod"
        } else {
            "count only, output unchanged"
        },
        if stages.is_empty() {
            "none yet".to_owned()
        } else {
            stages.join("; ")
        }
    ))
}

#[cfg(test)]
mod tests {
    use super::{InterpHigh, parse};

    #[test]
    fn the_switch_parses_with_live_default() {
        assert_eq!(parse(None).0, InterpHigh::Live);
        assert_eq!(parse(Some("0")).0, InterpHigh::Off);
        assert_eq!(parse(Some("off")).0, InterpHigh::Off);
        assert_eq!(parse(Some(" Report ")).0, InterpHigh::Report);
        assert_eq!(parse(Some("1")).0, InterpHigh::Live);
        let (mode, unknown) = parse(Some("yes"));
        assert_eq!(mode, InterpHigh::Off);
        assert_eq!(unknown.as_deref(), Some("yes"));
    }
}

#[cfg(test)]
mod interp_high_more_tests {
    use super::*;
    use crate::gfx10::{Encoding, Instruction, Operand, Valu};
    use crate::ir::{Block, Exit, Inst};

    fn p2() -> Instruction {
        Instruction {
            offset: 0,
            encoding: Encoding::Vop3,
            opcode: 0x35a,
            words: vec![0; 4],
        }
    }

    fn other() -> Instruction {
        Instruction {
            offset: 0,
            encoding: Encoding::Vop3,
            opcode: 0x344,
            words: vec![0; 4],
        }
    }

    fn attr(high: bool) -> Operand {
        Operand::Attr {
            index: 2,
            chan: 1,
            high,
        }
    }

    fn inst(machine: Instruction, fields: Fields) -> Inst {
        Inst {
            machine,
            fields,
            reads: Vec::new(),
            writes: Vec::new(),
        }
    }

    #[test]
    fn interp_high_more_parse_and_names_cover_every_mode() {
        assert_eq!(InterpHigh::Off.name(), "0");
        assert_eq!(InterpHigh::Report.name(), "report");
        assert_eq!(InterpHigh::Live.name(), "1");
        assert_eq!(parse(Some("")), (InterpHigh::Live, None));
        assert_eq!(parse(Some("ON")), (InterpHigh::Live, None));
        assert_eq!(parse(Some(" Off ")), (InterpHigh::Off, None));
        assert_eq!(parse(Some("REPORT")), (InterpHigh::Report, None));
        assert_eq!(parse(Some("  Yes ")), (InterpHigh::Off, Some("yes".into())));
        assert_eq!(parse(Some("2")), (InterpHigh::Off, Some("2".into())));
    }

    #[test]
    fn interp_high_more_scan_counts_once_per_hash_and_summary_formats_stages() {
        let mode = interp_high_half();
        let settings = interp_high_half_setting();
        assert_eq!(settings.0, mode);
        if mode == InterpHigh::Off {
            assert!(summary().is_none());
            return;
        }
        assert!(settings.1.is_none());

        let program = Program {
            wave64: false,
            vgprs: 2,
            blocks: vec![Block {
                offset: 0,
                preds: Vec::new(),
                phis: Vec::new(),
                insts: vec![
                    inst(
                        p2(),
                        Fields::Valu(Valu {
                            src: vec![attr(true)],
                            opsel: 0b1000,
                            clamp: true,
                            omod: 1,
                            ..Valu::default()
                        }),
                    ),
                    inst(
                        p2(),
                        Fields::Valu(Valu {
                            src: vec![attr(false)],
                            ..Valu::default()
                        }),
                    ),
                    inst(
                        p2(),
                        Fields::Vintrp {
                            dst: Operand::Vector { reg: 0, dwords: 1 },
                            src: Operand::Const(0),
                            attr: Operand::Const(0),
                        },
                    ),
                    inst(
                        other(),
                        Fields::Valu(Valu {
                            src: vec![attr(true)],
                            opsel: 0b1000,
                            ..Valu::default()
                        }),
                    ),
                    inst(
                        p2(),
                        Fields::Valu(Valu {
                            src: vec![Operand::Const(0), attr(true)],
                            opsel: 0b1000,
                            ..Valu::default()
                        }),
                    ),
                ],
                exit: Exit::End,
            }],
            inputs: Vec::new(),
        };
        let one = Program {
            wave64: false,
            vgprs: 1,
            blocks: vec![Block {
                offset: 0,
                preds: Vec::new(),
                phis: Vec::new(),
                insts: vec![inst(p2(), Fields::Valu(Valu::default()))],
                exit: Exit::End,
            }],
            inputs: Vec::new(),
        };
        let (h1, h2) = (0x696e_7465_7270_6831, 0x696e_7465_7270_6832);
        let before = {
            let mut g = TALLY.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(t) = g.as_mut() {
                t.seen.remove(&h1);
                t.seen.remove(&h2);
            }
            g.as_ref()
                .and_then(|t| t.by_stage.get(&HwStage::Hs).copied())
                .unwrap_or_default()
        };

        scan(h1, HwStage::Hs, &program);
        scan(h1, HwStage::Hs, &program);
        scan(h2, HwStage::Hs, &one);
        let after = {
            let mut g = TALLY.lock().unwrap_or_else(|e| e.into_inner());
            let t = g.as_mut().expect("tally");
            assert!(t.seen.contains(&h1) && t.seen.contains(&h2));
            assert!(!t.seen.insert(h1), "the program hash is kept as seen");
            *t.by_stage.get(&HwStage::Hs).unwrap()
        };
        assert_eq!(
            after.p2_f16 - before.p2_f16,
            4,
            "three Valu p2 in the first program plus the one in the second"
        );
        assert_eq!(after.dst_high - before.dst_high, 2);
        assert_eq!(after.clamp - before.clamp, 1);
        assert_eq!(after.omod - before.omod, 1);
        assert_eq!(after.attr_high - before.attr_high, 1);
        assert_eq!(after.programs - before.programs, 2);
        assert_eq!(after.programs_high - before.programs_high, 1);

        let stage = format!(
            "Hs: programs {} (with a high-half write {}), v_interp_p2_f16 {}: op_sel[3] high half {}, clamp {}, omod {}, attribute high half read {}",
            after.programs,
            after.programs_high,
            after.p2_f16,
            after.dst_high,
            after.clamp,
            after.omod,
            after.attr_high
        );
        let text = summary().expect("summary with the switch on");
        assert!(
            text.starts_with("interp high half (VICTORYX_INTERP_HIGH_HALF="),
            "{text}"
        );
        assert!(text.contains(&stage), "{text}");
        let how = if mode == InterpHigh::Live {
            "lowered into the op_sel half"
        } else {
            "count only, output unchanged"
        };
        assert!(text.contains(how), "{text}");
    }
}
