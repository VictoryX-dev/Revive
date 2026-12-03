//! The runtime's writes into title memory, noted for the crash report
//! (`victory_core::writering`, `VICTORY_WRITE_RING=1`) and checked against
//! the range each writer was asked for (the canary, always on).

pub(crate) use victory_core::writering::Writer;

/// Notes `len` bytes written at `at`.
#[inline]
pub(crate) fn note(writer: Writer, at: usize, len: usize) {
    victory_core::writering::note(writer, at, len);
}

/// The first and last byte (exclusive) where `was` and `now` differ.
pub(crate) fn changed_span(was: &[u8], now: &[u8]) -> Option<(usize, usize)> {
    // 64 bytes at a time (a compare of slices), then the byte.
    const STEP: usize = 64;
    let n = was.len().min(now.len());
    let mut i = 0;
    while i < n && was[i..(i + STEP).min(n)] == now[i..(i + STEP).min(n)] {
        i += STEP;
    }
    let first = (i..(i + STEP).min(n)).find(|&k| was[k] != now[k])?;
    let mut j = n;
    loop {
        let s = j.saturating_sub(STEP).max(first);
        if was[s..j] != now[s..j] {
            let last = (s..j).rev().find(|&k| was[k] != now[k]).unwrap_or(first);
            return Some((first, last + 1));
        }
        j = s;
    }
}

/// Notes the bytes of `now` that differ from `was`, `at` on: what a writer
/// that puts only changed bytes stores (one note from the first to the last).
#[inline]
pub(crate) fn note_changed(writer: Writer, at: usize, was: &[u8], now: &[u8]) {
    if victory_core::writering::on()
        && let Some((from, to)) = changed_span(was, now)
    {
        note(writer, at + from, to - from);
    }
}

/// The canary: `writer` asked to write `[asked_from, asked_to)` of title
/// memory writes `[from, to)`. Said once per writer, with `what` it was.
#[inline]
pub(crate) fn within(writer: Writer, asked_from: usize, asked_to: usize, from: usize, to: usize, what: &dyn Fn() -> String) {
    if victory_core::writering::past_end(writer, asked_from, asked_to, from, to) {
        tracing::warn!(
            writer = writer.name(),
            asked = format_args!("{asked_from:#x}..{asked_to:#x}"),
            wrote = format_args!("{from:#x}..{to:#x}"),
            before = asked_from.saturating_sub(from),
            past = to.saturating_sub(asked_to),
            "WRITE CANARY: the runtime writes title memory outside the range it was asked for ({}); said once a writer, every time counted in the crash report",
            what()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_changed_span_is_from_the_first_to_the_last_difference() {
        let was = [0u8; 32];
        let mut now = was;
        assert_eq!(changed_span(&was, &now), None);
        now[3] = 1;
        now[20] = 2;
        assert_eq!(changed_span(&was, &now), Some((3, 21)));
        now[31] = 9;
        assert_eq!(changed_span(&was, &now), Some((3, 32)));
    }
}
