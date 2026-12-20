//! Diagnostics: the peds' sun-tan textures as a run shows them.
//!
//! The title keeps a pool of two 256x256 R10G10B10A2 textures with
//! unordered access, created with no contents.
//! A ped that takes one has it cleared by one compute pass
//! (later passes update it), and the ped's skin draws read it; a ped with
//! none reads a fallback texture. A texture read before any pass wrote it
//! shows whatever the host made it with.
//!
//! Counted here per such texture: draws that read it and commands that
//! write it through unordered access, per frame; when each began (by
//! frame, to set beside saved frames); reads before any write.

use std::collections::HashMap;
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
};

#[derive(Default)]
struct Seen {
    /// Since the last line.
    reads: u64,
    writes: u64,
    /// Since the texture was first seen.
    all_reads: u64,
    all_writes: u64,
    unwritten_reads: u64,
    first_read: Option<u64>,
    first_write: Option<u64>,
    last_read: u64,
    last_write: u64,
}

static SEEN: Mutex<Option<HashMap<usize, Seen>>> = Mutex::new(None);

/// A stretch of frames with no read (or no write) after which the next one
/// is logged as beginning again.
const GAP: u64 = 16;

/// Whether `desc` is a sun-tan texture's: 256x256, one mip, a 10:10:10:2
/// format (typeless, unorm or uint), unordered access allowed.
fn is(desc: &D3D12_RESOURCE_DESC) -> bool {
    desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.Width == 256
        && desc.Height == 256
        && desc.MipLevels == 1
        && (23..=25).contains(&desc.Format.0)
        && desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0 != 0
}

fn with(resource: usize, desc: &D3D12_RESOURCE_DESC, f: impl FnOnce(&mut Seen, u64)) {
    if !is(desc) {
        return;
    }
    let frame = crate::frame::current();
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    f(seen.get_or_insert_with(HashMap::new).entry(resource).or_default(), frame);
}

/// A draw or dispatch reads texture `resource` (the title's object) through
/// a shader resource view.
pub(crate) fn read(resource: usize, desc: &D3D12_RESOURCE_DESC) {
    with(resource, desc, |s, frame| {
        if s.first_read.is_none() || frame > s.last_read + GAP {
            tracing::debug!(
                texture = format_args!("{resource:#x}"),
                frame,
                frames_since_last_read = s.first_read.map(|_| frame - s.last_read),
                writes_so_far = s.all_writes,
                last_write_frame = s.first_write.map(|_| s.last_write),
                "sun-tan texture: read begins"
            );
        }
        if s.all_writes == 0 {
            s.unwritten_reads += 1;
        }
        s.first_read.get_or_insert(frame);
        s.last_read = frame;
        s.reads += 1;
        s.all_reads += 1;
    });
}

/// A command writes texture `resource` through an unordered access view.
pub(crate) fn written(resource: usize, desc: &D3D12_RESOURCE_DESC) {
    with(resource, desc, |s, frame| {
        if s.first_write.is_none() || frame > s.last_write + GAP {
            tracing::debug!(
                texture = format_args!("{resource:#x}"),
                frame,
                frames_since_last_write = s.first_write.map(|_| frame - s.last_write),
                reads_so_far = s.all_reads,
                reads_before_any_write = s.unwritten_reads,
                "sun-tan texture: writes begin"
            );
        }
        s.first_write.get_or_insert(frame);
        s.last_write = frame;
        s.writes += 1;
        s.all_writes += 1;
    });
}

/// The lines, per frame: one per texture seen.
pub(crate) fn line(frames: f64) {
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(seen) = seen.as_mut() else {
        return;
    };
    for (resource, s) in seen.iter_mut() {
        tracing::debug!(
            "  sun-tan texture {resource:#x} per frame: read by {:.1} draws, written by {:.2} commands; since it was first seen {} reads and {} writes, {} \
             reads before any write; first read at frame {:?}, first write at frame {:?}, last write at frame {}",
            std::mem::take(&mut s.reads) as f64 / frames,
            std::mem::take(&mut s.writes) as f64 / frames,
            s.all_reads,
            s.all_writes,
            s.unwritten_reads,
            s.first_read,
            s.first_write,
            s.last_write,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_TEXTURE_LAYOUT_UNKNOWN,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_SAMPLE_DESC,
    };

    static LOCK: Mutex<()> = Mutex::new(());

    fn tan() -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 256,
            Height: 256,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R10G10B10A2_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        }
    }

    fn reset() {
        *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    #[test]
    fn is_accepts_only_256_tan_textures_with_unordered_access() {
        assert!(is(&tan()));
        for f in 21..=27 {
            let mut d = tan();
            d.Format.0 = f;
            assert_eq!(is(&d), (23..=25).contains(&f), "format {f}");
        }
        let mut d = tan();
        d.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
        assert!(!is(&d));
        for (width, height, mips) in [
            (255, 256, 1),
            (257, 256, 1),
            (256, 255, 1),
            (256, 257, 1),
            (256, 256, 0),
            (256, 256, 2),
        ] {
            let mut d = tan();
            d.Width = width;
            d.Height = height;
            d.MipLevels = mips;
            assert!(!is(&d), "width={width} height={height} mips={mips}");
        }
        for dimension in [
            D3D12_RESOURCE_DIMENSION_BUFFER,
            D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        ] {
            assert!(!is(&D3D12_RESOURCE_DESC {
                Dimension: dimension,
                ..tan()
            }));
        }
        let mut d = tan();
        d.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        assert!(!is(&d));
        d.Flags.0 |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0;
        assert!(is(&d));
    }

    #[test]
    fn read_and_written_count_totals_and_line_keeps_them() {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        reset();
        line(1.0);
        let d = tan();
        let frame = crate::frame::current();
        read(0x1000, &d);
        read(0x1000, &d);
        {
            let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let s = seen.as_ref().and_then(|m| m.get(&0x1000)).expect("seen");
            assert_eq!((s.reads, s.writes, s.all_reads, s.all_writes), (2, 0, 2, 0));
            assert_eq!(s.unwritten_reads, 2);
            assert_eq!(s.first_read, Some(frame));
            assert_eq!(s.last_read, frame);
            assert_eq!(s.first_write, None);
            assert_eq!(s.last_write, 0);
        }
        written(0x1000, &d);
        written(0x1000, &d);
        read(0x1000, &d);
        {
            let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let s = seen.as_ref().and_then(|m| m.get(&0x1000)).expect("seen");
            assert_eq!((s.reads, s.writes, s.all_reads, s.all_writes), (3, 2, 3, 2));
            assert_eq!(s.unwritten_reads, 2);
            assert_eq!((s.first_read, s.last_read), (Some(frame), frame));
            assert_eq!((s.first_write, s.last_write), (Some(frame), frame));
        }
        // A description that is not a sun-tan texture is ignored entirely.
        let mut small = tan();
        small.Width = 128;
        read(0x2000, &small);
        written(0x2000, &small);
        // Another texture has its own entry and its first read is before a write.
        read(0x3000, &d);
        {
            let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let map = seen.as_ref().expect("map");
            assert!(!map.contains_key(&0x2000));
            let other = map.get(&0x3000).expect("second texture");
            assert_eq!(
                (other.reads, other.all_reads, other.unwritten_reads),
                (1, 1, 1)
            );
            assert_eq!((other.all_writes, other.first_write), (0, None));
        }
        // Without a debug-enabled tracing subscriber `line`'s event fields are not
        // evaluated, so its per-period reset is not observable here; the totals,
        // starts and entries stay intact and it does not panic.
        line(2.0);
        {
            let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let map = seen.as_ref().expect("map");
            let first = map.get(&0x1000).expect("seen");
            assert_eq!(
                (first.all_reads, first.all_writes, first.unwritten_reads),
                (3, 2, 2)
            );
            assert_eq!((first.first_read, first.last_read), (Some(frame), frame));
            assert_eq!((first.first_write, first.last_write), (Some(frame), frame));
            let other = map.get(&0x3000).expect("second texture");
            assert_eq!((other.all_reads, other.writes), (1, 0));
        }
        reset();
    }
}
