//! AMD GPU generation detection by PCI device ID.
//!
//! Ported from `iceboerg00/larp-amd` (`amd-4.7`, GPL-3.0-or-later).

/// Discrete AMD GPU generation identified by PCI device ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AmdGen {
    /// RX 5000 (Navi 10, 12, 14).
    Rdna1,
    /// RX 6000 (Navi 21, 22, 23, 24).
    Rdna2,
    /// RX 7000 (Navi 31, 32, 33).
    Rdna3,
    /// RX 9000 (Navi 48, 44).
    Rdna4,
}

impl AmdGen {
    /// Display name for startup logs.
    pub(crate) fn name(self) -> &'static str {
        match self {
            AmdGen::Rdna1 => "RDNA 1 (RX 5000)",
            AmdGen::Rdna2 => "RDNA 2 (RX 6000)",
            AmdGen::Rdna3 => "RDNA 3 (RX 7000)",
            AmdGen::Rdna4 => "RDNA 4 (RX 9000)",
        }
    }
}

/// Returns the discrete AMD generation for PCI `device_id`, if known.
pub(crate) fn generation(device_id: u32) -> Option<AmdGen> {
    match device_id {
        // Navi 10 (0x731f: RX 5700 XT), Navi 14 (0x7340s: RX 5500), Navi 12 (0x7360).
        0x7310..=0x737f => Some(AmdGen::Rdna1),
        // Navi 21 (0x73bf: RX 6800/6900 XT; 0x73a5: RX 6950 XT), Navi 22 (0x73df:
        // RX 6700/6750 XT), Navi 23 (0x73ff/0x73ef: RX 6600/6650 XT), Navi 24 (0x743f).
        0x73a0..=0x73ff | 0x7420..=0x743f => Some(AmdGen::Rdna2),
        // Navi 31 (0x744c: RX 7900), Navi 32 (0x747e: RX 7700/7800 XT), Navi 33 (0x7480).
        0x7440..=0x749f => Some(AmdGen::Rdna3),
        // Navi 48 (0x7550: RX 9070 / 9070 XT), Navi 44 (0x7590: RX 9060 XT).
        0x7500..=0x75ff => Some(AmdGen::Rdna4),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_by_device_id() {
        assert_eq!(generation(0x7550), Some(AmdGen::Rdna4));
        assert_eq!(generation(0x7590), Some(AmdGen::Rdna4));
        assert_eq!(generation(0x744c), Some(AmdGen::Rdna3));
        assert_eq!(generation(0x747e), Some(AmdGen::Rdna3));
        assert_eq!(generation(0x7480), Some(AmdGen::Rdna3));
        assert_eq!(generation(0x73bf), Some(AmdGen::Rdna2));
        assert_eq!(generation(0x73a5), Some(AmdGen::Rdna2));
        assert_eq!(generation(0x73df), Some(AmdGen::Rdna2));
        assert_eq!(generation(0x73ff), Some(AmdGen::Rdna2));
        assert_eq!(generation(0x73ef), Some(AmdGen::Rdna2));
        assert_eq!(generation(0x743f), Some(AmdGen::Rdna2));
        assert_eq!(generation(0x731f), Some(AmdGen::Rdna1));
        assert_eq!(generation(0x15bf), None);
        assert_eq!(generation(0x164e), None);
        assert_eq!(generation(0x0000), None);
    }
}
