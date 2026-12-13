//! Refreshes of host copies that pass over title memory nothing was written in
//! (`VICTORYX_COLD_SKIP=0` disables, `VICTORYX_COLD_SKIP=alt` alternates; on by default).
//!
//! Adapted from `iceboerg00/larp-amd` (GPL-3.0-or-later), paired with `vx-gpu`'s
//! flat `PageU64` chunk bitmask for O(1) mark tracking.
//!
//! A refresh walks every 64 KiB page of its range and compares the asking the
//! copy last took the page at with the asking that last found it written
//! (`crate::shadow::Shadow::copy_stale`). A large copy that many submissions
//! refresh is walked whole each time, mostly to find nothing.
//!
//! `PageU64` keeps, per 2 MiB chunk (`CHUNK_PAGES` 64 KiB pages), a monotonic
//! mark of its last write note. A copy keeps per chunk the mark seen when a
//! walk of the whole chunk left every page [`fresh`]. While that mark has not
//! moved, no page of the chunk can be stale, so the chunk is skipped in O(1).

use std::ops::Range;

/// Pages of a chunk: 2 MiB of 64 KiB pages.
pub(crate) const CHUNK_PAGES: usize = 32;

/// `VICTORYX_COLD_SKIP`: 0 off, 1 on (default), 2 alternating (`alt`).
pub(crate) fn mode() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let val = std::env::var("VICTORYX_COLD_SKIP").ok();
        match val.as_deref().map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("0" | "false" | "off" | "no") => 0,
            Some("alt") => 2,
            _ => 1,
        }
    })
}

/// Whether a page taken at asking `taken` (0: never) holds its last write,
/// found at asking `write` (0: none).
#[inline]
pub(crate) fn fresh(taken: u64, write: u64) -> bool {
    taken != 0 && write <= taken
}

/// Pages `[first, last]` split at 2 MiB chunk boundaries.
#[inline]
pub(crate) fn spans(first: usize, last: usize) -> impl Iterator<Item = Range<usize>> {
    (first / CHUNK_PAGES..=last / CHUNK_PAGES).map(move |chunk| {
        (chunk * CHUNK_PAGES).max(first)..((chunk + 1) * CHUNK_PAGES).min(last + 1)
    })
}

/// Per-chunk verification cursor for a single `copy_stale` pass.
pub(crate) struct Chunks<'a> {
    pages: Range<usize>,
    verified: &'a mut Vec<u64>,
    marks: &'a [(usize, u64)],
}

impl<'a> Chunks<'a> {
    /// Initializes a chunk cursor over `pages` using `verified` and journal `marks`.
    #[inline]
    pub(crate) fn new(
        verified: &'a mut Vec<u64>,
        pages: Range<usize>,
        marks: &'a [(usize, u64)],
    ) -> Self {
        let count = pages
            .end
            .div_ceil(CHUNK_PAGES)
            .saturating_sub(pages.start / CHUNK_PAGES);
        verified.resize(count, 0);
        Chunks {
            pages,
            verified,
            marks,
        }
    }

    #[inline]
    fn of(&self, page: usize) -> (usize, u64) {
        let chunk = page / CHUNK_PAGES;
        let mark = self
            .marks
            .binary_search_by_key(&chunk, |m| m.0)
            .map_or(0, |i| self.marks[i].1);
        (chunk.saturating_sub(self.pages.start / CHUNK_PAGES), mark)
    }

    /// True if every page of `span` was verified fresh and its chunk mark has
    /// not advanced since.
    #[inline]
    pub(crate) fn unchanged(&self, span: &Range<usize>) -> bool {
        let (at, mark) = self.of(span.start);
        self.verified.get(at).is_some_and(|&v| v != 0 && mark < v)
    }

    /// Records completion of `span`: stores `mark + 1` if all pages in the
    /// copy's slice of this chunk were walked and left fresh.
    #[inline]
    pub(crate) fn walked(&mut self, span: &Range<usize>, all_fresh: bool) {
        let chunk = span.start / CHUNK_PAGES;
        let whole = span.start <= (chunk * CHUNK_PAGES).max(self.pages.start)
            && span.end >= ((chunk + 1) * CHUNK_PAGES).min(self.pages.end);
        if all_fresh && whole {
            let (at, mark) = self.of(span.start);
            if let Some(slot) = self.verified.get_mut(at) {
                *slot = mark + 1;
            }
        }
    }
}

/// Returns `true` if every 2 MiB chunk overlapping `[first_page, last_page]`
/// has already been verified fresh and its journal mark in sorted `marks` has
/// not advanced since. Lets `Shadow::update_free` return 0 immediately on
/// clean buffers without collecting per-page write entries from `PageU64`.
#[inline]
pub(crate) fn all_unchanged(
    verified: &[u64],
    base_page: usize,
    first_page: usize,
    last_page: usize,
    marks: &[(usize, u64)],
) -> bool {
    if verified.is_empty() {
        return false;
    }
    let base_chunk = base_page / CHUNK_PAGES;
    let first_chunk = first_page / CHUNK_PAGES;
    let last_chunk = last_page / CHUNK_PAGES;
    let mut mi = 0usize;
    for chunk in first_chunk..=last_chunk {
        while mi < marks.len() && marks[mi].0 < chunk {
            mi += 1;
        }
        let mark = if mi < marks.len() && marks[mi].0 == chunk {
            mi += 1;
            marks[mi - 1].1
        } else {
            0
        };
        let at = chunk.saturating_sub(base_chunk);
        if !verified.get(at).is_some_and(|&v| v != 0 && mark < v) {
            return false;
        }
    }
    true
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;
    use crate::pagetable::PageU64;

    struct Rig {
        pages: Range<usize>,
        copied: Vec<u64>,
        verified: Vec<u64>,
        written: PageU64,
        asked: u64,
    }

    type Walk = (Vec<Range<usize>>, usize);

    impl Rig {
        fn new(base: usize, pages: usize) -> Self {
            Rig {
                pages: base..base + pages,
                copied: vec![0; pages],
                verified: Vec::new(),
                written: PageU64::new(),
                asked: 0,
            }
        }

        fn ask(&mut self) -> u64 {
            self.asked += 1;
            self.asked
        }

        fn write(&mut self, page: usize) {
            let asking = self.ask();
            self.written.insert(page, asking);
        }

        fn refresh(&mut self, first: usize, last: usize, skip: bool) -> Walk {
            let now = self.ask();
            self.refresh_at(now, first, last, skip, |_| true)
        }

        fn refresh_at(
            &mut self,
            now: u64,
            first: usize,
            last: usize,
            skip: bool,
            whole: impl Fn(usize) -> bool,
        ) -> Walk {
            let mut marks = Vec::new();
            if skip {
                self.written.collect_chunk_marks(first, last + 1, &mut marks);
                if all_unchanged(&self.verified, self.pages.start, first, last, &marks) {
                    return (Vec::new(), last + 1 - first);
                }
            }
            let noted = self.written.collect_range(first, last + 1);
            let mut writes = noted.iter().peekable();
            let mut chunks =
                skip.then(|| Chunks::new(&mut self.verified, self.pages.clone(), &marks));
            let (mut runs, mut run, mut passed) = (Vec::new(), None, 0);
            for span in spans(first, last) {
                if chunks.as_ref().is_some_and(|c| c.unchanged(&span)) {
                    runs.extend(run.take().map(|a| a..span.start));
                    passed += span.len();
                    continue;
                }
                let mut all_fresh = true;
                for page in span.clone() {
                    while writes.peek().is_some_and(|w| w.0 < page) {
                        writes.next();
                    }
                    let write = match writes.peek() {
                        Some(&&(p, w)) if p == page => {
                            writes.next();
                            w
                        }
                        _ => 0,
                    };
                    let at = &mut self.copied[page - self.pages.start];
                    if !fresh(*at, write) {
                        if whole(page) {
                            *at = now;
                        }
                        all_fresh &= fresh(*at, write);
                        run.get_or_insert(page);
                    } else {
                        runs.extend(run.take().map(|a| a..page));
                    }
                }
                if let Some(chunks) = chunks.as_mut() {
                    chunks.walked(&span, all_fresh);
                }
            }
            runs.extend(run.map(|a| a..last + 1));
            (runs, passed)
        }
    }

    #[test]
    fn spans_are_cut_where_chunks_begin() {
        assert_eq!(spans(5, 5).collect::<Vec<_>>(), [5..6]);
        assert_eq!(
            spans(31, 64).collect::<Vec<_>>(),
            [31..32, 32..64, 64..65]
        );
    }

    #[test]
    fn the_first_walk_takes_all_and_the_next_passes_over_all() {
        let mut r = Rig::new(40, 100);
        assert_eq!(r.refresh(40, 139, true), (vec![40..140], 0));
        assert_eq!(r.refresh(40, 139, true), (vec![], 100));
    }

    #[test]
    fn a_write_has_its_chunk_walked_and_no_other() {
        let mut r = Rig::new(0, 128);
        r.refresh(0, 127, true);
        r.write(70);
        assert_eq!(r.refresh(0, 127, true), (vec![70..71], 96));
        assert_eq!(r.refresh(0, 127, true), (vec![], 128));
    }

    #[test]
    fn a_chunk_walked_in_part_is_not_remembered() {
        let mut r = Rig::new(0, 64);
        r.refresh(0, 39, true);
        assert_eq!(r.refresh(0, 63, true), (vec![40..64], 32));
    }

    #[test]
    fn a_page_taken_in_part_keeps_its_chunk_walked() {
        let mut r = Rig::new(0, 32);
        let now = r.ask();
        r.refresh_at(now, 0, 31, true, |p| p != 5);
        assert_eq!(r.refresh(0, 31, true), (vec![5..6], 0));
    }

    #[test]
    fn a_write_numbered_after_the_standing_asking_keeps_its_chunk_walked() {
        let mut r = Rig::new(0, 32);
        r.refresh(0, 31, true);
        let standing = r.ask();
        r.write(3);
        for _ in 0..2 {
            assert_eq!(
                r.refresh_at(standing, 0, 31, true, |_| true),
                (vec![3..4], 0)
            );
        }
        assert_eq!(r.refresh(0, 31, true), (vec![3..4], 0));
        assert_eq!(r.refresh(0, 31, true), (vec![], 32));
    }

    #[test]
    fn a_passed_over_chunk_ends_a_run_where_it_starts() {
        let mut r = Rig::new(0, 96);
        r.refresh(32, 63, true);
        assert_eq!(r.refresh(0, 95, true), (vec![0..32, 64..96], 32));
    }

    #[test]
    fn the_same_runs_with_and_without_the_skip() {
        let (mut on, mut off) = (Rig::new(17, 300), Rig::new(17, 300));
        let mut x: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x % n as u64) as usize
        };
        let (mut standing, mut passed) = (None, 0);
        for _ in 0..20_000 {
            match next(8) {
                0 | 1 => {
                    let p = 17 + next(300);
                    on.write(p);
                    off.write(p);
                }
                2 => {
                    let asking = on.ask();
                    assert_eq!(asking, off.ask());
                    standing = Some(asking);
                }
                3 => standing = None,
                _ => {
                    let a = 17 + next(300);
                    let b = (a + next(200)).min(316);
                    let new = on.ask();
                    assert_eq!(new, off.ask());
                    let now = standing.unwrap_or(new);
                    let (head, tail) = (next(2) == 0, next(2) == 0);
                    let whole = move |p| !(p == a && head || p == b && tail);
                    let (runs_on, skipped) = on.refresh_at(now, a, b, true, whole);
                    let (runs_off, none) = off.refresh_at(now, a, b, false, whole);
                    assert_eq!(runs_on, runs_off);
                    assert_eq!(on.copied, off.copied);
                    assert_eq!(none, 0);
                    passed += skipped;
                }
            }
        }
        assert!(passed > 0);
    }

    #[test]
    #[ignore = "benchmark"]
    fn cold_skip_vs_full_page_walk_bench() {
        use std::time::Instant;

        for (label, total_pages, dirty_pages) in [
            ("16mib_clean", 256usize, &[][..]),
            ("16mib_1dirty", 256usize, &[100usize][..]),
            ("64mib_clean", 1024usize, &[][..]),
            ("64mib_4dirty", 1024usize, &[10usize, 300, 600, 950][..]),
        ] {
            let base = 4096usize;
            let last = base + total_pages - 1;
            let mut on = Rig::new(base, total_pages);
            let mut off = Rig::new(base, total_pages);
            // Warm initial full copy so subsequent passes only refresh new writes.
            on.refresh(base, last, true);
            off.refresh(base, last, false);
            // Seed historical writes across the buffer (realistic steady-state journal).
            for p in (base..=last).step_by(3) {
                on.write(p);
                off.write(p);
            }
            on.refresh(base, last, true);
            off.refresh(base, last, false);

            let iters = 20_000usize;

            let t0 = Instant::now();
            let mut sum_off = 0usize;
            for i in 0..iters {
                if !dirty_pages.is_empty() && i % 4 == 0 {
                    for &d in dirty_pages {
                        off.write(base + d);
                    }
                }
                let (runs, _) = off.refresh(base, last, false);
                sum_off += std::hint::black_box(runs.len());
            }
            let off_us = t0.elapsed().as_secs_f64() * 1e6 / iters as f64;

            let t1 = Instant::now();
            let mut sum_on = 0usize;
            for i in 0..iters {
                if !dirty_pages.is_empty() && i % 4 == 0 {
                    for &d in dirty_pages {
                        on.write(base + d);
                    }
                }
                let (runs, _) = on.refresh(base, last, true);
                sum_on += std::hint::black_box(runs.len());
            }
            let on_us = t1.elapsed().as_secs_f64() * 1e6 / iters as f64;
            assert_eq!(sum_off, sum_on);
            println!("BENCH cold_skip_{label}_walk {off_us:.2} us/refresh");
            println!("BENCH cold_skip_{label}_skip {on_us:.2} us/refresh");
        }
    }
}
