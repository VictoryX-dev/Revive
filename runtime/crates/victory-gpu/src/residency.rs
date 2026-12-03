//! Host-memory admission for speculative texture work and reusable upload storage.
//!
//! From codec-d/cool_fox (641835a4, fabb872a, c64fc9b4, 08e4574d, e94d277a,
//! 8cc31ab, 18bdf79, ab75ac3, f4b48ad; the values of the last). On ([`on`]),
//! the memory of the system is asked once a second; below some free RAM or
//! commit (out again above a little more) texture prefetch is limited a frame
//! and idle scratch and staging blocks are let go; below a critical commit
//! more so; the texture pass stops below a reserve of commit, new staging
//! blocks for textures picked by index below a larger one. On a PC of limited
//! RAM the per-frame staging, the uploads on their way ahead and the lag of
//! objects let go are smaller too ([`limited_host_ram`]). Off, nothing here
//! changes anything, except that for 500 ms after the card refused memory
//! (E_OUTOFMEMORY) the texture pass stops ([`upload_refused`]).
//!
//! What is on, and with which numbers ([`Budgets`]), is decided once, from
//! the machine ([`Machine`]: `GlobalMemoryStatusEx` and the DXGI budgets of
//! the adapter the host device runs on, [`adapter_memory`]) and two switches:
//!
//! - `VICTORY_MEM_BUDGET` (VictoryX): `off` (and unset): as before, the
//!   switch below decides; `auto`: on when the PC has less than 48 GiB of
//!   RAM or the card a budget of less than 12 GiB of its own memory, with
//!   budgets scaled to the PC's RAM and the card's memory ([`Budgets::scaled`];
//!   otherwise as `off`); `<GiB>` (a number, e.g. `24`): on, with the budgets
//!   of a PC of that much RAM (a launcher's profile, or a test of a smaller
//!   PC's budgets on a larger one).
//! - `VICTORY_RESIDENCY=1` (a-publier): on with cool_fox's own numbers, those
//!   of a 32 GiB PC, where `VICTORY_MEM_BUDGET` does not turn it on; with
//!   32 GiB of RAM or less (or `VICTORY_RESIDENCY_LIMITED=1`) the budgets of a
//!   smaller PC ([`Budgets::legacy`]).
//!
//! The decision is logged once (`memory budgets`).
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;

/// Whether the memory budgets of this module are on ([`Budgets::on`]).
pub(crate) fn on() -> bool {
    budgets().on
}

/// What `VICTORY_MEM_BUDGET` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    Off,
    Auto,
    /// The budgets of a PC with this many bytes of RAM.
    Ram(u64),
}

/// `VICTORY_MEM_BUDGET`'s value: unset, empty, `off` or `0` is off; a number
/// of GiB is taken between 4 and 1024; anything else is off (and said).
pub(crate) fn parse_asked(value: Option<&str>) -> Asked {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Asked::Off;
    };
    if value.eq_ignore_ascii_case("off") || value == "0" {
        return Asked::Off;
    }
    if value.eq_ignore_ascii_case("auto") || value.eq_ignore_ascii_case("on") {
        return Asked::Auto;
    }
    match value.parse::<f64>() {
        Ok(gib) if gib.is_finite() && gib > 0.0 => Asked::Ram((gib.clamp(4.0, 1024.0) * GIB as f64) as u64),
        _ => {
            tracing::warn!(value, "VICTORY_MEM_BUDGET is auto, off or a number of GiB; taken as off");
            Asked::Off
        }
    }
}

/// The PC's memory as the system says it at startup, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Machine {
    pub(crate) total_physical: u64,
    pub(crate) free_physical: u64,
    /// The commit limit (RAM and page files) and what is left of it.
    pub(crate) commit_limit: u64,
    pub(crate) free_commit: u64,
    /// The DXGI budgets of the adapter in use: its own memory (local) and
    /// the PC's memory it may use (non-local), when known.
    pub(crate) vram_local: Option<u64>,
    pub(crate) vram_shared: Option<u64>,
}

/// Why the budgets are what they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// Nothing of this module changes anything.
    Off,
    /// `VICTORY_RESIDENCY=1`: cool_fox's numbers.
    Legacy,
    /// `VICTORY_MEM_BUDGET=auto` on a PC that needs it.
    Auto,
    /// `VICTORY_MEM_BUDGET=<GiB>`.
    Asked,
}

/// The numbers the rest of the module goes by, in bytes unless said.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Budgets {
    pub(crate) on: bool,
    pub(crate) source: Source,
    /// The RAM the budgets were made for.
    pub(crate) ram: u64,
    /// A PC of limited RAM: smaller per-frame staging, fewer uploads ahead,
    /// a shorter lag for objects let go, no idle caches kept for minutes.
    pub(crate) limited: bool,
    /// Pressure is entered at or below these (free physical, free commit)
    /// and left only above the second pair.
    pub(crate) enter: [u64; 2],
    pub(crate) leave: [u64; 2],
    /// Below this much free commit: critical (16 MiB a frame, no spare
    /// staging block).
    pub(crate) critical_commit: u64,
    /// The free commit the texture pass needs: for a bake, for the rest.
    pub(crate) upload_reserve: [u64; 2],
    /// The same for a new 64 MiB staging block.
    pub(crate) growth_reserve: [u64; 2],
    /// The frame's speculative staging under pressure and when critical.
    pub(crate) prefetch_pressured: u64,
    pub(crate) prefetch_critical: u64,
    /// With [`Budgets::limited`]: live staging above this limits a frame's
    /// speculative staging as pressure does.
    pub(crate) limited_staging: u64,
    /// With [`Budgets::limited`]: the most a frame's texture pass stages.
    pub(crate) staging_frame_cap: Option<u64>,
    /// With [`Budgets::limited`]: the most bytes on their way ahead
    /// (`texture::ahead`).
    pub(crate) ahead_most: Option<u64>,
    /// Submissions an object let go waits for ([`crate::host`] `bury_lag`).
    pub(crate) bury_lag: u64,
    /// The most empty 64 MiB texture blocks kept while the card has room
    /// (`pool::SPARE_KEPT`, 64: 4 GiB, made for a 24 GiB card).
    pub(crate) texture_spares: usize,
}

impl Budgets {
    pub(crate) const OFF: Budgets = Budgets {
        on: false,
        source: Source::Off,
        ram: 0,
        limited: false,
        enter: [3 * GIB, 4 * GIB],
        leave: [5 * GIB, 6 * GIB],
        critical_commit: 1536 * MIB,
        upload_reserve: [256 * MIB, 512 * MIB],
        growth_reserve: [256 * MIB, 1024 * MIB],
        prefetch_pressured: 64 * MIB,
        prefetch_critical: 16 * MIB,
        limited_staging: GIB,
        staging_frame_cap: None,
        ahead_most: None,
        bury_lag: 64,
        texture_spares: 64,
    };

    /// cool_fox's own numbers (f4b48ad), those of its 32 GiB PC:
    /// `VICTORY_RESIDENCY=1`.
    pub(crate) const fn legacy(limited: bool) -> Budgets {
        Budgets {
            on: true,
            source: Source::Legacy,
            ram: 32 * GIB,
            limited,
            staging_frame_cap: if limited { Some(128 * MIB) } else { None },
            ahead_most: if limited { Some(32 * MIB) } else { None },
            bury_lag: if limited { 16 } else { 64 },
            ..Budgets::OFF
        }
    }

    /// The budgets for `ram` bytes of RAM and the card `machine` has: cool_fox's
    /// numbers of a 32 GiB PC scaled in proportion to the RAM (exactly those
    /// at 32 GiB), with floors where an allocation's own size sets the danger
    /// (a 64 MiB block, a Rust allocation that aborts) and ceilings where a
    /// larger PC does not need more:
    ///
    /// - pressure entered at RAM x 3/32 free physical (1..8 GiB) or RAM x 4/32
    ///   free commit (1.5..10 GiB), left above RAM x 5/32 (at least 1 GiB
    ///   more, at most 12) and RAM x 6/32 (at least 1 GiB more, at most 14);
    /// - critical below RAM x 1.5/32 free commit (768 MiB..4 GiB);
    /// - the texture pass needs RAM/128 (bake) and RAM/64 of commit, a new
    ///   staging block RAM/128 and RAM/32, never less than 256 / 512 MiB and
    ///   256 MiB / 1 GiB;
    /// - a frame's speculative staging under pressure RAM/512 (32..128 MiB),
    ///   when critical RAM/2048 (8..32 MiB);
    /// - limited below 48 GiB of RAM: a frame's staging at most RAM/256
    ///   (64..256 MiB), on their way ahead RAM/1024 (16..64 MiB), live staging
    ///   above RAM/32 (and above a sixteenth of the card's non-local budget,
    ///   256 MiB..2 GiB) as pressure, objects let go after 16 submissions;
    /// - empty texture blocks kept: a sixth of the card's local budget in
    ///   64 MiB blocks (2..64; 4 GiB of a 24 GiB card, as before).
    pub(crate) fn scaled(ram: u64, machine: &Machine, source: Source) -> Budgets {
        // `x` at 32 GiB, for `ram`.
        let of = |x: u64| (u128::from(x) * u128::from(ram) / u128::from(32 * GIB)) as u64;
        let limited = ram < 48 * GIB;
        let enter_physical = of(3 * GIB).clamp(GIB, 8 * GIB);
        let enter_commit = of(4 * GIB).clamp(1536 * MIB, 10 * GIB);
        let leave_physical = of(5 * GIB).clamp(enter_physical + GIB, (12 * GIB).max(enter_physical + GIB));
        let leave_commit = of(6 * GIB).clamp(enter_commit + GIB, (14 * GIB).max(enter_commit + GIB));
        let bake_reserve = of(256 * MIB).max(256 * MIB);
        let limited_staging = {
            let by_ram = of(GIB);
            let by_card = machine.vram_shared.filter(|&b| b > 0).map_or(u64::MAX, |b| b / 16);
            by_ram.min(by_card).clamp(256 * MIB, 2 * GIB)
        };
        let texture_spares = match machine.vram_local {
            Some(local) if local > 0 => ((local / 6) / (64 * MIB)).clamp(2, 64) as usize,
            _ => 64,
        };
        Budgets {
            on: true,
            source,
            ram,
            limited,
            enter: [enter_physical, enter_commit],
            leave: [leave_physical, leave_commit],
            critical_commit: of(1536 * MIB).clamp(768 * MIB, 4 * GIB),
            upload_reserve: [bake_reserve, of(512 * MIB).max(512 * MIB)],
            growth_reserve: [bake_reserve, of(GIB).max(GIB)],
            prefetch_pressured: of(64 * MIB).clamp(32 * MIB, 128 * MIB),
            prefetch_critical: of(16 * MIB).clamp(8 * MIB, 32 * MIB),
            limited_staging,
            staging_frame_cap: limited.then(|| of(128 * MIB).clamp(64 * MIB, 256 * MIB)),
            ahead_most: limited.then(|| of(32 * MIB).clamp(16 * MIB, 64 * MIB)),
            bury_lag: if limited { 16 } else { 64 },
            texture_spares,
        }
    }
}

/// Whether `VICTORY_MEM_BUDGET=auto` turns the budgets on for `machine`:
/// less than 48 GiB of RAM, or a card whose own memory's budget is under
/// 12 GiB.
pub(crate) fn needs_budgets(machine: &Machine) -> bool {
    machine.total_physical < 48 * GIB || machine.vram_local.is_some_and(|b| b < 12 * GIB)
}

/// What is on, from `VICTORY_MEM_BUDGET` (`asked`), `VICTORY_RESIDENCY=1`
/// (`legacy`) and `VICTORY_RESIDENCY_LIMITED=1` (`legacy_limited`).
pub(crate) fn decide(asked: Asked, legacy: bool, legacy_limited: bool, machine: &Machine) -> Budgets {
    match asked {
        Asked::Ram(ram) => Budgets::scaled(ram, machine, Source::Asked),
        Asked::Auto if needs_budgets(machine) => Budgets::scaled(machine.total_physical, machine, Source::Auto),
        Asked::Auto | Asked::Off if legacy => {
            Budgets::legacy(legacy_limited || (machine.total_physical != 0 && machine.total_physical <= 32 * GIB))
        }
        Asked::Auto | Asked::Off => Budgets::OFF,
    }
}

/// The adapter's (local, non-local) DXGI budgets, told once by the host
/// device's creation, before the budgets are first asked for.
static ADAPTER: OnceLock<(Option<u64>, Option<u64>)> = OnceLock::new();

/// Tells the module the DXGI budgets of the adapter the host device runs on
/// (`QueryVideoMemoryInfo`), and logs the budgets.
pub(crate) fn adapter_memory(local: Option<u64>, shared: Option<u64>) {
    if ADAPTER.set((local, shared)).is_err() || BUDGETS.get().is_some() {
        return;
    }
    let _ = budgets();
}

static BUDGETS: OnceLock<Budgets> = OnceLock::new();

/// The budgets, decided on first use and logged once.
pub(crate) fn budgets() -> &'static Budgets {
    BUDGETS.get_or_init(|| {
        let status = memory_status();
        let (local, shared) = ADAPTER.get().copied().unwrap_or((None, None));
        let machine = Machine {
            total_physical: status.map_or(0, |s| s.ullTotalPhys),
            free_physical: status.map_or(0, |s| s.ullAvailPhys),
            commit_limit: status.map_or(0, |s| s.ullTotalPageFile),
            free_commit: status.map_or(0, |s| s.ullAvailPageFile),
            vram_local: local,
            vram_shared: shared,
        };
        let asked = parse_asked(std::env::var("VICTORY_MEM_BUDGET").ok().as_deref());
        let legacy = std::env::var_os("VICTORY_RESIDENCY").is_some_and(|v| v == "1");
        let legacy_limited = std::env::var_os("VICTORY_RESIDENCY_LIMITED").is_some_and(|v| v == "1");
        let b = decide(asked, legacy, legacy_limited, &machine);
        tracing::info!(
            asked = ?asked,
            source = ?b.source,
            on = b.on,
            limited = b.limited,
            ram_total_mib = machine.total_physical >> 20,
            ram_free_mib = machine.free_physical >> 20,
            commit_limit_mib = machine.commit_limit >> 20,
            commit_free_mib = machine.free_commit >> 20,
            vram_local_budget_mib = machine.vram_local.map(|b| b >> 20),
            vram_shared_budget_mib = machine.vram_shared.map(|b| b >> 20),
            budgets_for_ram_mib = b.ram >> 20,
            pressure_enter_mib = ?b.enter.map(|v| v >> 20),
            pressure_leave_mib = ?b.leave.map(|v| v >> 20),
            critical_commit_mib = b.critical_commit >> 20,
            upload_reserve_mib = ?b.upload_reserve.map(|v| v >> 20),
            growth_reserve_mib = ?b.growth_reserve.map(|v| v >> 20),
            prefetch_mib = ?[b.prefetch_pressured >> 20, b.prefetch_critical >> 20],
            limited_staging_mib = b.limited_staging >> 20,
            staging_frame_cap_mib = b.staging_frame_cap.map(|v| v >> 20),
            ahead_most_mib = b.ahead_most.map(|v| v >> 20),
            bury_lag = b.bury_lag,
            texture_spares = b.texture_spares,
            "memory budgets (VICTORY_MEM_BUDGET=auto|off|<GiB>, VICTORY_RESIDENCY=1)"
        );
        b
    })
}

static PRESSURED: AtomicBool = AtomicBool::new(false);
static HEADROOM: AtomicU64 = AtomicU64::new(u64::MAX);

fn memory_status() -> Option<MEMORYSTATUSEX> {
    // SAFETY: the API initializes the fields of a correctly sized structure.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status)
}

// The texture sweep may run for seconds inside a single submitted frame.
static NEXT_COMMIT_SAMPLE: AtomicU64 = AtomicU64::new(0);
static AVAILABLE_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static RETRY_UPLOAD_AT: AtomicU64 = AtomicU64::new(0);

pub(crate) fn allocation_error(error: &windows::core::Error) {
    if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
        RETRY_UPLOAD_AT.fetch_max(crate::host::coarse_ms().saturating_add(500), Ordering::Relaxed);
    }
}

thread_local! {
    static STAGING_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn note_staging_deferred() {
    STAGING_DEFERRED.set(true);
}

pub(crate) fn take_staging_deferred() -> bool {
    STAGING_DEFERRED.replace(false)
}

pub(crate) fn upload_refused() -> bool {
    crate::host::coarse_ms() < RETRY_UPLOAD_AT.load(Ordering::Relaxed)
}

fn sample_commit(now: u64) -> u64 {
    let next = NEXT_COMMIT_SAMPLE.load(Ordering::Relaxed);
    if now >= next
        && NEXT_COMMIT_SAMPLE
            .compare_exchange(next, now.saturating_add(32), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        && let Some(status) = memory_status()
    {
        AVAILABLE_COMMIT.store(status.ullAvailPageFile, Ordering::Relaxed);
    }
    AVAILABLE_COMMIT.load(Ordering::Relaxed)
}

fn has_upload_reserve(b: &Budgets, commit: u64, bake: bool) -> bool {
    // Keep a protective floor against Rust/game OOM aborts without starving
    // bindless world textures or one-shot ped decoration bakes when steady-state
    // commit headroom sits in the 1-4 GiB range on 32 GiB hosts.
    commit >= b.upload_reserve[usize::from(!bake)]
}

fn has_growth_reserve(b: &Budgets, commit: u64, bake: bool) -> bool {
    // Growing a fresh 64 MiB upload block for speculative bindless prefetch
    // requires more headroom than reusing slices already committed inside the
    // staging pool.
    commit >= b.growth_reserve[usize::from(!bake)]
}

/// Leave commit for game allocations and submissions already in flight while
/// still letting bindless textures and one-shot material bakes upload.
pub(crate) fn admit_texture_pass(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    let b = budgets();
    if !b.on {
        return true;
    }
    has_upload_reserve(b, sample_commit(now), bake)
}

/// Whether the staging allocator may commit a brand-new OS upload buffer
/// (reusing existing free ranges in already-committed pool blocks stays open
/// whenever `admit_texture_pass` is true).
pub(crate) fn allow_staging_growth(bake: bool) -> bool {
    let b = budgets();
    if !b.on {
        return true;
    }
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    has_growth_reserve(b, sample_commit(now), bake)
}

/// A PC of limited RAM ([`Budgets::limited`]; only while on).
pub(crate) fn limited_host_ram() -> bool {
    let b = budgets();
    b.on && b.limited
}

/// The most a frame's texture pass stages on a PC of limited RAM (none: its
/// own budget).
pub(crate) fn staging_frame_cap() -> Option<u64> {
    let b = budgets();
    if b.on && b.limited { b.staging_frame_cap } else { None }
}

/// The most bytes of uploads on their way ahead on a PC of limited RAM
/// (none: `texture::ahead`'s own).
pub(crate) fn ahead_most() -> Option<u64> {
    let b = budgets();
    if b.on && b.limited { b.ahead_most } else { None }
}

/// The default of `VICTORY_BURY_LAG`.
pub(crate) fn bury_lag() -> u64 {
    let b = budgets();
    if b.on { b.bury_lag } else { Budgets::OFF.bury_lag }
}

/// The most empty texture blocks kept while the card has room (only while
/// on; else `most`).
pub(crate) fn texture_spares(most: usize) -> usize {
    let b = budgets();
    if b.on { most.min(b.texture_spares) } else { most }
}

fn next_pressure(b: &Budgets, was: bool, physical: u64, commit: u64) -> bool {
    if was {
        physical < b.leave[0] || commit < b.leave[1]
    } else {
        physical <= b.enter[0] || commit <= b.enter[1]
    }
}

/// Called by the once-per-second submission sweep. A failed sample keeps the last good state.
pub(crate) fn refresh() {
    let b = budgets();
    if !b.on {
        return;
    }
    let Some(status) = memory_status() else { return };
    let (physical, commit) = (status.ullAvailPhys, status.ullAvailPageFile);
    HEADROOM.store(physical.min(commit), Ordering::Relaxed);
    let was = pressured();
    let pressure = next_pressure(b, was, physical, commit);
    if pressure != was {
        PRESSURED.store(pressure, Ordering::Relaxed);
        if pressure {
            tracing::warn!(
                pid = std::process::id(),
                frame = crate::frame::current(),
                physical_free_mib = physical >> 20,
                available_commit_mib = commit >> 20,
                buffer_mirror_span_mib = crate::shadow::live_span_bytes() >> 20,
                texture_staging_mib = crate::texture::live_staging_bytes() >> 20,
                spare_scratch_mib = crate::host::ALIVE[4].load(Ordering::Relaxed) >> 20,
                game_filled_gpu_texture_mib = crate::resource::KINDS[1].load(Ordering::Relaxed) >> 20,
                windows_on_card_mib = crate::shadow::windows_on_card_bytes() >> 20,
                title_trimmed_mib = crate::membreak::trimmed_bytes() >> 20,
                "host memory pressure: limiting texture prefetch and idle upload storage"
            );
        } else {
            tracing::info!(physical_free_mib = physical >> 20, available_commit_mib = commit >> 20, "host memory pressure cleared");
        }
    }
}

pub(crate) fn headroom() -> Option<u64> {
    let bytes = HEADROOM.load(Ordering::Relaxed);
    (bytes != u64::MAX).then_some(bytes)
}

pub(crate) fn pressured() -> bool {
    PRESSURED.load(Ordering::Relaxed)
}

/// True when OS commit headroom is critically low ([`Budgets::critical_commit`],
/// 1.5 GiB on 32 GiB) or an allocation just failed with `E_OUTOFMEMORY`,
/// requiring emergency throttling.
pub(crate) fn critical_commit() -> bool {
    let b = budgets();
    if !b.on {
        return false;
    }
    let now = crate::host::coarse_ms();
    now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) || sample_commit(now) < b.critical_commit
}

/// A soft per-frame admission limit. A single texture can cross it. The
/// queue retains unserved slots so they can be retried on later frames.
pub(crate) fn prefetch_limit(bytes: u64, pressure: bool, critical: bool, limited: bool, staging: u64) -> u64 {
    prefetch_limit_of(budgets(), bytes, pressure, critical, limited, staging)
}

fn prefetch_limit_of(b: &Budgets, bytes: u64, pressure: bool, critical: bool, limited: bool, staging: u64) -> u64 {
    if critical {
        bytes.min(b.prefetch_critical)
    } else if pressure || (limited && staging >= b.limited_staging) {
        bytes.min(b.prefetch_pressured)
    } else {
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOL_FOX: Budgets = Budgets::legacy(true);

    fn machine(ram_gib: u64, local_gib: Option<u64>) -> Machine {
        Machine {
            total_physical: ram_gib * GIB,
            free_physical: ram_gib * GIB / 2,
            commit_limit: ram_gib * GIB * 3 / 2,
            free_commit: ram_gib * GIB / 2,
            vram_local: local_gib.map(|g| g * GIB),
            vram_shared: None,
        }
    }

    #[test]
    fn bake_and_lookahead_leave_room_for_live_game_allocations() {
        for (commit, bake, lookahead, growth) in [
            (128 * MIB, false, false, false),
            (256 * MIB, true, false, false),
            (512 * MIB, true, true, false),
            (768 * MIB, true, true, false),
            (1024 * MIB, true, true, true),
        ] {
            assert_eq!(has_upload_reserve(&COOL_FOX, commit, true), bake);
            assert_eq!(has_upload_reserve(&COOL_FOX, commit, false), lookahead);
            assert_eq!(has_growth_reserve(&COOL_FOX, commit, false), growth);
        }
    }

    #[test]
    fn either_constraint_enters_pressure_and_both_must_recover() {
        let b = &COOL_FOX;
        assert!(next_pressure(b, false, 12 * GIB, 4 * GIB));
        assert!(next_pressure(b, false, 3 * GIB, 16 * GIB));
        assert!(next_pressure(b, true, 4 * GIB, 7 * GIB));
        assert!(next_pressure(b, true, 6 * GIB, 5 * GIB));
        assert!(!next_pressure(b, true, 5 * GIB, 6 * GIB));
        assert!(!next_pressure(b, false, 4 * GIB, 5 * GIB));
    }

    #[test]
    fn prefetch_respects_existing_budgets_and_resumes_after_recovery() {
        let b = &COOL_FOX;
        assert_eq!(prefetch_limit_of(b, 512 << 20, false, false, true, GIB), 64 << 20);
        assert_eq!(prefetch_limit_of(b, 512 << 20, false, false, true, GIB - 1), 512 << 20);
        assert_eq!(prefetch_limit_of(b, 512 << 20, false, false, false, 2 * GIB), 512 << 20);
        assert_eq!(prefetch_limit_of(b, 0, true, true, false, 0), 0);
        assert_eq!(prefetch_limit_of(b, 8 << 20, true, true, false, 0), 8 << 20);
        assert_eq!(prefetch_limit_of(b, 512 << 20, true, false, false, 0), 64 << 20);
        assert_eq!(prefetch_limit_of(b, 512 << 20, true, true, false, 0), 16 << 20);
        assert_eq!(prefetch_limit_of(b, 192 << 20, false, false, false, 0), 192 << 20);
    }

    #[test]
    fn the_switch_is_read_as_auto_off_or_gib() {
        assert_eq!(parse_asked(None), Asked::Off);
        assert_eq!(parse_asked(Some("")), Asked::Off);
        assert_eq!(parse_asked(Some("off")), Asked::Off);
        assert_eq!(parse_asked(Some("0")), Asked::Off);
        assert_eq!(parse_asked(Some("AUTO")), Asked::Auto);
        assert_eq!(parse_asked(Some(" auto ")), Asked::Auto);
        assert_eq!(parse_asked(Some("24")), Asked::Ram(24 * GIB));
        assert_eq!(parse_asked(Some("31.5")), Asked::Ram(31 * GIB + GIB / 2));
        assert_eq!(parse_asked(Some("1")), Asked::Ram(4 * GIB));
        assert_eq!(parse_asked(Some("lots")), Asked::Off);
    }

    /// At 32 GiB of RAM and a card that does not limit them, the scaled
    /// budgets are cool_fox's own.
    #[test]
    fn scaled_to_32_gib_they_are_cool_fox_numbers() {
        let scaled = Budgets::scaled(32 * GIB, &machine(32, None), Source::Legacy);
        assert_eq!(scaled, COOL_FOX);
        let scaled = Budgets::scaled(32 * GIB, &machine(32, Some(24)), Source::Legacy);
        assert_eq!(scaled, COOL_FOX);
    }

    #[test]
    fn budgets_follow_the_ram_with_floors_and_ceilings() {
        let b16 = Budgets::scaled(16 * GIB, &machine(16, Some(8)), Source::Auto);
        assert!(b16.limited);
        assert_eq!(b16.enter, [1536 * MIB, 2 * GIB]);
        assert_eq!(b16.leave, [2 * GIB + 512 * MIB, 3 * GIB]);
        assert_eq!(b16.critical_commit, 768 * MIB);
        // (The floors: an allocation's danger does not shrink with the PC.)
        assert_eq!(b16.upload_reserve, [256 * MIB, 512 * MIB]);
        assert_eq!(b16.growth_reserve, [256 * MIB, GIB]);
        assert_eq!([b16.prefetch_pressured, b16.prefetch_critical], [32 * MIB, 8 * MIB]);
        assert_eq!(b16.limited_staging, 512 * MIB);
        assert_eq!(b16.staging_frame_cap, Some(64 * MIB));
        assert_eq!(b16.ahead_most, Some(16 * MIB));
        assert_eq!(b16.bury_lag, 16);
        // An 8 GiB card: a sixth of it in 64 MiB blocks.
        assert_eq!(b16.texture_spares, 21);

        let b64 = Budgets::scaled(64 * GIB, &machine(64, Some(10)), Source::Auto);
        assert!(!b64.limited);
        assert_eq!(b64.enter, [6 * GIB, 8 * GIB]);
        assert_eq!(b64.leave, [10 * GIB, 12 * GIB]);
        assert_eq!(b64.critical_commit, 3 * GIB);
        assert_eq!(b64.upload_reserve, [512 * MIB, GIB]);
        assert_eq!(b64.growth_reserve, [512 * MIB, 2 * GIB]);
        assert_eq!(b64.staging_frame_cap, None);
        assert_eq!(b64.ahead_most, None);
        assert_eq!(b64.bury_lag, 64);

        // Ceilings.
        let b256 = Budgets::scaled(256 * GIB, &machine(256, None), Source::Asked);
        assert_eq!(b256.enter, [8 * GIB, 10 * GIB]);
        assert_eq!(b256.leave, [12 * GIB, 14 * GIB]);
        assert_eq!(b256.critical_commit, 4 * GIB);
        // Entering is always below leaving, whatever the RAM.
        for gib in [4, 6, 8, 12, 16, 24, 31, 32, 48, 64, 96, 128, 512, 1024] {
            let b = Budgets::scaled(gib * GIB, &machine(gib, Some(gib / 2)), Source::Asked);
            assert!(b.enter[0] < b.leave[0] && b.enter[1] < b.leave[1], "{gib} GiB");
            assert!(b.critical_commit < b.enter[1], "{gib} GiB");
            assert!(b.upload_reserve[0] <= b.upload_reserve[1] && b.upload_reserve[1] <= b.growth_reserve[1]);
            assert!((2..=64).contains(&b.texture_spares));
        }
    }

    /// The owner's PC (31.2 GB of RAM, a 16 GB RX 9070 XT): limited, about
    /// cool_fox's numbers, fewer empty texture blocks.
    #[test]
    fn a_31_gib_pc_with_a_16_gib_card() {
        let m = Machine {
            total_physical: 31 * GIB + 205 * MIB,
            vram_local: Some(15 * GIB + 300 * MIB),
            vram_shared: Some(15 * GIB + 600 * MIB),
            ..machine(31, None)
        };
        let b = decide(Asked::Auto, false, false, &m);
        assert!(b.on && b.limited);
        assert_eq!(b.source, Source::Auto);
        assert!(b.enter[0] < 3 * GIB && b.enter[0] > 2 * GIB + 900 * MIB);
        assert_eq!(b.upload_reserve, [256 * MIB, 512 * MIB]);
        assert_eq!(b.staging_frame_cap.map(|c| c >> 20), Some(124));
        assert_eq!(b.texture_spares, 40);
    }

    #[test]
    fn auto_is_on_for_little_ram_or_a_small_card_and_off_stays_as_before() {
        // Little RAM, or a small card.
        assert!(decide(Asked::Auto, false, false, &machine(32, Some(16))).on);
        assert!(decide(Asked::Auto, false, false, &machine(16, None)).on);
        assert!(decide(Asked::Auto, false, false, &machine(64, Some(8))).on);
        assert!(!decide(Asked::Auto, false, false, &machine(64, Some(8))).limited);
        // Plenty of both: as off.
        assert_eq!(decide(Asked::Auto, false, false, &machine(64, Some(24))), Budgets::OFF);
        assert_eq!(decide(Asked::Auto, false, false, &machine(48, Some(12))), Budgets::OFF);
        // Off is as before: VICTORY_RESIDENCY decides, with cool_fox's numbers.
        assert_eq!(decide(Asked::Off, false, false, &machine(16, Some(8))), Budgets::OFF);
        assert_eq!(decide(Asked::Off, true, false, &machine(32, None)), Budgets::legacy(true));
        assert_eq!(decide(Asked::Off, true, false, &machine(64, None)), Budgets::legacy(false));
        assert_eq!(decide(Asked::Off, true, true, &machine(64, None)), Budgets::legacy(true));
        assert_eq!(decide(Asked::Auto, true, false, &machine(64, Some(24))), Budgets::legacy(false));
        // A number: those budgets, whatever the PC.
        let asked = decide(Asked::Ram(16 * GIB), false, false, &machine(64, Some(24)));
        assert!(asked.on && asked.limited);
        assert_eq!(asked.ram, 16 * GIB);
        assert_eq!(asked.source, Source::Asked);
    }
}
