//! The device titles get from device creation, laid out as their inlined
//! code expects: the object header, then device fields. Its table starts
//! like the PC device interface (IUnknown, the object methods, then the
//! device methods in PC order); console additions follow. Methods we have
//! not written log their table offset and fail, so a run shows what to
//! write next.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;

use crate::object::{
    self, E_INVALIDARG, E_NOINTERFACE, E_NOTIMPL, HRESULT, Iid, Object, S_FALSE, S_OK, Table, This,
    guid, guid_text,
};
use crate::{
    descriptor, dxgi, fence, frame, list, pipeline, query, queue, resource, root, signature,
};

/// What D3D returns when none of the requested feature levels is supported.
const UNSUPPORTED: HRESULT = 0x887A_0004_u32 as i32;

/// The device interface id (the same as on PC). Titles also import it as
/// data.
pub static IID: Iid = guid(
    0x189819f1,
    0x1db6,
    0x4b57,
    [0xbe, 0x54, 0x18, 0x21, 0x33, 0x9b, 0x85, 0xf7],
);

/// The levels the device answers to, as on PC: `ID3D12Device1` to
/// `ID3D12Device8`, and `ID3D12Device11`, which the title creates
/// its device as. Each level's table is the one before plus its methods.
const LEVEL_IIDS: [Iid; 9] = [
    guid(
        0x77acce80,
        0x638e,
        0x4e65,
        [0x88, 0x95, 0xc1, 0xf2, 0x33, 0x86, 0x86, 0x3e],
    ),
    guid(
        0x30baa41e,
        0xb15b,
        0x475c,
        [0xa0, 0xbb, 0x1a, 0xf5, 0xc5, 0xb6, 0x43, 0x28],
    ),
    guid(
        0x81dadc15,
        0x2bad,
        0x4392,
        [0x93, 0xc5, 0x10, 0x13, 0x45, 0xc4, 0xaa, 0x98],
    ),
    guid(
        0xe865df17,
        0xa9ee,
        0x46f9,
        [0xa4, 0x63, 0x30, 0x98, 0x31, 0x5a, 0xa2, 0xe5],
    ),
    guid(
        0x8b4f173b,
        0x2fea,
        0x4b80,
        [0x8f, 0x58, 0x43, 0x07, 0x19, 0x1a, 0xb9, 0x5d],
    ),
    guid(
        0xc70b221b,
        0x40e4,
        0x4a17,
        [0x89, 0xaf, 0x02, 0x5a, 0x07, 0x27, 0xa6, 0xdc],
    ),
    guid(
        0x5c014b53,
        0x68a1,
        0x4b9b,
        [0x8b, 0xd1, 0xdd, 0x60, 0x46, 0xb9, 0x35, 0x8b],
    ),
    guid(
        0x728f1fa2,
        0xea11,
        0x4a9f,
        [0x9b, 0x52, 0x9b, 0x42, 0xa4, 0x84, 0xd5, 0xc9],
    ),
    guid(
        0x5405c344,
        0xd457,
        0x444e,
        [0xb4, 0xdd, 0x23, 0x66, 0xe4, 0x5a, 0xee, 0x39],
    ),
];

/// Whether `iid` names the device: its first interface or a newer level.
pub(crate) fn is_device(iid: *const Iid) -> bool {
    object::is(iid, &[IID]) || object::is(iid, &LEVEL_IIDS)
}

/// The interface version these layouts were checked against (2.4). Both
/// Minecraft (March 2022) and the title (April 2026) pass it.
pub const CHECKED_VERSION: u32 = 0x0002_0004;

/// Feature level 12_2, what the console hardware supports.
const HIGHEST_FEATURE_LEVEL: u32 = 0xc200;

#[repr(C)]
pub struct Device {
    object: Object,
    /// GPU address of a null constant buffer; none yet.
    null_constant_buffer: u64,
    /// Byte 0 non-zero: calls the title would otherwise inline come to the
    /// table. The rest is reserved.
    out_of_line: [u32; 16],
}
const _: () = assert!(size_of::<Device>() == 0x58);

/// One device per process, as on the console.
pub(crate) static DEVICE: Device = Device {
    object: Object::new(&FUNCTIONS),
    null_constant_buffer: 0,
    out_of_line: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
};

pub(crate) fn device() -> This {
    (&raw const DEVICE).cast()
}

/// Device creation: `(adapter, parameters, iid, out)`. The parameters start
/// with the interface version; the rest (ring and scratch sizes, features
/// to leave out) does not matter to us yet.
pub extern "system" fn create(
    _adapter: *const c_void,
    parameters: *const u32,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if parameters.is_null() || iid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes its parameters and an id.
    let (version, iid) = unsafe { (parameters.read(), &*iid) };
    tracing::info!(version = format_args!("{version:#x}"), "device: D3D12.X device made");
    if version != CHECKED_VERSION {
        tracing::warn!(
            version = format_args!("{version:#x}"),
            "device: its layouts were checked against version {CHECKED_VERSION:#x} only"
        );
    }
    if !is_device(iid) {
        tracing::warn!(iid = %guid_text(iid), "device: asked for as an unknown interface; refused");
        return E_NOINTERFACE;
    }
    if out.is_null() {
        return S_FALSE;
    }
    if *iid == LEVEL_IIDS[8] {
        NEWER.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    object::answer(object::DEVICE, iid, Some(device()), out)
}

/// Set when the title creates the device as `ID3D12Device11`. Its lists and
/// queues then have the newer layouts (two more methods each; see
/// `list` and `queue`), although the interface version stays 2.4.
/// shortcut: the creation interface is the only sign of the newer layouts
/// we have (the title, April 2026, versus Minecraft, March 2022);
/// look for a better one if a title breaks the rule.
static NEWER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn newer() -> bool {
    NEWER.load(std::sync::atomic::Ordering::Relaxed)
}

/// The device, or its DXGI side.
extern "system" fn query_interface(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = if is_device(iid) {
        Some(this)
    } else if object::is(iid, &dxgi::DEVICE_IIDS) {
        Some(dxgi::device())
    } else {
        None
    };
    object::answer(object::DEVICE, iid, found, out)
}

/// What `D3D12ConfigureVirtualMemoryX` takes and fills in.
#[repr(C)]
pub struct VirtualMemory {
    flags: u32,
    /// GPU page table size in 4 MiB pages.
    page_table_pages: u32,
    /// Memory kept across title processes for the frame buffer.
    preserved_bytes: u32,
    /// Out: the range graphics addresses fall in.
    lowest: u64,
    highest: u64,
}
const _: () = assert!(size_of::<VirtualMemory>() == 0x20);

/// `d3d12_xs!D3D12ConfigureVirtualMemoryX`, called before any graphics
/// allocation. The inputs size console structures we do not have; the
/// range out is all of user space, since GPU addresses are CPU addresses.
pub extern "system" fn configure_virtual_memory(config: *mut VirtualMemory) -> HRESULT {
    // SAFETY: the title passes its configuration (null is tolerated).
    let Some(config) = (unsafe { config.as_mut() }) else {
        return E_INVALIDARG;
    };
    tracing::debug!(
        flags = config.flags,
        page_table_pages = config.page_table_pages,
        preserved_bytes = config.preserved_bytes,
        "device: the title's graphics virtual memory configuration"
    );
    (config.lowest, config.highest) = user_space();
    S_OK
}

fn user_space() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    // SAFETY: plain data, filled in by the call.
    let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer.
    unsafe { GetSystemInfo(&mut info) };
    (
        info.lpMinimumApplicationAddress as u64,
        info.lpMaximumApplicationAddress as u64,
    )
}

extern "system" fn node_count(_: This) -> u32 {
    1
}

/// Feature query 2: the highest of the requested feature levels we support.
#[repr(C)]
struct FeatureLevels {
    count: u32,
    requested: *const u32,
    highest: u32,
}

/// Feature query 0, what an RDNA 2 GPU reports. The console's layout has
/// one field more than PC's (index 11).
const OPTIONS: [u32; 16] = [
    1,  // double-precision shader operations
    1,  // output-merger logic operations
    2,  // minimum precision: 16-bit
    3,  // tiled resources tier
    3,  // resource binding tier
    1,  // stencil reference from pixel shaders
    1,  // typed UAV loads of more formats
    1,  // rasterizer-ordered views
    3,  // conservative rasterization tier
    40, // GPU address bits per resource
    0,  // 64 KiB standard swizzle
    0,  // console-only field
    0,  // cross-node sharing tier
    0,  // cross-adapter row-major textures
    1,  // viewport and render target index from any stage
    2,  // resource heap tier
];

extern "system" fn check_feature_support(
    _: This,
    feature: u32,
    data: *mut c_void,
    size: u32,
) -> HRESULT {
    const OPTIONS_QUERY: u32 = 0;
    const ARCHITECTURE: u32 = 1;
    const FEATURE_LEVELS: u32 = 2;
    const FORMAT_SUPPORT: u32 = 3;
    const MULTISAMPLE: u32 = 4;
    let expected = match feature {
        OPTIONS_QUERY => size_of_val(&OPTIONS),
        ARCHITECTURE => 16,
        FEATURE_LEVELS => size_of::<FeatureLevels>(),
        FORMAT_SUPPORT => 12,
        MULTISAMPLE => 16,
        _ => {
            tracing::warn!(feature, size, "device: a feature query not implemented; refused");
            return E_NOTIMPL;
        }
    };
    if data.is_null() || size as usize != expected {
        return E_INVALIDARG;
    }
    match feature {
        OPTIONS_QUERY => {
            // SAFETY: checked size and non-null.
            unsafe { data.cast::<[u32; 16]>().write_unaligned(OPTIONS) };
            S_OK
        }
        ARCHITECTURE => {
            // SAFETY: checked size and non-null.
            let a = unsafe { &mut *data.cast::<[u32; 4]>() };
            if a[0] != 0 {
                return E_INVALIDARG; // one node only
            }
            // Not tile-based; unified, cache-coherent memory.
            a[1..].copy_from_slice(&[0, 1, 1]);
            S_OK
        }
        FORMAT_SUPPORT => {
            // SAFETY: checked size and non-null.
            let q = unsafe { &mut *data.cast::<[u32; 3]>() };
            // shortcut: every use of every format; answer from the host
            // device once there is one.
            q[1] = 0x7fff_ffff;
            q[2] = 0xffff;
            S_OK
        }
        MULTISAMPLE => {
            // SAFETY: checked size and non-null.
            let q = unsafe { &mut *data.cast::<[u32; 4]>() };
            // Format, sample count, flags in; one quality level out for the
            // counts the hardware has.
            q[3] = u32::from(matches!(q[1], 1 | 2 | 4 | 8));
            S_OK
        }
        _ => feature_levels(data),
    }
}

fn feature_levels(data: *mut c_void) -> HRESULT {
    // SAFETY: the caller checked size and non-null.
    let query = unsafe { &mut *data.cast::<FeatureLevels>() };
    if query.requested.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes `count` levels.
    let requested = unsafe { std::slice::from_raw_parts(query.requested, query.count as usize) };
    match requested
        .iter()
        .copied()
        .filter(|&l| l <= HIGHEST_FEATURE_LEVEL)
        .max()
    {
        Some(level) => {
            query.highest = level;
            S_OK
        }
        None => UNSUPPORTED,
    }
}

/// Device methods 0x1c8 and 0x218 (`SLOT`): the title's fast path into its
/// precompiled pipeline library, tried in one burst at the shader load.
/// Both fail here with `out` null, and for each pipeline the title falls
/// back to a creation method the layer implements.
extern "system" fn unknown_pipeline<const SLOT: usize>(
    _: This,
    _desc: *const u8,
    _iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if !out.is_null() {
        // SAFETY: the title's out pointer (a local of its own).
        unsafe { *out = std::ptr::null() };
    }
    E_NOTIMPL
}

/// IUnknown 3, object methods 4, device methods 76 (0x18-0x290), then the
/// methods `ID3D12Device1` to `ID3D12Device8` add, in order: 3, 1, 3, 6, 9,
/// 1, 2, 9 (0x298-0x3a0, the console's own among them), then those of
/// `ID3D12Device9` to `ID3D12Device11`, whose console layout is unknown.
/// Every slot exists so that a call to one we have not written logs it.
static FUNCTIONS: Table<160> = {
    let mut f = object::d3d12_object(object::missing_table::<{ object::DEVICE }, 160>());
    f[0] = query_interface as *const (); // 0x00
    f[7] = node_count as *const (); // 0x38
    f[8] = queue::create as *const (); // 0x40
    f[9] = list::create_allocator as *const (); // 0x48
    f[12] = list::create_list as *const (); // 0x60
    f[10] = pipeline::create_graphics as *const (); // 0x50
    f[11] = pipeline::create_compute as *const (); // 0x58
    f[13] = check_feature_support as *const (); // 0x68
    f[14] = descriptor::create_heap as *const (); // 0x70
    f[15] = descriptor::increment_size as *const (); // 0x78
    f[16] = root::create as *const (); // 0x80
    f[17] = descriptor::create_cbv as *const (); // 0x88
    f[18] = descriptor::create_srv as *const (); // 0x90
    f[19] = descriptor::create_uav as *const (); // 0x98
    f[20] = descriptor::create_rtv as *const (); // 0xa0
    f[21] = descriptor::create_dsv as *const (); // 0xa8
    f[22] = descriptor::create_sampler as *const (); // 0xb0
    f[23] = descriptor::copy as *const (); // 0xb8
    f[24] = descriptor::copy_simple as *const (); // 0xc0
    f[25] = resource::allocation_info as *const (); // 0xc8
    f[26] = resource::custom_heap_properties as *const (); // 0xd0
    f[27] = resource::create_committed as *const (); // 0xd8
    f[28] = resource::create_heap as *const (); // 0xe0
    f[29] = resource::create_placed as *const (); // 0xe8
    f[36] = fence::create as *const (); // 0x120
    f[38] = resource::copyable_footprints as *const (); // 0x130
    f[39] = query::create as *const (); // 0x138
    f[41] = signature::create as *const (); // 0x148
    f[48] = queue::create_x as *const (); // 0x180
    f[57] = unknown_pipeline::<0x1c8> as *const (); // 0x1c8
    f[61] = descriptor::create_sampler_x as *const (); // 0x1e8
    f[62] = pipeline::create_compute_x as *const (); // 0x1f0
    f[67] = unknown_pipeline::<0x218> as *const (); // 0x218
    f[69] = object::ignore as *const (); // 0x228 debug error filter
    f[70] = descriptor::create_placed_srv as *const (); // 0x230
    f[71] = descriptor::create_placed_uav as *const (); // 0x238
    f[73] = list::create_list_x as *const (); // 0x248
    // 0x250 `RegisterPagePoolX` and 0x258 its unregistering: the title's
    // streaming pager calls them, and it does not run (`crate::pager`); a
    // call is said by the slot's report.
    // CreateCommittedResourceX: its description is PC's plus DCC options,
    // which we have no use for (the AMD upscaler's, on Series S).
    f[76] = resource::create_committed as *const (); // 0x260
    f[78] = frame::set_interval as *const (); // 0x270
    f[79] = frame::schedule as *const (); // 0x278
    f[80] = frame::wait as *const (); // 0x280
    f[81] = frame::statistics as *const (); // 0x288
    f[86] = pipeline::create_stream as *const (); // 0x2b0
    f[108] = resource::allocation_info2 as *const (); // 0x360
    f[127] = resource::create_committed3 as *const (); // 0x3f8
    f[133] = resource::create_at_address as *const (); // 0x428
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;

    fn as_this(object: &'static Object) -> This {
        object as *const Object
    }

    fn sentinel() -> This {
        0x1234 as This
    }

    #[test]
    fn device_ids_layout_and_table() {
        assert_eq!(guid_text(&IID), "189819f1-1db6-4b57-be54-1821339b85f7");
        assert_eq!(LEVEL_IIDS.len(), 9);
        assert_eq!(
            guid_text(&LEVEL_IIDS[0]),
            "77acce80-638e-4e65-8895-c1f23386863e"
        );
        assert_eq!(
            guid_text(&LEVEL_IIDS[4]),
            "8b4f173b-2fea-4b80-8f58-4307191ab95d"
        );
        assert_eq!(
            guid_text(&LEVEL_IIDS[8]),
            "5405c344-d457-444e-b4dd-2366e45aee39"
        );
        let mut all = vec![&IID];
        all.extend(LEVEL_IIDS.iter());
        for (i, a) in all.iter().enumerate() {
            for b in all.iter().skip(i + 1) {
                assert_ne!(a, b, "two device ids are equal: {}", guid_text(a));
            }
        }
        assert!(is_device(&IID));
        for level in &LEVEL_IIDS {
            assert!(is_device(level));
        }
        assert!(!is_device(&[0xAA; 16]));
        assert!(!is_device(std::ptr::null()));
        // An adapter's id is not a device's.
        assert!(!is_device(&crate::dxgi::DEVICE_IIDS[0]));

        assert_eq!(size_of::<Device>(), 0x58);
        assert_eq!(size_of::<VirtualMemory>(), 0x20);
        assert_eq!(CHECKED_VERSION, 0x0002_0004);
        assert_eq!(HIGHEST_FEATURE_LEVEL, 0xc200);
        assert!(std::ptr::eq(
            device(),
            (&raw const DEVICE).cast::<Object>() as This
        ));
        assert_eq!(DEVICE.null_constant_buffer, 0);
        assert_eq!(DEVICE.out_of_line[0], 1);
        assert!(DEVICE.out_of_line[1..].iter().all(|&w| w == 0));
        assert!(std::ptr::eq(DEVICE.object.table(), FUNCTIONS.0.as_ptr()));
        assert_eq!(FUNCTIONS.0.len(), 160);
        assert!(
            FUNCTIONS.0.iter().all(|f| !f.is_null()),
            "every slot has a function"
        );

        let slot = |i: usize| FUNCTIONS.0[i];
        assert!(std::ptr::eq(slot(0), query_interface as *const ()));
        assert!(std::ptr::eq(slot(7), node_count as *const ()));
        assert!(std::ptr::eq(slot(8), crate::queue::create as *const ()));
        assert!(std::ptr::eq(
            slot(9),
            crate::list::create_allocator as *const ()
        ));
        assert!(std::ptr::eq(
            slot(10),
            crate::pipeline::create_graphics as *const ()
        ));
        assert!(std::ptr::eq(
            slot(11),
            crate::pipeline::create_compute as *const ()
        ));
        assert!(std::ptr::eq(
            slot(12),
            crate::list::create_list as *const ()
        ));
        assert!(std::ptr::eq(slot(13), check_feature_support as *const ()));
        assert!(std::ptr::eq(
            slot(14),
            crate::descriptor::create_heap as *const ()
        ));
        assert!(std::ptr::eq(
            slot(15),
            crate::descriptor::increment_size as *const ()
        ));
        assert!(std::ptr::eq(slot(16), crate::root::create as *const ()));
        assert!(std::ptr::eq(
            slot(27),
            crate::resource::create_committed as *const ()
        ));
        assert!(std::ptr::eq(slot(36), crate::fence::create as *const ()));
        assert!(std::ptr::eq(slot(39), crate::query::create as *const ()));
        assert!(std::ptr::eq(
            slot(41),
            crate::signature::create as *const ()
        ));
        assert!(std::ptr::eq(slot(48), crate::queue::create_x as *const ()));
        assert!(std::ptr::eq(
            slot(57),
            unknown_pipeline::<0x1c8> as *const ()
        ));
        assert!(std::ptr::eq(
            slot(67),
            unknown_pipeline::<0x218> as *const ()
        ));
        assert!(std::ptr::eq(slot(69), object::ignore as *const ()));
        assert!(std::ptr::eq(
            slot(73),
            crate::list::create_list_x as *const ()
        ));
        assert!(std::ptr::eq(
            slot(76),
            crate::resource::create_committed as *const ()
        ));
        assert!(std::ptr::eq(
            slot(78),
            crate::frame::set_interval as *const ()
        ));
        assert!(std::ptr::eq(
            slot(86),
            crate::pipeline::create_stream as *const ()
        ));
        assert!(std::ptr::eq(
            slot(108),
            crate::resource::allocation_info2 as *const ()
        ));
        assert!(std::ptr::eq(
            slot(127),
            crate::resource::create_committed3 as *const ()
        ));
        assert!(std::ptr::eq(
            slot(133),
            crate::resource::create_at_address as *const ()
        ));
        assert!(
            !std::ptr::eq(slot(57), slot(67)),
            "the two pipeline slots are distinct"
        );
    }

    #[test]
    fn create_validates_parameters_and_interface() {
        let version = CHECKED_VERSION;
        let unknown: Iid = [0xAA; 16];
        let mut out = sentinel();

        assert_eq!(
            create(std::ptr::null(), std::ptr::null(), &IID, &mut out),
            E_INVALIDARG
        );
        assert_eq!(
            create(std::ptr::null(), &version, std::ptr::null(), &mut out),
            E_INVALIDARG
        );
        assert_eq!(
            create(std::ptr::null(), &version, &unknown, &mut out),
            E_NOINTERFACE
        );
        assert!(
            std::ptr::eq(out, sentinel()),
            "a refused creation writes nothing"
        );
        // An unknown interface is refused even when out is null.
        assert_eq!(
            create(std::ptr::null(), &version, &unknown, std::ptr::null_mut()),
            E_NOINTERFACE
        );
        // A known interface with null out only asks whether creation would succeed.
        assert_eq!(
            create(std::ptr::null(), &version, &IID, std::ptr::null_mut()),
            S_FALSE
        );
        // A version other than the checked one still creates the device.
        let other = 0x0001_0000u32;
        assert_eq!(create(std::ptr::null(), &other, &IID, &mut out), S_OK);
        assert!(std::ptr::eq(out, device()));

        for iid in std::iter::once(&IID).chain(&LEVEL_IIDS[..8]) {
            let mut out = sentinel();
            assert_eq!(
                create(std::ptr::null(), &version, iid, &mut out),
                S_OK,
                "{}",
                guid_text(iid)
            );
            assert!(std::ptr::eq(out, device()));
        }
        // The newest level (LEVEL_IIDS[8]) flips the process-wide NEWER flag, so it is left alone.
        assert!(
            !newer(),
            "no test may have created the device as the newest level"
        );
    }

    #[test]
    fn query_interface_answers_device_and_dxgi() {
        let this = device();
        let mut out = sentinel();
        assert_eq!(query_interface(this, &IID, &mut out), S_OK);
        assert!(std::ptr::eq(out, this), "a device id answers with this");
        assert_eq!(query_interface(this, &LEVEL_IIDS[3], &mut out), S_OK);
        assert!(std::ptr::eq(out, this));
        assert_eq!(
            query_interface(this, &crate::dxgi::DEVICE_IIDS[0], &mut out),
            S_OK
        );
        assert!(
            std::ptr::eq(out, crate::dxgi::device()),
            "a DXGI device id answers with the DXGI side"
        );
        assert_eq!(
            query_interface(this, &crate::dxgi::DEVICE_IIDS[2], &mut out),
            S_OK
        );
        assert!(std::ptr::eq(out, crate::dxgi::device()));

        let unknown: Iid = [0xBB; 16];
        assert_eq!(query_interface(this, &unknown, &mut out), E_NOINTERFACE);
        assert!(out.is_null());
        assert_eq!(
            query_interface(this, std::ptr::null(), &mut out),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            query_interface(this, &IID, std::ptr::null_mut()),
            crate::object::E_POINTER
        );
        // The adapter's id is neither the device's nor the DXGI device's.
        assert_eq!(
            query_interface(this, &crate::dxgi::DEVICE_IIDS[0], &mut out),
            S_OK
        );
        assert!(!std::ptr::eq(out, this));
    }

    #[test]
    fn configure_virtual_memory_reports_user_space() {
        assert_eq!(configure_virtual_memory(std::ptr::null_mut()), E_INVALIDARG);
        let mut config = VirtualMemory {
            flags: 7,
            page_table_pages: 3,
            preserved_bytes: 9,
            lowest: 1,
            highest: 2,
        };
        assert_eq!(configure_virtual_memory(&mut config), S_OK);
        assert_eq!(
            (
                config.flags,
                config.page_table_pages,
                config.preserved_bytes
            ),
            (7, 3, 9)
        );
        let (low, high) = user_space();
        assert_eq!((config.lowest, config.highest), (low, high));
        assert!(low < high, "user space is a non-empty range");
        assert_ne!((config.lowest, config.highest), (1, 2));
    }

    #[test]
    fn node_count_is_one() {
        assert_eq!(node_count(device()), 1);
        assert_eq!(node_count(std::ptr::null()), 1);
    }

    #[test]
    fn check_feature_support_answers_each_query() {
        let this = device();
        let unknown_feature = 9u32;
        assert_eq!(
            check_feature_support(this, unknown_feature, std::ptr::null_mut(), 0),
            E_NOTIMPL
        );

        // Options query (0): 16 dwords, unaligned tolerated.
        let mut options = [0xDEADu32; 16];
        let data: *mut std::ffi::c_void = (&mut options as *mut [u32; 16]).cast();
        assert_eq!(
            check_feature_support(this, 0, std::ptr::null_mut(), 64),
            E_INVALIDARG
        );
        assert_eq!(check_feature_support(this, 0, data, 63), E_INVALIDARG);
        assert_eq!(check_feature_support(this, 0, data, 68), E_INVALIDARG);
        assert_eq!(check_feature_support(this, 0, data, 64), S_OK);
        assert_eq!(options, OPTIONS);
        assert_eq!(OPTIONS, [1, 1, 2, 3, 3, 1, 1, 1, 3, 40, 0, 0, 0, 0, 1, 2]);
        let mut bytes = [0u8; 68];
        let unaligned: *mut std::ffi::c_void = unsafe { bytes.as_mut_ptr().add(1) }.cast();
        assert_eq!(check_feature_support(this, 0, unaligned, 64), S_OK);
        let written = unsafe { (unaligned.cast::<u32>()).read_unaligned() };
        assert_eq!(written, OPTIONS[0], "an unaligned out buffer is written");

        // Architecture (1): one node, not tile-based, unified cache-coherent memory.
        let mut arch = [0u32, 9, 9, 9];
        let data: *mut std::ffi::c_void = (&mut arch as *mut [u32; 4]).cast();
        assert_eq!(check_feature_support(this, 1, data, 12), E_INVALIDARG);
        assert_eq!(check_feature_support(this, 1, data, 16), S_OK);
        assert_eq!(arch, [0, 0, 1, 1]);
        let mut two_nodes = [1u32, 9, 9, 9];
        let data: *mut std::ffi::c_void = (&mut two_nodes as *mut [u32; 4]).cast();
        assert_eq!(check_feature_support(this, 1, data, 16), E_INVALIDARG);
        assert_eq!(
            two_nodes,
            [1, 9, 9, 9],
            "a refused architecture query writes nothing"
        );

        // Feature levels (2): the highest requested level we support, or unsupported.
        let size = size_of::<FeatureLevels>() as u32;
        let mut fl = FeatureLevels {
            count: 0,
            requested: std::ptr::null(),
            highest: 0x5555,
        };
        assert_eq!(
            check_feature_support(this, 2, std::ptr::null_mut(), size),
            E_INVALIDARG
        );
        let data: *mut std::ffi::c_void = (&mut fl as *mut FeatureLevels).cast();
        assert_eq!(check_feature_support(this, 2, data, size - 4), E_INVALIDARG);
        assert_eq!(check_feature_support(this, 2, data, size), E_INVALIDARG);
        assert_eq!(fl.highest, 0x5555);
        let requested = [0xc100u32, 0xc200, 0xc300];
        fl = FeatureLevels {
            count: 3,
            requested: requested.as_ptr(),
            highest: 0,
        };
        let data: *mut std::ffi::c_void = (&mut fl as *mut FeatureLevels).cast();
        assert_eq!(check_feature_support(this, 2, data, size), S_OK);
        assert_eq!(fl.highest, 0xc200);
        let requested = [0xc201u32, 0xc300];
        fl = FeatureLevels {
            count: 2,
            requested: requested.as_ptr(),
            highest: 0x5555,
        };
        assert_eq!(feature_levels(data), UNSUPPORTED);
        assert_eq!(fl.highest, 0x5555);
        assert_eq!(feature_levels(data), UNSUPPORTED);
        let requested = [0xb000u32, 0xc000];
        fl = FeatureLevels {
            count: 2,
            requested: requested.as_ptr(),
            highest: 0,
        };
        assert_eq!(feature_levels(data), S_OK);
        assert_eq!(fl.highest, 0xc000);

        // Format support (3): every use of every format.
        let mut fmt = [0xDEADu32, 0, 0];
        let data: *mut std::ffi::c_void = (&mut fmt as *mut [u32; 3]).cast();
        assert_eq!(check_feature_support(this, 3, data, 8), E_INVALIDARG);
        assert_eq!(check_feature_support(this, 3, data, 12), S_OK);
        assert_eq!(fmt, [0xDEAD, 0x7fff_ffff, 0xffff]);

        // Multisample (4): one quality level for the counts the hardware has.
        for (count, expected) in [
            (0u32, 0u32),
            (1, 1),
            (2, 1),
            (3, 0),
            (4, 1),
            (8, 1),
            (16, 0),
        ] {
            let mut ms = [0xDEADu32, count, 0x55, 0x5555];
            let data: *mut std::ffi::c_void = (&mut ms as *mut [u32; 4]).cast();
            assert_eq!(check_feature_support(this, 4, data, 12), E_INVALIDARG);
            assert_eq!(check_feature_support(this, 4, data, 16), S_OK);
            assert_eq!(ms, [0xDEAD, count, 0x55, expected], "sample count {count}");
        }
    }

    #[test]
    fn unknown_pipeline_fails_with_not_implemented() {
        let this = device();
        let mut out = sentinel();
        assert_eq!(
            unknown_pipeline::<0x1c8>(this, std::ptr::null(), std::ptr::null(), &mut out),
            E_NOTIMPL
        );
        assert!(out.is_null(), "a failed pipeline creation clears out");
        out = sentinel();
        assert_eq!(
            unknown_pipeline::<0x218>(this, std::ptr::null(), std::ptr::null(), &mut out),
            E_NOTIMPL
        );
        assert!(out.is_null());
        // A null out is tolerated.
        assert_eq!(
            unknown_pipeline::<0x1c8>(
                this,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut()
            ),
            E_NOTIMPL
        );
        assert_eq!(
            unknown_pipeline::<0x218>(
                this,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut()
            ),
            E_NOTIMPL
        );
    }
}
