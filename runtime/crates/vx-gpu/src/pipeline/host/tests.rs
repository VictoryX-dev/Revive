use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::{Fallback, GraphicsState, with_rect_fallback};

/// What a creation does: made, refused by the host, or passed over
/// because its blob is on disk (`super::super::blobs::unless_on_disk`).
#[derive(Clone, Copy)]
enum Outcome {
    Made,
    Refused,
    PassedOver,
}

/// Runs [`with_rect_fallback`] with creations that end as `outcomes`, in
/// order; returns how it ended, the stages asked for, and the retries.
fn run(gs: bool, outcomes: &[Outcome]) -> (Fallback<u32>, Vec<bool>, u32) {
    // Like `super::super::blobs::passed_over`: about the last creation.
    let passed = Cell::new(false);
    let asked = RefCell::new(Vec::new());
    let retries = Cell::new(0);
    let made = with_rect_fallback(
        gs,
        |with_gs| {
            let mut asked = asked.borrow_mut();
            let outcome = outcomes[asked.len()];
            asked.push(with_gs);
            passed.set(matches!(outcome, Outcome::PassedOver));
            match outcome {
                Outcome::Made => Ok(7),
                Outcome::Refused => Err(E_INVALIDARG.into()),
                Outcome::PassedOver => Err(E_ABORT.into()),
            }
        },
        || passed.get(),
        || retries.set(retries.get() + 1),
    );
    (made, asked.into_inner(), retries.get())
}

#[test]
fn the_fallback_without_the_geometry_stage_passed_over_is_not_refused() {
    // The geometry stage refused, the pipeline without it on disk: a warm
    // start, nothing for the host to refuse.
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn a_pipeline_passed_over_with_the_geometry_stage_is_not_tried_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn a_geometry_stage_the_host_refuses_falls_back_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, false)), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn refused_with_and_without_the_geometry_stage_is_refused() {
    let (made, asked, _) = run(true, &[Outcome::Refused, Outcome::Refused]);
    assert!(
        matches!(made, Fallback::Refused(ref e) if e.code() == E_INVALIDARG),
        "{made:?}"
    );
    assert_eq!(asked, [true, false]);
}

#[test]
fn a_pipeline_made_with_the_geometry_stage_keeps_it() {
    let (made, asked, retries) = run(true, &[Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, true)), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn without_a_geometry_stage_a_refusal_is_not_retried() {
    let (made, asked, retries) = run(false, &[Outcome::Refused]);
    assert!(matches!(made, Fallback::Refused(_)), "{made:?}");
    assert_eq!(asked, [false]);
    assert_eq!(retries, 0);
    let (made, ..) = run(false, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
}

#[test]
fn a_geometry_material_and_a_shadow_foresee_what_the_title_creates_next() {
    let targets = |formats: &[DXGI_FORMAT]| {
        let mut t = D3D12_RT_FORMAT_ARRAY { NumRenderTargets: formats.len() as u32, ..Default::default() };
        t.RTFormats[..formats.len()].copy_from_slice(formats);
        t
    };
    let srgb = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
    let six = targets(&[srgb, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM]);
    let material = || GraphicsState { targets: six, depth_format: DXGI_FORMAT_D32_FLOAT_S8X24_UINT, ..Default::default() };
    let next = material().foreseen().expect("a material");
    let wanted = GraphicsState { targets: targets(&[srgb]), depth_format: DXGI_FORMAT_D16_UNORM, ..Default::default() };
    assert_eq!(next.describe(), wanted.describe(), "its first target alone, and nothing else changed");
    assert!(next.foreseen().is_none(), "no further one of that");

    let shadow = GraphicsState { depth_format: DXGI_FORMAT_D16_UNORM, ..Default::default() };
    let next = shadow.foreseen().expect("a shadow's");
    assert_eq!(next.rasterizer.CullMode, D3D12_CULL_MODE_NONE);
    assert_eq!(next.rasterizer.ConservativeRaster, D3D12_CONSERVATIVE_RASTERIZATION_MODE_ON);
    assert_eq!(next.targets.NumRenderTargets, 0);
    assert!(next.foreseen().is_none(), "no further one of that");

    assert!(GraphicsState::default().foreseen().is_none());
    assert!(GraphicsState { depth_format: DXGI_FORMAT_D16_UNORM, ..material() }.foreseen().is_none());
    assert!(GraphicsState { samples: DXGI_SAMPLE_DESC { Count: 4, Quality: 0 }, ..material() }.foreseen().is_none());
}

#[test]
fn d16_s8_depth_bias_scales_in_both_subobject_orders() {
    use super::{D16_S8, d16_bias};

    #[repr(C)]
    struct RastSub {
        kind: u32,
        desc: D3D12_RASTERIZER_DESC,
    }
    #[repr(C)]
    struct DsvSub {
        kind: u32,
        format: u32,
    }

    let rast = RastSub {
        kind: 10,
        desc: D3D12_RASTERIZER_DESC { DepthBias: -3, ..Default::default() },
    };
    let d16 = DsvSub { kind: 16, format: D16_S8 };
    let d16_unorm = DsvSub { kind: 16, format: DXGI_FORMAT_D16_UNORM.0 as u32 };
    let d32 = DsvSub { kind: 16, format: 40 }; // DXGI_FORMAT_D32_FLOAT

    // Rasterizer before DSV format
    let mut g = GraphicsState::default();
    unsafe {
        assert!(g.read(10, (&rast as *const RastSub).cast()));
        assert_eq!(g.rasterizer.DepthBias, -3);
        assert!(g.read(16, (&d16 as *const DsvSub).cast()));
    }
    assert_eq!(g.depth_format, DXGI_FORMAT_D24_UNORM_S8_UINT);
    assert_eq!(g.rasterizer.DepthBias, -768);

    // DSV format before rasterizer
    let mut g = GraphicsState::default();
    unsafe {
        assert!(g.read(16, (&d16 as *const DsvSub).cast()));
        assert!(g.read(10, (&rast as *const RastSub).cast()));
    }
    assert_eq!(g.rasterizer.DepthBias, -768);

    // D32_FLOAT (40) and native D16_UNORM (55) stay unscaled
    for unscaled in [&d32, &d16_unorm] {
        let mut g = GraphicsState::default();
        unsafe {
            assert!(g.read(16, (unscaled as *const DsvSub).cast()));
            assert!(g.read(10, (&rast as *const RastSub).cast()));
        }
        assert_eq!(g.rasterizer.DepthBias, -3);
    }

    assert_eq!(d16_bias(i32::MAX), i32::MAX);
    assert_eq!(d16_bias(i32::MIN), i32::MIN);
}
