//! Host memory for the textures the title fills, and for their staging
//! buffers, cut from blocks made once.
//!
//! Each such texture had an allocation of its own and its staging buffer
//! another. On an RX 7900 XTX an allocation takes about 310 microseconds
//! whatever its size, on one thread (`texture::allocation_costs`), and a
//! texture cut from a block 6: the pass that makes the textures shaders
//! pick by index (`draw.rs` `heap_textures`) got through 350-500 of the
//! 24,000 queued when the world loads in each of its 250 ms turns, some
//! forty seconds of a world without its textures.
//! `VICTORY_TEXTURE_POOL=0` makes every one an allocation of its own again.
//!
//! A piece given back is used again only two seconds later (nothing the card
//! was told before that is still running: Windows resets a card that takes
//! that long over one submission), and by then no list names it (the owners' rule, as for allocations of their own): a
//! texture's piece comes back when the last reference to the host texture
//! goes (an object of ours the texture holds says so), a staging buffer's
//! when the last list that recorded its copy is reset.

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, HRESULT, IUnknown, Interface};

/// Bytes of a block; pieces of more than half of one are not pooled (with
/// blocks made ahead, [`ahead`]: of more than one).
const BLOCK: u64 = 64 << 20;
/// Blocks with nothing in them that are kept.
const SPARE: usize = 2;
/// The same while the card has room ([`room`]): 4 GiB of them.
const SPARE_KEPT: usize = 64;
/// The same of blocks of staging buffers, which are the PC's memory: run
/// crash-1 held 5.2 GB of them.
const STAGING_KEPT: usize = 8;
/// How many are kept now.
static SPARES: AtomicUsize = AtomicUsize::new(SPARE);

/// The most empty blocks the switches let stay: [`SPARE_KEPT`] with
/// [`crate::host::keep_freed`] and the PC not short of memory, else
/// [`SPARE`]; with the memory budgets on (`VICTORY_MEM_BUDGET`) at most a
/// sixth of the card's own memory's budget
/// (`crate::residency::texture_spares`).
pub(crate) fn most_spares() -> usize {
    let pressure = crate::residency::on() && crate::residency::pressured();
    crate::residency::texture_spares(if crate::host::keep_freed() && !pressure { SPARE_KEPT } else { SPARE })
}

/// Sets how many empty blocks stay, by the card's memory (budget and use),
/// and lets the others go now. Asked once a second.
///
/// Empty blocks are the card's memory in use as much as any texture: only
/// as many stay as fit in half of what is left under the texture line
/// (`crate::vram::plan`), none at or past it, and never more than
/// [`most_spares`]. (They were [`SPARE_KEPT`] below 85 % of the budget
/// counted with them, [`SPARE`] above: a 16 GB card was allowed 40 of them,
/// 2.5 GB, while new textures waited for room.) One stays while blocks are
/// made ahead to ripen (`VICTORY_RIPE_BLOCKS`; 64 MiB): without one a
/// texture is cut from a block made that moment (the device losses of runs
/// n08 and n11), and the copies made smaller under pressure need blocks too.
pub(crate) fn room(memory: Option<[u64; 4]>) {
    let most = most_spares();
    let limit = match crate::vram::plan_for(memory) {
        Some(plan) => {
            let ripening = usize::from(ahead() > 0);
            plan.spares.max(ripening).min(most.max(ripening))
        }
        None => spares(memory, crate::host::keep_freed()).min(most),
    };
    // (None while short of commit: an empty block is charged twice.)
    let limit = if crate::commit::short() { 0 } else { limit };
    SPARES.store(limit, Ordering::Relaxed);
    let tick = now();
    let drain = crate::vram::plan_for(memory).map_or(0, |p| p.drain);
    if let Ok(mut pool) = TEXTURES.try_lock() {
        let before = pool.blocks();
        pool.reclaim(tick, limit, true);
        let gone = before.saturating_sub(pool.blocks());
        crate::vram::COUNTS[crate::vram::SPARES_LET_GO].fetch_add(gone as u64, Ordering::Relaxed);
        pool.drain(drain, DRAIN_MOST);
        DRAINING_NOW.store(pool.blocks.iter().flatten().filter(|b| b.draining).count(), Ordering::Relaxed);
    }
    // Staging blocks are the PC's memory (upload memory, write-combined):
    // empty ones stay by what the PC has free, not by the card's budget
    // ([`staging_spares`]).
    let free = crate::host::available_physical_ram();
    if !crate::residency::on() {
        if let Some(limit) = staging_spares(free)
            && let Ok(mut pool) = STAGING.try_lock()
        {
            pool.reclaim(tick, limit, true);
        }
        return;
    }
    // (`VICTORY_RESIDENCY=1`, codec-d/cool_fox c64fc9b4/e94d277a: fewer
    // staging spares while the system is short of memory, and idle blocks
    // let go now, not at the pool's next allocation.)
    let pressure = crate::residency::pressured();
    if let Ok(mut pool) = STAGING.try_lock() {
        let staging_limit = if crate::residency::critical_commit() || crate::commit::short() {
            0
        } else if pressure {
            1
        } else {
            let by_card = spares(memory, crate::host::keep_freed()).min(most);
            staging_spares(free).map_or(by_card, |by_ram| by_ram.min(by_card))
        };
        pool.reclaim(tick, staging_limit, true);
    }
}

/// The empty staging blocks kept with `free` bytes of the PC's memory free
/// (`VICTORY_STAGING_SPARES` says a number instead): one under 6 GB free,
/// two under 12 GB, else no bound of its own (`None`). The owner's run of
/// 2026-11-27 kept 576 MB of staging blocks with 2.9 GB of 31 GB free.
pub(crate) fn staging_spares(free: Option<u64>) -> Option<usize> {
    static SET: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    if let Some(n) = *SET.get_or_init(|| std::env::var("VICTORY_STAGING_SPARES").ok().and_then(|v| v.trim().parse().ok())) {
        return Some(n);
    }
    staging_spares_for(free)
}

fn staging_spares_for(free: Option<u64>) -> Option<usize> {
    const GB: u64 = 1 << 30;
    match free? {
        f if f < 6 * GB => Some(1),
        f if f < 12 * GB => Some(2),
        _ => None,
    }
}

fn spares(memory: Option<[u64; 4]>, keep: bool) -> usize {
    match memory {
        Some([budget, used, ..]) if keep && u128::from(used) * 100 < u128::from(budget) * 85 => SPARE_KEPT,
        _ => SPARE,
    }
}

/// Milliseconds until a piece given back is used again. (It was three
/// frames, a tenth of a second while the title shows a loading screen at 30
/// a second, with up to 18 submissions in the air.)
const REST: u64 = 2500;

fn now() -> u64 {
    crate::host::now_ms()
}

/// `VICTORY_POOL_REST_FENCE=1` (1G of `docs/memory-and-remap-review.md`;
/// off by default): a piece of staging memory given back is used again once
/// every submission begun or waiting when it came back has finished, the
/// rule `crate::host::retire` drops objects by, instead of after [`REST`]
/// whatever the card did. Streaming bursts give back hundreds of MB a
/// second: with 2.5 s of rest each, the staging blocks grow by that much.
///
/// `VICTORY_POOL_REST_FENCE=2`: the pieces of texture blocks too
/// ([`textures_rest_by_fence`]).
pub(crate) fn rest_by_fence() -> bool {
    rest_fence_level() >= 1
}

/// `VICTORY_POOL_REST_FENCE`: the level in force, 0 (unset), 1 or 2.
fn rest_fence_level() -> u8 {
    rest_fence().0
}

/// The level of `VICTORY_POOL_REST_FENCE` in force, and whether 2 was asked
/// for and refused ([`fence_level`]: said once in the log, and on the
/// memory line).
pub(crate) fn rest_fence() -> (u8, bool) {
    static LEVEL: std::sync::OnceLock<(u8, bool)> = std::sync::OnceLock::new();
    *LEVEL.get_or_init(|| {
        let asked = match std::env::var("VICTORY_POOL_REST_FENCE").as_deref() {
            Ok("1") => 1,
            Ok("2") => 2,
            _ => 0,
        };
        const OWNER: &str = "VICTORY_RETIRE_BY_OWNER";
        const HOLD: &str = "VICTORY_HOLD_NAMED";
        let owner = !crate::switch::alternates(OWNER) && std::env::var_os(OWNER).is_none_or(|v| v != "0");
        let hold = !crate::switch::alternates(HOLD) && std::env::var_os(HOLD).is_some_and(|v| v == "1");
        let level = fence_level(asked, owner, hold);
        if level != asked {
            tracing::warn!(
                owner_rule_on_for_the_run = owner,
                hold_named_on_for_the_run = hold,
                "VICTORY_POOL_REST_FENCE=2 is refused and level 1 is in force (texture pieces rest by time): by fence, a texture's memory is another's once the submissions of that moment finish, so every list must hold what it names for the whole run. That needs VICTORY_RETIRE_BY_OWNER not 0 and VICTORY_HOLD_NAMED=1, neither named in VICTORY_AB"
            );
        }
        (level, level != asked)
    })
}

/// The level in force when `asked` is: 2 only while every list holds what
/// it names for the whole run, `owner` (the owner rule on, not alternating)
/// and `hold` (`VICTORY_HOLD_NAMED=1`, not alternating); else 1. A list
/// recorded and not sent that names a texture without holding it would
/// execute into memory another texture has by then: copies, resolves,
/// clears and read-backs without the second, barriers and targets without
/// the first or in its off phases.
fn fence_level(asked: u8, owner: bool, hold: bool) -> u8 {
    if asked >= 2 && !(owner && hold) { 1 } else { asked }
}

/// `VICTORY_POOL_REST_FENCE=2` (retirement by ownership; off by default):
/// a texture's piece of a block, given back when the last reference to the
/// texture goes, is used again once every submission begun or waiting at
/// that moment has finished, instead of after [`REST`] whatever the card
/// did. The texture's last reference goes only after the submissions that
/// could read it (`crate::host::retire`, and the slots' and lists' own
/// references); the time also covered lists recorded and not sent that
/// named a texture without holding it, which holding closes
/// (`VICTORY_RETIRE_BY_OWNER`, `VICTORY_HOLD_NAMED=1`). Without both for
/// the whole run it is refused: level 1 is in force ([`fence_level`]).
/// Read once: pieces resting by one rule and the other would lie in one
/// line, whose order the rules share.
pub(crate) fn textures_rest_by_fence() -> bool {
    rest_fence_level() >= 2
}

/// Since the start: pieces given back to rest by fence, of staging memory
/// and of texture blocks.
pub(crate) static FENCED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_POOL").is_none_or(|v| v != "0"))
}

/// How many blocks of textures are made ahead, so that one has been there
/// for a while when its first piece is taken (`VICTORY_RIPE_BLOCKS`, 12;
/// 0: none, and new blocks are used at once, as before).
///
/// A page fault of lists already on the card, in a texture made the same
/// tenth of a second as the first piece of a block made for it, lost the
/// device in runs n08 and n11 (2026-11-25): the title gives a slot that
/// those lists read by index a new texture. Why the card does not have the
/// new block's addresses yet is not known (n11 waited for `MakeResident`;
/// `indirect::tests::new_blocks_under_readers` never loses it). A block that
/// every submission begun before its making has left behind ([`Ripe`]) has
/// no such lists: pieces are cut from those first.
fn ahead() -> usize {
    static AHEAD: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AHEAD.get_or_init(|| std::env::var("VICTORY_RIPE_BLOCKS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(12))
}

/// Submissions begun and finished ([`crate::host::submissions`]), and how
/// many blocks to make ahead (0: every block is ripe at once).
#[derive(Clone, Copy)]
struct Ripe {
    started: u64,
    finished: u64,
    ahead: usize,
}

impl Ripe {
    const ALL: Ripe = Ripe { started: 0, finished: 0, ahead: 0 };

    fn now() -> Ripe {
        let (started, finished) = crate::host::submissions();
        // Not more than are kept ([`room`]): they would go and be made again.
        let mut ahead = ahead().min(SPARES.load(Ordering::Relaxed));
        if blocks_by_plan()
            && let Some(plan) = crate::vram::plan_lately()
        {
            ahead = plan_ahead(ahead, plan.state, plan.spares, crate::commit::short());
        }
        Ripe { started, finished, ahead }
    }

    fn is<B>(self, block: &Block<B>) -> bool {
        self.ahead == 0 || block.made <= self.finished
    }
}

/// Whether texture blocks follow the card's plan (`VICTORY_BLOCKS_BY_PLAN`,
/// off unless `1`): no new block while the plan refuses them
/// (`crate::vram::Plan::new_blocks`: the system counts the card at or past
/// the line) and no blocks made ahead then; a texture that fits no free
/// range is made from fewer levels so that it fits one
/// (`resource::hosted`), and a committed texture only if even that does
/// not fit. Before, the plan's "refused" was only said: the run of
/// 2026-11-27 16:02 stood at 106 % of the budget with 2,415 MB free inside
/// 64 blocks, and blocks went on being made ahead.
pub(crate) fn blocks_by_plan() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BLOCKS_BY_PLAN").is_some_and(|v| v == "1"))
}

/// The blocks made ahead with the plan: none while tight, over or short of
/// commit; else at most `ripe` (`VICTORY_RIPE_BLOCKS`, already bounded by
/// the spares kept) and the plan's spares, and one at least while the card
/// is roomy or calm (a texture cut from a block made that moment lost the
/// device in runs n08 and n11).
pub(crate) fn plan_ahead(ripe: usize, state: crate::vram::State, spares: usize, short_of_commit: bool) -> usize {
    use crate::vram::State;
    if short_of_commit || matches!(state, State::Tight | State::Over) || ripe == 0 {
        return 0;
    }
    ripe.min(spares).max(1)
}

/// Since the start: blocks the plan refused, textures then made from
/// fewer levels into a block's free range, textures made committed all the
/// same (not cut from a block at all), and textures for which one block was
/// made all the same.
pub(crate) static BY_PLAN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

thread_local! {
    /// The last `texture` on this thread found no room and the plan
    /// refused a new block.
    static REFUSED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`texture`] on this thread may make one block though the plan
    /// refuses them ([`grow_all_the_same`]).
    static GROW_ANYWAY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether `plan` refuses new texture blocks: only past the budget by the
/// system's count (`State::Over`). At the line (tight) it refused them too,
/// and the run of 2026-11-27 20:37 made 24,644 textures committed instead
/// (72,877 refusals, 486 made from fewer levels): each its own allocation of
/// the same card bytes, made on the submitting thread, the frame from 30 to
/// 24 a second. Tight now means: no blocks made ahead, one at a time.
pub(crate) fn refuses_blocks(plan: &crate::vram::Plan) -> bool {
    !plan.new_blocks && plan.state == crate::vram::State::Over
}

/// [`texture`] with one block made all the same if none has room: for a
/// texture refused a block whose fewer levels did not fit either, rather
/// than a committed texture (`resource::hosted`).
///
/// # Safety
/// As [`texture`].
pub(crate) unsafe fn grow_all_the_same(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    GROW_ANYWAY.set(true);
    // SAFETY: the caller's.
    let made = unsafe { texture(device, desc, state) };
    GROW_ANYWAY.set(false);
    if made.is_some() {
        BY_PLAN[3].fetch_add(1, Ordering::Relaxed);
    }
    made
}

/// Whether the last [`texture`] on this thread was refused by the plan
/// (and forgets it).
pub(crate) fn take_refused_by_plan() -> bool {
    REFUSED.replace(false)
}

/// Pieces cut from blocks that were not ripe, for want of a ripe one.
static UNRIPE: AtomicU64 = AtomicU64::new(0);

/// The free ranges of a block: start and length, never two that touch; and
/// their bytes.
struct Ranges(BTreeMap<u64, u64>, u64);

impl Ranges {
    fn new(size: u64) -> Ranges {
        Ranges(BTreeMap::from([(0, size)]), size)
    }

    /// Bytes free.
    fn free(&self) -> u64 {
        self.1
    }

    /// The lowest place for `len` bytes at a multiple of `align`.
    fn take(&mut self, len: u64, align: u64) -> Option<u64> {
        let (start, size, at) = self.0.iter().find_map(|(&start, &size)| {
            let at = start.next_multiple_of(align);
            (at + len <= start + size).then_some((start, size, at))
        })?;
        self.0.remove(&start);
        if at > start {
            self.0.insert(start, at - start);
        }
        if at + len < start + size {
            self.0.insert(at + len, start + size - at - len);
        }
        self.1 -= len;
        Some(at)
    }

    fn give(&mut self, mut start: u64, mut len: u64) {
        self.1 += len;
        if let Some((&before, &size)) = self.0.range(..start).next_back()
            && before + size == start
        {
            self.0.remove(&before);
            (start, len) = (before, len + size);
        }
        if let Some(size) = self.0.remove(&(start + len)) {
            len += size;
        }
        self.0.insert(start, len);
    }

    fn whole(&self, size: u64) -> bool {
        self.0.get(&0) == Some(&size)
    }
}

/// A part of a block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Piece {
    block: usize,
    start: u64,
    len: u64,
}

struct Block<B> {
    memory: B,
    free: Ranges,
    /// The end of the highest piece ever taken: above it the memory is as
    /// it was made (zeros).
    used_to: u64,
    /// The newest submission begun when it was made ([`Ripe`]).
    made: u64,
    /// When that was (ms).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    since: u64,
    /// Being emptied (`crate::vram::Plan::drain`): nothing new is cut from
    /// it while other blocks have room, its copies are moved out, and it is
    /// let go once empty.
    draining: bool,
    /// Not drained before this (ms): it held copies that cannot be made
    /// again elsewhere ([`give_up_draining`]).
    no_drain_until: u64,
}

/// The order blocks are tried in for a new piece: the fullest first (the
/// least free), so that sparse blocks empty out and can be let go, where
/// the first with room was taken before (64 blocks of the owner's run held
/// 2.4 GB free among them); draining ones last. `blocks`: (index, free
/// bytes, draining).
fn fill_order(blocks: &[(usize, u64, bool)]) -> Vec<usize> {
    let mut order: Vec<(bool, u64, usize)> = blocks.iter().map(|&(i, free, draining)| (draining, free, i)).collect();
    order.sort_unstable();
    order.into_iter().map(|(_, _, i)| i).collect()
}

/// Of `blocks` (index, free bytes, empty), the ones to drain to give back
/// `bytes`: the sparsest that are not empty and are at least half free, at
/// most `most` of them (each gives back a whole block once emptied).
fn to_drain(blocks: &[(usize, u64, bool)], bytes: u64, most: usize) -> Vec<usize> {
    if bytes == 0 {
        return Vec::new();
    }
    let mut sparse: Vec<(u64, usize)> =
        blocks.iter().filter(|&&(_, free, empty)| !empty && free >= BLOCK / 2).map(|&(i, free, _)| (u64::MAX - free, i)).collect();
    sparse.sort_unstable();
    let want = bytes.div_ceil(BLOCK) as usize;
    sparse.into_iter().take(want.min(most)).map(|(_, i)| i).collect()
}

struct Pool<B> {
    /// `None`: a block let go, its place to be used again.
    blocks: Vec<Option<Block<B>>>,
    /// Pieces given back, and when each may be used again: a time (ms),
    /// and a number of submissions that must have finished first (0:
    /// none; [`rest_by_fence`]).
    resting: VecDeque<(u64, u64, Piece)>,
    /// The empty blocks it was last told to keep, and the most it keeps.
    spare: usize,
    most: usize,
    /// No new block is asked for before this time after one was refused
    /// ([`Pool::grow`]).
    retry_growth_at: u64,
}

impl<B: Clone> Pool<B> {
    const fn new(most: usize) -> Pool<B> {
        Pool { blocks: Vec::new(), resting: VecDeque::new(), spare: 0, most, retry_growth_at: 0 }
    }

    /// A piece of `len` bytes and the memory it lies in, and whether that
    /// part was ever used before; `make` makes a block when none has room.
    fn take(&mut self, len: u64, align: u64, now: u64, make: impl FnMut() -> Option<B>) -> Option<(Piece, B, bool)> {
        self.take_ripe(len, align, now, Ripe::ALL, true, make)
    }

    /// The same from a block that is ripe, if one has room; `make` makes one
    /// ahead too, when few are empty.
    /// `grow`: whether a new block may be made (`VICTORY_BLOCKS_BY_PLAN`:
    /// not while the card's plan refuses new blocks); without, `make` is
    /// never called.
    #[allow(clippy::too_many_arguments)]
    fn take_ripe(
        &mut self,
        len: u64,
        align: u64,
        now: u64,
        ripe: Ripe,
        grow: bool,
        mut make: impl FnMut() -> Option<B>,
    ) -> Option<(Piece, B, bool)> {
        // With blocks made ahead, what would be an allocation of its own (and
        // new when the card first reads it) lies in one of those too.
        if len == 0 || len > if ripe.ahead > 0 { BLOCK } else { BLOCK / 2 } {
            return None;
        }
        self.rested(now);
        let mut found = None;
        let packed = pack();
        if packed {
            let ripe_blocks: Vec<(usize, u64, bool)> = self
                .blocks
                .iter()
                .enumerate()
                // (A draining block takes a piece only when no block can be
                // made: else what is moved out of it would land in it again.)
                .filter_map(|(i, b)| {
                    b.as_ref().filter(|b| ripe.is(b) && b.free.free() >= len && (!b.draining || !grow)).map(|b| (i, b.free.free(), b.draining))
                })
                .collect();
            for i in fill_order(&ripe_blocks) {
                if let Some(block) = self.blocks[i].as_mut()
                    && let Some(start) = block.free.take(len, align)
                {
                    found = Some((i, start));
                    break;
                }
            }
        } else {
            for (i, block) in self.blocks.iter_mut().enumerate() {
                if let Some(block) = block
                    && ripe.is(block)
                    && let Some(start) = block.free.take(len, align)
                {
                    found = Some((i, start));
                    break;
                }
            }
        }
        if found.is_none() && ripe.ahead > 0 {
            // The one that has been there the longest.
            let mut unripe: Vec<(u64, usize)> =
                self.blocks.iter().enumerate().filter_map(|(i, b)| Some((b.as_ref()?.made, i))).collect();
            unripe.sort_unstable();
            found = unripe.into_iter().find_map(|(_, i)| Some((i, self.blocks[i].as_mut()?.free.take(len, align)?)));
        }
        let (i, start) = match found {
            Some(found) => found,
            None if !grow => return None,
            None => {
                let memory = self.grow(now, &mut make)?;
                let i = self.add(memory, ripe.started);
                (i, self.blocks[i].as_mut()?.free.take(len, align)?)
            }
        };
        if ripe.ahead > 0 {
            if !ripe.is(self.blocks[i].as_ref()?) {
                let n = UNRIPE.fetch_add(1, Ordering::Relaxed) + 1;
                if n.is_power_of_two() {
                    tracing::info!("textures cut from blocks made while lists ran that still run: {n}");
                }
            }
            let empty = self.blocks.iter().flatten().filter(|b| b.free.whole(BLOCK)).count();
            if grow
                && empty < ripe.ahead
                && let Some(memory) = self.grow(now, &mut make)
            {
                self.add(memory, ripe.started);
            }
        }
        let block = self.blocks[i].as_mut()?;
        let again = start < block.used_to;
        block.used_to = block.used_to.max(start + len);
        Some((Piece { block: i, start, len }, block.memory.clone(), again))
    }

    /// A new block from `make`, unless one was refused less than 500 ms ago
    /// (codec-d/cool_fox 08e4574d: a refused 64 MiB block is not asked for
    /// again for each small texture; the blocks there are still used).
    fn grow(&mut self, now: u64, make: &mut impl FnMut() -> Option<B>) -> Option<B> {
        if now < self.retry_growth_at {
            return None;
        }
        let block = make();
        if block.is_none() {
            self.retry_growth_at = now.saturating_add(500);
        }
        block
    }

    fn add(&mut self, memory: B, made: u64) -> usize {
        let i = match self.blocks.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.blocks.push(None);
                self.blocks.len() - 1
            }
        };
        self.blocks[i] = Some(Block { memory, free: Ranges::new(BLOCK), used_to: 0, made, since: crate::host::now_ms(), draining: false, no_drain_until: 0 });
        i
    }

    fn give(&mut self, piece: Piece, now: u64) {
        self.resting.push_back((now + REST, 0, piece));
    }

    /// A piece given back that may be used again once `fence` submissions
    /// have finished (every one begun or waiting now), rather than after
    /// [`REST`] ([`rest_by_fence`]). The fences only grow in the order
    /// pieces come back, as the times do.
    fn give_fenced(&mut self, piece: Piece, now: u64, fence: u64) {
        self.resting.push_back((now, fence.max(1), piece));
    }

    /// Makes the pieces that rested long enough free, and lets go of empty
    /// blocks past [`SPARE`].
    fn rested(&mut self, now: u64) {
        self.reclaim(now, SPARES.load(Ordering::Relaxed), false);
    }

    /// [`Pool::rested`] with at most `limit` empty blocks kept; `sweep`: the
    /// empty blocks are looked at even if no piece came back.
    fn reclaim(&mut self, now: u64, limit: usize, sweep: bool) {
        self.reclaim_at(now, crate::host::submissions().1, limit, sweep);
    }

    /// [`Pool::reclaim`] with `finished` submissions finished.
    fn reclaim_at(&mut self, now: u64, finished: u64, limit: usize, sweep: bool) {
        let mut any = false;
        while let Some(&(ready, fence, piece)) = self.resting.front()
            && ready <= now
            && fence <= finished
        {
            self.resting.pop_front();
            if let Some(block) = self.blocks[piece.block].as_mut() {
                block.free.give(piece.start, piece.len);
                any |= block.free.whole(BLOCK);
            }
        }
        // (Without a piece given back too, once there is less room.)
        let most = limit.min(self.most);
        // (The memory budgets on, codec-d/cool_fox 18bdf79: the limit is
        // noted whether or not the blocks are looked at now, so that one that
        // went up and came down again still lets blocks go.)
        let previous = self.spare;
        if crate::residency::on() {
            self.spare = most;
        }
        if sweep || any || most < previous {
            self.spare = most;
            let mut spare = 0;
            for block in &mut self.blocks {
                if block.as_ref().is_some_and(|b| b.free.whole(BLOCK)) {
                    spare += 1;
                    if spare > most {
                        *block = None;
                    }
                }
            }
        }
    }

    fn blocks(&self) -> usize {
        self.blocks.iter().flatten().count()
    }

    /// Marks the blocks to drain for `bytes` ([`to_drain`]; none: every
    /// block takes pieces again); an emptied draining block is let go at
    /// once (counted in [`DRAINED`]).
    fn drain(&mut self, bytes: u64, most: usize) {
        for block in self.blocks.iter_mut() {
            if let Some(b) = block
                && b.draining
                && b.free.whole(BLOCK)
            {
                *block = None;
                DRAINED.fetch_add(1, Ordering::Relaxed);
                lock(&DRAINED_AT).push_back(now());
            }
        }
        let at = now();
        let now: Vec<(usize, u64, bool)> = self
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(i, b)| b.as_ref().filter(|b| b.no_drain_until <= at).map(|b| (i, b.free.free(), b.free.whole(BLOCK))))
            .collect();
        let already = self.blocks.iter().flatten().filter(|b| b.draining).count();
        let wanted = to_drain(&now, bytes, most);
        if bytes == 0 {
            for b in self.blocks.iter_mut().flatten() {
                b.draining = false;
            }
        } else if already < wanted.len() {
            for i in wanted {
                if let Some(b) = self.blocks[i].as_mut() {
                    b.draining = true;
                }
            }
        }
    }
}

/// Whether pieces are cut from the fullest block that has room
/// (`VICTORY_POOL_PACK`, on unless `0`; else the first, as before).
fn pack() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_PACK").is_none_or(|v| v != "0"))
}

/// Draining blocks emptied and let go, since the start.
static DRAINED: AtomicU64 = AtomicU64::new(0);

/// The most blocks drained at a time.
const DRAIN_MOST: usize = 8;

/// Textures in blocks, by their interface pointer: the block each lies in.
static PLACED: std::sync::LazyLock<Mutex<std::collections::HashMap<usize, usize>>> = std::sync::LazyLock::new(Default::default);

/// Whether `texture` was cut from a texture block (an aliasing barrier may
/// name it; a committed texture may not be named by one).
pub(crate) fn in_block(texture: &ID3D12Resource) -> bool {
    PLACED.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&(texture.as_raw() as usize))
}

/// The blocks being drained now.
pub(crate) fn draining_blocks() -> Vec<usize> {
    let pool = lock(&TEXTURES);
    pool.blocks.iter().enumerate().filter_map(|(i, b)| b.as_ref().filter(|b| b.draining).map(|_| i)).collect()
}

/// [`draining_blocks`] without waiting for the pool, whose lock is held
/// while a block of it is made (as long as the host takes to make a heap):
/// `None` if it is taken.
pub(crate) fn draining_blocks_now() -> Option<Vec<usize>> {
    let pool = match TEXTURES.try_lock() {
        Ok(pool) => pool,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None,
    };
    Some(pool.blocks.iter().enumerate().filter_map(|(i, b)| b.as_ref().filter(|b| b.draining).map(|_| i)).collect())
}

/// The draining `blocks` that hold copies which cannot be made again
/// elsewhere: they take pieces again, and are not drained for a minute.
pub(crate) fn give_up_draining(blocks: &[usize]) {
    let until = now() + 60_000;
    let mut pool = lock(&TEXTURES);
    for &i in blocks {
        if let Some(b) = pool.blocks.get_mut(i).and_then(Option::as_mut)
            && b.draining
        {
            b.draining = false;
            b.no_drain_until = until;
            GIVEN_UP.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Draining blocks given up since the start ([`give_up_draining`]).
pub(crate) static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

/// The block `texture` was cut from, if it was.
pub(crate) fn block_of(texture: &ID3D12Resource) -> Option<usize> {
    PLACED.lock().unwrap_or_else(|e| e.into_inner()).get(&(texture.as_raw() as usize)).copied()
}

/// Draining blocks emptied in the last minute.
pub(crate) fn drained_last_minute() -> usize {
    let now = now();
    let mut times = lock(&DRAINED_AT);
    while times.front().is_some_and(|&t| t + 60_000 < now) {
        times.pop_front();
    }
    times.len()
}

/// When draining blocks were emptied (ms), the last minute's.
static DRAINED_AT: Mutex<VecDeque<u64>> = Mutex::new(VecDeque::new());

/// Whether any block is being drained.
pub(crate) fn draining_any() -> bool {
    DRAINING_NOW.load(Ordering::Relaxed) > 0
}

static DRAINING_NOW: AtomicUsize = AtomicUsize::new(0);

/// Blocks draining now, and drained since the start.
pub(crate) fn drain_counts() -> [usize; 2] {
    [DRAINING_NOW.load(Ordering::Relaxed), DRAINED.load(Ordering::Relaxed) as usize]
}

/// A mapped upload buffer's memory.
#[derive(Clone)]
struct Upload(ID3D12Resource, *mut u8);
// SAFETY: the mapping is written by the owners of its pieces, each its own.
unsafe impl Send for Upload {}

static TEXTURES: Mutex<Pool<ID3D12Heap>> = Mutex::new(Pool::new(SPARE_KEPT));
static STAGING: Mutex<Pool<Upload>> = Mutex::new(Pool::new(STAGING_KEPT));

fn lock<T>(m: &'static Mutex<T>) -> std::sync::MutexGuard<'static, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Textures in blocks of less than 64 KiB alive, and the bytes their
/// pieces lose to the 64 KiB step (64 KiB less their own bytes): what
/// `VICTORY_POOL_SMALL` (4 KiB placement) could give back.
static SMALL: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// What a piece of `len` bytes loses to the 64 KiB step.
fn step_lost(len: u64) -> u64 {
    if len < 64 << 10 { (64 << 10) - len } else { 0 }
}

fn small_step(len: u64, made: bool) {
    let lost = step_lost(len);
    if lost == 0 {
        return;
    }
    if made {
        SMALL[0].fetch_add(1, Ordering::Relaxed);
        SMALL[1].fetch_add(lost, Ordering::Relaxed);
    } else {
        let _ = SMALL[0].fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| Some(v.saturating_sub(1)));
        let _ = SMALL[1].fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| Some(v.saturating_sub(lost)));
    }
}

/// For the memory line: small textures alive and the bytes lost to the
/// 64 KiB step.
pub(crate) fn small_counts() -> [u64; 2] {
    SMALL.each_ref().map(|a| a.load(Ordering::Relaxed))
}

/// Bytes of the pieces textures hold now.
static HELD: AtomicU64 = AtomicU64::new(0);

/// Bytes of the texture blocks no texture holds: the card's memory in use
/// by us that new textures take first.
///
/// Never waits for [`TEXTURES`]: the card's plan asks for this
/// (`crate::vram::live::sample`), and the plan is asked for by code that
/// may hold the pool. The run of 2026-11-28 01:35 hung so in a busy
/// cutscene: a list thread making a texture held the pool (`texture`)
/// while `Ripe::now` asked for a new plan, which waited here for the pool
/// it held; eight more threads waited behind it until the title's watchdog
/// ended the run 30 s later. While another holds the pool the count of
/// blocks last seen is used (blocks come and go a few a second).
pub(crate) fn texture_room() -> u64 {
    static BLOCKS_SEEN: AtomicU64 = AtomicU64::new(0);
    let blocks = match TEXTURES.try_lock() {
        Ok(pool) => {
            let n = pool.blocks() as u64;
            BLOCKS_SEEN.store(n, Ordering::Relaxed);
            n
        }
        Err(std::sync::TryLockError::Poisoned(e)) => {
            let n = e.into_inner().blocks() as u64;
            BLOCKS_SEEN.store(n, Ordering::Relaxed);
            n
        }
        Err(std::sync::TryLockError::WouldBlock) => BLOCKS_SEEN.load(Ordering::Relaxed),
    };
    (blocks * BLOCK).saturating_sub(HELD.load(Ordering::Relaxed))
}

/// Blocks of textures, and of them the empty ones.
pub(crate) fn block_counts() -> [usize; 2] {
    let pool = lock(&TEXTURES);
    [pool.blocks(), pool.blocks.iter().flatten().filter(|b| b.free.whole(BLOCK)).count()]
}

/// Instantaneous byte accounting of a [`Pool`]: `capacity == live + resting +
/// free_occupied + empty_bytes`. Direct allocations outside the pool are not
/// included; `empty_blocks` is the observed count at snapshot time (not the
/// configured spare target).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PoolSnapshot {
    pub(crate) capacity: u64,
    pub(crate) live: u64,
    pub(crate) resting: u64,
    pub(crate) free_occupied: u64,
    pub(crate) empty_blocks: usize,
    pub(crate) empty_bytes: u64,
}

impl<B> Pool<B> {
    fn snapshot(&self) -> PoolSnapshot {
        let mut capacity = 0u64;
        let mut empty_blocks = 0usize;
        let mut free_occupied = 0u64;
        for block in self.blocks.iter().flatten() {
            capacity += BLOCK;
            if block.free.whole(BLOCK) {
                empty_blocks += 1;
            } else {
                free_occupied += block.free.free();
            }
        }
        let empty_bytes = empty_blocks as u64 * BLOCK;
        let resting: u64 = self.resting.iter().map(|(_, _, p)| p.len).sum();
        let live = capacity.saturating_sub(empty_bytes + free_occupied + resting);
        PoolSnapshot {
            capacity,
            live,
            resting,
            free_occupied,
            empty_blocks,
            empty_bytes,
        }
    }
}

/// For the memory line: blocks of textures and of staging buffers, in MiB.
#[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
pub(crate) fn memory() -> [u64; 2] {
    // One lock at a time (in one expression both guards would live to its
    // end: `TEXTURES` held while `STAGING` is waited for).
    let textures = lock(&TEXTURES).blocks() as u64;
    let staging = lock(&STAGING).blocks() as u64;
    [textures * (BLOCK >> 20), staging * (BLOCK >> 20)]
}

/// Non-blocking instantaneous breakdown of `STAGING` for the low-rate memory
/// line. Returns `None` on lock contention rather than fabricating zeros.
pub(crate) fn staging_snapshot() -> Option<PoolSnapshot> {
    STAGING.try_lock().ok().map(|pool| pool.snapshot())
}

/// Part of a block of mapped upload memory, back in the pool when dropped.
pub(crate) struct StagingPiece(Piece);

impl Drop for StagingPiece {
    fn drop(&mut self) {
        if rest_by_fence() {
            // (As `crate::host::retire`: those the title made and the host
            // has not begun get the next numbers.)
            let fence = crate::host::submissions().0 + crate::queue::queued();
            lock(&STAGING).give_fenced(self.0, now(), fence);
            FENCED[0].fetch_add(1, Ordering::Relaxed);
        } else {
            lock(&STAGING).give(self.0, now());
        }
    }
}

/// `bytes` of upload memory, all zeros: the buffer it lies in, where in
/// that buffer, and its mapping. `None`: not pooled.
pub(crate) fn staging(host: &crate::host::Host, bytes: u64) -> Option<(StagingPiece, ID3D12Resource, u64, *mut u8)> {
    if !on() {
        return None;
    }
    // Copies from a buffer begin at multiples of 512.
    let bytes = bytes.next_multiple_of(512);
    let (piece, memory, again) = lock(&STAGING).take(bytes, 512, now(), || {
        // (`VICTORY_RESIDENCY=1`: no new block for a texture picked by index
        // while commit is short; those a draw samples now still get one.)
        let speculative = crate::texture::PICKING.get().is_some() && !crate::texture::BAKING.get();
        if speculative && !crate::residency::allow_staging_growth(false) {
            return None;
        }
        let (buffer, data) = host.upload_buffer(BLOCK)?;
        crate::host::name(&buffer, || "staging of textures (a block)".into());
        Some(Upload(buffer, data))
    })?;
    let owned = StagingPiece(piece);
    // SAFETY: the piece lies in the block's mapping.
    let data = unsafe { memory.1.add(piece.start as usize) };
    if again {
        // What is not detiled into it (an unmapped texture) uploads zeros,
        // as from a buffer of its own.
        // SAFETY: the piece is ours alone.
        unsafe { std::ptr::write_bytes(data, 0, bytes as usize) };
    }
    Some((owned, memory.0, piece.start, data))
}

/// An object the host texture holds and releases when it goes: its piece
/// is free then.
#[repr(C)]
struct Reclaim {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    piece: Piece,
    /// The texture's interface pointer ([`PLACED`]).
    texture: usize,
}

struct Methods([*const (); 3]);
// SAFETY: function addresses only.
unsafe impl Sync for Methods {}

static RECLAIM: Methods = Methods([query as *const (), add_ref as *const (), release as *const ()]);

unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    const E_NOINTERFACE: HRESULT = HRESULT(0x8000_4002_u32 as i32);
    // SAFETY: COM's arguments.
    unsafe {
        if out.is_null() {
            return HRESULT(0x8000_4003_u32 as i32);
        }
        if iid.as_ref().is_some_and(|iid| *iid == IUnknown::IID) {
            add_ref(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    E_NOINTERFACE
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<Reclaim>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<Reclaim>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<Reclaim>());
            small_step(gone.piece.len, false);
            {
                let mut placed = PLACED.lock().unwrap_or_else(|e| e.into_inner());
                if placed.get(&gone.texture) == Some(&gone.piece.block) {
                    placed.remove(&gone.texture);
                }
            }
            HELD.fetch_sub(gone.piece.len, Ordering::Relaxed);
            if textures_rest_by_fence() {
                // (As `StagingPiece`'s drop.)
                let fence = crate::host::submissions().0 + crate::queue::queued();
                lock(&TEXTURES).give_fenced(gone.piece, now(), fence);
                FENCED[1].fetch_add(1, Ordering::Relaxed);
            } else {
                lock(&TEXTURES).give(gone.piece, now());
            }
        }
        left
    }
}

/// Whether textures of 64 KiB and less are placed at multiples of 4 KiB in
/// their block, where the host allows it (`VICTORY_POOL_SMALL=1`; otherwise
/// at multiples of 64 KiB, as every other texture).
///
/// The two device losses of the night of 2026-11-25 with the pool in the
/// report (runs steps-ab2 and start-3) faulted in the same kind of texture:
/// 256x256, block-compressed, 7 levels, placed at a 4 KiB multiple that is no
/// 64 KiB one (offsets 0x406000 and 0x3fe6000 of their blocks), never used
/// before, read by the card the moment its slot was made; the descriptor's
/// base of both lies 0xa000 into the piece, on a 64 KiB multiple, and its
/// first level of 32 KiB from there ends 0x2000 past the piece. Why the card
/// faulted there is not proven; textures at 64 KiB multiples have none of
/// that, for some memory (at most 60 KiB a small texture).
fn small_placement() -> bool {
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_POOL_SMALL") {
        return on;
    }
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_POOL_SMALL").is_some_and(|v| v != "0"))
}

/// Diagnostics: whether the card reads a pooled texture inside the piece it
/// was placed in. A block's address is taken as the lowest of its textures'
/// descriptor bases less their pieces' starts (a texture's first level may
/// lie past its piece's start, never before it); a texture whose first level
/// the card would read from past its piece's end is said loudly.
#[cfg(feature = "diagnostics")]
fn where_the_card_reads(heap: &ID3D12Heap, texture: &ID3D12Resource, piece: Piece) {
    static BLOCKS: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
    static SAID: AtomicU64 = AtomicU64::new(0);
    let Some(base) = crate::book::address(texture) else { return };
    let Some(seen) = base.checked_sub(piece.start) else { return };
    let raw = heap.as_raw() as usize;
    let block = {
        let mut blocks = BLOCKS.lock().unwrap_or_else(|e| e.into_inner());
        match blocks.iter_mut().find(|b| b.0 == raw) {
            Some(b) => {
                b.1 = b.1.min(seen);
                b.1
            }
            None => {
                if blocks.len() >= 4096 {
                    blocks.remove(0);
                }
                blocks.push((raw, seen));
                seen
            }
        }
    };
    let into = base - block - piece.start;
    // SAFETY: a live texture.
    let desc = unsafe { texture.GetDesc() };
    // The first level's bytes, as a copy would have them.
    let mut level = 0u64;
    if let Some(host) = crate::host::made_host() {
        // SAFETY: plain query of a valid description.
        unsafe { host.device.GetCopyableFootprints(&desc, 0, 1, 0, None, None, None, Some(&raw mut level)) };
    }
    if into + level > piece.len {
        let n = SAID.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 50 || n.is_power_of_two() {
            // (Debug only: it assumes a texture's address is its block's
            // start and its piece's offset, which this driver does not
            // keep: 56 false alarms in run pool-1.)
            tracing::debug!(
                times = n,
                base = format_args!("{base:#x}"),
                piece_start = format_args!("{:#x}", piece.start),
                piece_len = format_args!("{:#x}", piece.len),
                into = format_args!("{into:#x}"),
                first_level_bytes = format_args!("{level:#x}"),
                width = desc.Width,
                height = desc.Height,
                levels = desc.MipLevels,
                format = desc.Format.0,
                "POOL: the card reads a pooled texture's first level past the end of the piece it was placed in"
            );
        }
    }
    // Every placement offset and where the first level lies, a few of them.
    static SHOWN: AtomicU64 = AtomicU64::new(0);
    if into > 0 && SHOWN.fetch_add(1, Ordering::Relaxed) < 40 {
        tracing::info!(
            into = format_args!("{into:#x}"),
            piece_start = format_args!("{:#x}", piece.start),
            piece_len = format_args!("{:#x}", piece.len),
            width = desc.Width,
            height = desc.Height,
            levels = desc.MipLevels,
            format = desc.Format.0,
            alignment = desc.Alignment,
            "pool: a texture's first level lies past its piece's start"
        );
    }
}

// Card buffers cut from blocks, never from memory used before.

/// Whether the card sides of title buffers' copies are cut from blocks
/// (`VICTORY_CARD_BUFFER_BLOCKS`, on unless `0`).
///
/// Measured outside the game (`crate::memprobe`, RX 9070 XT): a committed
/// buffer of 64, 128 or 256 KiB in the card's own memory takes 256 KiB of
/// it (one of 320 KiB takes 512), and as much of the process's commit; one
/// placed in a heap takes its own size. The owner's run of 2026-11-27 17:28
/// made 3,540 such copies of 64 KiB multiples (1,212 MB) as committed
/// buffers: 1,851 MB of the card, 639 MB of it rounding.
pub(crate) fn card_buffer_blocks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_BUFFER_BLOCKS").is_none_or(|v| v != "0"))
}

/// Bytes of a block of card buffers.
const BUFFER_BLOCK: u64 = 32 << 20;
/// The largest buffer cut from one (larger ones are committed: their
/// rounding is small beside them).
const BUFFER_MOST: u64 = 4 << 20;

/// A block of card buffers: its heap, the bytes cut so far (pieces are cut
/// one after the other and never cut again, so every piece is memory the
/// heap was made with, zeros, as a committed buffer's is), and the pieces
/// alive in it.
struct BufferBlock {
    heap: ID3D12Heap,
    cut: u64,
    alive: u32,
}

/// The blocks (`None`: let go), and the one pieces are cut from now.
struct BufferBlocks {
    blocks: Vec<Option<BufferBlock>>,
    current: Option<usize>,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for BufferBlocks {}

static BUFFER_BLOCKS: Mutex<BufferBlocks> = Mutex::new(BufferBlocks { blocks: Vec::new(), current: None });

/// Card buffers cut from blocks since the start, their bytes, and the
/// bytes of the blocks alive.
static BUFFER_COUNTS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// For the memory line: card buffers cut from blocks since the start, their
/// bytes, and the blocks' bytes alive.
pub(crate) fn buffer_block_counts() -> [u64; 3] {
    BUFFER_COUNTS.each_ref().map(|c| c.load(Ordering::Relaxed))
}

/// Where in a block a piece of `len` bytes is cut: at `cut` if it fits in
/// `block` bytes (aligned to 64 KiB), else nowhere.
fn bump(cut: u64, len: u64, block: u64) -> Option<u64> {
    let at = cut.next_multiple_of(64 << 10);
    (at + len <= block).then_some(at)
}

impl BufferBlocks {
    /// A place for `len` bytes: the current block, or a new one from `make`.
    fn take(&mut self, len: u64, make: impl FnOnce() -> Option<ID3D12Heap>) -> Option<(usize, u64, ID3D12Heap)> {
        if let Some(i) = self.current
            && let Some(block) = self.blocks[i].as_mut()
            && let Some(at) = bump(block.cut, len, BUFFER_BLOCK)
        {
            block.cut = at + len;
            block.alive += 1;
            return Some((i, at, block.heap.clone()));
        }
        // The current one is full: it goes when its last piece does.
        if let Some(i) = self.current.take()
            && self.blocks[i].as_ref().is_some_and(|b| b.alive == 0)
        {
            self.blocks[i] = None;
            BUFFER_COUNTS[2].fetch_sub(BUFFER_BLOCK, Ordering::Relaxed);
        }
        let heap = make()?;
        BUFFER_COUNTS[2].fetch_add(BUFFER_BLOCK, Ordering::Relaxed);
        let i = match self.blocks.iter().position(Option::is_none) {
            Some(i) => i,
            None => {
                self.blocks.push(None);
                self.blocks.len() - 1
            }
        };
        self.blocks[i] = Some(BufferBlock { heap: heap.clone(), cut: len, alive: 1 });
        self.current = Some(i);
        Some((i, 0, heap))
    }

    /// A piece of block `i` is gone: the block goes with its last piece,
    /// unless pieces are still cut from it.
    fn gone(&mut self, i: usize) {
        let Some(block) = self.blocks.get_mut(i).and_then(Option::as_mut) else { return };
        block.alive = block.alive.saturating_sub(1);
        if block.alive == 0 && self.current != Some(i) {
            self.blocks[i] = None;
            BUFFER_COUNTS[2].fetch_sub(BUFFER_BLOCK, Ordering::Relaxed);
        }
    }
}

/// An object the card buffer holds and releases when it goes: its block
/// then has one piece less.
#[repr(C)]
struct BufferReclaim {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    block: usize,
}

static BUFFER_RECLAIM: Methods = Methods([query as *const (), buffer_add_ref as *const (), buffer_release as *const ()]);

unsafe extern "system" fn buffer_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: one of ours, alive while a reference to it is.
    unsafe { (*this.cast::<BufferReclaim>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}

unsafe extern "system" fn buffer_release(this: *mut c_void) -> u32 {
    // SAFETY: as above; the last reference frees the box it was made as.
    unsafe {
        let left = (*this.cast::<BufferReclaim>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 {
            let gone = Box::from_raw(this.cast::<BufferReclaim>());
            lock(&BUFFER_BLOCKS).gone(gone.block);
        }
        left
    }
}

/// A buffer of `size` bytes in the card's own memory with unordered access,
/// in the common state, cut from a block ([`card_buffer_blocks`]): all
/// zeros, as a committed one. `None`: not cut (too large, or the host
/// refused), and the caller makes a committed one.
pub(crate) fn card_buffer(device: &ID3D12Device, size: u64) -> Option<ID3D12Resource> {
    if !card_buffer_blocks() || size == 0 || size > BUFFER_MOST {
        return None;
    }
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    // SAFETY: a plain query of a valid description.
    let len = unsafe { device.GetResourceAllocationInfo(0, &[desc]) }.SizeInBytes;
    if len == u64::MAX || len > BUFFER_MOST {
        return None;
    }
    let (block, at, heap) = lock(&BUFFER_BLOCKS).take(len, || {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: BUFFER_BLOCK,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | crate::host::not_resident(),
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
            crate::residency::allocation_error(&e);
            return None;
        }
        let heap = heap?;
        crate::host::made(device, &heap, false, true, std::panic::Location::caller()).ok()?;
        Some(heap)
    })?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's and never was; the heap lives while
    // a piece of it is alive (its block holds it).
    let result = unsafe { device.CreatePlacedResource(&heap, at, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) };
    let Some(made) = result.ok().and(made) else {
        lock(&BUFFER_BLOCKS).gone(block);
        return None;
    };
    const KEY: GUID = GUID::from_u128(0x1d4b7a2e_93c6_4f0e_b8a1_5c27e9d04f31);
    let reclaim = Box::into_raw(Box::new(BufferReclaim { methods: &BUFFER_RECLAIM.0, references: AtomicU32::new(1), block }));
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the buffer takes its own.
    unsafe {
        let object = IUnknown::from_raw(reclaim.cast());
        if made.SetPrivateDataInterface(&KEY, &object).is_err() {
            // Never given back: the block stays.
            std::mem::forget(object);
        }
    }
    BUFFER_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    BUFFER_COUNTS[1].fetch_add(len, Ordering::Relaxed);
    Some(made)
}

/// Short of commit (`crate::commit`): every empty staging block goes; the
/// bytes let go.
pub(crate) fn shed_staging() -> u64 {
    let Ok(mut pool) = STAGING.try_lock() else { return 0 };
    let before = pool.blocks();
    pool.reclaim(now(), 0, true);
    (before.saturating_sub(pool.blocks()) as u64) * BLOCK
}

/// Short of commit: every empty texture block goes, and the open block of
/// card buffers is closed (it goes with its last piece): the bytes let go
/// now.
pub(crate) fn shed_card_blocks() -> u64 {
    let mut bytes = 0;
    if let Ok(mut pool) = TEXTURES.try_lock() {
        let before = pool.blocks();
        pool.reclaim(now(), 0, true);
        bytes += (before.saturating_sub(pool.blocks()) as u64) * BLOCK;
    }
    let mut blocks = lock(&BUFFER_BLOCKS);
    if let Some(i) = blocks.current.take()
        && blocks.blocks[i].as_ref().is_some_and(|b| b.alive == 0)
    {
        blocks.blocks[i] = None;
        BUFFER_COUNTS[2].fetch_sub(BUFFER_BLOCK, Ordering::Relaxed);
        bytes += BUFFER_BLOCK;
    }
    bytes
}

/// Textures made in the last second ([`fresh`]), and when.
static RECENT: Mutex<VecDeque<(usize, u64)>> = Mutex::new(VecDeque::new());

/// Whether `texture` was made in a block in the last second.
pub(crate) fn fresh(texture: &ID3D12Resource) -> bool {
    let raw = texture.as_raw() as usize;
    let since = now().saturating_sub(1000);
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().take_while(|r| r.1 >= since).any(|r| r.0 == raw)
}

/// For tests of what is asked of a copy made this second ([`fresh`]).
#[cfg(test)]
pub(crate) fn test_fresh(texture: &ID3D12Resource) {
    RECENT.lock().unwrap_or_else(|e| e.into_inner()).push_back((texture.as_raw() as usize, now()));
}

/// For tests of what is asked of a copy in a block ([`block_of`]).
#[cfg(test)]
pub(crate) fn test_placed(texture: &ID3D12Resource, block: usize) {
    PLACED.lock().unwrap_or_else(|e| e.into_inner()).insert(texture.as_raw() as usize, block);
}

fn made_now(texture: &ID3D12Resource) {
    let now = now();
    let raw = texture.as_raw() as usize;
    {
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        while recent.front().is_some_and(|r| r.1 + 1000 < now) {
            recent.pop_front();
        }
        recent.push_back((raw, now));
    }
    let begun = crate::host::submissions().0;
    NEWEST_BEGUN.fetch_max(begun, Ordering::Relaxed);
    let mut unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    let finished = crate::host::submissions().1;
    // Those every submission begun before them has left behind are no
    // one's concern any more (and a raw pointer may come again).
    unseen.retain(|_, b| *b > finished);
    unseen.insert(raw, begun);
}

/// Pooled textures made while submissions begun before them may still run:
/// the submissions begun when each was made.
static UNSEEN: std::sync::LazyLock<Mutex<std::collections::HashMap<usize, u64>>> = std::sync::LazyLock::new(Default::default);
/// The newest of those numbers (nothing to look up once it has finished).
static NEWEST_BEGUN: AtomicU64 = AtomicU64::new(0);

/// Whether a texture was made in a block while a submission begun before
/// it may still run ([`begun_before`]).
pub(crate) fn any_unseen() -> bool {
    NEWEST_BEGUN.load(Ordering::Relaxed) > crate::host::submissions().1
}

/// The submissions begun when `texture` was made in a block, if one of
/// those may still be on the card: lists already sent then must not find it
/// in a slot they read by index ([`crate::descriptor::host::show_new_later`]).
/// Every device loss with the pool in the report (runs n08, n11, n15,
/// steps-ab2, start-3 and the user's play-1125-2107) was a page fault at the
/// first byte of a texture made that very millisecond, its title slot
/// changed "at once" while lists sent before it read that slot by index.
pub(crate) fn begun_before(texture: &ID3D12Resource) -> Option<u64> {
    if !any_unseen() {
        return None;
    }
    let finished = crate::host::submissions().1;
    let raw = texture.as_raw() as usize;
    let unseen = UNSEEN.lock().unwrap_or_else(|e| e.into_inner());
    unseen.get(&raw).copied().filter(|&begun| begun > finished)
}

/// Makes `texture` give `piece` back when the last reference to it goes.
fn give_back_with(texture: &ID3D12Resource, piece: Piece) {
    const KEY: GUID = GUID::from_u128(0x6f0e2f0c_5a59_4b1e_9a3f_7f4d2c9be713);
    let made = Box::into_raw(Box::new(Reclaim {
        methods: &RECLAIM.0,
        references: AtomicU32::new(1),
        piece,
        texture: texture.as_raw() as usize,
    }));
    PLACED.lock().unwrap_or_else(|e| e.into_inner()).insert(texture.as_raw() as usize, piece.block);
    // SAFETY: a COM object of ours with one reference, which this takes and
    // drops at the end; the texture takes its own.
    unsafe {
        let object = IUnknown::from_raw(made.cast());
        if texture.SetPrivateDataInterface(&KEY, &object).is_err() {
            // Never given back: the piece stays taken, nothing is reused
            // under a texture that may be alive.
            std::mem::forget(object);
        }
    }
}

/// A texture of `desc` (no target, depth or unordered access) in a block;
/// `None`: not pooled, or the host refused.
///
/// # Safety
/// `desc` is a valid description.
pub(crate) unsafe fn texture(
    device: &ID3D12Device,
    desc: *const D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
) -> Option<ID3D12Resource> {
    if !on() {
        return None;
    }
    // Small textures lie at multiples of 4 KiB where the host allows it
    // (the top mip is 64 KiB at most) and [`small_placement`] says so: 64 KiB
    // each otherwise.
    // SAFETY: the caller's description.
    let mut d = unsafe { *desc };
    d.Alignment = if small_placement() { u64::from(D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT) } else { 0 };
    // SAFETY: plain queries.
    let mut info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    if info.SizeInBytes == u64::MAX || info.Alignment != d.Alignment {
        d.Alignment = 0;
        info = unsafe { device.GetResourceAllocationInfo(0, &[d]) };
    }
    if info.SizeInBytes == u64::MAX {
        return None;
    }
    // The card's plan: no new block while the card is past its budget
    // ([`blocks_by_plan`], [`refuses_blocks`]); one block all the same when
    // the caller found nothing smaller fits ([`grow_all_the_same`]).
    let grow = !blocks_by_plan() || GROW_ANYWAY.get() || crate::vram::plan_lately().is_none_or(|p| !refuses_blocks(&p));
    REFUSED.set(false);
    // Before the pool is locked: `Ripe::now` asks for the card's plan, and
    // in one expression with the lock the guard is taken first (the hang of
    // the run of 2026-11-28 01:35, `texture_room`).
    let (tick, ripe) = (now(), Ripe::now());
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    let taken = lock(&TEXTURES).take_ripe(info.SizeInBytes, info.Alignment.max(1), tick, ripe, grow, || {
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: BLOCK,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES | crate::host::not_resident(),
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        if let Err(e) = unsafe { device.CreateHeap(&desc, &mut heap) } {
            crate::residency::allocation_error(&e);
            tracing::warn!(error = %e, "no block of texture memory");
        }
        if let Some(h) = &heap
            && let Err(e) = crate::host::made(device, h, false, true, std::panic::Location::caller())
        {
            tracing::warn!(error = %e, "a block of texture memory is not resident");
            return None;
        }
        heap
    });
    #[cfg_attr(not(feature = "diagnostics"), allow(unused_variables))]
    let Some((piece, heap, again)) = taken else {
        if !grow {
            REFUSED.set(true);
            BY_PLAN[0].fetch_add(1, Ordering::Relaxed);
        }
        return None;
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: the piece is no one else's; the heap lives while a piece of
    // it is taken.
    let result = unsafe { device.CreatePlacedResource(&heap, piece.start, &d, state, None, &mut made) };
    match (result, made) {
        (Ok(()), Some(made)) => {
            HELD.fetch_add(piece.len, Ordering::Relaxed);
            small_step(piece.len, true);
            give_back_with(&made, piece);
            made_now(&made);
            #[cfg(feature = "diagnostics")]
            {
                crate::book::made(&made, || "a texture in a block".into());
                where_the_card_reads(&heap, &made, piece);
                crate::book::block(&heap, &made, piece.start, BLOCK);
                crate::book::note(made.as_raw() as usize, || {
                    let block = lock(&TEXTURES).blocks.get(piece.block).and_then(Option::as_ref).map(|b| (b.made, b.since));
                    let (submission, since) = block.unwrap_or_default();
                    format!(
                        "; piece {:#x}+{:#x} of block {} {:#x} made {:.1} s before it at submission {submission}, used before: {again}, made at submissions {:?}",
                        piece.start,
                        piece.len,
                        piece.block,
                        heap.as_raw() as usize,
                        now().saturating_sub(since) as f64 / 1e3,
                        crate::host::submissions()
                    )
                });
            }
            Some(made)
        }
        _ => {
            if textures_rest_by_fence() {
                // No texture was made in it: free as soon as it is at the
                // front. (By time it would hold up, for [`REST`], every
                // piece behind it in a line that rests by fence.)
                lock(&TEXTURES).give_fenced(piece, now(), 0);
            } else {
                lock(&TEXTURES).give(piece, now());
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Texture pieces rest by fence only while every list holds what it
    /// names for the whole run: asked for without the owner rule or
    /// without the holds of copies, resolves, clears and read-backs (or
    /// with either alternating, which the caller passes as off), level 2
    /// is refused and level 1 is in force.
    #[test]
    fn fence_level_two_is_refused_without_the_holds() {
        assert_eq!(fence_level(2, true, true), 2);
        assert_eq!(fence_level(2, false, true), 1);
        assert_eq!(fence_level(2, true, false), 1);
        assert_eq!(fence_level(2, false, false), 1);
        // The lower levels ask for nothing.
        for (owner, hold) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(fence_level(1, owner, hold), 1);
            assert_eq!(fence_level(0, owner, hold), 0);
        }
    }

    #[test]
    fn the_room_in_blocks_is_told_while_the_pool_is_held() {
        // As `texture` held the pool while the plan asked for this: it
        // waited for itself. Now it answers from the count last seen.
        let seen = texture_room();
        let held = lock(&TEXTURES);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            s.spawn(|| tx.send(texture_room()).unwrap());
            assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).expect("texture_room waited for the pool"), seen);
        });
        // And on the thread that holds it.
        assert_eq!(texture_room(), seen);
        drop(held);
    }

    #[test]
    fn a_failed_block_is_not_retried_for_each_small_upload() {
        let mut pool: Pool<u32> = Pool::new(2);
        let calls = std::cell::Cell::new(0);
        let refuse = || {
            calls.set(calls.get() + 1);
            None
        };
        for size in [704008, 179720, 179720, 24080, 48648, 524288, 89616, 351760] {
            assert!(pool.take(size, 512, 12, refuse).is_none());
        }
        assert_eq!(calls.get(), 1);
        assert!(pool.take(24080, 512, 1012, || Some(1)).is_some());
    }

    #[test]
    fn a_piece_resting_by_fence_is_used_again_once_its_submissions_finished_never_before() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let (a, _, _) = pool.take(1 << 20, 65536, 0, || Some(1)).unwrap();
        let (b, _, _) = pool.take(1 << 20, 65536, 0, || Some(1)).unwrap();
        // Back while submissions up to 7 (a) and 9 (b) are begun.
        pool.give_fenced(a, 100, 7);
        pool.give_fenced(b, 100, 9);
        // 6 finished: neither is free, however long ago.
        pool.reclaim_at(u64::MAX, 6, SPARE, false);
        assert_eq!(pool.resting.len(), 2);
        // 7 finished: a is, at once (no rest by time), b is not.
        pool.reclaim_at(100, 7, SPARE, false);
        assert_eq!(pool.resting.len(), 1);
        let (c, _, again) = pool.take(1 << 20, 65536, 100, || None).unwrap();
        assert_eq!((c.block, c.start, again), (a.block, a.start, true));
        pool.reclaim_at(100, 9, SPARE, false);
        assert!(pool.resting.is_empty());
        // Given back with nothing begun: fence 1 at least, free once the
        // first has finished.
        pool.give_fenced(c, 100, 0);
        pool.reclaim_at(100, 0, SPARE, false);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim_at(100, 1, SPARE, false);
        assert!(pool.resting.is_empty());
        // By time as before: the fence is never asked.
        let (d, _, _) = pool.take(1 << 20, 65536, 0, || Some(1)).unwrap();
        pool.give(d, 100);
        pool.reclaim_at(100 + REST - 1, u64::MAX, SPARE, false);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim_at(100 + REST, 0, SPARE, false);
        assert!(pool.resting.is_empty());
    }

    #[test]
    fn budget_tick_reclaims_idle_blocks_without_reusing_live_or_resting_pieces() {
        let mut pool = Pool::new(STAGING_KEPT);
        let (held, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(1)).unwrap();
        let (resting, _, _) = pool.take(BLOCK / 2, 1, 0, || Some(2)).unwrap();
        pool.give(resting, 0);
        for i in 0..12 {
            pool.add(i, 0);
        }
        pool.reclaim(0, SPARE_KEPT, true);
        assert_eq!(pool.blocks(), STAGING_KEPT + 1);
        pool.reclaim(REST - 1, SPARE, true);
        assert_eq!(pool.blocks(), SPARE + 1);
        assert_eq!(pool.resting.len(), 1);
        pool.reclaim(REST, 0, true);
        assert_eq!(pool.blocks(), 1);
        assert!(pool.resting.is_empty());
        pool.give(held, REST);
        pool.reclaim(2 * REST, 0, true);
        assert_eq!(pool.blocks(), 0);
    }

    #[test]
    fn the_fullest_block_with_room_is_filled_first_and_draining_ones_last() {
        // (index, free, draining)
        let blocks = [(0, 40 << 20, false), (1, 2 << 20, false), (2, 1 << 20, true), (3, 10 << 20, false)];
        assert_eq!(fill_order(&blocks), vec![1, 3, 0, 2]);
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        // Two blocks: the first nearly full, the second nearly empty.
        let (a, _, _) = pool.take(BLOCK / 2, 65536, 0, make).unwrap();
        let (_b, _, _) = pool.take(BLOCK / 2 - (1 << 20), 65536, 0, make).unwrap();
        let (c, _, _) = pool.take(BLOCK / 2, 65536, 0, make).unwrap();
        assert_eq!((a.block, c.block), (0, 1));
        // A small piece goes to the fuller first block, not the second.
        if pack() {
            let (d, _, _) = pool.take(1 << 20, 65536, 0, make).unwrap();
            assert_eq!(d.block, 0);
        }
    }

    #[test]
    fn the_sparsest_blocks_are_drained_and_go_once_empty() {
        // (index, free, empty)
        let blocks = [(0, BLOCK - (1 << 20), false), (1, BLOCK / 4, false), (2, BLOCK, true), (3, BLOCK * 3 / 4, false)];
        assert_eq!(to_drain(&blocks, BLOCK + 1, 8), vec![0, 3]);
        assert_eq!(to_drain(&blocks, 1, 8), vec![0]);
        assert_eq!(to_drain(&blocks, 10 * BLOCK, 1), vec![0]);
        assert!(to_drain(&blocks, 0, 8).is_empty());
        // On a pool: the sparse block drains, takes nothing while another
        // has room, and goes once its piece is back.
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let (half, _, _) = pool.take(BLOCK / 2, 65536, 0, make).unwrap();
        let (full, _, _) = pool.take(BLOCK / 2 - (4 << 20), 65536, 0, make).unwrap();
        let (sparse, _, _) = pool.take(BLOCK / 2, 65536, 0, make).unwrap();
        let (lone, _, _) = pool.take(2 << 20, 65536, 0, make).unwrap();
        assert_eq!((half.block, full.block, sparse.block, lone.block), (0, 0, 1, 0));
        pool.give(sparse, 0);
        pool.reclaim(REST, SPARE_KEPT, true);
        // Too large for what block 0 has left: in the other one.
        let (in_sparse, _, _) = pool.take(3 << 20, 65536, REST, make).unwrap();
        assert_eq!(in_sparse.block, 1);
        pool.drain(BLOCK, 8);
        assert!(pool.blocks[1].as_ref().unwrap().draining);
        // Nothing new from it while block 0 has room.
        let (next, _, _) = pool.take(1 << 19, 65536, REST, make).unwrap();
        assert_eq!(next.block, 0);
        pool.give(in_sparse, REST);
        pool.reclaim(2 * REST, SPARE_KEPT, true);
        pool.drain(BLOCK, 8);
        assert!(pool.blocks[1].is_none());
        // Calm again: nothing drains.
        pool.drain(0, 8);
        assert!(pool.blocks.iter().flatten().all(|b| !b.draining));
    }

    #[test]
    fn card_buffers_are_cut_once_and_blocks_go_with_their_last_piece() {
        assert_eq!(bump(0, 64 << 10, BUFFER_BLOCK), Some(0));
        assert_eq!(bump(1, 64 << 10, BUFFER_BLOCK), Some(64 << 10));
        assert_eq!(bump(BUFFER_BLOCK - (64 << 10), 64 << 10, BUFFER_BLOCK), Some(BUFFER_BLOCK - (64 << 10)));
        assert_eq!(bump(BUFFER_BLOCK - (64 << 10), 128 << 10, BUFFER_BLOCK), None);
        let Some(host) = crate::host::host() else { return };
        // Pieces of one block lie one after the other, each its own memory.
        let a = card_buffer(&host.device, 64 << 10).unwrap();
        let b = card_buffer(&host.device, 200 << 10).unwrap();
        // SAFETY: plain queries.
        let (ga, gb) = unsafe { (a.GetGPUVirtualAddress(), b.GetGPUVirtualAddress()) };
        assert!(gb >= ga + (64 << 10) || ga >= gb + (256 << 10));
        assert!(card_buffer(&host.device, BUFFER_MOST + 1).is_none());
        let alive = |i: usize| lock(&BUFFER_BLOCKS).blocks.get(i).and_then(Option::as_ref).map(|b| b.alive);
        let block = lock(&BUFFER_BLOCKS).current.unwrap();
        let before = alive(block).unwrap();
        drop(a);
        assert_eq!(alive(block), Some(before - 1));
        drop(b);
    }

    #[test]
    fn a_plan_that_refuses_blocks_never_makes_one() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        let calls = std::cell::Cell::new(0);
        let make = || {
            calls.set(calls.get() + 1);
            Some(calls.get())
        };
        let ripe = Ripe { started: 0, finished: 0, ahead: 2 };
        // One block, made while growth was allowed.
        let (a, _, _) = pool.take_ripe(BLOCK / 4, 65536, 0, ripe, true, make).unwrap();
        let made = calls.get();
        // Refused: cut from the block that has room, nothing made, none ahead.
        let (b, _, _) = pool.take_ripe(BLOCK / 4, 65536, 0, ripe, false, make).unwrap();
        assert_eq!(b.block, a.block);
        assert_eq!(calls.get(), made);
        // No room anywhere: none, and still nothing made.
        assert!(pool.take_ripe(BLOCK / 2 + BLOCK / 4, 65536, 0, Ripe::ALL, false, make).is_none());
        assert_eq!(calls.get(), made);
    }

    #[test]
    fn blocks_are_refused_only_past_the_budget() {
        use crate::vram::{Admit, Plan, State};
        let plan = |state, new_blocks| Plan { state, spares: 0, evict: 0, admit: Admit::Full, grow: 0, new_blocks, drain: 0, helpers_back: 0 };
        assert!(!refuses_blocks(&plan(State::Tight, false)));
        assert!(refuses_blocks(&plan(State::Over, false)));
        assert!(!refuses_blocks(&plan(State::Over, true)));
        assert!(!refuses_blocks(&plan(State::Roomy, true)));
    }

    #[test]
    fn blocks_ahead_follow_the_plan() {
        use crate::vram::State;
        assert_eq!(plan_ahead(12, State::Tight, 8, false), 0);
        assert_eq!(plan_ahead(12, State::Over, 8, false), 0);
        assert_eq!(plan_ahead(12, State::Calm, 8, true), 0);
        assert_eq!(plan_ahead(12, State::Calm, 8, false), 8);
        assert_eq!(plan_ahead(12, State::Roomy, 0, false), 1);
        assert_eq!(plan_ahead(2, State::Calm, 40, false), 2);
        assert_eq!(plan_ahead(0, State::Calm, 40, false), 0);
    }

    #[test]
    fn small_textures_lose_the_rest_of_their_64_kib() {
        assert_eq!(step_lost(4096), (64 << 10) - 4096);
        assert_eq!(step_lost(64 << 10), 0);
        assert_eq!(step_lost(1 << 20), 0);
    }

    #[test]
    fn staging_spares_follow_the_pcs_free_memory() {
        const GB: u64 = 1 << 30;
        assert_eq!(staging_spares_for(Some(3 * GB)), Some(1));
        assert_eq!(staging_spares_for(Some(8 * GB)), Some(2));
        assert_eq!(staging_spares_for(Some(20 * GB)), None);
        assert_eq!(staging_spares_for(None), None);
    }

    #[test]
    fn a_draining_block_takes_nothing_while_a_block_can_be_made() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let (a, _, _) = pool.take(1 << 20, 65536, 0, make).unwrap();
        pool.blocks[a.block].as_mut().unwrap().draining = true;
        // Room in the draining block, but a block can be made: a new one.
        let (b, _, _) = pool.take_ripe(1 << 20, 65536, 0, Ripe::ALL, true, make).unwrap();
        assert_ne!(b.block, a.block);
        // The other block full and none can be made: the draining one takes it.
        let (f, _, _) = pool.take_ripe(BLOCK / 2, 65536, 0, Ripe::ALL, false, make).unwrap();
        let (g, _, _) = pool.take_ripe(BLOCK / 2 - (1 << 20), 65536, 0, Ripe::ALL, false, make).unwrap();
        assert_eq!((f.block, g.block), (b.block, b.block));
        let (c, _, _) = pool.take_ripe(1 << 20, 65536, 0, Ripe::ALL, false, make).unwrap();
        assert_eq!(c.block, a.block);
    }

    #[test]
    fn a_block_given_up_is_not_drained_again_for_a_while() {
        let mut pool: Pool<u32> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let (a, _, _) = pool.take(1 << 20, 65536, 0, make).unwrap();
        pool.blocks[a.block].as_mut().unwrap().no_drain_until = u64::MAX;
        pool.drain(BLOCK, 8);
        assert!(!pool.blocks[a.block].as_ref().unwrap().draining);
        pool.blocks[a.block].as_mut().unwrap().no_drain_until = 0;
        pool.drain(BLOCK, 8);
        assert!(pool.blocks[a.block].as_ref().unwrap().draining);
    }

    #[test]
    fn ranges_count_their_free_bytes() {
        let mut r = Ranges::new(1024);
        let a = r.take(100, 64).unwrap();
        assert_eq!(r.free(), 924);
        r.give(a, 100);
        assert_eq!(r.free(), 1024);
    }

    #[test]
    fn ranges_are_cut_aligned_and_join_again() {
        let mut r = Ranges::new(1024);
        assert_eq!(r.take(100, 64), Some(0));
        assert_eq!(r.take(100, 64), Some(128));
        assert_eq!(r.take(28, 4), Some(100));
        assert_eq!(r.take(2000, 4), None);
        r.give(128, 100);
        r.give(0, 100);
        assert!(!r.whole(1024));
        r.give(100, 28);
        assert!(r.whole(1024));
    }

    #[test]
    fn empty_blocks_stay_while_the_card_has_room() {
        assert_eq!(spares(Some([100, 84, 0, 0]), true), SPARE_KEPT);
        assert_eq!(spares(Some([100, 85, 0, 0]), true), SPARE);
        assert_eq!(spares(Some([100, 10, 0, 0]), false), SPARE);
        assert_eq!(spares(None, true), SPARE);
    }

    #[test]
    fn pieces_never_overlap_and_rest_before_they_are_used_again() {
        let mut pool: Pool<u32> = Pool::new(SPARE);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let mut taken: Vec<Piece> = Vec::new();
        for i in 0..500u64 {
            let (p, _, again) = pool.take(65536 * (1 + i % 7), 65536, 0, make).unwrap();
            assert!(!again);
            assert!(taken.iter().all(|q| q.block != p.block || p.start + p.len <= q.start || q.start + q.len <= p.start));
            taken.push(p);
        }
        let blocks = pool.blocks();
        assert!(blocks >= 2);
        // Given back at 10: not used again before 10 + REST.
        let first = taken[0];
        pool.give(first, 10);
        let (p, _, _) = pool.take(first.len, 65536, 10 + REST - 1, make).unwrap();
        assert_ne!((p.block, p.start), (first.block, first.start));
        let (q, _, again) = pool.take(first.len, 65536, 10 + REST, make).unwrap();
        assert_eq!((q.block, q.start, again), (first.block, first.start, true));
        // Everything back: the empty blocks past the spare ones go.
        for p in taken.drain(1..).chain([p, q]) {
            pool.give(p, 20);
        }
        pool.rested(20 + REST);
        assert_eq!(pool.blocks(), blocks.min(SPARE));
        // Too big for a block, and a block that cannot be made.
        assert!(pool.take(BLOCK, 65536, 30, make).is_none());
        let mut none: Pool<u32> = Pool::new(SPARE);
        assert!(none.take(65536, 65536, 0, || None).is_none());
    }

    #[test]
    fn pieces_come_from_blocks_older_than_the_lists_that_run() {
        let mut pool: Pool<u64> = Pool::new(SPARE_KEPT);
        let made = std::cell::Cell::new(0);
        let make = || {
            made.set(made.get() + 1);
            Some(made.get())
        };
        let at = |started, finished| Ripe { started, finished, ahead: 2 };
        let take = |pool: &mut Pool<u64>, ripe| pool.take_ripe(BLOCK / 2, 65536, 0, ripe, true, make).unwrap().1;
        // Nothing runs: at once, and two are made ahead, one a time.
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 2);
        assert_eq!(take(&mut pool, at(0, 0)), 1);
        assert_eq!(made.get(), 3);
        // 4 is made while submission 5 runs.
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(made.get(), 4);
        assert_eq!(take(&mut pool, at(5, 4)), 2);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        assert_eq!(take(&mut pool, at(6, 4)), 3);
        // None is ripe: the oldest; it is ripe once 5 has finished.
        assert_eq!(take(&mut pool, at(7, 4)), 4);
        assert_eq!(take(&mut pool, at(7, 5)), 4);
        // A whole block's worth too.
        assert_eq!(pool.take_ripe(BLOCK, 65536, 0, at(8, 7), true, make).unwrap().1, 5);
        // Off: the first with room, whatever its age, none ahead.
        let n = made.get();
        assert_eq!(pool.take(BLOCK / 2, 65536, 0, make).unwrap().1, 6);
        assert_eq!(made.get(), n);
        assert!(pool.take(BLOCK, 65536, 0, make).is_none());
    }

    /// A texture placed in a heap holds no reference to it that its count
    /// shows (this host, 2026-11-25: 1 before placing, 1 with the texture):
    /// the pool must not count on one, and does not (a block goes only with
    /// every piece back and rested, [`Pool::rested`]). Said here, and the
    /// count is the same again once the texture went.
    #[test]
    fn a_placed_texture_holds_its_heap() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: 1 << 20,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: 0,
            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES,
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        unsafe { host.device.CreateHeap(&desc, &mut heap) }.unwrap();
        let heap = heap.unwrap();
        let before = crate::host::references(&heap);
        let texture_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: a live heap, a valid description.
        unsafe { host.device.CreatePlacedResource(&heap, 0, &texture_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made) }.unwrap();
        let made = made.unwrap();
        let held = crate::host::references(&heap);
        println!("heap references: {before} before placing, {held} with a texture in it");
        assert!(held >= before);
        drop(made);
        assert_eq!(crate::host::references(&heap), before);
    }

    /// A pooled texture's piece comes back when its last reference goes, not
    /// before; its staging piece begins as zeros.
    #[test]
    fn a_texture_gives_its_piece_back_when_it_goes() {
        let Some(host) = crate::host::host() else { return };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        // SAFETY: a valid description.
        let Some(t) = (unsafe { texture(&host.device, &desc, D3D12_RESOURCE_STATE_COMMON) }) else { return };
        assert_eq!(crate::host::references(&t), 1, "what the texture holds is no reference to it");
        // Cut from a block: an aliasing barrier may name it; a committed
        // texture is in no block (one naming that fails the list's close).
        assert!(in_block(&t));
        let mut committed: Option<ID3D12Resource> = None;
        // SAFETY: a valid description.
        unsafe {
            host.device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut committed,
            )
        }
        .unwrap();
        assert!(!in_block(&committed.unwrap()));
        let resting = || lock(&TEXTURES).resting.len();
        let before = resting();
        let other = t.clone();
        drop(t);
        assert_eq!(resting(), before);
        drop(other);
        assert_eq!(resting(), before + 1);
        // SAFETY: the piece's mapping, 4096 bytes of it ours.
        unsafe {
            let (piece, _, at, data) = staging(host, 4096).unwrap();
            assert!(at.is_multiple_of(512));
            std::ptr::write_bytes(data, 0xAB, 4096);
            drop(piece);
            lock(&STAGING).rested(u64::MAX);
            let (_piece, _, _, data) = staging(host, 4096).unwrap();
            assert!((0..4096).all(|i| *data.add(i) == 0));
            // SAFETY: plain query.
            assert!(host.device.GetDeviceRemovedReason().is_ok());
        }
    }

    #[test]
    fn pool_snapshot_accounts_for_live_resting_free_and_empty_blocks() {
        let mut pool: Pool<()> = Pool::new(4);
        let half = BLOCK / 2;
        let small = 2 << 20;
        let live = pool.take(half, 512, 0, || Some(())).unwrap().0;
        let by_fence = pool.take(small, 512, 0, || Some(())).unwrap().0;
        let by_time = pool.take(half, 512, 0, || Some(())).unwrap().0;
        assert_eq!(live.block, by_fence.block);
        assert_ne!(live.block, by_time.block);
        pool.give(by_time, 100);
        pool.give_fenced(by_fence, 100, 42);

        let before = PoolSnapshot {
            capacity: 2 * BLOCK,
            live: half,
            resting: half + small,
            free_occupied: BLOCK - small,
            empty_blocks: 0,
            empty_bytes: 0,
        };
        assert_eq!(pool.snapshot(), before);
        pool.reclaim_at(100 + REST - 1, 41, 1, true);
        assert_eq!(pool.snapshot(), before);

        // The time-resting piece's block becomes empty. The fence-resting
        // piece still occupies space until submission 42 completes.
        pool.reclaim_at(100 + REST, 41, 1, true);
        let after_time = PoolSnapshot {
            resting: small,
            free_occupied: half - small,
            empty_blocks: 1,
            empty_bytes: BLOCK,
            ..before
        };
        assert_eq!(pool.snapshot(), after_time);
        pool.reclaim_at(100 + REST, 42, 1, true);
        assert_eq!(
            pool.snapshot(),
            PoolSnapshot { resting: 0, free_occupied: half, ..after_time }
        );
    }
}
