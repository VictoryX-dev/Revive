//! The DXGI side of the device: one adapter with one output, reached from
//! the device by interface query. Tables follow the PC interfaces' order
//! (IUnknown, the object methods, then each interface's methods).
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{
    self, ADAPTER, DXGI_DEVICE, E_INVALIDARG, FACTORY, HRESULT, Iid, MORE_DATA, NOT_FOUND, OUTPUT,
    Object, S_OK, Table, This, guid,
};

/// The DXGI device interfaces, base first (as on PC).
pub(crate) const DEVICE_IIDS: [Iid; 3] = [
    guid(
        0x54ec77fa,
        0x1377,
        0x44e6,
        [0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c],
    ),
    guid(
        0x77db970f,
        0x6276,
        0x48ba,
        [0xba, 0x28, 0x07, 0x01, 0x43, 0xb4, 0x39, 0x2c],
    ),
    guid(
        0x05008617,
        0xfbfd,
        0x4051,
        [0xa7, 0x90, 0x14, 0x48, 0x84, 0xb4, 0xf6, 0xa9],
    ),
];
const ADAPTER_IIDS: [Iid; 3] = [
    guid(
        0x2411e7e1,
        0x12ac,
        0x4ccf,
        [0xbd, 0x14, 0x97, 0x98, 0xe8, 0x53, 0x4d, 0xc0],
    ),
    guid(
        0x29038f61,
        0x3839,
        0x4626,
        [0x91, 0xfd, 0x08, 0x68, 0x79, 0x01, 0x1a, 0x05],
    ),
    guid(
        0x0aa1ae0a,
        0xfa0e,
        0x4b84,
        [0x86, 0x44, 0xe0, 0x5f, 0xf8, 0xe5, 0xac, 0xb5],
    ),
];
const FACTORY_IIDS: [Iid; 3] = [
    guid(
        0x7b7166ec,
        0x21c7,
        0x44ae,
        [0xb2, 0x1a, 0xc9, 0xae, 0x32, 0x1a, 0xe3, 0x69],
    ),
    guid(
        0x770aae78,
        0xf26f,
        0x4dba,
        [0xa8, 0x29, 0x25, 0x3c, 0x83, 0xd1, 0xb3, 0x87],
    ),
    guid(
        0x50c83a1c,
        0xe072,
        0x4c48,
        [0x87, 0xb0, 0x36, 0x30, 0xfa, 0x36, 0xa6, 0xd0],
    ),
];
const OUTPUT_IIDS: [Iid; 1] = [guid(
    0xae02eedb,
    0xc735,
    0x4690,
    [0x8d, 0x52, 0x5a, 0x8d, 0xc2, 0x02, 0x13, 0xaa],
)];

static DEVICE: Object = Object::new(&DEVICE_FUNCTIONS);
static ADAPTER_OBJECT: Object = Object::new(&ADAPTER_FUNCTIONS);
static FACTORY_OBJECT: Object = Object::new(&FACTORY_FUNCTIONS);
static OUTPUT_OBJECT: Object = Object::new(&OUTPUT_FUNCTIONS);

pub(crate) fn device() -> This {
    &DEVICE
}

/// `found` if `iid` is one of `known`.
fn query(kind: usize, iid: *const Iid, known: &[Iid], found: This, out: *mut This) -> HRESULT {
    object::answer(kind, iid, object::is(iid, known).then_some(found), out)
}

/// The DXGI device also answers for the D3D12 device.
extern "system" fn device_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    if crate::device::is_device(iid) {
        return object::answer(DXGI_DEVICE, iid, Some(crate::device::device()), out);
    }
    query(DXGI_DEVICE, iid, &DEVICE_IIDS, this, out)
}
extern "system" fn device_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(DXGI_DEVICE, iid, &ADAPTER_IIDS, &ADAPTER_OBJECT, out)
}
extern "system" fn device_adapter(_: This, out: *mut This) -> HRESULT {
    object::answer(DXGI_DEVICE, &ADAPTER_IIDS[0], Some(&ADAPTER_OBJECT), out)
}

extern "system" fn adapter_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(ADAPTER, iid, &ADAPTER_IIDS, this, out)
}
extern "system" fn adapter_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(ADAPTER, iid, &FACTORY_IIDS, &FACTORY_OBJECT, out)
}
extern "system" fn adapter_outputs(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return NOT_FOUND;
    }
    object::answer(ADAPTER, &OUTPUT_IIDS[0], Some(&OUTPUT_OBJECT), out)
}

#[repr(C)]
struct AdapterDescription {
    name: [u16; 128],
    vendor: u32,
    device: u32,
    subsystem: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    luid: [u32; 2],
}
const _: () = assert!(size_of::<AdapterDescription>() == 0x130);

const AMD: u32 = 0x1002;

extern "system" fn adapter_description(_: This, out: *mut AdapterDescription) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    let mut name = [0; 128];
    for (slot, unit) in name.iter_mut().zip("VictoryX console GPU".encode_utf16()) {
        *slot = unit;
    }
    // shortcut: memory sizes are the title's split (GPU-optimal, standard),
    // not measured; revisit once memory is emulated.
    let (gpu_optimal, standard) = crate::console::current().title_memory();
    let description = AdapterDescription {
        name,
        vendor: AMD,
        device: 0,
        subsystem: 0,
        revision: 0,
        dedicated_video_memory: gpu_optimal,
        dedicated_system_memory: 0,
        shared_system_memory: standard,
        luid: [1, 0],
    };
    // SAFETY: checked non-null; the title passes room for the description.
    unsafe { out.write(description) };
    S_OK
}

extern "system" fn factory_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(FACTORY, iid, &FACTORY_IIDS, this, out)
}
extern "system" fn factory_adapters(_: This, index: u32, out: *mut This) -> HRESULT {
    if index != 0 {
        return NOT_FOUND;
    }
    object::answer(FACTORY, &ADAPTER_IIDS[0], Some(&ADAPTER_OBJECT), out)
}

extern "system" fn output_query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(OUTPUT, iid, &OUTPUT_IIDS, this, out)
}
extern "system" fn output_parent(_: This, iid: *const Iid, out: *mut This) -> HRESULT {
    query(OUTPUT, iid, &ADAPTER_IIDS, &ADAPTER_OBJECT, out)
}

/// IUnknown 3, object 4, device 5 + 2 + 3.
static DEVICE_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<DXGI_DEVICE, 32>();
    f[0] = device_query as *const ();
    f[6] = device_parent as *const (); // 0x30
    f[7] = device_adapter as *const (); // 0x38
    Table(f)
};

/// IUnknown 3, object 4, adapter 3 + 1 + 1.
static ADAPTER_FUNCTIONS: Table<24> = {
    let mut f = object::missing_table::<ADAPTER, 24>();
    f[0] = adapter_query as *const ();
    f[6] = adapter_parent as *const (); // 0x30
    f[7] = adapter_outputs as *const (); // 0x38
    f[8] = adapter_description as *const (); // 0x40
    Table(f)
};

/// IUnknown 3, object 4, factory 5 + 2 + 11.
static FACTORY_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<FACTORY, 32>();
    f[0] = factory_query as *const ();
    f[7] = factory_adapters as *const (); // 0x38
    f[12] = factory_adapters as *const (); // 0x60, the same for version 1
    Table(f)
};

/// A display mode as the console lists it: size, refresh rate (numerator,
/// denominator), format, scanline order, scaling, flags.
#[repr(C)]
struct Mode {
    width: u32,
    height: u32,
    refresh: [u32; 2],
    format: u32,
    scanlines: u32,
    scaling: u32,
    flags: u32,
}
const _: () = assert!(size_of::<Mode>() == 32);

/// Report the native mode selected at startup. Other profiles keep the
/// console's default 4K display. The title enumerates one mode at 60 Hz.
extern "system" fn modes(
    _: This,
    _format: u32,
    _flags: u32,
    count: *mut u32,
    out: *mut Mode,
) -> HRESULT {
    // SAFETY: the title passes its count (null is tolerated).
    let Some(count) = (unsafe { count.as_mut() }) else {
        return E_INVALIDARG;
    };
    if out.is_null() {
        *count = 1;
        return S_OK;
    }
    if *count < 1 {
        return MORE_DATA;
    }
    *count = 1;
    let (width, height) = vx_core::NATIVE_OUTPUT.get().copied().unwrap_or((3840, 2160));
    let mode = Mode {
        width,
        height,
        refresh: [60, 1],
        format: 0,
        scanlines: 1, // progressive
        scaling: 0,
        flags: 0,
    };
    // SAFETY: checked non-null; room for `count` >= 1 modes.
    unsafe { out.write(mode) };
    S_OK
}

/// IUnknown 3, object 4, output 15 (12 as on PC, then 3 console ones).
static OUTPUT_FUNCTIONS: Table<32> = {
    let mut f = object::missing_table::<OUTPUT, 32>();
    f[0] = output_query as *const ();
    f[6] = output_parent as *const (); // 0x30
    f[21] = modes as *const (); // 0xa8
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
    fn interface_ids_are_the_pc_guids_and_distinct() {
        assert_eq!(DEVICE_IIDS.len(), 3);
        assert_eq!(ADAPTER_IIDS.len(), 3);
        assert_eq!(FACTORY_IIDS.len(), 3);
        assert_eq!(OUTPUT_IIDS.len(), 1);
        assert_eq!(
            crate::object::guid_text(&DEVICE_IIDS[0]),
            "54ec77fa-1377-44e6-8c32-88fd5f44c84c"
        );
        assert_eq!(
            crate::object::guid_text(&DEVICE_IIDS[1]),
            "77db970f-6276-48ba-ba28-070143b4392c"
        );
        assert_eq!(
            crate::object::guid_text(&DEVICE_IIDS[2]),
            "05008617-fbfd-4051-a790-144884b4f6a9"
        );
        assert_eq!(
            crate::object::guid_text(&ADAPTER_IIDS[0]),
            "2411e7e1-12ac-4ccf-bd14-9798e8534dc0"
        );
        assert_eq!(
            crate::object::guid_text(&ADAPTER_IIDS[1]),
            "29038f61-3839-4626-91fd-086879011a05"
        );
        assert_eq!(
            crate::object::guid_text(&ADAPTER_IIDS[2]),
            "0aa1ae0a-fa0e-4b84-8644-e05ff8e5acb5"
        );
        assert_eq!(
            crate::object::guid_text(&FACTORY_IIDS[0]),
            "7b7166ec-21c7-44ae-b21a-c9ae321ae369"
        );
        assert_eq!(
            crate::object::guid_text(&FACTORY_IIDS[1]),
            "770aae78-f26f-4dba-a829-253c83d1b387"
        );
        assert_eq!(
            crate::object::guid_text(&FACTORY_IIDS[2]),
            "50c83a1c-e072-4c48-87b0-3630fa36a6d0"
        );
        assert_eq!(
            crate::object::guid_text(&OUTPUT_IIDS[0]),
            "ae02eedb-c735-4690-8d52-5a8dc20213aa"
        );
        let all: Vec<&Iid> = DEVICE_IIDS
            .iter()
            .chain(&ADAPTER_IIDS)
            .chain(&FACTORY_IIDS)
            .chain(&OUTPUT_IIDS)
            .collect();
        for (i, a) in all.iter().enumerate() {
            for b in all.iter().skip(i + 1) {
                assert_ne!(
                    a,
                    b,
                    "two interface ids are equal: {}",
                    crate::object::guid_text(a)
                );
            }
        }
        // The ABI sizes the vtables are written against.
        assert_eq!(size_of::<AdapterDescription>(), 0x130);
        assert_eq!(size_of::<Mode>(), 32);
        assert_eq!(size_of::<Object>(), 16);
    }

    #[test]
    fn device_returns_the_dxgi_device_object() {
        assert!(std::ptr::eq(device(), as_this(&DEVICE)));
        assert_eq!(DEVICE_FUNCTIONS.0.len(), 32);
        assert_eq!(ADAPTER_FUNCTIONS.0.len(), 24);
        assert_eq!(FACTORY_FUNCTIONS.0.len(), 32);
        assert_eq!(OUTPUT_FUNCTIONS.0.len(), 32);
        // The overridden entries point at our functions, and the tables are distinct.
        assert!(std::ptr::eq(DEVICE_FUNCTIONS.0.as_ptr(), DEVICE.table()));
        assert!(std::ptr::eq(
            ADAPTER_FUNCTIONS.0.as_ptr(),
            ADAPTER_OBJECT.table()
        ));
        assert!(std::ptr::eq(
            FACTORY_FUNCTIONS.0.as_ptr(),
            FACTORY_OBJECT.table()
        ));
        assert!(std::ptr::eq(
            OUTPUT_FUNCTIONS.0.as_ptr(),
            OUTPUT_OBJECT.table()
        ));
        assert!(!std::ptr::eq(DEVICE_FUNCTIONS.0[0], ADAPTER_FUNCTIONS.0[0]));
        assert!(std::ptr::eq(
            ADAPTER_FUNCTIONS.0[8],
            adapter_description as *const ()
        ));
        assert!(std::ptr::eq(OUTPUT_FUNCTIONS.0[21], modes as *const ()));
        assert!(std::ptr::eq(
            FACTORY_FUNCTIONS.0[7],
            factory_adapters as *const ()
        ));
        assert!(std::ptr::eq(
            FACTORY_FUNCTIONS.0[12],
            factory_adapters as *const ()
        ));
    }

    #[test]
    fn adapter_description_reports_the_console_adapter() {
        // SAFETY: plain data.
        let mut d: AdapterDescription = unsafe { std::mem::zeroed() };
        assert_eq!(
            adapter_description(as_this(&DEVICE), std::ptr::null_mut()),
            E_INVALIDARG
        );
        assert_eq!(d.vendor, 0, "a null out pointer writes nothing");
        assert_eq!(adapter_description(as_this(&DEVICE), &mut d), S_OK);
        assert_eq!(d.vendor, AMD);
        assert_eq!(d.vendor, 0x1002);
        assert_eq!((d.device, d.subsystem, d.revision), (0, 0, 0));
        assert_eq!(d.dedicated_system_memory, 0);
        assert_eq!(d.luid, [1, 0]);
        let (gpu_optimal, standard) = crate::console::current().title_memory();
        assert_eq!(d.dedicated_video_memory, gpu_optimal);
        assert_eq!(d.shared_system_memory, standard);
        let name: String = d
            .name
            .iter()
            .take_while(|&&u| u != 0)
            .map(|&u| char::from_u32(u32::from(u)).unwrap())
            .collect();
        assert_eq!(name, "VictoryX console GPU");
        assert!(
            d.name[20..].iter().all(|&u| u == 0),
            "the name is NUL padded"
        );
        // The this pointer is not read.
        assert_eq!(adapter_description(std::ptr::null(), &mut d), S_OK);
    }

    #[test]
    fn modes_reports_one_native_mode() {
        let this = as_this(&DEVICE);
        assert_eq!(
            modes(this, 0, 0, std::ptr::null_mut(), std::ptr::null_mut()),
            E_INVALIDARG
        );
        let mut count = 7u32;
        assert_eq!(modes(this, 0, 0, &mut count, std::ptr::null_mut()), S_OK);
        assert_eq!(
            count, 1,
            "a null out pointer only asks how many modes there are"
        );

        // SAFETY: plain data.
        let mut m: Mode = unsafe { std::mem::zeroed() };
        let mut count = 0u32;
        assert_eq!(modes(this, 0, 0, &mut count, &mut m), MORE_DATA);
        assert_eq!(count, 0);
        assert_eq!(
            (m.width, m.height, m.scanlines),
            (0, 0, 0),
            "MORE_DATA writes no mode"
        );

        for given in [1u32, 3, 64] {
            let mut count = given;
            let mut m: Mode = unsafe { std::mem::zeroed() };
            assert_eq!(modes(this, 0x20, 0x1, &mut count, &mut m), S_OK);
            assert_eq!(count, 1);
            let (width, height) = vx_core::NATIVE_OUTPUT
                .get()
                .copied()
                .unwrap_or((3840, 2160));
            assert_eq!((m.width, m.height), (width, height));
            assert_eq!(m.refresh, [60, 1]);
            assert_eq!(m.format, 0);
            assert_eq!(m.scanlines, 1);
            assert_eq!(m.scaling, 0);
            assert_eq!(m.flags, 0);
        }
        // The this pointer is not read.
        count = 1;
        assert_eq!(modes(std::ptr::null(), 0, 0, &mut count, &mut m), S_OK);
        assert_eq!(count, 1);
    }

    #[test]
    fn adapter_outputs_and_factory_adapters_answer_only_index_zero() {
        let this = as_this(&DEVICE);
        let mut out = sentinel();
        assert_eq!(adapter_outputs(this, 1, &mut out), NOT_FOUND);
        assert!(std::ptr::eq(out, sentinel()));
        assert_eq!(adapter_outputs(this, u32::MAX, &mut out), NOT_FOUND);
        assert_eq!(
            adapter_outputs(this, 0, std::ptr::null_mut()),
            crate::object::E_POINTER
        );
        assert_eq!(adapter_outputs(this, 0, &mut out), S_OK);
        assert!(std::ptr::eq(out, as_this(&OUTPUT_OBJECT)));

        let mut out = sentinel();
        assert_eq!(factory_adapters(this, 1, &mut out), NOT_FOUND);
        assert!(std::ptr::eq(out, sentinel()));
        assert_eq!(
            factory_adapters(this, 0, std::ptr::null_mut()),
            crate::object::E_POINTER
        );
        assert_eq!(factory_adapters(this, 0, &mut out), S_OK);
        assert!(std::ptr::eq(out, as_this(&ADAPTER_OBJECT)));

        let mut out = sentinel();
        assert_eq!(
            device_adapter(this, std::ptr::null_mut()),
            crate::object::E_POINTER
        );
        assert_eq!(device_adapter(this, &mut out), S_OK);
        assert!(std::ptr::eq(out, as_this(&ADAPTER_OBJECT)));
    }

    #[test]
    fn queries_answer_known_interfaces_and_refuse_others() {
        let unknown: Iid = [0xAA; 16];
        let this = as_this(&DEVICE);

        // A known iid answers with the object and S_OK; a null out is crate::object::E_POINTER.
        let mut out = sentinel();
        assert_eq!(
            adapter_query(this, &ADAPTER_IIDS[2], std::ptr::null_mut()),
            crate::object::E_POINTER
        );
        assert_eq!(
            adapter_query(as_this(&ADAPTER_OBJECT), &ADAPTER_IIDS[2], &mut out),
            S_OK
        );
        assert!(std::ptr::eq(out, as_this(&ADAPTER_OBJECT)));

        let mut out = sentinel();
        assert_eq!(
            adapter_query(this, &unknown, &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null(), "a refused query writes null");
        assert_eq!(
            adapter_query(this, std::ptr::null(), &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null());

        // The adapter's parent is the factory; other iids are refused.
        let mut out = sentinel();
        assert_eq!(adapter_parent(this, &FACTORY_IIDS[2], &mut out), S_OK);
        assert!(std::ptr::eq(out, as_this(&FACTORY_OBJECT)));
        assert_eq!(
            adapter_parent(this, &ADAPTER_IIDS[0], &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null());

        // The factory's query and the output's query/parent.
        let mut out = sentinel();
        assert_eq!(
            factory_query(as_this(&FACTORY_OBJECT), &FACTORY_IIDS[1], &mut out),
            S_OK
        );
        assert!(std::ptr::eq(out, as_this(&FACTORY_OBJECT)));
        assert_eq!(
            factory_query(this, &unknown, &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null());

        let mut out = sentinel();
        assert_eq!(
            output_query(as_this(&OUTPUT_OBJECT), &OUTPUT_IIDS[0], &mut out),
            S_OK
        );
        assert!(std::ptr::eq(out, as_this(&OUTPUT_OBJECT)));
        assert_eq!(
            output_query(this, &ADAPTER_IIDS[0], &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null());

        let mut out = sentinel();
        assert_eq!(output_parent(this, &ADAPTER_IIDS[0], &mut out), S_OK);
        assert!(std::ptr::eq(out, as_this(&ADAPTER_OBJECT)));
        assert_eq!(
            output_parent(this, &unknown, &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null());

        // The DXGI device: its own interfaces, then the D3D12 device answering its levels.
        let mut out = sentinel();
        assert_eq!(device_query(this, &DEVICE_IIDS[0], &mut out), S_OK);
        assert!(
            std::ptr::eq(out, this),
            "the DXGI device answers with itself"
        );
        assert_eq!(device_query(this, &DEVICE_IIDS[1], &mut out), S_OK);
        assert!(std::ptr::eq(out, this));
        assert_eq!(device_query(this, &DEVICE_IIDS[2], &mut out), S_OK);
        assert!(std::ptr::eq(out, this));
        assert_eq!(device_query(this, &crate::device::IID, &mut out), S_OK);
        assert!(std::ptr::eq(out, crate::device::device()));
        assert_eq!(
            device_query(this, &unknown, &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            device_query(this, &DEVICE_IIDS[0], std::ptr::null_mut()),
            crate::object::E_POINTER
        );

        // The DXGI device's parent is the adapter.
        let mut out = sentinel();
        assert_eq!(device_parent(this, &ADAPTER_IIDS[1], &mut out), S_OK);
        assert!(std::ptr::eq(out, as_this(&ADAPTER_OBJECT)));
        assert_eq!(
            device_parent(this, &DEVICE_IIDS[0], &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null());

        // `query` itself: known iid gives `found`, unknown gives E_NOINTERFACE.
        let mut out = sentinel();
        assert_eq!(
            query(0, &DEVICE_IIDS[1], &DEVICE_IIDS, this, &mut out),
            S_OK
        );
        assert!(std::ptr::eq(out, this));
        assert_eq!(
            query(0, &unknown, &DEVICE_IIDS, this, &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(
            query(0, &DEVICE_IIDS[1], &DEVICE_IIDS, this, std::ptr::null_mut()),
            crate::object::E_POINTER
        );
        assert_eq!(
            query(0, std::ptr::null(), &DEVICE_IIDS, this, &mut out),
            crate::object::E_NOINTERFACE
        );
        assert!(out.is_null());
    }
}
