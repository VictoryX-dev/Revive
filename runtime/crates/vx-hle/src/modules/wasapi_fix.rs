//! Distinguish intentional audio suspension from a failed render endpoint.
//! The notification dispatcher calls a callback which tail-jumps through
//! the engine vtable. Its saved return address is still in the dispatcher.
//! Direct endpoint failures and recovery must continue to reach the monitor.

/// Use at the entry of the build-checked no-output setter. The tail jump
/// leaves the address of the setter in RAX. Comparing the two saved addresses
/// cancels image relocation without reading any guest memory.
pub fn is_lifecycle_transition(rax: u64, ret: u64) -> bool {
    const SETTER: u64 = 0x5A6_5430;
    const DISPATCH_RETURN: u64 = 0x221_850C;
    rax.checked_sub(ret) == Some(SETTER - DISPATCH_RETURN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_event_tail_call_is_filtered() {
        for base in [0x1_4000_0000, 0x7FFC_0000_0000] {
            let setter = base + 0x5A6_5430;
            assert!(is_lifecycle_transition(setter, base + 0x221_850C));
            assert!(!is_lifecycle_transition(0, base + 0x221_850C));
            for ret in [0x1DA_87F2, 0x1E9_54B8, 0x43A_DB3B, 0x43A_DB47] {
                assert!(!is_lifecycle_transition(setter, base + ret));
            }
        }
    }
}
