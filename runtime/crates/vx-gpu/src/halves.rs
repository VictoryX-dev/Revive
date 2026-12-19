//! Buffer views a translated program moves 16-bit halves through as
//! unsigned integers (`vx_shader::emit::HostShader::half_views`).
//! The translation reads and writes such a view
//! through an unsigned handle, which an unsigned 16-bit view (the title's
//! `R16G16B16A16_UINT` and `R16_UINT` buffers) carries as it is. A 16-bit
//! float or signed buffer view at such a place is shown to the program as
//! the unsigned format of the same layout ([`twin`], made in a single slot
//! of the stage's list by `crate::draw`, `table_lists`); the title's own
//! slot keeps the title's format for the programs that read it as floats.

#[cfg(feature = "diagnostics")]
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use crate::descriptor::View;

/// D3D12's buffer dimension, in a view description's second word (shader
/// resource and unordered access alike) and in a resource description's
/// first.
const BUFFER: u32 = 1;

/// The format of `view` if it is a typed buffer view.
fn buffer_format(view: &View) -> Option<u32> {
    match view {
        View::Shader(_, Some(desc)) | View::Unordered(_, _, Some(desc)) if desc[1] == BUFFER => {
            Some(desc[0])
        }
        View::Placed(_, resource, desc) if resource[0] == BUFFER && desc[1] == BUFFER => Some(desc[0]),
        _ => None,
    }
    .filter(|&f| f != 0)
}

/// The unsigned integer format with the layout of a 16-bit float or signed
/// integer format of one, two or four channels.
fn unsigned_twin(format: u32) -> Option<u32> {
    match format {
        // R16G16B16A16_FLOAT and _SINT: R16G16B16A16_UINT.
        10 | 14 => Some(12),
        // R16G16_FLOAT and _SINT: R16G16_UINT.
        34 | 38 => Some(36),
        // R16_FLOAT and _SINT: R16_UINT.
        54 | 59 => Some(57),
        _ => None,
    }
}

/// The 16-bit unsigned formats, which carry the integers as they are.
const UNSIGNED: [u32; 3] = [12, 36, 57];

/// `view` as a program that moves halves through it is shown it: a buffer
/// view in a 16-bit float or signed format, in the unsigned format of the
/// same layout (the same elements, every 16-bit pattern read and stored as
/// it is). `None` for every other view.
pub(crate) fn twin(view: &View) -> Option<View> {
    let unsigned = unsigned_twin(buffer_format(view)?)?;
    let mut view = view.clone();
    match &mut view {
        View::Shader(_, Some(desc)) | View::Unordered(_, _, Some(desc)) => desc[0] = unsigned,
        View::Placed(_, _, desc) => desc[0] = unsigned,
        _ => return None,
    }
    Some(view)
}

/// What a half place's view is, counted by [`looked`]: a 16-bit unsigned
/// view (used as it is), a view with an unsigned twin, or another view
/// (none at the place, or not a typed buffer view, or of another format:
/// the integers move unconverted, where the console would convert them).
pub(crate) fn looked(view: Option<&View>) -> Option<View> {
    add(N::Looked, 1);
    let format = view.and_then(buffer_format);
    #[cfg(feature = "diagnostics")]
    FORMATS[format.map_or(0, |f| f.min(255)) as usize].fetch_add(1, Relaxed);
    match format {
        Some(f) if UNSIGNED.contains(&f) => None,
        Some(f) => {
            let twin = view.and_then(twin);
            if twin.is_none() {
                add(N::Unhandled, 1);
                once(f);
            }
            twin
        }
        None => {
            if view.is_some() {
                add(N::Unhandled, 1);
                once(0);
            }
            None
        }
    }
}

/// Said once: a program moves halves through a view the integers do not
/// serve as the console's conversion would (`format` 0: not a typed buffer
/// view).
fn once(format: u32) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::warn!(
            format,
            "16-bit halves: a program moves them as unsigned integers through a view that is no 16-bit float, signed \
             or unsigned buffer view (format 0: not a typed buffer view): they are read and written unconverted, \
             where the console converts them by the view's format"
        );
    });
}

/// A translation that moves halves through table places: said once per
/// program, and counted.
pub(crate) fn translated(hash: &str, stage: &str, host: &vx_shader::emit::HostShader) {
    if host.half_views.is_empty() {
        return;
    }
    add(N::Programs, 1);
    add(N::Places, host.half_views.len() as u64);
    add(N::Accesses, u64::from(host.half_accesses));
    tracing::debug!(
        stage,
        hash,
        places = ?host.half_views,
        accesses = host.half_accesses,
        "16-bit halves: the shader moves them through table views as unsigned integers (places: root parameter, \
         dword)"
    );
}

/// Counts: since the start unless said.
#[derive(Clone, Copy)]
pub(crate) enum N {
    /// Programs translated that name half places, their places, their
    /// accesses lowered as unsigned integers.
    Programs,
    Places,
    Accesses,
    /// Per frame: stage binds of such programs, half places looked at,
    /// unsigned twins made, lists made afresh for them (not kept for other
    /// stages).
    Binds,
    Looked,
    Twins,
    Fresh,
    /// Half places whose view no integer handle serves exactly.
    Unhandled,
}
#[cfg(feature = "diagnostics")]
const COUNTS: usize = 8;
#[cfg(feature = "diagnostics")]
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];

#[inline]
pub(crate) fn add(_n: N, _by: u64) {
    #[cfg(feature = "diagnostics")]
    COUNT[_n as usize].fetch_add(_by, Relaxed);
}

/// Half places looked at, by the format of their view (0: none, or not a
/// typed buffer view; 255: 255 and above), since the start.
#[cfg(feature = "diagnostics")]
static FORMATS: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let at = |n: N| COUNT[n as usize].load(Relaxed);
    let per_frame = |n: N| COUNT[n as usize].swap(0, Relaxed) as f64 / frames.max(1.0);
    let formats: Vec<String> = FORMATS
        .iter()
        .enumerate()
        .filter_map(|(f, n)| {
            let n = n.load(Relaxed);
            (n > 0).then(|| format!("{f}: {n}"))
        })
        .collect();
    tracing::debug!(
        "  halves through 16-bit views: programs naming half places {} ({} places, {} accesses as unsigned integers); \
         per frame: binds {:.1}, places looked at {:.1}, unsigned twins made {:.1}, lists made afresh {:.1}; views at \
         half places by format since the start (0: none or not a typed buffer view): {}; not served exactly {}",
        at(N::Programs),
        at(N::Places),
        at(N::Accesses),
        per_frame(N::Binds),
        per_frame(N::Looked),
        per_frame(N::Twins),
        per_frame(N::Fresh),
        if formats.is_empty() { "none".into() } else { formats.join(", ") },
        at(N::Unhandled),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const SENTINEL: u32 = 0xA5A5_1234;

    fn buffer_shader(format: u32, dimension: u32) -> View {
        let mut desc = [0u32; 10];
        desc[0] = format;
        desc[1] = dimension;
        desc[9] = SENTINEL;
        View::Shader(1, Some(desc))
    }

    #[test]
    fn unsigned_twin_maps_only_the_six_sixteen_bit_formats() {
        let pairs = [(10, 12), (14, 12), (34, 36), (38, 36), (54, 57), (59, 57)];
        for format in 0..=255u32 {
            let expected = pairs
                .iter()
                .find(|&&(from, _)| from == format)
                .map(|&(_, to)| to);
            assert_eq!(unsigned_twin(format), expected, "format {format}");
        }
        assert_eq!(unsigned_twin(0x1000), None);
    }

    #[test]
    fn twin_swaps_the_format_word_of_shader_unordered_and_placed_buffer_views() {
        for (from, to) in [(10, 12), (14, 12), (34, 36), (38, 36), (54, 57), (59, 57)] {
            let shader = twin(&buffer_shader(from, BUFFER)).unwrap();
            match shader {
                View::Shader(r, Some(desc)) => {
                    assert_eq!(r, 1);
                    assert_eq!(desc[0], to);
                    assert_eq!(desc[1], BUFFER);
                    assert_eq!(desc[9], SENTINEL);
                }
                other => panic!("unexpected {other:?}"),
            }

            let mut desc = [0u32; 10];
            desc[0] = from;
            desc[1] = BUFFER;
            desc[9] = SENTINEL;
            let unordered = twin(&View::Unordered(2, 3, Some(desc))).unwrap();
            match unordered {
                View::Unordered(r, c, Some(desc)) => {
                    assert_eq!((r, c), (2, 3));
                    assert_eq!(desc[0], to);
                    assert_eq!(desc[1], BUFFER);
                    assert_eq!(desc[9], SENTINEL);
                }
                other => panic!("unexpected {other:?}"),
            }

            let mut resource = [0u32; 14];
            resource[0] = BUFFER;
            resource[13] = SENTINEL;
            let mut desc = [0u32; 16];
            desc[0] = from;
            desc[1] = BUFFER;
            desc[15] = SENTINEL;
            let placed = twin(&View::Placed(false, resource, desc)).unwrap();
            match placed {
                View::Placed(unordered, resource, desc) => {
                    assert!(!unordered);
                    assert_eq!(resource[0], BUFFER);
                    assert_eq!(resource[13], SENTINEL);
                    assert_eq!(desc[0], to);
                    assert_eq!(desc[1], BUFFER);
                    assert_eq!(desc[15], SENTINEL);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn twin_refuses_non_buffer_missing_desc_unsigned_and_other_formats() {
        assert_eq!(twin(&buffer_shader(12, BUFFER)), None);
        assert_eq!(twin(&buffer_shader(10, 4)), None);
        assert_eq!(twin(&buffer_shader(10, 0)), None);
        assert_eq!(twin(&buffer_shader(0, BUFFER)), None);
        assert_eq!(twin(&buffer_shader(28, BUFFER)), None);
        assert_eq!(twin(&View::Shader(1, None)), None);
        assert_eq!(twin(&View::Unordered(2, 3, None)), None);
        assert_eq!(twin(&View::Constant(0x1000, 64)), None);
        assert_eq!(twin(&View::Sampler([0; 13])), None);
        assert_eq!(twin(&View::ConsoleSampler([0; 27])), None);

        let mut resource = [0u32; 14];
        resource[0] = 4;
        let mut desc = [0u32; 16];
        desc[0] = 10;
        desc[1] = BUFFER;
        assert_eq!(twin(&View::Placed(false, resource, desc)), None);

        resource[0] = BUFFER;
        desc[1] = 4;
        assert_eq!(twin(&View::Placed(false, resource, desc)), None);

        desc[1] = BUFFER;
        desc[0] = 12;
        assert_eq!(twin(&View::Placed(false, resource, desc)), None);
    }

    #[test]
    fn looked_serves_unsigned_views_twins_and_nothing_else() {
        assert_eq!(looked(None), None);
        for format in UNSIGNED {
            assert_eq!(looked(Some(&buffer_shader(format, BUFFER))), None);
        }
        for (from, to) in [(10, 12), (34, 36), (59, 57)] {
            match looked(Some(&buffer_shader(from, BUFFER))) {
                Some(View::Shader(_, Some(desc))) => assert_eq!(desc[0], to),
                other => panic!("unexpected {other:?}"),
            }
        }
        let mut resource = [0u32; 14];
        resource[0] = BUFFER;
        let mut desc = [0u32; 16];
        desc[0] = 14;
        desc[1] = BUFFER;
        match looked(Some(&View::Placed(false, resource, desc))) {
            Some(View::Placed(_, _, desc)) => assert_eq!(desc[0], 12),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(looked(Some(&buffer_shader(28, BUFFER))), None);
        assert_eq!(looked(Some(&buffer_shader(10, 4))), None);
        assert_eq!(looked(Some(&View::Constant(0x1000, 64))), None);
    }
}
