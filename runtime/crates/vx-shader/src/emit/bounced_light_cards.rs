//! The graphics cards known to need the bounced light fix ([`super::bounced_light`]).
//!
//! Nothing but the list and its test: the launcher compiles this file as it is, so that its
//! switch starts where the runtime's does.

/// PCI vendor and device ids of the cards somebody saw the fault on, and saw it gone with the
/// fix on. A card is added when its owner has tried both; not a whole family for one card.
const CARDS: &[(u32, u32)] = &[
    // NVIDIA GeForce RTX 3080 Ti
    (0x10DE, 0x2208),
];

/// Whether the fix is on by default on this card.
pub fn needs_bounced_light_fix(vendor: u32, device: u32) -> bool {
    CARDS.contains(&(vendor, device))
}

#[cfg(test)]
mod tests {
    use super::needs_bounced_light_fix;

    #[test]
    fn only_the_cards_it_was_seen_on_start_with_the_fix() {
        assert!(needs_bounced_light_fix(0x10DE, 0x2208), "RTX 3080 Ti");
        assert!(!needs_bounced_light_fix(0x10DE, 0x2204), "RTX 3090");
        assert!(!needs_bounced_light_fix(0x10DE, 0x2206), "RTX 3080");
        assert!(!needs_bounced_light_fix(0x1002, 0x2208), "another maker's id");
        assert!(!needs_bounced_light_fix(0, 0), "no card");
    }
}
