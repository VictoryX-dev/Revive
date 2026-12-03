//! The card's memory as a budget: what is done, in order, when what we hold
//! of the card nears or passes the budget the system gives the process
//! (`QueryVideoMemoryInfo`, the local group).
//!
//! Before, the texture pass only refused: past nine tenths of the budget
//! (`resource::room`) no new host copy of a texture was made, and nothing
//! made room but host copies no slot held going after seconds idle (a
//! title that picks its textures by index holds nearly all of them in
//! slots). The owner's first run of 2026-11-27: 15,186 MB in use of a
//! budget of 12,992 MB (the system lowered it from 15,419 MB with the first
//! world frame), 40 empty texture blocks of 64 MiB allowed, 70,500 uploads
//! refused room, textures that waited 16 s on average, and none shown at a
//! sharper level.
//!
//! The order now ([`plan`], pure, tested below):
//! 1. Empty blocks of the texture pool are counted as used memory, and only
//!    as many are kept as fit in half of what is left under the line; none
//!    at or past the line ([`Plan::spares`]).
//! 2. Past the line, the least recently used host copies go
//!    (`resource::let_go_idle`): first those nothing holds, then those
//!    slots hold are made again from fewer levels (their slots go on
//!    showing the old copy until the smaller one is uploaded), enough to
//!    come down five points under the line ([`Plan::evict`]).
//! 3. New host copies are still made, from fewer levels the fuller the
//!    card ([`Admit`]): a blurrier texture now rather than none for
//!    seconds. Only well past the budget is a new copy refused.
//! 4. Ten points under the line, copies made from fewer levels are made
//!    again whole, a budget of bytes a second ([`Plan::grow`]).
//!
//! The line is `VICTORY_TEXTURE_ROOM_PERCENT` of the budget (90). What is in
//! use counts what the pool's blocks have free as free (they are ours to
//! fill or let go) and the room kept for buffer copies and render targets
//! not made yet as used, as `resource::room` always did.
//!
//! **Honest accounting** (`VICTORY_VRAM_HONEST`, on unless `0`). Free room
//! inside our texture blocks is still the card's memory in use: the system
//! counts the blocks whole, and past its budget it moves allocations of
//! ours to the PC's memory. The owner's run of 2026-11-27 said "roomy" with
//! 12,661 MB in use of a budget of 11,971 MB (106 %), counting 2,415 MB free
//! in 64 blocks as free. So the state is now also judged by what the system
//! counts (`CurrentUsage` against `Budget`, with the room kept): at or past
//! the line it is at least tight, past the budget over, whatever the blocks
//! hold free. Free room in blocks is still used first (a texture cut there
//! adds nothing the system counts), but then:
//! - no new block is made while the system's count is at or past the line
//!   ([`Plan::new_blocks`]): textures fill the room the blocks have;
//! - the sparsest blocks are drained ([`Plan::drain`]): nothing new is cut
//!   from them, the copies in them that nothing holds go, those slots hold
//!   are made again elsewhere (a budget of bytes a second), and an emptied
//!   block is let go;
//! - windows of title memory moved to the card go back to the PC's memory
//!   when they are idle ([`Plan::helpers_back`]), and none go there;
//! - past the budget, new copies are made from fewer levels.
//!
//! **Growth short of calm** (`VICTORY_VRAM_GROW=1`; off). The owner's run of
//! 2026-11-28 00:46: the system lowered the budget to 12,773 MB as the world
//! loaded and the title's own working set was some 12 GB, so the card was
//! tight by the system's count for the rest of the run (91 to 97 %), never
//! calm (80 %); what our count said moved about the line (88 to 92 %), so
//! copies made in those moments were made from the levels of 512 texels and
//! less, and none of them ever grew back: a cutscene's textures stayed
//! blurry. With the switch, copies made from fewer levels also grow back
//! ([`Plan::grow`], the most lately used first, `resource::grow_capped`):
//! - roomy: up to five points under the line, where eviction comes down
//!   to, so the two never meet;
//! - tight by the system's count (never past the budget): into the free
//!   room of our blocks, which the system counts already, keeping
//!   [`GROW_RESERVE`] of it for new copies, up to two points under the line
//!   by our count, and never more than would leave the system's count
//!   under 97 % of the budget were all of it new memory;
//! - and where that is not enough for the copies drawn lately, copies that
//!   nothing holds (no slot, no list) and nothing used for 30 s are let go
//!   for them (`resource::let_go_idle`): nothing shows those, and they are
//!   made again when used.
//!
//! Over the budget nothing grows. At most 128 MB a second
//! (`GROW_PER_TICK_PRESSED`; 256 MB when calm, as before).

/// A block of the texture pool (`pool::BLOCK`).
pub(crate) const BLOCK: u64 = 64 << 20;

/// The largest side of a host copy made while the card has room, unless
/// `VICTORY_TEXTURE_MAX` says another (as `resource::over_cap` had it).
pub(crate) const SIDE_ROOMY: u32 = 1024;
/// The same from the line up to 97 % of the budget.
pub(crate) const SIDE_TIGHT: u32 = 512;
/// The same from 97 % of the budget on.
pub(crate) const SIDE_FULL: u32 = 256;

/// The card as the policy sees it, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Card {
    /// The system's budget for the process (local group).
    pub(crate) budget: u64,
    /// What the process uses of it.
    pub(crate) used: u64,
    /// Bytes inside the texture pool's blocks no texture holds (empty
    /// blocks among them).
    pub(crate) free_in_blocks: u64,
    /// Bytes kept for card copies of title buffers and render targets not
    /// made yet.
    pub(crate) kept: u64,
}

impl Card {
    /// What is in use as the policy counts it.
    pub(crate) fn effective(&self) -> u64 {
        self.used.saturating_sub(self.free_in_blocks).saturating_add(self.kept)
    }
}

/// How full the card is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum State {
    /// Ten points or more under the line: copies made from fewer levels
    /// grow back.
    Calm,
    /// Under the line.
    Roomy,
    /// From the line to the budget: evicting, new copies smaller.
    Tight,
    /// Past the budget: evicting, new copies smallest or refused.
    Over,
}

impl State {
    pub(crate) fn name(self) -> &'static str {
        match self {
            State::Calm => "calm",
            State::Roomy => "roomy",
            State::Tight => "tight",
            State::Over => "over",
        }
    }
}

/// Whether a new host copy of a texture is made now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Admit {
    /// As it is (up to the usual largest side).
    Full,
    /// From the levels whose sides are at most this.
    Capped(u32),
    /// Not now: the slot waits, as before.
    Refuse,
}

/// What to do now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) state: State,
    /// Empty texture blocks kept, at most.
    pub(crate) spares: usize,
    /// Bytes of host copies to let go or make smaller.
    pub(crate) evict: u64,
    pub(crate) admit: Admit,
    /// Bytes copies made smaller may grow by.
    pub(crate) grow: u64,
    /// Whether new texture blocks may be made ([`honest`]: not while what
    /// the system counts is at or past the line).
    pub(crate) new_blocks: bool,
    /// Bytes of texture blocks to give back by draining the sparsest
    /// (what the system counts past five points under the line, at most
    /// what the blocks have free).
    pub(crate) drain: u64,
    /// Bytes of helpers on the card (windows of title memory) to move back
    /// to the PC's memory: what the system counts past the budget.
    pub(crate) helpers_back: u64,
}

impl Plan {
    /// The largest side of a new host copy.
    pub(crate) fn side(&self) -> u32 {
        match self.admit {
            Admit::Full => SIDE_ROOMY,
            Admit::Capped(side) => side,
            Admit::Refuse => SIDE_FULL,
        }
    }
}

/// Bytes of the free room in our blocks that growth short of calm leaves for
/// new copies.
pub(crate) const GROW_RESERVE: u64 = 256 << 20;

/// Whether copies made from fewer levels grow back short of calm too
/// (`VICTORY_VRAM_GROW=1`; off; see the module's comment).
pub(crate) fn grow_pressed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VRAM_GROW").is_some_and(|v| v == "1"))
}

/// Whether the plan also judges the card by what the system counts
/// (`VICTORY_VRAM_HONEST`, on unless `0`; see the module's comment).
pub(crate) fn honest() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VRAM_HONEST").is_none_or(|v| v != "0"))
}

/// The plan for `card`, with the line at `line_percent` of the budget and
/// at most `most_spares` empty blocks ([`honest`] as the switch says).
pub(crate) fn plan(card: &Card, line_percent: u64, most_spares: usize) -> Plan {
    plan_full(card, line_percent, most_spares, honest(), grow_pressed())
}

/// [`plan`], `honest` or not.
#[cfg(test)]
pub(crate) fn plan_with(card: &Card, line_percent: u64, most_spares: usize, honest: bool) -> Plan {
    plan_full(card, line_percent, most_spares, honest, false)
}

/// [`plan_with`]; `pressed`: copies grow back short of calm too
/// ([`grow_pressed`]).
pub(crate) fn plan_full(card: &Card, line_percent: u64, most_spares: usize, honest: bool, pressed: bool) -> Plan {
    let budget = card.budget;
    if budget == 0 {
        // Nothing known: as before, nothing changes.
        return Plan {
            state: State::Roomy,
            spares: most_spares,
            evict: 0,
            admit: Admit::Full,
            grow: 0,
            new_blocks: true,
            drain: 0,
            helpers_back: 0,
        };
    }
    let of = |percent: u64| (u128::from(budget) * u128::from(percent) / 100) as u64;
    let line = of(line_percent.clamp(50, 97));
    let effective = card.effective();
    // What the system counts, with the room kept: the truth of whether the
    // card is past its budget.
    let system = if honest { card.used.saturating_add(card.kept) } else { 0 };
    // Come down to five points under the line; grow back only ten under it.
    let down_to = line.saturating_sub(of(5));
    let calm = line.saturating_sub(of(10));
    let classify = |n: u64| {
        if n < calm {
            State::Calm
        } else if n < line {
            State::Roomy
        } else if n < budget {
            State::Tight
        } else {
            State::Over
        }
    };
    // Free room in blocks is ours to fill, but the system counts it: at or
    // past the line by its count the card is no roomier than that.
    let state = classify(effective).max(if system >= line { classify(system) } else { State::Calm });
    // 1. Spares: half of the room under the line at most, none at or past it.
    let under = line.saturating_sub(effective.max(system));
    let spares = ((under / 2) / BLOCK).min(most_spares as u64) as usize;
    // 2. Evict past the line.
    let evict = if effective >= line { effective - down_to } else { 0 };
    // 3. Admit, smaller the fuller (past the budget by the system's count
    // too: every new copy there is one the system moves off the card).
    let admit = |n: u64| {
        if n < line {
            Admit::Full
        } else if n < of(97) {
            Admit::Capped(SIDE_TIGHT)
        } else if n < of(103) {
            Admit::Capped(SIDE_FULL)
        } else {
            Admit::Refuse
        }
    };
    let admit = match (admit(effective), system >= budget) {
        (Admit::Full, true) => Admit::Capped(SIDE_TIGHT),
        (a, _) => a,
    };
    // 4. Grow back when calm, by what is left to the calm line; with
    // `pressed` short of calm too (the module's comment).
    let counted = effective.max(system);
    let grow = if counted < calm {
        calm - counted
    } else if !pressed {
        0
    } else if counted < down_to {
        down_to - counted
    } else if system < of(97) && effective < line.saturating_sub(of(2)) {
        (line - of(2) - effective).min(card.free_in_blocks.saturating_sub(GROW_RESERVE)).min(of(97) - system)
    } else {
        0
    };
    // 5. The blocks: none new at or past the line; drained down to five
    // points under it, at most what they have free.
    let new_blocks = system < line;
    let drain = if system >= line { (system - down_to).min(card.free_in_blocks) } else { 0 };
    // 6. Helpers back to the PC's memory past the budget; and copies let go
    // as far as the system counts the card past it (drained blocks take
    // longer).
    let helpers_back = system.saturating_sub(budget);
    let evict = evict.max(helpers_back);
    Plan { state, spares, evict, admit, grow, new_blocks, drain, helpers_back }
}

/// Whether `admit` lets a new host copy be made; `can_cap`: copies are made
/// from fewer levels when asked (`resource::held_only`). Without that a
/// capped admission would make the copy whole: refused past the line, as
/// before.
pub(crate) fn admits(admit: Admit, can_cap: bool) -> bool {
    match admit {
        Admit::Full => true,
        Admit::Capped(_) => can_cap,
        Admit::Refuse => false,
    }
}

/// Whether a helper of `size` bytes that we would otherwise keep in the PC's
/// memory (a window of title memory, VictoryX's RAM work) may take card
/// memory now: only while what is in use as the policy counts it, with the
/// helper, stays `margin_points` of the budget under the line. So a helper
/// never makes the card tight: textures keep being made whole, and the
/// copies made smaller still grow back while the card is calm. Helpers are
/// not evicted by this policy; one let go (idle) is made again in the PC's
/// memory when the card has no room for it any more.
pub(crate) fn helper_fits_card(card: &Card, size: u64, line_percent: u64, margin_points: u64) -> bool {
    helper_fits_card_with(card, size, line_percent, margin_points, honest())
}

/// [`helper_fits_card`]; `honest`: by what the system counts too (the free
/// room in our blocks is no room for a helper: it is texture memory).
pub(crate) fn helper_fits_card_with(card: &Card, size: u64, line_percent: u64, margin_points: u64, honest: bool) -> bool {
    if card.budget == 0 {
        return false;
    }
    let of = |percent: u64| (u128::from(card.budget) * u128::from(percent) / 100) as u64;
    let line = of(line_percent.clamp(50, 97));
    let counted = if honest { card.effective().max(card.used.saturating_add(card.kept)) } else { card.effective() };
    counted.saturating_add(size) < line.saturating_sub(of(margin_points))
}

/// Points of the budget kept under the line by helpers
/// (`VICTORY_HELPERS_CARD_MARGIN`, 5 unless set).
fn helper_margin() -> u64 {
    static POINTS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *POINTS.get_or_init(|| {
        std::env::var("VICTORY_HELPERS_CARD_MARGIN").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(5).min(40)
    })
}

#[cfg(windows)]
pub(crate) use live::*;

#[cfg(windows)]
mod live {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// The card now, from `memory` (`Host::video_memory`: budget, use, ...).
    pub(crate) fn sample(memory: Option<[u64; 4]>) -> Option<Card> {
        let [budget, used, ..] = memory?;
        Some(Card {
            budget,
            used,
            free_in_blocks: crate::pool::texture_room(),
            kept: crate::shadow::card_room_kept() + crate::resource::targets_room_kept(),
        })
    }

    /// [`helper_fits_card`] for the card now (`memory`: `Host::video_memory`).
    pub(crate) fn helper_fits(memory: Option<[u64; 4]>, size: u64) -> bool {
        // (None while the process is short of commit: a helper on the card
        // is charged twice, `crate::commit`.)
        !crate::commit::short()
            && sample(memory).is_some_and(|card| helper_fits_card(&card, size, line_percent(), helper_margin()))
    }

    /// Bytes of helpers moved from the PC's memory to the card, by kind:
    /// windows of title memory. (In the card's use the system counts; said
    /// with the card's line and the memory breakdown line.)
    pub(crate) fn moved() -> [u64; 1] {
        [crate::shadow::windows_on_card_bytes()]
    }

    /// The queue of textures picked by index by reason
    /// (`crate::descriptor::host::queue_reasons`).
    fn reasons_text(r: &[u64; 9]) -> String {
        format!(
            "due now {} (the oldest {:.1} s), held for room on the card {}, waiting for their memory {} (the oldest {:.1} s), \
             uploaded and looked at again {}, uploaded in part {}, due later {} ({} of them 30 frames or more)",
            r[0],
            r[7] as f64 / 1e3,
            r[1],
            r[2],
            r[8] as f64 / 1e3,
            r[3],
            r[4],
            r[5],
            r[6],
        )
    }

    /// The texture line: `VICTORY_TEXTURE_ROOM_PERCENT`, less
    /// `VICTORY_COMMIT_CARD_POINTS` while the process is short of commit
    /// (`crate::commit`: every byte on the card is charged to it twice).
    pub(crate) fn line_percent() -> u64 {
        crate::resource::room_percent().saturating_sub(crate::commit::card_points())
    }

    /// `plan` while the process is short of commit: every idle window on
    /// the card goes back to the PC's memory (on the card it is charged
    /// twice, `crate::commit`).
    fn with_commit(mut plan: Plan) -> Plan {
        if crate::commit::short() {
            plan.helpers_back = plan.helpers_back.max(moved()[0]);
            plan.spares = 0;
        }
        plan
    }

    /// The most empty blocks kept by the switches (`pool::room`).
    fn most_spares() -> usize {
        crate::pool::most_spares()
    }

    /// The plan for the card now.
    pub(crate) fn plan_for(memory: Option<[u64; 4]>) -> Option<Plan> {
        let card = sample(memory)?;
        Some(with_commit(plan(&card, line_percent(), most_spares())))
    }

    /// The plan of at most a tenth of a second ago (asked for every
    /// texture made).
    pub(crate) fn plan_lately() -> Option<Plan> {
        static LAST: Mutex<Option<(u64, Option<Plan>)>> = Mutex::new(None);
        let tenth = crate::host::now_ms() / 100;
        if let Some((at, plan)) = *LAST.lock().unwrap_or_else(|e| e.into_inner())
            && at == tenth
        {
            return plan;
        }
        let plan = plan_for(crate::host::host().and_then(|h| h.video_memory()));
        *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((tenth, plan));
        plan
    }

    /// The largest side of a new host copy now (`resource::over_cap`).
    pub(crate) fn side_now() -> u32 {
        plan_lately().map_or(SIDE_ROOMY, |p| p.side())
    }

    /// Since the start: host copies let go to make room and their bytes;
    /// copies made again from fewer levels and the bytes that saves (an
    /// estimate); copies grown back and the bytes that takes (an
    /// estimate); empty blocks let go to make room.
    pub(crate) static COUNTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
    pub(crate) const LET_GO: usize = 0;
    pub(crate) const LET_GO_BYTES: usize = 1;
    pub(crate) const SHRUNK: usize = 2;
    pub(crate) const SHRUNK_BYTES: usize = 3;
    pub(crate) const GROWN: usize = 4;
    pub(crate) const GROWN_BYTES: usize = 5;
    pub(crate) const SPARES_LET_GO: usize = 6;
    /// Copies in draining blocks made again elsewhere, and their bytes.
    pub(crate) const MOVED: usize = 7;
    pub(crate) const MOVED_BYTES: usize = 8;
    /// Copies made from fewer levels made again whole (by the card's rule
    /// now: up to the usual largest side), counted when the new copy is made.
    pub(crate) const MADE_WHOLE: usize = 9;
    /// Copies nothing held let go to make room for copies drawn lately to
    /// grow back ([`grow_pressed`]), and their bytes.
    pub(crate) const LET_GO_FOR_GROWTH: usize = 10;
    pub(crate) const LET_GO_FOR_GROWTH_BYTES: usize = 11;

    /// Bytes the copies made from fewer levels that were used in the last
    /// two seconds would grow by and the growth budget did not have
    /// (`resource::grow_capped`, once a second, with [`grow_pressed`]): what
    /// `resource::let_go_idle` makes room for.
    pub(crate) static GROW_WANTED: AtomicU64 = AtomicU64::new(0);

    /// At most this a second short of calm ([`grow_pressed`]).
    pub(crate) const GROW_PER_TICK_PRESSED: u64 = 128 << 20;

    /// The most copies may grow by a second under `plan`.
    pub(crate) fn grow_per_tick(plan: &Plan) -> u64 {
        if plan.state == State::Calm { GROW_PER_TICK } else { GROW_PER_TICK_PRESSED }
    }

    /// Bytes of copies nothing holds to let go now so that copies drawn
    /// lately can grow back ([`grow_pressed`]): what they want past the
    /// growth budget, at most a growth second's worth; only roomy or tight
    /// (calm has room, past the budget the eviction does more), and not
    /// while the plan evicts anyway.
    pub(crate) fn let_go_for_growth(plan: &Plan) -> u64 {
        if !grow_pressed() || !matches!(plan.state, State::Roomy | State::Tight) || plan.evict > 0 {
            return 0;
        }
        GROW_WANTED.load(Relaxed).saturating_sub(plan.grow).min(GROW_PER_TICK_PRESSED)
    }

    /// Bytes copies may still grow by until the next [`tick`].
    static GROW_LEFT: AtomicU64 = AtomicU64::new(0);
    /// At most this a second, however calm the card: each growth is an
    /// upload, and the pass's staging is a few hundred MB a second.
    const GROW_PER_TICK: u64 = 256 << 20;

    /// Takes `bytes` of the growth budget; false if not that much is left.
    pub(crate) fn take_grow(bytes: u64) -> bool {
        GROW_LEFT
            .fetch_update(Relaxed, Relaxed, |left| left.checked_sub(bytes))
            .is_ok()
    }

    /// The state at the last tick (for the panel): a [`State`] as a number.
    static STATE: AtomicU64 = AtomicU64::new(1);
    static SIDE: AtomicU64 = AtomicU64::new(SIDE_ROOMY as u64);

    /// The state and the largest side of a new copy at the last tick.
    pub(crate) fn last() -> (State, u32) {
        let state = match STATE.load(Relaxed) {
            0 => State::Calm,
            1 => State::Roomy,
            2 => State::Tight,
            _ => State::Over,
        };
        (state, SIDE.load(Relaxed) as u32)
    }

    /// Once a second (`host::sweep`, before the pool and the textures are
    /// swept): the growth budget, and a line when the state changes.
    pub(crate) fn tick(memory: Option<[u64; 4]>) -> Option<Plan> {
        let card = sample(memory)?;
        let plan = with_commit(plan(&card, line_percent(), most_spares()));
        GROW_LEFT.store(plan.grow.min(grow_per_tick(&plan)), Relaxed);
        let was = STATE.swap(plan.state as u64, Relaxed);
        SIDE.store(u64::from(plan.side()), Relaxed);
        if was != plan.state as u64 {
            let mb = |b: u64| b >> 20;
            if plan.state >= State::Tight {
                tracing::warn!(
                    used_mb = mb(card.used),
                    budget_mb = mb(card.budget),
                    counted_mb = mb(card.effective()),
                    free_in_blocks_mb = mb(card.free_in_blocks),
                    kept_mb = mb(card.kept),
                    evict_mb = mb(plan.evict),
                    largest_side = plan.side(),
                    admit = ?plan.admit,
                    new_blocks = plan.new_blocks,
                    drain_mb = mb(plan.drain),
                    helpers_back_mb = mb(plan.helpers_back),
                    "card memory {}: empty texture blocks let go, idle textures let go or made smaller, new ones smaller (crate::vram)",
                    plan.state.name()
                );
            } else {
                tracing::info!(
                    used_mb = mb(card.used),
                    budget_mb = mb(card.budget),
                    counted_mb = mb(card.effective()),
                    "card memory {} again (crate::vram)",
                    plan.state.name()
                );
            }
        }
        Some(plan)
    }

    /// What we hold of the card by part, in bytes: the copies the host
    /// renders to or writes (targets), the copies of textures the title
    /// fills with their levels on demand, the card copies of title buffers
    /// (and lists' scratch), windows of title memory on the card, and
    /// ray-tracing structures (as the panel's VRAM parts). The rest of what
    /// the system counts is ours too: the swap chain, frame generation,
    /// descriptor heaps, pipelines, staging on the card, the driver's.
    fn card_parts() -> [u64; 5] {
        let all = crate::resource::HOST_TEXTURES[1].load(Relaxed);
        let filled = crate::resource::KINDS[1].load(Relaxed);
        let [buffers, bvh] = crate::shadow::vram_breakdown();
        let windows = crate::shadow::windows_on_card_bytes();
        [all.saturating_sub(filled), filled + crate::tiles::given_total(), buffers.saturating_sub(windows), windows, bvh]
    }

    /// The line every few seconds (`host`'s five-second lines): the card's
    /// use against its budget, the pool's empty blocks, what was let go,
    /// made smaller and grown since the line before, and the textures
    /// waiting with their mean wait.
    pub(crate) fn line() {
        static BEFORE: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
        let Some(memory) = crate::host::host().and_then(|h| h.video_memory()) else { return };
        let Some(card) = sample(Some(memory)) else { return };
        let plan = with_commit(plan(&card, line_percent(), most_spares()));
        let now: Vec<u64> = COUNTS.iter().map(|c| c.load(Relaxed)).collect();
        let d: Vec<u64> = now.iter().zip(&BEFORE).map(|(&n, b)| n.saturating_sub(b.swap(n, Relaxed))).collect();
        let [blocks, spare_blocks] = crate::pool::block_counts();
        let [queued, due, ..] = [0, 1, 2, 3, 4].map(|i| crate::draw::HEAP_TEXTURES_QUEUE[i].load(Relaxed));
        let reasons = crate::descriptor::host::queue_reasons();
        let (waited, wait_ms) = crate::texlate::since_last(crate::texlate::Kind::Waited);
        let (ready, ready_ms) = crate::texlate::since_last(crate::texlate::Kind::Ready);
        let mb = |b: u64| b >> 20;
        let partly_now = crate::texture::levels::partly_now();
        let [draining, drained] = crate::pool::drain_counts();
        // Textures made since the line before (count, ns: in blocks, committed).
        static MADE_BEFORE: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
        let made: [u64; 4] = std::array::from_fn(|i| {
            let now = crate::resource::MADE_TEXTURES[i].load(Relaxed);
            now.saturating_sub(MADE_BEFORE[i].swap(now, Relaxed))
        });
        let capped = crate::resource::capped_census();
        let parts = card_parts();
        tracing::info!(
            "card memory (crate::vram): {} MB in use of a budget of {} MB ({:.0} %), counted {} MB ({} MB free in our texture blocks, {} MB kept for buffers and targets): {}{}; \
             new texture blocks {} (VICTORY_BLOCKS_BY_PLAN, refused only past the budget: {} refused, then {} made from fewer \
             levels into a block, {} with one block made all the same, {} made committed); textures made since the line before: \
             {} tried in blocks in {:.1} ms, {} committed in {:.1} ms; {} blocks draining ({} MB to give back; {} drained since the start, {} in the last minute, {} given up for holding copies that cannot move; of those copies, by why: {}), {} MB of copies moved out of them; \
             texture blocks {} ({} empty, at most {} kept); since the line before: {} empty blocks let go, {} host copies let go ({} MB), \
             {} made from fewer levels (about {} MB less), {} grown back (about {} MB more); new copies: {:?} (largest side {}); \
             textures picked by index waiting: {} ({} due; by reason: {}); brought up to date since the line before: {} with their memory there (mean {:.0} ms), \
             {} after waiting (mean {:.0} ms); helpers moved here from the PC's memory: windows {} MB ({} MB of them to move back now; {} windows, {} MB, moved back since the start);              copies made from fewer levels for want of room: {} now ({} MB; {} of them used in the last 5 s), {} made whole again since the line before, {} taken off for good since the start because the card wrote them ({} views of more levels of copies the card wrote not made anew, VICTORY_CARD_LEVELS); uploads of textures the card wrote in part, since the start, at their submission (once an upload): {} left out with no view showing the title put those levels in its memory, {} left out although one did (VICTORY_CARD_LEVELS=1; 3 brings them up), {} brought up from title memory with no such view (2); asked for while recorded and left out then (once a list a texture): {} with no such view, {} with one; records of views begun again by the title's card write: {} that had widened, {} that had not (a narrow view written before the copy: evidence lost); textures the card wrote only in part, now: {}, of them {} with a view that showed the title put levels in its memory (what VICTORY_CARD_LEVELS=3 can act on);              growth short of calm (VICTORY_VRAM_GROW): {} (may grow by {} MB now; {} MB more wanted by copies used lately; {} copies nothing held let go for them since the line before, {} MB);              the card by part: targets {} MB, textures the title fills {} MB, free in our blocks {} MB, buffers' card copies {} MB, windows {} MB, ray-tracing structures {} MB, the rest {} MB",
            mb(card.used),
            mb(card.budget),
            card.used as f64 * 100.0 / card.budget.max(1) as f64,
            mb(card.effective()),
            mb(card.free_in_blocks),
            mb(card.kept),
            plan.state.name(),
            if honest() { " (judged by the system's count too, VICTORY_VRAM_HONEST)" } else { "" },
            if plan.new_blocks { "allowed" } else { "refused (the system counts the card at or past the line)" },
            crate::pool::BY_PLAN[0].load(Relaxed),
            crate::pool::BY_PLAN[1].load(Relaxed),
            crate::pool::BY_PLAN[3].load(Relaxed),
            crate::pool::BY_PLAN[2].load(Relaxed),
            made[0],
            made[1] as f64 / 1e6,
            made[2],
            made[3] as f64 / 1e6,
            draining,
            mb(plan.drain),
            drained,
            crate::pool::drained_last_minute(),
            crate::pool::GIVEN_UP.load(Relaxed),
            crate::resource::given_up_why_text(),
            mb(COUNTS[MOVED_BYTES].load(Relaxed)),
            blocks,
            spare_blocks,
            plan.spares,
            d[SPARES_LET_GO],
            d[LET_GO],
            mb(d[LET_GO_BYTES]),
            d[SHRUNK],
            mb(d[SHRUNK_BYTES]),
            d[GROWN],
            mb(d[GROWN_BYTES]),
            plan.admit,
            plan.side(),
            queued,
            due,
            reasons_text(&reasons),
            ready,
            ready_ms,
            waited,
            wait_ms,
            mb(moved()[0]),
            mb(plan.helpers_back),
            crate::shadow::windows_back()[0],
            mb(crate::shadow::windows_back()[1]),
            capped[0],
            mb(capped[1]),
            capped[2],
            d[MADE_WHOLE],
            crate::resource::CARD_KEPT[1].load(Relaxed),
            crate::resource::CARD_KEPT[0].load(Relaxed),
            crate::texture::levels::PARTLY[0].load(Relaxed),
            crate::texture::levels::PARTLY[1].load(Relaxed),
            crate::texture::levels::PARTLY[2].load(Relaxed),
            crate::texture::levels::ASKED[0].load(Relaxed),
            crate::texture::levels::ASKED[1].load(Relaxed),
            crate::resource::SHOWN_RESTARTED[0].load(Relaxed),
            crate::resource::SHOWN_RESTARTED[1].load(Relaxed),
            partly_now[0],
            partly_now[1],
            if grow_pressed() { "on" } else { "off" },
            mb(plan.grow.min(grow_per_tick(&plan))),
            mb(GROW_WANTED.load(Relaxed)),
            d[LET_GO_FOR_GROWTH],
            mb(d[LET_GO_FOR_GROWTH_BYTES]),
            mb(parts[0]),
            mb(parts[1]),
            mb(card.free_in_blocks),
            mb(parts[2]),
            mb(parts[3]),
            mb(parts[4]),
            mb(card.used.saturating_sub(parts.iter().sum::<u64>() + card.free_in_blocks)),
        );
    }
}

#[cfg(test)]
mod helper_tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn helpers_take_only_the_headroom_under_the_line() {
        // The owner's card: 9.1 GB in use of a 12 GB budget, 1.1 GB free in
        // our texture blocks. The line at 90 %, 5 points kept: 10.2 GB.
        let card = Card { budget: 12 * GB, used: 9 * GB + GB / 10, free_in_blocks: GB + GB / 10, kept: 0 };
        // Counted 8.0 GB the old way: 2.2 GB of helpers fit, not 2.3.
        assert!(helper_fits_card_with(&card, 2 * GB, 90, 5, false));
        assert!(!helper_fits_card_with(&card, 2 * GB + GB / 4, 90, 5, false));
        // Honest: the system counts 9.1 GB; 1.1 GB fit, not 1.2.
        assert!(helper_fits_card_with(&card, GB + GB / 20, 90, 5, true));
        assert!(!helper_fits_card_with(&card, GB + GB / 5, 90, 5, true));
        // A tight card takes none.
        let tight = Card { budget: 12 * GB, used: 11 * GB, free_in_blocks: 0, kept: 0 };
        assert!(!helper_fits_card(&tight, 1 << 20, 90, 5));
        // Nothing known: none.
        assert!(!helper_fits_card(&Card::default(), 1, 90, 5));
        // What fits never makes the plan tight.
        for honest in [false, true] {
            let size = if honest { GB } else { 2 * GB };
            assert!(helper_fits_card_with(&card, size, 90, 5, honest));
            let after = Card { used: card.used + size, ..card };
            assert!(plan_with(&after, 90, 40, honest).state <= State::Roomy);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    fn card(budget_mb: u64, used_mb: u64) -> Card {
        Card { budget: budget_mb * MIB, used: used_mb * MIB, free_in_blocks: 0, kept: 0 }
    }

    /// The owner's run: 15,186 MB of 12,992 MB, 40 spares allowed.
    #[test]
    fn past_the_budget_no_spares_evict_and_refuse() {
        let p = plan(&card(12992, 15186), 90, 40);
        assert_eq!(p.state, State::Over);
        assert_eq!(p.spares, 0);
        assert_eq!(p.admit, Admit::Refuse);
        // Down to 85 % of the budget: 15,186 - 11,043 MB.
        assert_eq!(p.evict >> 20, 15186 - 12992 * 85 / 100 - 1);
        assert_eq!(p.grow, 0);
    }

    /// Spares are memory in use: with 2.5 GB of empty blocks the card is
    /// counted without them, and they go before anything is evicted.
    #[test]
    fn empty_blocks_count_as_used_and_shrink_to_none_under_pressure() {
        let most = 64;
        // 70 % in use, 2.5 GiB of it empty blocks: counted 50.3 %.
        let mut c = card(12992, 12992 * 70 / 100);
        c.free_in_blocks = 2560 * MIB;
        let p = plan_with(&c, 90, most, false);
        assert_eq!(p.state, State::Calm);
        // Half of what is under the line (5,159 MB): 40 blocks.
        assert_eq!(p.spares, 40);
        assert_eq!(p.evict, 0);
        // Honest: half of what the system's count leaves under the line
        // (2,598 MB): 20 blocks.
        let p = plan_with(&c, 90, most, true);
        assert_eq!((p.state, p.spares, p.evict), (State::Calm, 20, 0));
        // The same card at 89 % without counting the empty blocks: few
        // (by the old count, which took the blocks' free room for free).
        let mut c = card(12992, 12992 * 89 / 100 + 2560);
        c.free_in_blocks = 2560 * MIB;
        let p = plan_with(&c, 90, most, false);
        assert_eq!(p.state, State::Roomy);
        assert_eq!(p.spares, 1);
        // Honest: the system counts 108 % in use; over, no spare, no new
        // block, the blocks drained.
        let p = plan_with(&c, 90, most, true);
        assert_eq!(p.state, State::Over);
        assert_eq!(p.spares, 0);
        assert!(!p.new_blocks);
        assert!(p.drain > 0 && p.drain <= c.free_in_blocks);
        // At the line: none, and evicting.
        let mut c = card(12992, 12992 * 90 / 100 + 1 + 2560);
        c.free_in_blocks = 2560 * MIB;
        let p = plan_with(&c, 90, most, false);
        assert_eq!(p.state, State::Tight);
        assert_eq!(p.spares, 0);
        assert!(p.evict > 0);
        // Never more than the switches allow.
        assert_eq!(plan(&card(24576, 1000), 90, 4).spares, 4);
    }

    /// The order: spares go first (they need no eviction); past the line
    /// the eviction brings the card to five points under it.
    #[test]
    fn pressure_releases_spares_then_evicts_then_admits() {
        // 92 % counted.
        let p = plan(&card(10000, 9200), 90, 64);
        assert_eq!((p.state, p.spares), (State::Tight, 0));
        assert_eq!(p.evict, 9200 * MIB - (10000 * MIB * 85 / 100));
        assert_eq!(p.admit, Admit::Capped(SIDE_TIGHT));
        // After the eviction: under the line, admitted whole again, no
        // growth yet (85 % is not ten points under the line).
        let p = plan(&card(10000, 8500), 90, 64);
        assert_eq!((p.state, p.evict, p.admit, p.grow), (State::Roomy, 0, Admit::Full, 0));
        // 98 %: the smallest copies; 104 %: refused.
        assert_eq!(plan(&card(10000, 9800), 90, 64).admit, Admit::Capped(SIDE_FULL));
        assert_eq!(plan(&card(10000, 10299), 90, 64).admit, Admit::Capped(SIDE_FULL));
        assert_eq!(plan(&card(10000, 10300), 90, 64).admit, Admit::Refuse);
        // The room kept for buffers and targets counts as used.
        let mut c = card(10000, 8000);
        c.kept = 1200 * MIB;
        assert_eq!(plan(&c, 90, 64).state, State::Tight);
    }

    /// Growth back only well under the line (no flapping between making a
    /// copy smaller and making it whole again), by the room to that line.
    #[test]
    fn copies_grow_back_only_when_calm() {
        let p = plan(&card(10000, 7000), 90, 0);
        assert_eq!(p.state, State::Calm);
        assert_eq!(p.grow, 1000 * MIB);
        assert_eq!(plan(&card(10000, 8000), 90, 0).grow, 0);
        // Growing never starts where evicting would.
        for used in (0..12000).step_by(100) {
            let p = plan(&card(10000, used), 90, 0);
            assert!(p.grow == 0 || p.evict == 0, "{used}");
            assert!(p.grow == 0 || p.admit == Admit::Full, "{used}");
        }
    }

    /// With `VICTORY_VRAM_GROW=1`: the owner's run of 2026-11-28 00:46,
    /// tight by the system's count for minutes, never calm.
    #[test]
    fn copies_grow_back_short_of_calm_within_the_budget() {
        let of = |c: &Card, p: u64| c.budget * p / 100;
        // 00:50:20: 12,050 MB of 12,873 MB, 1,247 MB free in our blocks,
        // 199 MB kept: tight, nothing to evict, new copies whole.
        let c = Card { budget: 12873 * MIB, used: 12050 * MIB, free_in_blocks: 1247 * MIB, kept: 199 * MIB };
        let old = plan_full(&c, 90, 64, true, false);
        assert_eq!((old.state, old.evict, old.admit, old.grow), (State::Tight, 0, Admit::Full, 0));
        let p = plan_full(&c, 90, 64, true, true);
        assert_eq!((p.state, p.evict, p.admit, p.new_blocks), (State::Tight, 0, Admit::Full, false));
        let room_to_line = of(&c, 90) - of(&c, 2) - c.effective();
        let room_to_97 = of(&c, 97) - (c.used + c.kept);
        assert_eq!(p.grow, room_to_line.min(c.free_in_blocks - GROW_RESERVE).min(room_to_97));
        assert!(p.grow > 0);
        // Were all of it new memory, the system's count stays under 97 %.
        assert!(c.used + c.kept + p.grow <= of(&c, 97));
        // 00:51:52: our count two points or less under the line: none (the
        // copies nothing holds make room for it, `let_go_for_growth`).
        let c = Card { budget: 13014 * MIB, used: 11969 * MIB, free_in_blocks: 656 * MIB, kept: 199 * MIB };
        assert_eq!(plan_full(&c, 90, 64, true, true).grow, 0);
        // Little free room in our blocks: what is left past the reserve.
        let c = Card { budget: 12873 * MIB, used: 11500 * MIB, free_in_blocks: 300 * MIB, kept: 0 };
        assert_eq!(plan_full(&c, 90, 64, true, true).grow, 44 * MIB);
        // Past 97 % by the system's count, or over: none.
        let c = Card { budget: 12873 * MIB, used: 12600 * MIB, free_in_blocks: 2000 * MIB, kept: 0 };
        assert_eq!(plan_full(&c, 90, 64, true, true).grow, 0);
        let c = Card { budget: 12000 * MIB, used: 12100 * MIB, free_in_blocks: 3000 * MIB, kept: 0 };
        let p = plan_full(&c, 90, 64, true, true);
        assert_eq!((p.state, p.grow), (State::Over, 0));
        // Roomy: up to five points under the line, where eviction comes
        // down to; calm as before.
        assert_eq!(plan_full(&card(10000, 8200), 90, 0, true, true).grow, 300 * MIB);
        assert_eq!(plan_full(&card(10000, 8200), 90, 0, true, false).grow, 0);
        assert_eq!(plan_full(&card(10000, 7000), 90, 0, true, true).grow, 1000 * MIB);
    }

    /// Growth short of calm never meets eviction or a capped admission, and
    /// never takes the system's count past 97 % of the budget.
    #[test]
    fn growth_short_of_calm_keeps_the_rules() {
        for honest in [false, true] {
            for free in [0, 200, 800, 2000] {
                for used in (0..14000).step_by(50) {
                    let c = Card { budget: 12000 * MIB, used: used * MIB, free_in_blocks: free.min(used) * MIB, kept: 150 * MIB };
                    let p = plan_full(&c, 90, 0, honest, true);
                    assert!(p.grow == 0 || p.evict == 0, "{honest} {free} {used}");
                    assert!(p.grow == 0 || p.admit == Admit::Full, "{honest} {free} {used}");
                    assert!(p.grow == 0 || p.state < State::Over, "{honest} {free} {used}");
                    if honest && p.state > State::Calm && p.grow > 0 {
                        assert!(c.used + c.kept + p.grow <= 12000 * MIB * 97 / 100, "{free} {used}");
                    }
                    // Never less than without the switch.
                    assert!(p.grow >= plan_full(&c, 90, 0, honest, false).grow);
                }
            }
        }
    }

    #[test]
    fn the_line_follows_the_switch_and_an_unknown_budget_changes_nothing() {
        assert_eq!(plan(&card(10000, 9300), 94, 8).state, State::Roomy);
        assert_eq!(plan(&card(10000, 9300), 90, 8).state, State::Tight);
        let p = plan(&card(0, 9300), 90, 8);
        assert_eq!((p.admit, p.evict, p.spares), (Admit::Full, 0, 8));
    }

    /// The owner's run of 2026-11-27: 12,661 MB in use of 11,971 MB, 2,415
    /// MB free in our blocks, 77 MB kept. The old count said roomy.
    #[test]
    fn past_the_budget_by_the_systems_count_is_never_roomy() {
        let c = Card { budget: 11971 * MIB, used: 12661 * MIB, free_in_blocks: 2415 * MIB, kept: 77 * MIB };
        assert_eq!(plan_with(&c, 90, 64, false).state, State::Roomy);
        let p = plan_with(&c, 90, 64, true);
        assert_eq!(p.state, State::Over);
        assert!(!p.new_blocks);
        assert_eq!(p.spares, 0);
        // Down to 85 % of the budget by the system's count (12,738 - 10,175
        // MB), at most what the blocks have free.
        assert_eq!(p.drain, c.free_in_blocks);
        let less_free = Card { free_in_blocks: 4000 * MIB, ..c };
        assert_eq!(plan_with(&less_free, 90, 64, true).drain >> 20, 12738 - 11971 * 85 / 100 - 1);
        assert_eq!(p.helpers_back >> 20, 12738 - 11971);
        assert_eq!(p.grow, 0);
        // New copies smaller past the budget, though the blocks have room.
        assert_eq!(p.admit, Admit::Capped(SIDE_TIGHT));
        // No helper goes to the card then.
        assert!(!helper_fits_card_with(&c, 1 << 20, 90, 5, true));
        // A card the old count took for roomy with room for helpers: 9,900
        // MB in use, 2,415 MB of it free in blocks.
        let roomy = Card { used: 9900 * MIB, ..c };
        assert!(helper_fits_card_with(&roomy, 512 * MIB, 90, 5, false));
        assert!(!helper_fits_card_with(&roomy, 512 * MIB, 90, 5, true));
        // Under the line by the system's count: as before.
        let fine = Card { used: 9000 * MIB, ..c };
        let p = plan_with(&fine, 90, 64, true);
        let old = plan_with(&fine, 90, 64, false);
        assert_eq!((p.state, p.admit, p.evict), (old.state, old.admit, old.evict));
        assert!(p.new_blocks && p.drain == 0 && p.helpers_back == 0);
        // Spares and growth by the room the system's count leaves.
        assert!(p.spares <= old.spares && p.grow <= old.grow);
        // Between the line and the budget: tight, blocks drained, helpers
        // stay where they are.
        let tight = Card { used: 11000 * MIB, ..c };
        let p = plan_with(&tight, 90, 64, true);
        assert_eq!(p.state, State::Tight);
        assert!(!p.new_blocks && p.drain > 0);
        assert_eq!(p.helpers_back, 0);
        assert_eq!(p.admit, Admit::Full);
    }

    #[test]
    fn capped_admission_needs_copies_that_can_be_capped() {
        assert!(admits(Admit::Full, false));
        assert!(admits(Admit::Capped(512), true));
        assert!(!admits(Admit::Capped(512), false));
        assert!(!admits(Admit::Refuse, true));
        assert_eq!(plan(&card(10000, 9500), 90, 0).side(), SIDE_TIGHT);
        assert_eq!(plan(&card(10000, 5000), 90, 0).side(), SIDE_ROOMY);
        assert_eq!(plan(&card(10000, 20000), 90, 0).side(), SIDE_FULL);
    }
}
