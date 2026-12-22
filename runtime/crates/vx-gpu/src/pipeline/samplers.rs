//! Static samplers given to NVIDIA's Windows driver in one order in every run.
//!
//! The driver gives each distinct static sampler a place in a table of the
//! device's when a root signature with it is made, first come first served,
//! and a compiled pipeline holds its samplers' places. So does its cached
//! blob (`super::blobs`), and the driver takes the blob in a later run
//! whatever the places are then: the pipeline samples through other samplers,
//! with no error. The pipeline workers' order differs from run to run, so a
//! first start was right and the next ones showed blocky shadows and dark
//! skin (upstream #1554, #1607; Linux: #1007).
//!
//! Measured on an RTX 5080, driver 617.42: a compute pipeline loaded from its
//! blob read 0.800 for 0.500 with one to thirty other samplers made before
//! its own, and 0.500 with its samplers made first in a fixed order.
//!
//! So the title's samplers ([`TITLE`]) are made right after the device, in
//! the table's order, and kept ([`prime`]). The places are part of a blob's
//! name ([`places`]): blobs written before this are not read.
//!
//! The same idea as Darner's static sampler order (TrustNo1/Darner,
//! GPL-3.0-or-later) and its Wine version in VictoryX-dev/Revive #1008.

use std::sync::{Mutex, OnceLock};

use vx_shader::emit::StaticSampler;
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIFactory4};

/// Filter, the three address modes, LOD bias (bits), anisotropy, comparison,
/// border, least and greatest LOD (bits).
type Words = [u32; 10];

/// Every static sampler of the title's shaders and of `shaders/replace`.
/// Append only: an entry's index is its place, which blobs are named by.
const TITLE: [Words; 25] = [
    [0x15, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x3, 0x3, 0x3, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x4, 0x4, 0x3, 0x0, 0x1, 0x4, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x3, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x95, 0x3, 0x3, 0x3, 0x0, 0x1, 0x4, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x1, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x1, 0x1, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x4, 0x4, 0x4, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x14, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x4, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x3, 0x3, 0x3, 0x0, 0x8, 0x1, 0x0, 0x0, 0x41400000],
    [0x55, 0x1, 0x1, 0x1, 0xbfc00000, 0x2, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x4, 0x0, 0x1, 0x1, 0x2, 0x0, 0x41400000],
    [0x15, 0x1, 0x1, 0x1, 0xbf000000, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x0, 0x4, 0x4, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
    [0x15, 0x3, 0x3, 0x1, 0x0, 0x1, 0x1, 0x0, 0x0, 0x41400000],
];

/// The samplers made, by place, and their root signatures: kept, so that the
/// driver keeps the places.
struct Made {
    samplers: Vec<Words>,
    _roots: Vec<ID3D12RootSignature>,
}

// SAFETY: D3D12 objects are free-threaded; these are only held.
unsafe impl Send for Made {}

/// Set by [`prime`] where the order matters (NVIDIA, native Windows).
static MADE: OnceLock<Mutex<Made>> = OnceLock::new();

/// Makes the title's samplers in their order. Called right after the device
/// is made, before anything else has a static sampler.
pub(crate) fn prime(device: &ID3D12Device) {
    if crate::host::on_wine() || !nvidia(device) {
        return;
    }
    let mut roots = Vec::with_capacity(TITLE.len());
    for w in &TITLE {
        match root_with(device, w) {
            Ok(root) => roots.push(root),
            Err(e) => {
                // The places after it would be off: [`places`] then names
                // every blob for this run alone.
                tracing::warn!(error = %e, sampler = ?w, "static samplers: one was refused, pipelines with any are not kept");
                let _ = MADE.set(Mutex::new(Made { samplers: Vec::new(), _roots: roots }));
                return;
            }
        }
    }
    tracing::info!(samplers = roots.len(), "static samplers: made first, in a fixed order (NVIDIA)");
    let _ = MADE.set(Mutex::new(Made { samplers: TITLE.to_vec(), _roots: roots }));
}

/// What the name of a blob takes besides its root signature: the places of
/// its samplers. Empty without samplers and where the order does not matter.
/// For a sampler not in [`TITLE`] the place is this run's own, and so is the
/// name: a later run never reads the blob. Call before the root signature is
/// made.
pub(crate) fn places(device: &ID3D12Device, samplers: &[StaticSampler]) -> Vec<u8> {
    let Some(made) = MADE.get().filter(|_| !samplers.is_empty()) else {
        return Vec::new();
    };
    let mut made = made.lock().unwrap_or_else(|e| e.into_inner());
    let mut name = b"sampler places".to_vec();
    for s in samplers {
        let w = words(s);
        let place = made.samplers.iter().position(|m| *m == w).unwrap_or_else(|| {
            tracing::warn!(sampler = ?w, "static samplers: one not in the list, its pipelines are compiled at every start");
            match root_with(device, &w) {
                Ok(root) => made._roots.push(root),
                Err(e) => tracing::warn!(error = %e, "static samplers: refused"),
            }
            made.samplers.push(w);
            made.samplers.len() - 1
        });
        name.extend((place as u32).to_le_bytes());
        if TITLE.get(place) != Some(&w) {
            name.extend(run().to_le_bytes());
            RUN_OWN.set(true);
        }
    }
    name
}

thread_local! {
    /// A name [`places`] made on this thread since [`take_run_own`] holds
    /// this run's own number.
    static RUN_OWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a name [`places`] made on this thread since the last call holds
/// this run's own number: its blob is never read in a later run, which must
/// not pass the pipeline over for it (`super::manifest`).
pub(crate) fn take_run_own() -> bool {
    RUN_OWN.replace(false)
}

/// What [`places`] puts in this run's names, for the identity of the
/// pipelines' warm manifest (`super::manifest`): nothing where the order does
/// not matter, the places of [`TITLE`] when [`prime`] made it whole, or this
/// run's own places when it refused one.
pub(crate) fn identity() -> &'static [u8] {
    let Some(made) = MADE.get() else {
        return b"unordered";
    };
    let made = made.lock().unwrap_or_else(|e| e.into_inner());
    if made.samplers.starts_with(&TITLE) {
        b"title places"
    } else {
        b"this run's places"
    }
}

/// A number of this run's own.
fn run() -> u128 {
    static RUN: OnceLock<u128> = OnceLock::new();
    *RUN.get_or_init(|| std::time::UNIX_EPOCH.elapsed().map_or(0, |t| t.as_nanos()) ^ u128::from(std::process::id()) << 96)
}

fn nvidia(device: &ID3D12Device) -> bool {
    // SAFETY: plain calls on live objects.
    unsafe {
        CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid()))
            .and_then(|a| a.GetDesc1())
            .is_ok_and(|d| d.VendorId == 0x10de)
    }
}

fn words(s: &StaticSampler) -> Words {
    let [u, v, w] = s.address;
    [
        s.filter,
        u,
        v,
        w,
        s.mip_lod_bias.to_bits(),
        s.max_anisotropy,
        s.comparison,
        s.border,
        s.min_lod.to_bits(),
        s.max_lod.to_bits(),
    ]
}

/// A root signature with the one static sampler `w`.
fn root_with(device: &ID3D12Device, w: &Words) -> windows::core::Result<ID3D12RootSignature> {
    let sampler = static_sampler_desc(w, 0, 0, D3D12_SHADER_VISIBILITY_ALL);
    let desc = D3D12_ROOT_SIGNATURE_DESC { NumStaticSamplers: 1, pStaticSamplers: &sampler, ..Default::default() };
    // SAFETY: the description points at `sampler`, which lives through the
    // call; the blob is read before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

/// Bumped to compile every pipeline with static samplers once more past NVIDIA's
/// `DXCache` and cached blobs on upgrade (ported from `larpcity/larp` #2206 /
/// `Androtim/MiniXS` #480, GPL-3.0-or-later).
const GENERATION: u32 = 1;

/// Register space range reserved for [`sentinel`]: outside spaces 0 and 1 bound
/// by translated shaders and below D3D12's reserved `0xFFFFFFF0..=0xFFFFFFFF`.
const SENTINEL_SPACE_BASE: u32 = 0x4000_0000;
const SENTINEL_SPACE_MASK: u32 = 0x0FFF_FFFF;

/// An unused static sampler appended to serialized root signatures on native
/// Windows NVIDIA when `places` is non-empty, encoding both `places` and
/// [`GENERATION`] so NVIDIA's `DXCache` cannot serve stale pre-upgrade entries.
/// Returns `None` when `places` is empty (AMD, Intel, Wine, or pipelines without
/// static samplers), leaving non-NVIDIA root signatures byte-identical.
pub(crate) fn sentinel(places: &[u8]) -> Option<D3D12_STATIC_SAMPLER_DESC> {
    if places.is_empty() {
        return None;
    }
    let hash = blake3::hash(places);
    let tag = u32::from_le_bytes(hash.as_bytes()[..4].try_into().unwrap()) & SENTINEL_SPACE_MASK;
    Some(static_sampler_desc(
        &TITLE[0],
        GENERATION,
        SENTINEL_SPACE_BASE | tag,
        D3D12_SHADER_VISIBILITY_ALL,
    ))
}

/// The static sampler with the state `w` at `register` in `space`.
fn static_sampler_desc(
    w: &Words,
    register: u32,
    space: u32,
    visibility: D3D12_SHADER_VISIBILITY,
) -> D3D12_STATIC_SAMPLER_DESC {
    D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(w[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(w[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(w[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(w[3] as i32),
        MipLODBias: f32::from_bits(w[4]),
        MaxAnisotropy: w[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(w[7] as i32),
        MinLOD: f32::from_bits(w[8]),
        MaxLOD: f32::from_bits(w[9]),
        ShaderRegister: register,
        RegisterSpace: space,
        ShaderVisibility: visibility,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(d: &D3D12_STATIC_SAMPLER_DESC) -> Words {
        [
            d.Filter.0 as u32,
            d.AddressU.0 as u32,
            d.AddressV.0 as u32,
            d.AddressW.0 as u32,
            d.MipLODBias.to_bits(),
            d.MaxAnisotropy,
            d.ComparisonFunc.0 as u32,
            d.BorderColor.0 as u32,
            d.MinLOD.to_bits(),
            d.MaxLOD.to_bits(),
        ]
    }

    #[test]
    fn sentinel_follows_the_places_and_is_none_for_non_nvidia() {
        assert!(sentinel(&[]).is_none());
        let title = [b"sampler places".as_slice(), &0u32.to_le_bytes()].concat();
        let a = sentinel(&title).expect("a sentinel");
        let again = sentinel(&title).expect("a sentinel");
        assert_eq!((a.RegisterSpace, a.ShaderRegister), (again.RegisterSpace, again.ShaderRegister));
        let other = [title.as_slice(), &1234u128.to_le_bytes()].concat();
        let b = sentinel(&other).expect("a sentinel");
        assert_ne!(a.RegisterSpace, b.RegisterSpace);
        for d in [&a, &b] {
            assert!((0x4000_0000..=0x4FFF_FFFF).contains(&d.RegisterSpace));
            assert_eq!(d.ShaderRegister, GENERATION);
            assert_eq!(d.ShaderVisibility, D3D12_SHADER_VISIBILITY_ALL);
            assert_eq!(state(d), TITLE[0]);
        }
    }

    fn sampler(w: &Words) -> StaticSampler {
        StaticSampler {
            filter: w[0],
            address: [w[1], w[2], w[3]],
            mip_lod_bias: f32::from_bits(w[4]),
            max_anisotropy: w[5],
            comparison: w[6],
            border: w[7],
            min_lod: f32::from_bits(w[8]),
            max_lod: f32::from_bits(w[9]),
        }
    }

    #[test]
    fn the_titles_samplers_are_distinct() {
        let distinct: std::collections::HashSet<_> = TITLE.iter().collect();
        assert_eq!(distinct.len(), TITLE.len());
    }

    /// Needs an NVIDIA card on native Windows, where [`prime`] makes the
    /// list: every listed sampler is accepted and has its index as its place;
    /// one not listed gets a name of this run's own. Skipped elsewhere.
    #[test]
    #[ignore = "needs an NVIDIA card on native Windows"]
    fn places_are_the_lists() {
        let device = &crate::host::host().expect("a device").device;
        if crate::host::on_wine() || !nvidia(device) {
            assert_eq!(identity(), b"unordered");
            eprintln!("not NVIDIA on native Windows, static samplers are not primed; skipped");
            return;
        }
        assert_eq!(identity(), b"title places");
        let _ = take_run_own();
        for (i, w) in TITLE.iter().enumerate() {
            let name = places(device, &[sampler(w)]);
            assert_eq!(name, [b"sampler places".as_slice(), &(i as u32).to_le_bytes()].concat());
            assert!(!take_run_own(), "a listed sampler's place is every run's");
        }
        let mut other = TITLE[0];
        other[4] = 0.25f32.to_bits();
        let name = places(device, &[sampler(&other)]);
        assert_eq!(name.len(), 14 + 4 + 16);
        assert!(take_run_own(), "one not listed has this run's own");
        assert!(!take_run_own(), "taken");
        assert_eq!(name, places(device, &[sampler(&other)]));
        assert!(take_run_own());
        assert!(places(device, &[]).is_empty());
        assert!(!take_run_own());
        // Samplers made past the list leave the identity as it was.
        assert_eq!(identity(), b"title places");
    }
}

#[cfg(test)]
mod samplers_more_tests {
    use super::*;

    fn sampler(w: &Words) -> StaticSampler {
        StaticSampler {
            filter: w[0],
            address: [w[1], w[2], w[3]],
            mip_lod_bias: f32::from_bits(w[4]),
            max_anisotropy: w[5],
            comparison: w[6],
            border: w[7],
            min_lod: f32::from_bits(w[8]),
            max_lod: f32::from_bits(w[9]),
        }
    }

    fn state(d: &D3D12_STATIC_SAMPLER_DESC) -> Words {
        [
            d.Filter.0 as u32,
            d.AddressU.0 as u32,
            d.AddressV.0 as u32,
            d.AddressW.0 as u32,
            d.MipLODBias.to_bits(),
            d.MaxAnisotropy,
            d.ComparisonFunc.0 as u32,
            d.BorderColor.0 as u32,
            d.MinLOD.to_bits(),
            d.MaxLOD.to_bits(),
        ]
    }

    #[test]
    fn words_round_trips_every_title_sampler_and_unusual_bits() {
        for (at, w) in TITLE.iter().enumerate() {
            assert_eq!(words(&sampler(w)), *w, "TITLE[{at}]");
        }
        let special: Words = [
            0xFFFF_FFFF,
            0x8000_0000,
            0x7FC0_0001,
            0x0000_0001,
            f32::NAN.to_bits(),
            0,
            0xFFFF_FFFF,
            0x8000_0000,
            (-0.0f32).to_bits(),
            f32::INFINITY.to_bits(),
        ];
        assert_eq!(words(&sampler(&special)), special);
        let zero = [0u32; 10];
        assert_eq!(words(&sampler(&zero)), zero);
    }

    #[test]
    fn static_sampler_desc_carries_the_words_register_space_and_visibility() {
        let w: Words = [
            0x15,
            4,
            3,
            2,
            (-1.5f32).to_bits(),
            16,
            7,
            2,
            f32::MIN_POSITIVE.to_bits(),
            100.0f32.to_bits(),
        ];
        for (register, space, visibility) in [
            (0, 0, D3D12_SHADER_VISIBILITY_ALL),
            (1, 0x4000_1234, D3D12_SHADER_VISIBILITY_PIXEL),
            (u32::MAX, u32::MAX, D3D12_SHADER_VISIBILITY_VERTEX),
        ] {
            let d = static_sampler_desc(&w, register, space, visibility);
            assert_eq!(state(&d), w);
            assert_eq!(d.ShaderRegister, register);
            assert_eq!(d.RegisterSpace, space);
            assert_eq!(d.ShaderVisibility, visibility);
        }
        for (at, w) in TITLE.iter().enumerate() {
            let d = static_sampler_desc(w, 2, 3, D3D12_SHADER_VISIBILITY_GEOMETRY);
            assert_eq!(state(&d), *w, "TITLE[{at}]");
            assert_eq!((d.ShaderRegister, d.RegisterSpace), (2, 3));
            assert_eq!(d.ShaderVisibility, D3D12_SHADER_VISIBILITY_GEOMETRY);
        }
    }

    #[test]
    fn sentinel_space_is_the_hash_tag_over_the_reserved_base() {
        for places in [b"a".as_slice(), b"sampler places", &[0u8, 1, 2, 3, 255]] {
            let d = sentinel(places).expect("a sentinel");
            let hash = blake3::hash(places);
            let tag =
                u32::from_le_bytes(hash.as_bytes()[..4].try_into().unwrap()) & SENTINEL_SPACE_MASK;
            assert_eq!(d.RegisterSpace, SENTINEL_SPACE_BASE | tag);
            assert_eq!(d.RegisterSpace >> 28, 4);
            assert_eq!(d.ShaderRegister, GENERATION);
            assert_eq!(d.ShaderVisibility, D3D12_SHADER_VISIBILITY_ALL);
            assert_eq!(state(&d), TITLE[0]);
        }
        assert!(sentinel(&[]).is_none());
    }

    #[test]
    fn run_own_flag_is_read_and_cleared_once() {
        assert!(!take_run_own());
        RUN_OWN.set(true);
        assert!(take_run_own());
        assert!(!take_run_own());
    }
}
