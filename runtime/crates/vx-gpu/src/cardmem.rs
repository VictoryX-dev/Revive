//! The card's memory as one budget for the whole layer: what the system
//! allows, what the layer aims to stay under, and what each pool may be
//! asked to give up for it.
//!
//! The system accounts a budget of the card's own memory to the process and
//! does not refuse what goes past it: it moves the excess to the PC's
//! memory, the card then reads it from there, and frames take seconds until
//! the device is removed (two release runs on a card with a budget of
//! 7.1 GB, as a Series S: 11.8 and 13.6 GB in use at the removal). Nothing
//! of the title's sizes itself by the host's card (its budgets are constants
//! by console), so the bound is the layer's to keep. `crate::hostmem` is
//! the account of what each pool holds; this module is what is done with it.
//!
//! **The figures.** The system's budget and use ([`figures`]) are asked once
//! a frame and held: every reader in a frame goes by the same figures, and
//! a copy made on a title thread costs no call into the system. The launch
//! may name a lower budget (`revive-runtime run --card-budget`, [`ask`]): for a
//! card other programs share, and for a run on a large card that is to
//! behave as a small one.
//!
//! **The target** is the budget less a margin ([`Figures::target`]): the
//! system's budget moves by hundreds of MB while a title runs, and what no
//! pool names (the runtime's and the driver's own) grows with it. The layer
//! aims to keep the use at or under the target.
//!
//! **The classes.** A pool is of one class ([`Class`]), which says what is
//! done with it when the use nears the target, in this order:
//! - a cache is dropped (the kept mip textures, `crate::mips` `Store::trim`;
//!   free space of the layer's heaps);
//! - what can be placed in the PC's memory instead is placed there
//!   ([`may_place`], asked when a copy is made);
//! - the title's own demand is left to the title, which bounds it by its
//!   stream budget: that budget stepped down while the world ran had the
//!   title retry refused loads tens of thousands of times a frame and shed
//!   slowly, so nothing here moves it; the player can ask for coarser
//!   streamed textures (the texture detail, [`ask_texture_drop`]), which the
//!   title then streams by its own level choice;
//! - the rest is required and is never refused.
//!
//! What was given up is counted in every build and said with the account's
//! line ([`line`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::time::{Duration, Instant};

use crate::hostmem::Pool;

/// What may be done with a pool's memory when the use nears the target
/// (module comment), in the order it is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub(crate) enum Class {
    /// Held to save work, made again from what the title or the layer still
    /// has: dropped first.
    Cache = 0,
    /// On the card for speed, with a variant in the PC's memory.
    Placeable,
    /// What the title streams, bounded by its own stream budget.
    TitleDemand,
    /// What the title's frame cannot do without.
    Required,
}

/// Every class, in [`Class`]'s order, with its name in the line.
pub(crate) const CLASSES: [(Class, &str); 4] = [
    (Class::Cache, "cache"),
    (Class::Placeable, "placeable"),
    (Class::TitleDemand, "the title's streaming"),
    (Class::Required, "required"),
];

/// The class of `pool`'s memory on the card. The streamed textures are two
/// classes in one pool: the kept ones are a cache, counted apart by the
/// caller (`crate::mips::kept_bytes`).
pub(crate) fn class(pool: Pool) -> Class {
    match pool {
        Pool::Streamed | Pool::Geometry => Class::TitleDemand,
        Pool::Copies | Pool::Bind => Class::Placeable,
        Pool::Textures
        | Pool::FedHeap
        | Pool::RayTracing
        | Pool::FrameGen
        | Pool::Sharpen
        | Pool::Upload
        | Pool::ReadBack
        | Pool::Diagnostics
        | Pool::AliasPool => Class::Required,
    }
}

/// The budget the launch asked for, in bytes; 0: the system's.
static ASKED: AtomicU64 = AtomicU64::new(0);

/// The launch names a budget of the card's memory (`revive-runtime run
/// --card-budget`), in bytes: it takes the place of the system's where it
/// is lower. Call before the title runs.
pub fn ask(budget: Option<u64>) {
    ASKED.store(budget.unwrap_or(0), Relaxed);
    if let Some(b) = budget {
        tracing::info!("card memory: budget {} MB (--card-budget); the lower of it and the system's holds", b >> 20);
    }
}

/// The card's memory as the layer goes by it, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Figures {
    /// The budget: the system's, or the launch's where that is lower.
    pub(crate) budget: u64,
    /// The system's own budget.
    pub(crate) system: u64,
    /// The card's own memory in use, by the system's count.
    pub(crate) used: u64,
}

impl Figures {
    /// What the layer aims to stay under: the budget less a sixteenth of
    /// it, at least [`MARGIN_LEAST`].
    pub(crate) fn target(&self) -> u64 {
        self.budget.saturating_sub((self.budget / 16).max(MARGIN_LEAST))
    }

    /// The free space the streamed textures' heaps are held at while the
    /// use is near the target (`crate::mips` `Store::trim`): what the
    /// textures of the next frames take with no heap made. A sixteenth of
    /// the budget, between [`RESERVE_LEAST`] and [`RESERVE_MOST`].
    pub(crate) fn reserve(&self) -> u64 {
        reserve_for(self.budget, crate::host::uma_opt())
    }

    /// Whether current VRAM usage exceeds the process's budget.
    #[inline]
    pub(crate) fn over_budget(&self) -> bool {
        self.budget != 0 && self.used > self.budget
    }

    /// VRAM pressure floor (`0` under target, `CARD_OVER_MOST` between target
    /// and budget, `MOST_PRESSURE` once over budget; adapted from
    /// `skuza-oss/vodka` `60e4ffd`, GPL-3.0-or-later).
    pub(crate) fn pressure_floor(&self) -> u32 {
        if self.over_budget() {
            MOST_PRESSURE
        } else if self.budget != 0 && self.used > self.target() {
            CARD_OVER_MOST
        } else {
            0
        }
    }
}

/// Hysteretic VRAM pressure level (`0..=4`) tracked per frame without
/// modifying the user's `ask_texture_drop` setting (`skuza-oss/vodka`
/// `60e4ffd` / `larpcity/larp#5691`, GPL-3.0-or-later).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pressure {
    pub(crate) level: u32,
    hot: u32,
    calm: u32,
    bounces: u32,
    since_lower: u32,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Sample {
    pub(crate) refused: u64,
    pub(crate) pool_milli: u64,
    pub(crate) card_floor: u32,
}

pub(crate) const MOST_PRESSURE: u32 = 4;
const CARD_OVER_MOST: u32 = 2;
const RAISE_FRAMES: u32 = 8;
const LOWER_FRAMES: u32 = 450;
const BOUNCE_FRAMES: u32 = 300;
const MOST_BOUNCES: u32 = 3;

impl Default for Pressure {
    fn default() -> Self {
        Self::NEW
    }
}

impl Pressure {
    const NEW: Pressure = Pressure { level: 0, hot: 0, calm: 0, bounces: 0, since_lower: u32::MAX };

    /// Steps by one frame's figures; returns the new level if it changed.
    pub(crate) fn step(&mut self, s: Sample) -> Option<u32> {
        self.since_lower = self.since_lower.saturating_add(1);
        let floor = if s.refused > 0 { MOST_PRESSURE } else { s.card_floor };
        if self.level < floor {
            self.calm = 0;
            self.hot += 1;
            if self.hot >= RAISE_FRAMES {
                self.hot = 0;
                if self.since_lower <= BOUNCE_FRAMES {
                    self.bounces = (self.bounces + 1).min(MOST_BOUNCES);
                }
                self.level += 1;
                return Some(self.level);
            }
            return None;
        }
        self.hot = 0;
        if s.pool_milli >= 900 || self.level == floor {
            self.calm = 0;
            return None;
        }
        self.calm += 1;
        if self.level > 0 && self.calm >= LOWER_FRAMES << self.bounces {
            self.calm = 0;
            self.level -= 1;
            self.since_lower = 0;
            if self.level == 0 {
                self.bounces = self.bounces.saturating_sub(1);
            }
            return Some(self.level);
        }
        None
    }
}

/// Tracks brief VRAM spikes and minimum budget headroom across a reporting
/// interval (`skuza-oss/vodka` `60e4ffd`, GPL-3.0-or-later).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BudgetWindow {
    samples: u64,
    over_target: u64,
    at_budget: u64,
    min_headroom_mb: Option<i64>,
}

impl BudgetWindow {
    const EMPTY: Self = Self { samples: 0, over_target: 0, at_budget: 0, min_headroom_mb: None };

    fn observe(&mut self, card: Option<Figures>) {
        let Some(f) = card.filter(|f| f.budget != 0) else { return };
        self.samples += 1;
        self.over_target += u64::from(f.used > f.target());
        self.at_budget += u64::from(f.used >= f.budget);
        // Subtract before rounding down to MiB so even a 1-byte overrun stays negative.
        let room = ((i128::from(f.budget) - i128::from(f.used)) >> 20) as i64;
        self.min_headroom_mb = Some(self.min_headroom_mb.map_or(room, |min| min.min(room)));
    }

    fn take(&mut self) -> Self {
        std::mem::replace(self, Self::EMPTY)
    }
}

static PRESSURE_LEVEL: AtomicU64 = AtomicU64::new(0);

/// Current hysteretic VRAM pressure level (`0..=4`), lock-free.
#[allow(dead_code)]
pub(crate) fn pressure_level() -> u32 {
    PRESSURE_LEVEL.load(Relaxed) as u32
}

/// [`Figures::reserve`] for a `budget`: on an AMD APU (`uma`) the card's
/// memory is the PC's, so a fixed 128 MB is kept free; elsewhere a sixteenth
/// of the budget. Ported from neon-agi/tequila 3b383a4 (GPL-3.0-or-later).
fn reserve_for(budget: u64, uma: bool) -> u64 {
    if uma {
        return 128 << 20;
    }
    (budget / 16).clamp(RESERVE_LEAST, RESERVE_MOST)
}

/// The budget cap on an AMD APU, from its dedicated (carved-out) memory and
/// the shared memory the system reports, 0 (no cap) when it reports no shared
/// memory. Windows
/// reports the combined segment budget as the card's own (~19.3 GB on a
/// 32 GB Strix Halo), so the budget is bounded: at carveouts up to 8 GB, to
/// 12 GiB or `dedicated + shared / 2` where that is less; at larger ones, to
/// the dedicated memory, so the pools stay inside it. Ported from
/// neon-agi/tequila 3b383a4 (GPL-3.0-or-later).
pub(crate) fn uma_budget_cap(dedicated: u64, shared: u64) -> u64 {
    // No shared figure: no cap (a small carve-out would otherwise become the budget).
    if shared == 0 {
        return 0;
    }
    dedicated
        .max(12 << 30)
        .min(dedicated.saturating_add(shared / 2))
}

/// The system's budget and the card's use, from the four figures of
/// `video_memory`. Not `uma`: the card's own, as ever. `uma` (an AMD APU):
/// the own budget with half the shared one, bounded by `cap`; the use counts
/// the shared memory too. With no cap (the adapter reports no shared memory,
/// [`uma_budget_cap`]) the own figures alone: Windows' own budget then
/// already holds what the shared one would add, so adding half of it would
/// count it twice; and it is never zero for want of shared figures. Ported
/// from neon-agi/tequila 3b383a4 (GPL-3.0-or-later); the no-cap case is
/// ReVIve's own (tequila adds half the shared budget there too).
fn uma_figures(
    uma: bool,
    own_budget: u64,
    own_used: u64,
    shared_budget: u64,
    shared_used: u64,
    cap: u64,
) -> (u64, u64) {
    if !uma || cap == 0 {
        return (own_budget, own_used);
    }
    let combined = own_budget.saturating_add(shared_budget / 2);
    (combined.min(cap), own_used.saturating_add(shared_used))
}

/// The least margin between the budget and the target.
const MARGIN_LEAST: u64 = 256 << 20;
/// The bounds of [`Figures::reserve`].
const RESERVE_LEAST: u64 = 256 << 20;
const RESERVE_MOST: u64 = 1 << 30;

/// How long figures are held when no frame begins (a load).
const HELD: Duration = Duration::from_millis(50);

/// The last look at the system: the frame and the time of it, what it
/// gave, the bytes of the streamed textures' heaps then, and per-interval
/// VRAM headroom/pressure tracking.
struct Look {
    frame: u64,
    at: Option<Instant>,
    figures: Option<Figures>,
    heaps: u64,
    window: BudgetWindow,
    pressure: Pressure,
}

static LOOK: Mutex<Look> = Mutex::new(Look {
    frame: 0,
    at: None,
    figures: None,
    heaps: 0,
    window: BudgetWindow::EMPTY,
    pressure: Pressure::NEW,
});

/// The figures of this frame and the streamed textures' heaps' bytes at the
/// look that gave them; the system is asked at the first call of a frame
/// (and after [`HELD`] where none begins). `None`: the system reports none,
/// or no host is made yet (the frame line's telemetry asks too, and must
/// not make one).
fn look() -> (Option<Figures>, u64) {
    // Before the look is kept: a later caller with a host gets its own.
    let Some(host) = crate::host::host_if_initialized() else {
        return (None, 0);
    };
    let frame = crate::frame::current();
    let mut l = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if l.at.is_some_and(|at| l.frame == frame && at.elapsed() < HELD) {
        return (l.figures, l.heaps);
    }
    let asked = ASKED.load(Relaxed);
    let uma = crate::host::uma_opt();
    let cap = if uma { uma_budget_cap(host.adapter_memory(), host.adapter_shared_memory()) } else { 0 };
    l.figures = host.video_memory().map(|[own_budget, own_used, shared_budget, shared_used]| {
        let (system, used) = uma_figures(uma, own_budget, own_used, shared_budget, shared_used, cap);
        Figures { budget: if asked == 0 { system } else { system.min(asked) }, system, used }
    });
    let new_frame = l.at.is_none() || l.frame != frame;
    l.heaps = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps);
    PLACED_SINCE.store(0, Relaxed);
    (l.frame, l.at) = (frame, Some(Instant::now()));
    add(LOOKS, 1);
    let figs = l.figures;
    l.window.observe(figs);
    if new_frame
        && let Some(f) = figs
        && let Some(level) = l.pressure.step(Sample { refused: 0, pool_milli: 0, card_floor: f.pressure_floor() })
    {
        PRESSURE_LEVEL.store(u64::from(level), Relaxed);
    }
    if l.figures.is_some_and(|f| f.used > f.target()) {
        add(LOOKS_OVER, 1);
    }
    (l.figures, l.heaps)
}

/// The card's memory as the layer goes by it this frame; `None`: the
/// system reports no figures.
pub(crate) fn figures() -> Option<Figures> {
    look().0
}

/// The texture detail the player asked for (`vx_game` `settings.rs`
/// `Target::TextureDetail`): how many levels below the title's choice every
/// streamed texture is asked for, 0 to 2. The title's own band choice is
/// replaced whole by one that takes this many bands off its answer
/// (`apps/victory` `hooks.rs` `stream_band`); the title then drops the
/// levels through its own jobs and sets its own views. Textures loaded
/// whole with their resource have no bands and keep every level.
static TEXTURE_DROP: AtomicU64 = AtomicU64::new(0);

/// Whether the title's band choice is the layer's (`stream_band` placed).
static TEXTURE_DROP_PLACED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The player's texture detail: `levels` below the title's choice.
pub fn ask_texture_drop(levels: u32) {
    let levels = levels.min(MOST_TEXTURE_DROP);
    if TEXTURE_DROP.swap(u64::from(levels), Relaxed) != u64::from(levels) {
        tracing::info!("card memory: streamed textures {levels} levels below the title's choice");
    }
}

/// The most levels [`ask_texture_drop`] takes: the bands are four, and the
/// coarsest stays.
const MOST_TEXTURE_DROP: u32 = 2;

/// The levels below the title's choice; read at every band the title
/// chooses.
pub fn texture_drop() -> u32 {
    TEXTURE_DROP.load(Relaxed) as u32
}

/// The title's band choice is the layer's: [`ask_texture_drop`] reaches it.
pub fn texture_drop_placed() {
    TEXTURE_DROP_PLACED.store(true, Relaxed);
}

/// The texture detail's line for the menu: empty when it takes effect.
pub fn texture_drop_status() -> String {
    if TEXTURE_DROP_PLACED.load(Relaxed) {
        String::new()
    } else {
        vx_core::i18n::text("status.texture_drop_inactive").to_owned()
    }
}

/// Whether VRAM usage is currently at or near the layer's target (`used + reserve >= target`),
/// signaling that optional idle VRAM spares (e.g. empty `Kind::Card` heaps) should be released.
pub(crate) fn tight() -> bool {
    figures().is_some_and(|f| f.used.saturating_add(f.reserve()) >= f.target())
}

/// Whether the streamed textures' heaps may grow by `bytes`: the use, with
/// what those heaps grew by since the frame's look, stays at or under the
/// target. With no figures, they may.
pub(crate) fn may_grow(bytes: u64) -> bool {
    let (Some(f), at_look) = look() else { return true };
    let grown = crate::texheap::bytes().map_or(0, |[heaps, _]| heaps.saturating_sub(at_look));
    f.used + grown + bytes <= f.target()
}

/// Whether a copy of title memory of `bytes` may be made in the card's
/// memory instead of the PC's (`crate::shadow`): with it the use stays
/// under four fifths of the budget (`VICTORYX_PLACE_LIMIT` may say another
/// share, [`place_limit`]). Copies are made as the world loads, before its
/// textures and targets are on the card: the rest is theirs.
/// With no figures, it may. What was allowed since the frame's look is
/// counted with the use: a load makes many copies between two looks.
pub(crate) fn may_place(bytes: u64) -> bool {
    let Some(f) = figures() else { return true };
    // With VICTORYX_PLACE_AT_RESET=1, for [`RESET_GRACE`] after a frame
    // reset other than the first (the upscaler or its quality changed
    // mid-game; [`frame_reset`]) the line is the target, by
    // the use at the reset: the title makes its render-size set again while
    // the old one is still being released, so the use is past the budget
    // for seconds. Without this every copy made then went to PC memory and
    // stayed there for the rest of the run (31-33 fps before the change, 19
    // after). Ported from MrEikka/jaxe 22318a8 (GPL-3.0-or-later).
    if let Some(at_reset) = after_reset() {
        let may = reserve_placement(&PLACED_SINCE_RESET, f.used.min(at_reset), f.target(), bytes);
        if may {
            PLACED_SINCE.fetch_add(bytes, Relaxed);
        }
        return may;
    }
    reserve_placement(&PLACED_SINCE, f.used, place_limit(&f, crate::host::uma_opt(), place_percent()), bytes)
}

/// Takes `bytes` of the room under `limit` past `used` and what `placed`
/// holds, in one step: two threads that test and then add apart can both
/// take the last of it. Ported from MrEikka/jaxe 22318a8 (GPL-3.0-or-later).
fn reserve_placement(placed: &AtomicU64, used: u64, limit: u64, bytes: u64) -> bool {
    placed
        .fetch_update(Relaxed, Relaxed, |current| {
            let next = current.checked_add(bytes)?;
            (next <= limit.checked_sub(used)?).then_some(next)
        })
        .is_ok()
}

/// What the use may come to by placing copies in the card's memory: on an
/// AMD APU the target; elsewhere four fifths of the budget, or `percent` of
/// it (`VICTORYX_PLACE_LIMIT`) held to the target. The UMA arm is ported
/// from neon-agi/tequila 3b383a4 (GPL-3.0-or-later); the share and the hold
/// to the target from MrEikka/jaxe 22318a8 (GPL-3.0-or-later), which places
/// up to nine tenths on budgets of 9 GiB or more.
fn place_limit(f: &Figures, uma: bool, percent: Option<u64>) -> u64 {
    match percent {
        _ if uma => f.target(),
        // Unset: exactly the limit as it was, in whole tenths.
        None => f.budget / 10 * 8,
        Some(percent) => f.target().min((u128::from(f.budget) * u128::from(percent) / 100) as u64),
    }
}

/// `VICTORYX_PLACE_LIMIT`: the percent of the budget copies of title
/// memory may fill the card to, 1 to 100 (held to the target); unset or
/// any other value, four fifths. More keeps more copies on the card, where
/// it reads them without crossing the bus, but leaves less room for the
/// textures and targets made later: past the budget the system moves memory
/// out, a stall of many frames (jaxe keeps four fifths under 9 GiB for
/// that). Read once.
fn place_percent() -> Option<u64> {
    static PERCENT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *PERCENT.get_or_init(|| {
        let raw = std::env::var_os("VICTORYX_PLACE_LIMIT");
        let percent = parse_place_percent(raw.as_deref());
        match (percent, raw) {
            (Some(p), _) => tracing::info!(
                "card memory: copies of title memory placed up to {p}% of the budget (VICTORYX_PLACE_LIMIT)"
            ),
            (None, Some(raw)) if !raw.to_string_lossy().trim().is_empty() => {
                tracing::warn!("VICTORYX_PLACE_LIMIT: {raw:?} is not a percent from 1 to 100; four fifths");
            }
            (None, _) => {}
        }
        percent
    })
}

/// A percent from 1 to 100, a trailing `%` allowed; `None` for anything else.
fn parse_place_percent(value: Option<&std::ffi::OsStr>) -> Option<u64> {
    let percent = value?.to_str()?.trim().trim_end_matches('%').trim().parse::<u64>().ok()?;
    (1..=100).contains(&percent).then_some(percent)
}

/// How long after a frame reset copies are placed by the use before it
/// ([`frame_reset`]). Long enough for the title to release the old
/// render-size set and make the new one, then the usual limit holds again.
const RESET_GRACE: Duration = Duration::from_secs(20);
/// The title's frame resets so far; the first is the start's.
static RESETS: AtomicU64 = AtomicU64::new(0);
/// When the grace of the last frame reset past the first ends, in
/// `crate::host::now_ms`; 0 when there is none, or once it has ended. Plain
/// atomics, not a lock: [`may_place`] asks for every copy placed, for the
/// rest of the run, so outside a grace it must cost one load.
static GRACE_UNTIL_MS: AtomicU64 = AtomicU64::new(0);
/// The use at that reset. Stored before [`GRACE_UNTIL_MS`] (release) and
/// read after it (acquire), so a reader that sees the end sees this use.
static GRACE_USED: AtomicU64 = AtomicU64::new(0);
/// The bytes [`may_place`] allowed since the last frame reset, in its grace.
static PLACED_SINCE_RESET: AtomicU64 = AtomicU64::new(0);

/// The title's frame reset (`crate::dlss::resetting`). The first is taken
/// for the start's and changes nothing. With `VICTORYX_PLACE_AT_RESET=1`
/// ([`place_at_reset`]), after a later one copies are placed up to the
/// target by the use before it for [`RESET_GRACE`] ([`may_place`]), and
/// then by the usual limit again. Every reset is logged with its frame,
/// switch on or off: whether the title resets more than once before the
/// world is up decides whether this may become the default. Ported from
/// MrEikka/jaxe 22318a8 (GPL-3.0-or-later).
pub(crate) fn frame_reset() {
    let n = RESETS.fetch_add(1, Relaxed) + 1;
    let on = place_at_reset();
    let figures = figures();
    if n < 2 || !on {
        tracing::info!(
            "card memory: frame reset {n} at frame {}, use {} MB{}",
            crate::frame::current(),
            figures.map_or(0, |f| f.used >> 20),
            if n < 2 { " (taken for the start's)" } else { "" }
        );
        return;
    }
    let Some(f) = figures else { return };
    PLACED_SINCE_RESET.store(0, Relaxed);
    GRACE_USED.store(f.used, Relaxed);
    // Never 0 (that is "none"): now_ms() counts from its first call.
    GRACE_UNTIL_MS.store(crate::host::now_ms() + RESET_GRACE.as_millis() as u64, Release);
    tracing::info!(
        "card memory: frame reset {n} at frame {}, use {} MB of a target of {} MB: for {} s copies of title memory \
         are placed on the card up to the target (VICTORYX_PLACE_AT_RESET)",
        crate::frame::current(),
        f.used >> 20,
        f.target() >> 20,
        RESET_GRACE.as_secs()
    );
}

/// `VICTORYX_PLACE_AT_RESET`: `1` (also `on`/`true`/`yes`) turns the
/// placement after a frame reset on; unset or anything else, off. Off by
/// default because the first reset is only taken for the start's: if the
/// title also resets on its way from the menu into the world, the grace
/// would place copies up to the target by the menu's low use during the
/// world load, and the textures and targets made after could push the card
/// past its budget (a stall of many frames). Not yet checked on this title.
/// Read once, logged once.
fn place_at_reset() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = parse_place_at_reset(std::env::var_os("VICTORYX_PLACE_AT_RESET").as_deref());
        tracing::info!(on, "card memory: copies placed by the use before a frame reset (VICTORYX_PLACE_AT_RESET)");
        on
    })
}

/// Whether a `VICTORYX_PLACE_AT_RESET` value turns the switch on: `1`,
/// `on`, `true` or `yes`, case and surrounding whitespace ignored.
fn parse_place_at_reset(value: Option<&std::ffi::OsStr>) -> bool {
    value.and_then(|v| v.to_str()).map(str::trim).is_some_and(|v| {
        ["1", "on", "true", "yes"].iter().any(|word| v.eq_ignore_ascii_case(word))
    })
}

/// The use at the last frame reset, while within [`RESET_GRACE`] of it.
/// Outside a grace (before a second reset, and again once it has ended) one
/// atomic load and no clock read: the first call past the end clears
/// [`GRACE_UNTIL_MS`], so later ones stop at the load.
fn after_reset() -> Option<u64> {
    let until = GRACE_UNTIL_MS.load(Acquire);
    if until == 0 {
        return None;
    }
    if in_grace(until, crate::host::now_ms()) {
        return Some(GRACE_USED.load(Relaxed));
    }
    // Only this grace's end: a reset in between has stored a later one.
    let _ = GRACE_UNTIL_MS.compare_exchange(until, 0, Relaxed, Relaxed);
    None
}

/// Whether `now_ms` is before the grace's end `until_ms` (0: no grace).
fn in_grace(until_ms: u64, now_ms: u64) -> bool {
    now_ms < until_ms
}

/// Whether the host copies of the title's alias pool share memory as the
/// title's resources share pages (`crate::poolheap`), as far as is known
/// now: on a UMA host, on a card whose budget is under [`share_under`], and
/// from the first placement of the pool whose members need it
/// ([`share_pool_of`]). `VICTORYX_ALIAS_SHARE=1` or `0` (also
/// `true`/`on`/`yes` or `false`/`off`/`no`) says it for the run, whatever the
/// card. Ported from `larpcity/larp#6272` (GPL-3.0-or-later).
pub(crate) fn share_pool() -> bool {
    share_pool_why().is_some()
}

/// As [`share_pool`], with the reason.
pub(crate) fn share_pool_why() -> Option<&'static str> {
    by_card().or_else(|| BY_NEED.get().copied())
}

fn parse_alias_share_override(value: Option<&std::ffi::OsStr>) -> Option<bool> {
    let text = value?.to_str()?.trim();
    if text.eq_ignore_ascii_case("1")
        || text.eq_ignore_ascii_case("true")
        || text.eq_ignore_ascii_case("on")
        || text.eq_ignore_ascii_case("yes")
    {
        Some(true)
    } else if text.eq_ignore_ascii_case("0")
        || text.eq_ignore_ascii_case("false")
        || text.eq_ignore_ascii_case("off")
        || text.eq_ignore_ascii_case("no")
    {
        Some(false)
    } else {
        None
    }
}

fn share_asked() -> Option<bool> {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| parse_alias_share_override(std::env::var_os("VICTORYX_ALIAS_SHARE").as_deref()));
    *ASKED
}

fn by_card() -> Option<&'static str> {
    static DECIDED: std::sync::OnceLock<Option<&str>> = std::sync::OnceLock::new();
    if let Some(&why) = DECIDED.get() {
        return why;
    }
    let asked = share_asked();
    let uma_opt = asked.is_none() && crate::host::uma_opt();
    // A UMA host out of scope (Intel, or an APU under Wine) keeps today's rule.
    let legacy_uma = asked.is_none() && !uma_opt && crate::host::is_uma_if_ready();
    let budget = if asked.is_none() && !uma_opt && !legacy_uma { figures().map(|f| f.budget) } else { None };
    // The budget with the host's memory its card shares: figures() on a UMA
    // host already holds the shared half, so the larger of the two is used.
    let effective = if uma_opt {
        let budget = figures().map_or(0, |f| f.budget);
        crate::host::host().map_or(budget, |h| h.effective_gpu_memory().max(budget))
    } else {
        0
    };
    let decision = share_decision(asked, uma_opt, legacy_uma, effective, budget, crate::host::on_wine())?;
    *DECIDED.get_or_init(|| {
        match decision.source {
            ShareSource::Override => tracing::info!(
                "alias pool: host memory sharing {} (VICTORYX_ALIAS_SHARE)",
                if decision.share { "on" } else { "off" }
            ),
            ShareSource::Uma if uma_opt => tracing::info!(
                "alias pool: host memory sharing {} (AMD APU, effective {} MB, threshold {} MB); \
                 VICTORYX_ALIAS_SHARE=1 or 0 sets it",
                if decision.share { "on" } else { "off" },
                effective >> 20,
                SHARE_UNDER >> 20
            ),
            ShareSource::Uma => {
                tracing::info!("alias pool: host memory sharing on (UMA host); VICTORYX_ALIAS_SHARE=0 turns it off");
            }
            ShareSource::Budget { budget, threshold } => tracing::info!(
                "alias pool: host memory sharing {} (card budget {} MB, threshold {} MB, wine {}){}; \
                 VICTORYX_ALIAS_SHARE=1 or 0 sets it",
                if decision.share { "on" } else { "off" },
                budget >> 20,
                threshold >> 20,
                crate::host::on_wine(),
                if !decision.share && shares_by_need(may_share_by_need(), budget, u64::MAX).is_some() {
                    format!("; a pool whose members would take over {SHARE_OVER}% of that budget still shares")
                } else {
                    String::new()
                }
            ),
        }
        decision.share.then(|| decision.source.why())
    })
}

/// Whether [`share_pool`] may still become true by what a placement of the
/// pool needs ([`share_pool_of`]): discrete NVIDIA or discrete AMD card on
/// native Windows (AMD UMA / Strix Halo APUs stay on their own `uma_opt`
/// path so RDNA 3.5 aliased-target edge halos remain excluded). Not before
/// there are figures to go by.
pub(crate) fn may_share_by_need() -> bool {
    static DISCRETE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    share_asked().is_none()
        && figures().is_some()
        && !crate::host::on_wine()
        && !crate::host::uma_opt()
        && !crate::host::is_uma_if_ready()
        && crate::host::host().is_some_and(|h| {
            *DISCRETE.get_or_init(|| {
                h.is_discrete_nvidia() || (h.is_amd() && h.adapter_memory() > 0)
            })
        })
}

/// Whether the members of a placement of the pool share memory, whose host
/// copies come to `own` bytes with memory of their own each: the reason, if
/// they do. Once one shares, every later one does.
pub(crate) fn share_pool_of(own: u64, budget: Option<u64>) -> Option<&'static str> {
    share_pool_why().or_else(|| {
        let why = shares_by_need(may_share_by_need(), budget?, own)?;
        Some(*BY_NEED.get_or_init(|| why))
    })
}

static BY_NEED: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

fn shares_by_need(by_need: bool, budget: u64, own: u64) -> Option<&'static str> {
    (by_need && budget < SHARE_BY_NEED_UNDER && own > budget / 100 * SHARE_OVER)
        .then_some("memory of their own each would take too much of the card's budget")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShareSource {
    Override,
    Uma,
    Budget { budget: u64, threshold: u64 },
}

impl ShareSource {
    fn why(self) -> &'static str {
        match self {
            ShareSource::Override => "VICTORYX_ALIAS_SHARE",
            ShareSource::Uma => "the card's memory is the system's",
            ShareSource::Budget { threshold: SHARE_UNDER_WINE, .. } => "the card's budget is under 16 GB",
            ShareSource::Budget { .. } => "the card's budget is under 10 GB",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ShareDecision {
    share: bool,
    source: ShareSource,
}

/// Order: the override; an AMD APU in scope (`uma_opt`), which shares under
/// [`SHARE_UNDER`] of effective memory (Strix Halo above that keeps off, for
/// RDNA 3.5's aliased-target edge halos); any other UMA host (`legacy_uma`:
/// Intel, or an APU under Wine) as ever, sharing; the budget as ever.
/// `uma_opt` after neon-agi/tequila 3b383a4 (GPL-3.0-or-later).
fn share_decision(
    asked: Option<bool>,
    uma_opt: bool,
    legacy_uma: bool,
    effective: u64,
    budget: Option<u64>,
    wine: bool,
) -> Option<ShareDecision> {
    if let Some(share) = asked {
        return Some(ShareDecision { share, source: ShareSource::Override });
    }
    if uma_opt {
        return Some(ShareDecision { share: effective < SHARE_UNDER, source: ShareSource::Uma });
    }
    if legacy_uma {
        return Some(ShareDecision { share: true, source: ShareSource::Uma });
    }
    let budget = budget?;
    let threshold = share_under(wine);
    Some(ShareDecision { share: budget < threshold, source: ShareSource::Budget { budget, threshold } })
}

/// The budget under which the alias pool's host copies share memory natively
/// ([`share_pool`]): kept at 10 GiB so 12–16 GB discrete GPUs share only by
/// need ([`shares_by_need`]) when a placement would consume too much VRAM.
const SHARE_UNDER: u64 = 10 << 30;
/// Under Wine/Proton, cards up to 16 GB share by budget.
const SHARE_UNDER_WINE: u64 = 16 << 30;
/// Percentage of the budget past which a 12–16 GB discrete GPU on native
/// Windows shares the alias pool by need ([`shares_by_need`]): kept at 85%
/// so normal 21–24% alias pools on 16 GB cards stay unshared and
/// lazy-committed (avoiding upfront pre-commit, texture zeroing clears, and
/// `SYNC_ALL` barriers), while still protecting under true >= 85% VRAM
/// budget pressure.
const SHARE_OVER: u64 = 85;
/// Upper budget bound for share-by-need: stops at 16 GiB so 20–24 GB cards
/// keep dedicated memory per target.
const SHARE_BY_NEED_UNDER: u64 = 16 << 30;

fn share_under(wine: bool) -> u64 {
    if wine { SHARE_UNDER_WINE } else { SHARE_UNDER }
}

/// The budget under which small host copies pack into shared 256 KiB heaps on
/// AMD cards (`crate::copyheaps`, [`pack_copies`]): covers 8–16 GB AMD GPUs
/// (whose DXGI budget sits under 17 GiB) to eliminate AMD's 256 KiB minimum
/// committed allocation bloat.
const COPY_PACK_UNDER: u64 = 17 << 30;

/// Explicit `VICTORYX_PACK_COPIES=1|0` override, read once.
pub(crate) fn pack_copies_forced() -> Option<bool> {
    static ASKED: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| match std::env::var("VICTORYX_PACK_COPIES").ok().as_deref().map(str::trim) {
            Some("1" | "on" | "true") => Some(true),
            Some("0" | "off" | "false") => Some(false),
            _ => None,
        });
    *ASKED
}

/// Whether small (`<= 192 KiB`) shadow copies pack into shared 256 KiB heaps
/// (`crate::copyheaps`): on AMD GPUs with budget under [`COPY_PACK_UNDER`],
/// or overridden via `VICTORYX_PACK_COPIES=1|0`.
/// Ported from MrEikka/jaxe (GPL-3.0-or-later).
pub(crate) fn pack_copies() -> bool {
    static BY_CARD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    pack_copies_forced().unwrap_or_else(|| match BY_CARD.get() {
        Some(&pack) => pack,
        None => {
            let amd = crate::host::host_if_initialized().is_some_and(|h| h.is_amd());
            figures().is_some_and(|f| *BY_CARD.get_or_init(|| packs_on(amd, f.budget, crate::host::uma_opt())))
        }
    })
}

/// Whether 256 KiB `copyheaps` packing should take priority over 16 MiB
/// `ownedslab` slabs: true when forced (`VICTORYX_PACK_COPIES=1`), on
/// constrained AMD cards (`< 10 GiB` budget, where 16 MiB slabs fragment
/// scarce VRAM), or when D3D12 Tight Alignment is unavailable.
pub(crate) fn prefer_copyheaps_first() -> bool {
    if pack_copies_forced() == Some(true) {
        return true;
    }
    if !pack_copies() {
        return false;
    }
    let tight_budget = figures().is_some_and(|f| f.budget < SHARE_UNDER);
    let no_tight_align = crate::host::host_if_initialized()
        .is_none_or(|h| crate::texheap::tight_buffer_align(&h.device).is_none());
    tight_budget || no_tight_align
}

/// `uma`: an AMD APU out of Wine (`uma_opt`) packs whatever its budget, as
/// its card's memory is the PC's. The `uma` arm is ported from
/// neon-agi/tequila 3b383a4 (GPL-3.0-or-later).
fn packs_on(amd: bool, budget: u64, uma: bool) -> bool {
    uma || (amd && budget < COPY_PACK_UNDER)
}

/// The bytes [`may_place`] allowed since the last look at the system.
static PLACED_SINCE: AtomicU64 = AtomicU64::new(0);

// What was given up and what went past the target, since the last line.
const LOOKS: usize = 0;
const LOOKS_OVER: usize = 1;
/// Kept textures dropped for the target, and their bytes.
pub(crate) const KEPT_DROPPED: usize = 2;
pub(crate) const KEPT_DROPPED_BYTES: usize = 3;
/// Textures placed in a heap made past the target (no room in the heaps
/// there were), and textures larger than a heap, given one of their own.
pub(crate) const PAST_TARGET: usize = 4;
pub(crate) const OWN_HEAP: usize = 5;
/// Streamed textures placed; those of them placed on 4 KiB, and the bytes
/// that took less than the default alignment would have
/// (`crate::texheap`).
pub(crate) const PLACED: usize = 6;
pub(crate) const PLACED_SMALL: usize = 7;
pub(crate) const PLACED_SMALL_SAVED: usize = 8;
const COUNTS: usize = 9;

static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

/// Counts `n` of `what` (one of the constants above).
pub(crate) fn add(what: usize, n: u64) {
    COUNT[what].fetch_add(n, Relaxed);
}

/// Process working set, process committed bytes, system free physical RAM, and
/// system free commit headroom in MiB. Sampled only for periodic telemetry;
/// missing counters stay `None` so unsupported queries never look like zero
/// headroom. Adapted from `readmet3xt-lab/Beer-by-Foxhound` `8605958` via
/// `skuza-oss/vodka` `30e05ef` (GPL-3.0-or-later).
#[cfg(windows)]
fn host_memory_mb() -> [Option<u64>; 4] {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut process = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    let mut system = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: current process pseudo-handle and writable struct with matching `cb`.
    let process_ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut process, process.cb) } != 0;
    // SAFETY: `dwLength` matches the size of the writable `MEMORYSTATUSEX` struct.
    let system_ok = unsafe { GlobalMemoryStatusEx(&mut system) } != 0;
    [
        process_ok.then_some(process.WorkingSetSize as u64 >> 20),
        process_ok.then_some(process.PagefileUsage as u64 >> 20),
        system_ok.then_some(system.ullAvailPhys >> 20),
        system_ok.then_some(system.ullAvailPageFile >> 20),
    ]
}

#[cfg(not(windows))]
fn host_memory_mb() -> [Option<u64>; 4] {
    [None; 4]
}

fn format_host_memory(mem: [Option<u64>; 4]) -> String {
    let labels = ["ram", "committed", "pc_ram_free", "pc_commit_free"];
    let parts: Vec<String> = labels
        .into_iter()
        .zip(mem)
        .filter_map(|(name, mb)| mb.map(|v| format!("{name} {v} MB")))
        .collect();
    if parts.is_empty() {
        String::new()
    } else {
        format!("; host memory: {}", parts.join(", "))
    }
}

/// The budget's part of the account's line (`crate::hostmem` `line`), with
/// `kept` bytes of kept textures and the account `a`; the counts are since
/// the last call.
pub(crate) fn line(a: &crate::hostmem::Account, kept: u64) -> String {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].swap(0, Relaxed));
    let mb = |b: u64| b >> 20;
    let host_mem = format_host_memory(host_memory_mb());
    let Some(f) = figures() else {
        return format!("; the card's budget: the system reports no figures, so nothing is bounded{host_mem}");
    };
    let window = LOOK.lock().unwrap_or_else(std::sync::PoisonError::into_inner).window.take();
    let window_note = match window.min_headroom_mb {
        Some(min_mb) => format!(
            ", min headroom {min_mb} MB, {} at/over budget, pressure {}",
            window.at_budget,
            pressure_level(),
        ),
        None => String::new(),
    };
    let mut by = [0u64; CLASSES.len()];
    for (pool, bytes) in a.largest(crate::hostmem::Place::Card) {
        by[class(pool) as usize] += bytes;
    }
    // The kept textures are the streamed pool's cache; the heaps' free
    // space is nobody's.
    let kept = kept.min(by[Class::TitleDemand as usize]);
    by[Class::TitleDemand as usize] -= kept;
    by[Class::Cache as usize] += kept + a.free[crate::hostmem::Place::Card as usize];
    let named: u64 = by.iter().sum();
    by[Class::Required as usize] += f.used.saturating_sub(named);
    let classes = CLASSES.iter().map(|&(class, name)| format!("{name} {}", mb(by[class as usize]))).collect::<Vec<_>>().join(", ");
    let heaps = crate::texheap::blocks().map_or(String::new(), |[blocks, pooled, all]| {
        format!(
            "; the streamed textures' heaps: {blocks} of {} MB, {} MB in heaps of one texture",
            mb(crate::texheap::block()),
            mb(all.saturating_sub(pooled))
        )
    });
    format!(
        "; the card's budget: target {} of a budget of {}{}, the use {} it by {}; by class: {classes} (what no pool names \
         is with the required){heaps}{host_mem}; since the last line: {} of {} looks over the target{window_note}, {} kept textures dropped for \
         it ({} MB), {} textures placed in a heap made past it, {} given a heap of their own; of {} streamed textures \
         placed {} on 4 KiB, {} MB less than at 64 KiB",
        mb(f.target()),
        mb(f.budget),
        if f.budget < f.system { " (--card-budget)" } else { "" },
        if f.used > f.target() { "over" } else { "under" },
        mb(f.used.abs_diff(f.target())),
        c[LOOKS_OVER],
        c[LOOKS],
        c[KEPT_DROPPED],
        mb(c[KEPT_DROPPED_BYTES]),
        c[PAST_TARGET],
        c[OWN_HEAP],
        c[PLACED],
        c[PLACED_SMALL],
        mb(c[PLACED_SMALL_SAVED]),
    )
}

#[cfg(test)]
mod tests {
    use super::{
        BudgetWindow, CARD_OVER_MOST, COPY_PACK_UNDER, Figures, LOWER_FRAMES, MOST_PRESSURE, Pressure, RAISE_FRAMES,
        RESET_GRACE, Sample, format_host_memory, host_memory_mb, in_grace, packs_on, parse_place_at_reset,
        parse_place_percent, place_limit,
        reserve_for, reserve_placement, share_decision, shares_by_need, uma_budget_cap, uma_figures,
    };
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    #[cfg(windows)]
    #[test]
    fn summary_samples_process_and_system_memory() {
        let [ram, committed, ram_free, commit_free] = host_memory_mb();
        assert!(ram.is_some_and(|mb| mb > 0));
        assert!(committed.is_some());
        assert!(ram_free.is_some());
        assert!(commit_free.is_some());
    }

    #[test]
    fn format_host_memory_omits_missing_counters() {
        assert_eq!(format_host_memory([None; 4]), "");
        assert_eq!(
            format_host_memory([Some(512), None, Some(8192), None]),
            "; host memory: ram 512 MB, pc_ram_free 8192 MB"
        );
    }

    #[test]
    fn budget_window_pairs_each_use_with_its_effective_budget_and_resets() {
        let mut window = BudgetWindow::EMPTY;
        let f = Figures { budget: 7 * GB, system: 8 * GB, used: 7 * GB - 16 * MB };
        window.observe(Some(f));
        assert_eq!(window.min_headroom_mb, Some(16));
        let capped = Figures { budget: 5 * GB, used: 5 * GB, ..f };
        window.observe(Some(capped));
        assert_eq!(window.min_headroom_mb, Some(0));
        window.observe(Some(Figures { used: capped.used + 1, ..capped }));
        window.observe(None);
        window.observe(Some(Figures { budget: 0, ..f }));
        let report = window.take();
        assert_eq!(report.min_headroom_mb, Some(-1));
        assert_eq!((report.samples, report.over_target, report.at_budget), (3, 3, 2));
        assert_eq!(window, BudgetWindow::EMPTY);
    }

    #[test]
    fn pressure_floor_and_hysteresis_respect_over_budget_and_bounces() {
        let f = Figures { budget: 8 * GB, system: 8 * GB, used: 4 * GB };
        assert_eq!(f.pressure_floor(), 0);
        assert_eq!(Figures { used: f.target() + 1, ..f }.pressure_floor(), CARD_OVER_MOST);
        assert_eq!(Figures { used: f.budget, ..f }.pressure_floor(), CARD_OVER_MOST);
        assert_eq!(Figures { used: f.budget + 1, ..f }.pressure_floor(), MOST_PRESSURE);
        assert_eq!(Figures { budget: 0, used: 100, ..f }.pressure_floor(), 0);

        let over_target = Sample { refused: 0, pool_milli: 0, card_floor: CARD_OVER_MOST };
        let over_budget = Sample { refused: 0, pool_milli: 0, card_floor: MOST_PRESSURE };
        let calm = Sample { refused: 0, pool_milli: 0, card_floor: 0 };

        let mut p = Pressure::default();
        // Needs RAISE_FRAMES consecutive frames per step.
        for _ in 0..RAISE_FRAMES - 1 {
            assert_eq!(p.step(over_target), None);
        }
        assert_eq!(p.step(over_target), Some(1));
        for _ in 0..RAISE_FRAMES - 1 {
            assert_eq!(p.step(over_target), None);
        }
        assert_eq!(p.step(over_target), Some(2));
        // Over target caps at CARD_OVER_MOST (2) without over-budget or refusals.
        for _ in 0..RAISE_FRAMES * 2 {
            assert_eq!(p.step(over_target), None);
        }
        // Going over budget escalates up to MOST_PRESSURE (4).
        let mut escalated = Vec::new();
        for _ in 0..RAISE_FRAMES * 3 {
            if let Some(level) = p.step(over_budget) {
                escalated.push(level);
            }
        }
        assert_eq!(escalated, vec![3, 4]);
        // Calm unwinds one level after LOWER_FRAMES.
        for _ in 0..LOWER_FRAMES - 1 {
            assert_eq!(p.step(calm), None);
        }
        assert_eq!(p.step(calm), Some(3));
        // Re-raising within BOUNCE_FRAMES doubles subsequent calm window.
        for _ in 0..RAISE_FRAMES - 1 {
            assert_eq!(p.step(over_budget), None);
        }
        assert_eq!(p.step(over_budget), Some(4));
        for _ in 0..LOWER_FRAMES {
            assert_eq!(p.step(calm), None);
        }
        for _ in 0..LOWER_FRAMES - 1 {
            assert_eq!(p.step(calm), None);
        }
        assert_eq!(p.step(calm), Some(3));
    }

    #[test]
    fn copy_packing_gates_on_amd_and_budget() {
        assert!(packs_on(true, 7 << 30, false));
        assert!(packs_on(true, 15 << 30, false));
        assert!(!packs_on(true, COPY_PACK_UNDER, false));
        assert!(!packs_on(true, 24 << 30, false));
        assert!(!packs_on(false, 7 << 30, false));
        assert!(!packs_on(false, 15 << 30, false));
        assert!(packs_on(true, 20 * GB, true));
        assert!(!packs_on(true, 20 * GB, false));
    }

    #[test]
    fn uma_budget_cap_scales_safely_across_8gb_and_16gb_carveouts() {
        // 8 GB BIOS carveout on 32 GB Strix Halo (8,014 MB L1 + 12,107 MB shared L0) -> 12,288 MB cap
        assert_eq!(uma_budget_cap(8014 * MB, 12107 * MB), 12288 * MB);
        // 16 GB BIOS carveout on 32 GB Strix Halo (16,384 MB L1 + 8,192 MB shared L0) -> 16,384 MB cap (stays inside L1)
        assert_eq!(uma_budget_cap(16384 * MB, 8192 * MB), 16384 * MB);
        // 4 GB BIOS carveout on 16 GB APU (4,096 MB L1 + 6,144 MB shared L0) -> bounded to 7,168 MB
        assert_eq!(uma_budget_cap(4096 * MB, 6144 * MB), 7168 * MB);
        assert_eq!(uma_budget_cap(0, 0), 0);
        // no shared figure: no cap, so a small carve-out is not the budget
        assert_eq!(uma_budget_cap(512 * MB, 0), 0);
        assert_eq!(uma_figures(true, 8 * GB, GB, 0, 0, uma_budget_cap(512 * MB, 0)), (8 * GB, GB));
    }

    #[test]
    fn uma_figures_are_todays_off_an_apu_and_never_zero_on_one() {
        // not UMA: today's figures
        assert_eq!(uma_figures(false, 10 * GB, 3 * GB, 8 * GB, GB, 0), (10 * GB, 3 * GB));
        // UMA: own + shared/2 capped; used includes shared
        assert_eq!(uma_figures(true, 8014 * MB, 2 * GB, 12000 * MB, GB, 12288 * MB), (12288 * MB, 3 * GB));
        // UMA with no shared figures and no cap: own budget, no zero
        assert_eq!(uma_figures(true, 8 * GB, GB, 0, 0, 0), (8 * GB, GB));
        assert_eq!(reserve_for(16 * GB, true), 128 * MB);
        assert_eq!(reserve_for(16 * GB, false), GB);
    }

    #[test]
    fn uma_figures_with_no_shared_memory_reported_count_the_own_budget_once() {
        // The adapter reports no shared memory (cap 0) but the segments do:
        // the own budget already holds them, so neither half the shared budget
        // nor the shared use is added on top.
        let cap = uma_budget_cap(512 * MB, 0);
        assert_eq!(cap, 0);
        assert_eq!(uma_figures(true, 19 * GB, 2 * GB, 8 * GB, GB, cap), (19 * GB, 2 * GB));
        // With a cap the combined figures, as before.
        assert_eq!(uma_figures(true, 8 * GB, 2 * GB, 8 * GB, GB, 12 * GB), (12 * GB, 3 * GB));
        // Not UMA: the cap is never consulted.
        assert_eq!(uma_figures(false, 19 * GB, 2 * GB, 8 * GB, GB, 12 * GB), (19 * GB, 2 * GB));
    }

    #[test]
    fn the_placement_limit_is_the_target_on_an_apu_and_four_fifths_elsewhere() {
        let f = Figures { budget: 16 * GB, system: 16 * GB, used: 0 };
        assert_eq!(place_limit(&f, true, None), 15 * GB);
        // not UMA: today's limit, four fifths of the budget in whole tenths
        assert_eq!(place_limit(&f, false, None), 16 * GB / 10 * 8);
        let small = Figures { budget: 3 * GB + 7, system: 4 * GB, used: GB };
        assert_eq!(place_limit(&small, true, None), small.target());
        assert_eq!(place_limit(&small, false, None), (3 * GB + 7) / 10 * 8);
    }

    #[test]
    fn an_asked_placement_share_is_held_to_the_target_and_leaves_an_apu_alone() {
        let f = Figures { budget: 16 * GB, system: 16 * GB, used: 0 };
        // jaxe's nine tenths
        assert_eq!(place_limit(&f, false, Some(90)), 16 * GB * 9 / 10);
        assert_eq!(place_limit(&f, false, Some(50)), 8 * GB);
        // past the target (15 of 16 GB) it is the target
        assert_eq!(place_limit(&f, false, Some(100)), f.target());
        assert_eq!(place_limit(&f, false, Some(95)), f.target());
        assert_eq!(place_limit(&f, true, Some(50)), f.target());
        // no figure overflows
        let huge = Figures { budget: u64::MAX, system: u64::MAX, used: 0 };
        assert_eq!(place_limit(&huge, false, Some(100)), huge.target());
    }

    #[test]
    fn the_placement_share_reads_a_percent_from_1_to_100() {
        use std::ffi::OsStr;
        let read = |s: &str| parse_place_percent(Some(OsStr::new(s)));
        assert_eq!(parse_place_percent(None), None);
        assert_eq!(read("90"), Some(90));
        assert_eq!(read(" 85% "), Some(85));
        assert_eq!(read("1"), Some(1));
        assert_eq!(read("100"), Some(100));
        for bad in ["", "0", "101", "-5", "0.9", "ninety"] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
    }

    /// Ported from MrEikka/jaxe 22318a8 (GPL-3.0-or-later).
    #[test]
    fn only_one_racing_request_can_take_the_last_bytes() {
        let placed = AtomicU64::new(0);
        let barrier = std::sync::Barrier::new(8);
        let winners = std::thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        reserve_placement(&placed, 16, 24, 8)
                    })
                })
                .collect();
            workers.into_iter().map(|w| usize::from(w.join().unwrap())).sum::<usize>()
        });
        assert_eq!(winners, 1);
        assert_eq!(placed.load(Relaxed), 8);
        assert!(!reserve_placement(&placed, 25, 24, 0));
        assert!(!reserve_placement(&placed, 0, u64::MAX, u64::MAX));
    }

    #[test]
    fn the_grace_after_a_frame_reset_ends_after_twenty_seconds() {
        let at = 5_000;
        let until = at + RESET_GRACE.as_millis() as u64;
        // 0 is no grace, whatever the clock
        assert!(!in_grace(0, 0));
        assert!(!in_grace(0, at));
        assert!(in_grace(until, at));
        assert!(in_grace(until, until - 1));
        assert!(!in_grace(until, until));
        // a clock read before the reset is still in it
        assert!(in_grace(until, at - 1_000));
    }

    #[test]
    fn the_placement_after_a_reset_is_off_unless_asked() {
        use std::ffi::OsStr;
        assert!(!parse_place_at_reset(None));
        for off in ["", " ", "0", "off", "false", "no", "2", "maybe"] {
            assert!(!parse_place_at_reset(Some(OsStr::new(off))), "{off:?}");
        }
        for on in ["1", " 1 ", "on", "ON", "true", "Yes"] {
            assert!(parse_place_at_reset(Some(OsStr::new(on))), "{on:?}");
        }
    }

    #[test]
    fn in_the_grace_copies_fill_to_the_target_by_the_use_at_the_reset() {
        // 16 GB card: target 15 GB, usual line 12.8 GB. At the reset 11 GB
        // were in use; the old render-size set pushes the use to 15.5 GB.
        let f = Figures { budget: 16 * GB, system: 16 * GB, used: 31 * GB / 2 };
        let at_reset = 11 * GB;
        let placed = AtomicU64::new(0);
        // the usual line refuses everything
        assert!(!reserve_placement(&placed, f.used, place_limit(&f, false, None), MB));
        // the grace line takes up to 4 GB past the use at the reset
        assert!(reserve_placement(&placed, f.used.min(at_reset), f.target(), 4 * GB - MB));
        assert!(reserve_placement(&placed, f.used.min(at_reset), f.target(), MB));
        assert!(!reserve_placement(&placed, f.used.min(at_reset), f.target(), 1));
    }

    #[test]
    fn a_placement_is_taken_exactly_up_to_the_limit() {
        // the same line as the test-then-add it replaced: used + placed + bytes <= limit
        let placed = AtomicU64::new(0);
        assert!(reserve_placement(&placed, 10, 30, 12));
        assert!(reserve_placement(&placed, 10, 30, 8));
        assert!(!reserve_placement(&placed, 10, 30, 1));
        assert_eq!(placed.load(Relaxed), 20);
        assert!(reserve_placement(&placed, 10, 30, 0));
    }

    #[test]
    fn the_alias_share_rule_by_host() {
        // the override wins; an APU in scope shares only under 10 GiB effective
        assert!(share_decision(Some(true), true, false, 20 * GB, None, false).unwrap().share);
        assert!(!share_decision(None, true, false, 20 * GB, None, false).unwrap().share);
        assert!(share_decision(None, true, false, 8 * GB, None, false).unwrap().share);
        // not UMA: unchanged
        assert!(share_decision(None, false, false, 0, Some(8 * GB), false).unwrap().share);
        assert!(!share_decision(None, false, false, 0, Some(12 * GB), false).unwrap().share);
        // a UMA host out of scope (Intel, APU under Wine) shares as ever
        assert!(share_decision(None, false, true, 0, None, false).unwrap().share);
    }

    #[test]
    fn a_larger_card_shares_its_pool_only_where_the_pool_takes_much_of_it() {
        let mb = |n: u64| n << 20;
        // Normal 21-50% pools on 12-16 GB discrete GPUs stay unshared and lazy-committed.
        assert!(shares_by_need(true, mb(11323), mb(1800)).is_none());
        assert!(shares_by_need(true, mb(12000), mb(2757)).is_none());
        assert!(shares_by_need(true, mb(12200), mb(3400)).is_none());
        assert!(shares_by_need(true, mb(11323), mb(5500)).is_none());
        assert!(shares_by_need(true, mb(15200), mb(5855)).is_none());
        assert!(shares_by_need(true, mb(12000), mb(10200)).is_none()); // exactly 85%
        // True > 85% VRAM pressure still triggers need-based sharing on < 16 GiB budgets.
        assert!(shares_by_need(true, mb(11323), mb(9700)).is_some());
        assert!(shares_by_need(true, mb(12000), mb(10300)).is_some());
        assert!(shares_by_need(true, mb(15200), mb(13000)).is_some());
        assert!(shares_by_need(true, mb(16383), mb(14000)).is_some());
        // >= 16 GiB budgets (20-24 GB cards) never share by need.
        assert!(shares_by_need(true, mb(23400), mb(21000)).is_none());
        assert!(shares_by_need(true, mb(23500), mb(21000)).is_none());
        assert!(shares_by_need(true, mb(16384), mb(15000)).is_none());
        assert!(shares_by_need(true, mb(16384), u64::MAX).is_none());
        // Disabled by_need never shares regardless of percentage.
        assert!(shares_by_need(false, mb(11323), mb(10500)).is_none());
        assert!(shares_by_need(false, mb(15500), mb(15000)).is_none());
    }

    #[test]
    fn a_sharing_decision_gives_its_reason_in_words() {
        let gib = |n: u64| n << 30;
        let why = |asked, uma, budget, wine| {
            share_decision(asked, false, uma, 0, budget, wine).filter(|d| d.share).map(|d| d.source.why())
        };
        assert_eq!(why(Some(true), false, None, false), Some("VICTORYX_ALIAS_SHARE"));
        assert_eq!(why(None, true, None, false), Some("the card's memory is the system's"));
        assert_eq!(why(None, false, Some(gib(8)), false), Some("the card's budget is under 10 GB"));
        assert_eq!(why(None, false, Some(gib(12)), true), Some("the card's budget is under 16 GB"));
        assert_eq!(why(None, false, Some(gib(12)), false), None);
        assert_eq!(why(Some(false), true, Some(gib(8)), true), None);
    }
}
