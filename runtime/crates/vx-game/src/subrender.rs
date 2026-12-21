//! More recording threads than the build has: what the layer changes in the
//! title for it, for one exact executable. The mechanism and the order are
//! in `apps/victory` `subrender.rs`.
//!
//! The title records its parallel render phases on five threads. A thread's
//! TLS block has a flag byte (1 on a recording thread) and an index byte
//! (the thread's number), and the title's per-thread data are static tables
//! addressed by the index ("by worker", five elements) or by index + flag
//! ("by slot", six: the render thread's and the five). An added thread gets
//! an index byte the build never used, far enough up that its elements of
//! every table lie behind the title's own, and every table is moved to
//! where it has that room.

/// What a table is addressed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    /// The TLS index byte plus the flag byte: six elements in the build.
    Slot,
    /// The TLS index byte: five elements in the build.
    Worker,
    /// The thread's number among the recording threads (0, 1, 2, ...).
    Thread,
    /// The number of tasks under way when a task is made.
    Rank,
}

/// What an added thread's element of a table starts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    Zero,
    /// Every byte 0xFF: the title's initialisers set the build's elements
    /// to -1, one by one.
    Ones,
    /// The bytes of the build's last element when the recording threads are
    /// first started: until then nothing has addressed that element by
    /// itself, so it holds what the title's initialisers and its "every
    /// element" code made of each.
    Copy,
}

/// A static table of the title's with an element per recording thread.
#[derive(Debug, Clone, Copy)]
pub struct Table {
    /// Its offset in the image and its length there.
    pub rva: usize,
    pub len: usize,
    /// An element's size.
    pub stride: usize,
    /// Where in the table each row's first element lies: one row, or
    /// several the code reaches from the first one's address.
    pub rows: &'static [usize],
    pub by: By,
    pub fill: Fill,
    /// How many instructions of the build address it.
    pub sites: u32,
    /// Instructions that reach it from an address outside it.
    pub extra: &'static [u32],
    /// 32-bit displacements that reach it from a register holding the
    /// address of an object it lies in, which stays: where, and the value.
    pub fields: &'static [(u32, i32)],
    /// Offsets in an element of pointers into the element itself, which a
    /// copy of it has to have aimed at the copy.
    pub fix: &'static [usize],
}

/// Title code rewritten in place: where, and the bytes there.
#[derive(Debug, Clone, Copy)]
pub struct Site {
    pub rva: usize,
    pub old: &'static [u8],
}

/// What is done for the added threads' elements after a call of the
/// title's that finishes the build's last element of an array (its rcx).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// The same call with each added element's address.
    Call,
    /// The last element's bytes copied to each added one: the title makes
    /// the elements alike and copies them itself with memcpy (viewports).
    Copy,
}

/// A call in code that builds or rewrites an array by worker or by slot
/// element by element, written out five or six times: the one on the last
/// element.
#[derive(Debug, Clone, Copy)]
pub struct Built {
    pub call: crate::mips::CallSite,
    pub stride: usize,
    pub by: By,
    pub act: Act,
    /// Where the last element of each array the code has just finished
    /// lies from the call's rcx.
    pub rows: &'static [isize],
    /// The array among `tables` the added elements are in, where the
    /// call's rcx is not its last element (a temporary the title then
    /// stores from).
    pub into: Option<usize>,
}

/// The seven viewports the title allocates for "the thread's slot, or the
/// one after it while the thread has a current viewport", all alike: the
/// added threads' are allocated after the function that makes them and
/// copied from the last after the one that refreshes them.
#[derive(Debug, Clone, Copy)]
pub struct SlotViewports {
    /// The table of their pointers among `tables`.
    pub table: usize,
    pub create: usize,
    pub refresh: usize,
    /// `xmem_new16(size) -> address`, and a viewport's size.
    pub allocate: usize,
    pub size: usize,
}

/// The queue object of async compute, which ends with an event per slot:
/// it is made longer and the added slots' events are made after its
/// constructor.
#[derive(Debug, Clone, Copy)]
pub struct AsyncQueue {
    /// `mov ecx, size` before the allocation and `mov edx, size` before the
    /// sized free.
    pub alloc: Site,
    pub free: Site,
    pub size: usize,
    /// The call of its constructor (`this`).
    pub construct: crate::mips::CallSite,
    /// The events' offset in the object (by slot) and
    /// `frame_event_create_auto() -> handle`.
    pub events_at: usize,
    pub event_create: usize,
}

/// The particle manager's three arrays by worker, which lie inside the
/// object: the object is made longer and the arrays are used at its end.
#[derive(Debug, Clone, Copy)]
pub struct Particles {
    /// `mov ecx, size` before the allocation and `mov edx, size` before the
    /// sized free.
    pub alloc: Site,
    pub free: Site,
    pub size: usize,
    /// The constructor (`this`), which fills the arrays where the build has
    /// them.
    pub constructor: usize,
    /// Each array's offset in the object, its element's size and the byte
    /// its elements are filled with.
    pub arrays: [(usize, usize, u8); 3],
    /// The 32-bit displacements that address an array: offset in the image,
    /// and which array.
    pub uses: &'static [(usize, usize)],
}

#[derive(Debug, Clone, Copy)]
pub struct Subrender {
    pub tables: &'static [Table],
    /// The table of wait semaphores among `tables`, and
    /// `frame_sema_create(initial) -> handle`.
    pub wait_semaphores: usize,
    pub semaphore_create: usize,
    /// Functions that change every slot when called off a recording thread
    /// (`vx_loader` `replay`), each with 0 (it is run again for an
    /// added slot) or the dirty bits it sets in every slot while it stores
    /// to the first only (they are set in the added slots' words). And the
    /// table of the dirty words among `tables`: three rows of a word per
    /// slot.
    pub replay: &'static [(usize, u32)],
    pub dirty_words: usize,
    /// `frame_run_render_phases(list)`: its first call makes the recording
    /// threads.
    pub run_phases: usize,
    /// `mov [count], 5`: the immediate is the instruction's last four bytes.
    pub count: Site,
    /// In `frame_subrender_worker_main`, `mov byte [rax + flag], 1` with the
    /// thread's number in sil and its TLS block in rax; rsi is not read
    /// again.
    pub index_store: Site,
    /// In `frame_worker_tagged_wait_q`, `movzx r10d, byte [rax + index]`:
    /// r10 becomes the waiter's tag (less one) and its semaphore's number.
    pub tag_index: Site,
    /// `cmp reg, 4`: the highest rank that has a page reservation.
    pub rank_bounds: [Site; 3],
    /// `mov byte [g_rdev_async_compute_enabled_q], 1`.
    pub async_compute: Site,
    pub async_queue: AsyncQueue,
    /// `mov byte [mask], 0x1F`: a bit for each recording thread's context,
    /// which takes its "queue slot" (`ctx+0x12300`) from this mask when it
    /// is made; a context without one indexes with -1. The mask is a byte,
    /// so the recording threads are eight at most.
    pub context_slots: Site,
    /// A texture's state record has two pointers per queue slot, five of
    /// each (`first_use_rec` at +0, `worker_xrec` at +0x28): the six
    /// instructions that address them by the slot, in this order: in
    /// `gctx_record_first_use` the load of the first into r12, its store
    /// from r12 and the clearing of the second (record r13, slot rdi); in
    /// `gctx_worker_xrec_get_or_alloc` the load of the second into rbx, its
    /// store from rbx and the clearing of the first (record r14, slot r12).
    pub track_slots: [Site; 6],
    /// The local lights' shadow maps keep a view of each depth target for
    /// each of five recording threads (`[12 rows][5]` of {views, count}, 16
    /// bytes each, by the index byte): the two places in
    /// `rtgt_shadow_zcm_copy_map_q` that take this thread's view, `mov rax,
    /// [rax + rdx]` (rax 16 times the index byte, rdx the row) and the load
    /// of view rcx into r12 at the first, into r15 at the second.
    pub shadow_views: [Site; 2],
    /// In `tex_alloc_state_track`, the call that clears a record just
    /// allocated (rcx).
    pub track_made: crate::mips::CallSite,
    pub built: &'static [Built],
    pub slot_viewports: SlotViewports,
    /// Sizes of objects that end, or are made to end, with an array by
    /// worker (`mov ecx, size` at the allocation, `mov edx, size` at the
    /// sized free), and the size that holds the added elements.
    pub grown: &'static [(Site, u32)],
    /// A function that sets every element of a table (its number in
    /// `tables`) to -1, the build's five by name: the layer does it for the
    /// added ones after it.
    pub reset: (usize, usize),
    pub particles: Particles,
    /// Offsets of the flag and the index bytes in the TLS block.
    pub flag_at: usize,
    pub index_at: usize,
    /// The index bytes of the threads that can be added, in order.
    pub added: &'static [u8],
}

use crate::mips::CallSite;

include!("subrender_table.rs");

pub(crate) const SUBRENDER: Subrender = Subrender {
    tables: TABLES,
    wait_semaphores: SEMAPHORE_TABLE,
    semaphore_create: 0x166_2430,
    replay: REPLAY,
    dirty_words: DIRTY_TABLE,
    run_phases: 0x43C_38A0,
    count: Site { rva: 0x43C_38DC, old: &[0xC7, 0x05, 0x7A, 0x9D, 0x87, 0x05, 0x05, 0x00, 0x00, 0x00] },
    index_store: Site { rva: 0x43C_41DB, old: &[0xC6, 0x80, 0x10, 0x11, 0x00, 0x00, 0x01] },
    tag_index: Site { rva: 0x3_7A5D, old: &[0x44, 0x0F, 0xB6, 0x90, 0x94, 0x12, 0x00, 0x00] },
    rank_bounds: [
        Site { rva: 0x55C_C060, old: &[0x41, 0x83, 0xF9, 0x04] },
        Site { rva: 0x55C_C066, old: &[0x41, 0x83, 0xFA, 0x04] },
        Site { rva: 0x4DE_B657, old: &[0x48, 0x83, 0xF8, 0x04] },
    ],
    async_compute: Site { rva: 0x19F_4F78, old: &[0xC6, 0x05, 0xDA, 0xE9, 0xF4, 0x08, 0x01] },
    context_slots: Site { rva: 0x247_0CE4, old: &[0xC6, 0x05, 0x91, 0xCE, 0x16, 0x05, 0x1F] },
    track_slots: [
        Site { rva: 0x4DB_D74D, old: &[0x4D, 0x8B, 0x64, 0xFD, 0x00] },
        Site { rva: 0x4DB_D7E0, old: &[0x4D, 0x89, 0x64, 0xFD, 0x00] },
        Site { rva: 0x4DB_D7E9, old: &[0x49, 0xC7, 0x44, 0xFD, 0x28, 0x00, 0x00, 0x00, 0x00] },
        Site { rva: 0x4DB_E4EF, old: &[0x4B, 0x8B, 0x5C, 0xE6, 0x28] },
        Site { rva: 0x4DB_E572, old: &[0x4B, 0x89, 0x5C, 0xE6, 0x28] },
        Site { rva: 0x4DB_E57C, old: &[0x4B, 0xC7, 0x04, 0xE6, 0x00, 0x00, 0x00, 0x00] },
    ],
    shadow_views: [
        Site { rva: 0x106_4B45, old: &[0x48, 0x8B, 0x04, 0x10, 0x4C, 0x8B, 0x24, 0xC8] },
        Site { rva: 0x106_5347, old: &[0x48, 0x8B, 0x04, 0x10, 0x4C, 0x8B, 0x3C, 0xC8] },
    ],
    track_made: CallSite { rva: 0x48_D881, bytes: [0xE8, 0xFA, 0x2C, 0xAB, 0x05] },
    async_queue: AsyncQueue {
        alloc: Site { rva: 0x247_89AC, old: &[0xB9, 0x60, 0x08, 0x00, 0x00] },
        free: Site { rva: 0x248_B607, old: &[0xBA, 0x60, 0x08, 0x00, 0x00] },
        size: 0x860,
        construct: CallSite { rva: 0x247_89C8, bytes: [0xE8, 0xA3, 0x1C, 0x00, 0x00] },
        events_at: 0x830,
        event_create: 0x19E_CD00,
    },
    built: &[
        // `frame_viewport_ctor_q` on element 4 of a static array of
        // viewports by worker: a static initialiser's, and three a function
        // builds at its first call on the thread that makes it.
        Built { call: CallSite { rva: 0x325_219D, bytes: [0xE8, 0xFE, 0xF5, 0xF7, 0x01] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x32B_2E09, bytes: [0xE8, 0x92, 0xE9, 0xF1, 0x01] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x32B_439B, bytes: [0xE8, 0x00, 0xD4, 0xF1, 0x01] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x106_5E98, bytes: [0xE8, 0x03, 0xB9, 0x16, 0x04] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x354_C846, bytes: [0xE8, 0x55, 0x4F, 0xC8, 0x01] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        // The last write to element 4 where two of them are rewritten at
        // every call of their user.
        Built { call: CallSite { rva: 0x106_5707, bytes: [0xE8, 0x54, 0xAE, 0xED, 0x04] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x1D_C3DE, bytes: [0xE8, 0x5D, 0x57, 0xFF, 0x04] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        // The render-phase objects' viewports by worker (post effects,
        // alpha, mirror, and the G-buffer's three arrays): element 4 in the
        // constructor, and in the method that rewrites all of them every
        // frame, where its last call sits on the second array's element.
        Built { call: CallSite { rva: 0x5D4_48D7, bytes: [0xE8, 0xC4, 0xCE, 0x48, 0xFF] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x32B_5CB1, bytes: [0xE8, 0xEA, 0xBA, 0xF1, 0x01] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x1D1_8650, bytes: [0xE8, 0x0B, 0x7F, 0x22, 0x04] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x5C0_C668, bytes: [0xE8, 0x33, 0x51, 0x5C, 0xFF] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x5C0_C6A4, bytes: [0xE8, 0xF7, 0x50, 0x5C, 0xFF] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x5C0_C6E0, bytes: [0xE8, 0xBB, 0x50, 0x5C, 0xFF] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x200_EC63, bytes: [0xE8, 0xE8, 0x6B, 0x34, 0x03] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x557_74CC, bytes: [0xE8, 0x7F, 0xE3, 0xDD, 0xFF] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0xCD_FE4D, bytes: [0xE8, 0x0E, 0x07, 0x26, 0x05] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[0], into: None },
        Built { call: CallSite { rva: 0x65_4996, bytes: [0xE8, 0xA5, 0xD1, 0xB7, 0x04] }, stride: 0x730, by: By::Worker, act: Act::Copy, rows: &[-0x23F0, 0, 0x23F0], into: None },
        // `desc_view_pool_alloc_thunk(&handle)` for slot 5's staging
        // descriptor: the handle comes back in a temporary.
        Built { call: CallSite { rva: 0x247_92E5, bytes: [0xE8, 0x76, 0x4B, 0xBF, 0xFD] }, stride: 8, by: By::Slot, act: Act::Call, rows: &[0], into: Some(STAGING_TABLE) },
    ],
    slot_viewports: SlotViewports { table: VIEWPORT_POINTERS_TABLE, create: 0x580_45B0, refresh: 0x249_3310, allocate: 0x4F9_7130, size: 0x730 },
    // The four render-phase objects, as long as index byte 25 needs.
    grown: &[
        (Site { rva: 0x1D8_86E7, old: &[0xB9, 0x90, 0x2B, 0x00, 0x00] }, 0xC260),
        (Site { rva: 0x32B_0B04, old: &[0xBA, 0x90, 0x2B, 0x00, 0x00] }, 0xC260),
        (Site { rva: 0x1D8_8669, old: &[0xB9, 0xE0, 0x2B, 0x00, 0x00] }, 0xC2A0),
        (Site { rva: 0x32B_9E34, old: &[0xBA, 0xE0, 0x2B, 0x00, 0x00] }, 0xC2A0),
        (Site { rva: 0x1D8_85FF, old: &[0xB9, 0x60, 0x99, 0x00, 0x00] }, 0xC290),
        (Site { rva: 0x329_B604, old: &[0xBA, 0x60, 0x99, 0x00, 0x00] }, 0xC290),
        (Site { rva: 0x1D8_81A5, old: &[0xB9, 0xC0, 0x73, 0x00, 0x00] }, 0x1_1510),
        (Site { rva: 0x329_6154, old: &[0xBA, 0xC0, 0x73, 0x00, 0x00] }, 0x1_1510),
    ],
    reset: (0x51_1AF0, RESET_TABLE),
    particles: Particles {
        alloc: Site { rva: 0x15E_08D1, old: &[0xB9, 0xB0, 0xB7, 0x02, 0x00] },
        free: Site { rva: 0x4AD_E444, old: &[0xBA, 0xB0, 0xB7, 0x02, 0x00] },
        size: 0x2_B7B0,
        constructor: 0x58A_4210,
        arrays: [(0x2_95E8, 4, 0xFF), (0x2_95FC, 4, 0xFF), (0x2_9610, 1, 0)],
        uses: PARTICLE_USES,
    },
    flag_at: 0x1110,
    index_at: 0x1294,
    // Far enough up that an added thread's element lies behind everything
    // of the build's in the arrays that have rows or fields behind them
    // (the dirty words' three rows of six; a phase object's viewports with
    // its other fields after them), and five in a row because rows of five
    // and of six lie back to back: two index bytes 5, 6, 7, 10, 12 or 14
    // apart would share an element.
    added: &[21, 22, 23, 24, 25],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_well_formed_and_distinct() {
        assert_eq!(TABLES.len(), 52);
        for (i, t) in TABLES.iter().enumerate() {
            assert!(t.rva != 0, "table {i}");
            assert!(t.len > 0 && t.stride > 0, "table {i}");
            assert_eq!(
                t.len % t.stride,
                0,
                "table {i}: len {} stride {}",
                t.len,
                t.stride
            );
            assert!(!t.rows.is_empty(), "table {i}");
            assert_eq!(t.rows[0], 0, "table {i}");
            for &row in t.rows {
                assert!(row < t.len, "table {i}: row {row:#x} outside {:#x}", t.len);
                assert_eq!(
                    row % t.stride,
                    0,
                    "table {i}: row {row:#x} stride {}",
                    t.stride
                );
            }
            for &fix in t.fix {
                assert!(
                    fix < t.stride,
                    "table {i}: fix {fix:#x} stride {}",
                    t.stride
                );
            }
            // Displacements and extra sites are listed in address order.
            let fields: Vec<u32> = t.fields.iter().map(|f| f.0).collect();
            assert!(fields.windows(2).all(|w| w[0] < w[1]), "table {i}: fields");
            assert!(t.extra.windows(2).all(|w| w[0] < w[1]), "table {i}: extra");
            // No other table starts inside this one.
            for (j, o) in TABLES.iter().enumerate() {
                if i != j {
                    assert!(
                        o.rva < t.rva || o.rva >= t.rva + t.len,
                        "table {j} at {:#x} inside table {i} at {:#x}..{:#x}",
                        o.rva,
                        t.rva,
                        t.rva + t.len
                    );
                }
            }
        }
    }

    #[test]
    fn table_constants_name_their_tables() {
        let staging = &TABLES[STAGING_TABLE];
        assert_eq!(
            (staging.len, staging.stride, staging.by, staging.fill),
            (0x30, 8, By::Slot, Fill::Zero)
        );
        assert_eq!(staging.len / staging.stride, 6);

        let viewports = &TABLES[VIEWPORT_POINTERS_TABLE];
        assert_eq!(
            (viewports.len, viewports.stride, viewports.by),
            (0x38, 8, By::Slot)
        );
        assert_eq!(viewports.len / viewports.stride, 7);

        let sems = &TABLES[SEMAPHORE_TABLE];
        assert_eq!(
            (sems.len, sems.stride, sems.by, sems.fill),
            (0x28, 8, By::Thread, Fill::Zero)
        );
        assert_eq!(sems.len / sems.stride, 5);

        let dirty = &TABLES[DIRTY_TABLE];
        assert_eq!(
            (dirty.len, dirty.stride, dirty.by, dirty.fill),
            (0x48, 4, By::Slot, Fill::Copy)
        );
        assert_eq!(dirty.rows, &[0, 0x18, 0x30]);
        assert_eq!(dirty.len / dirty.stride, 18);

        let reset = &TABLES[RESET_TABLE];
        assert_eq!(
            (reset.len, reset.stride, reset.by, reset.fill),
            (0x14, 4, By::Worker, Fill::Ones)
        );
        assert_eq!(reset.len / reset.stride, 5);

        // The constant points at the row named in the table comment.
        assert_eq!(dirty.rva, 0x8FCF880);
        assert_eq!(reset.rva, 0x9C3B770);
        assert_eq!(sems.rva, 0x75DEFC0);
        assert_eq!(staging.rva, 0x75E75A0);
        assert_eq!(viewports.rva, 0x87669C0);

        assert_eq!(SUBRENDER.tables.len(), TABLES.len());
        assert_eq!(SUBRENDER.wait_semaphores, SEMAPHORE_TABLE);
        assert_eq!(SUBRENDER.dirty_words, DIRTY_TABLE);
        assert_eq!(SUBRENDER.reset.1, RESET_TABLE);
        assert_eq!(SUBRENDER.slot_viewports.table, VIEWPORT_POINTERS_TABLE);
    }

    #[test]
    fn built_references_valid_tables_and_strides() {
        assert!(!SUBRENDER.built.is_empty());
        for (i, b) in SUBRENDER.built.iter().enumerate() {
            assert!(!b.call.bytes.is_empty(), "built {i}");
            assert!(b.stride > 0, "built {i}");
            assert!(!b.rows.is_empty(), "built {i}");
            for &row in b.rows {
                assert_eq!(
                    row % b.stride as isize,
                    0,
                    "built {i}: row {row:#x} stride {:#x}",
                    b.stride
                );
            }
            if let Some(into) = b.into {
                let t = SUBRENDER.tables.get(into).expect("into in tables");
                assert_eq!(t.by, b.by, "built {i}");
            }
        }
        // Only the staging-descriptor copy writes into a table, and it is the
        // one built by call.
        let into: Vec<usize> = SUBRENDER.built.iter().filter_map(|b| b.into).collect();
        assert_eq!(into, [STAGING_TABLE]);
        let last = SUBRENDER.built.last().expect("built");
        assert_eq!((last.act, last.by, last.stride), (Act::Call, By::Slot, 8));
        // One built call takes three rows behind its rcx.
        assert!(
            SUBRENDER
                .built
                .iter()
                .any(|b| b.rows == [-0x23F0, 0, 0x23F0])
        );
        assert!(
            SUBRENDER
                .built
                .iter()
                .all(|b| b.by == By::Worker || b.into.is_some())
        );
        // The slot viewports table's stride matches the viewport size.
        assert_eq!(SUBRENDER.slot_viewports.size, 0x730);
        assert_eq!(TABLES[VIEWPORT_POINTERS_TABLE].stride, 8);
    }

    #[test]
    fn replay_is_ascending_and_particles_use_valid_arrays() {
        assert!(!SUBRENDER.replay.is_empty());
        for w in SUBRENDER.replay.windows(2) {
            assert!(w[0].0 < w[1].0, "replay {:#x} then {:#x}", w[0].0, w[1].0);
        }
        // Every replay is a function address, and the dirty masks are bits
        // that fit the slot's dirty word.
        assert!(SUBRENDER.replay.iter().all(|r| r.0 != 0));
        assert!(SUBRENDER.replay.iter().any(|r| r.1 != 0));
        let masks: Vec<u32> = SUBRENDER
            .replay
            .iter()
            .map(|r| r.1)
            .filter(|&m| m != 0)
            .collect();
        assert!(
            masks.iter().all(|m| *m != 0 && m & !0xFFF == 0),
            "masks {masks:x?}"
        );
        assert_eq!(
            masks,
            [
                0x800, 0x410, 0x100, 0x100, 0x100, 0x100, 0x618, 0x618, 0x800, 0x800, 0x800, 0x800,
                0x20
            ]
        );

        let p = &SUBRENDER.particles;
        assert_eq!(p.arrays.len(), 3);
        assert!(
            p.arrays.windows(2).all(|w| w[0].0 < w[1].0),
            "array offsets"
        );
        for (i, &(off, size, fill)) in p.arrays.iter().enumerate() {
            assert!(off > 0 && off < p.size, "array {i}");
            assert!(size > 0 && size <= 4, "array {i}");
            assert!(fill == 0xFF || fill == 0, "array {i}");
        }
        assert!(!p.uses.is_empty());
        for &(rva, array) in p.uses {
            assert!(rva != 0, "use {rva:#x}");
            assert!(array < p.arrays.len(), "use {rva:#x} array {array}");
        }
        // All three arrays are used, and each array's uses are in address
        // order with no repeats.
        for array in 0..p.arrays.len() {
            let rvas: Vec<usize> = p
                .uses
                .iter()
                .filter(|u| u.1 == array)
                .map(|u| u.0)
                .collect();
            assert!(!rvas.is_empty(), "array {array} unused");
            assert!(rvas.windows(2).all(|w| w[0] < w[1]), "array {array} order");
        }
        // The fill bytes match how the constructor sets each array (two -1
        // arrays and one zero array).
        assert_eq!(p.arrays.map(|a| a.2), [0xFF, 0xFF, 0]);
    }

    #[test]
    fn sites_carry_their_expected_instruction_bytes() {
        // count: `mov dword [rip+...], 5`.
        assert_eq!(SUBRENDER.count.old.len(), 10);
        assert_eq!(&SUBRENDER.count.old[..2], &[0xC7, 0x05]);
        assert_eq!(&SUBRENDER.count.old[6..], &[0x05, 0x00, 0x00, 0x00]);
        // index_store: `mov byte [rax+0x1110], 1`.
        assert_eq!(
            SUBRENDER.index_store.old,
            &[0xC6, 0x80, 0x10, 0x11, 0x00, 0x00, 0x01]
        );
        // context_slots: `mov byte [rip+...], 0x1F`.
        assert_eq!(SUBRENDER.context_slots.old.len(), 7);
        assert_eq!(SUBRENDER.context_slots.old[6], 0x1F);
        // async_compute: `mov byte [rip+...], 1`.
        assert_eq!(SUBRENDER.async_compute.old.len(), 7);
        assert_eq!(SUBRENDER.async_compute.old[6], 0x01);
        // rank_bounds: three `cmp ..., 4`.
        for s in &SUBRENDER.rank_bounds {
            assert_eq!(s.old.len(), 4);
            assert_eq!(s.old[3], 0x04);
        }
        // track_slots: three 5-byte loads/stores and three zero stores (9 and 8 bytes).
        let lens: Vec<usize> = SUBRENDER.track_slots.iter().map(|s| s.old.len()).collect();
        assert_eq!(lens, [5, 5, 9, 5, 5, 8]);
        for s in SUBRENDER.track_slots.iter().skip(2).step_by(3) {
            assert!(s.old.ends_with(&[0, 0, 0, 0]));
        }
        // shadow_views: two 8-byte forms.
        assert!(SUBRENDER.shadow_views.iter().all(|s| s.old.len() == 8));
        assert_eq!(SUBRENDER.shadow_views[0].old[0], 0x48);
        assert_eq!(SUBRENDER.shadow_views[1].old[0], 0x48);
        // async_queue: `mov ecx/edx, 0x860` and the size field agrees.
        assert_eq!(
            SUBRENDER.async_queue.alloc.old,
            &[0xB9, 0x60, 0x08, 0x00, 0x00]
        );
        assert_eq!(
            SUBRENDER.async_queue.free.old,
            &[0xBA, 0x60, 0x08, 0x00, 0x00]
        );
        assert_eq!(SUBRENDER.async_queue.size, 0x860);
        assert!(SUBRENDER.async_queue.events_at < SUBRENDER.async_queue.size);
        // grown: pairs of `mov ecx/edx, size` and a larger grown size.
        assert_eq!(SUBRENDER.grown.len(), 8);
        for pair in SUBRENDER.grown.chunks(2) {
            assert_eq!(pair[0].0.old[0], 0xB9);
            assert_eq!(pair[1].0.old[0], 0xBA);
            assert_eq!(pair[0].0.old[1..], pair[1].0.old[1..]);
        }
    }

    #[test]
    fn added_indices_are_beyond_the_build_and_apart_from_colliding_gaps() {
        let added = SUBRENDER.added;
        assert_eq!(added, [21, 22, 23, 24, 25]);
        assert!(added.windows(2).all(|w| w[0] < w[1]));
        // The build uses index bytes 0..4.
        assert!(added.iter().all(|&a| a > 4));
        // Rows of five and six lie back to back: gaps of 5, 6, 7, 10, 12 or
        // 14 would share an element.
        for (i, &a) in added.iter().enumerate() {
            for &b in &added[i + 1..] {
                let gap = b - a;
                assert!(
                    !matches!(gap, 5 | 6 | 7 | 10 | 12 | 14),
                    "indices {a} and {b} are {gap} apart"
                );
            }
        }
        assert!(SUBRENDER.flag_at != SUBRENDER.index_at);
        assert!(SUBRENDER.flag_at != 0 && SUBRENDER.index_at != 0);
    }
}
