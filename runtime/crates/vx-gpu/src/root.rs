//! Root signatures.
//!
//! Serializing goes to the host's `D3D12SerializeRootSignature` (or its
//! versioned form): the description is laid out as on PC, and the blob it
//! returns works as the console's, whose two methods sit in the same slots.
//! The console's own flags (bit 24 and up) are dropped first.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_void};
use std::sync::OnceLock;

use crate::object::{
    self, E_INVALIDARG, E_NOTIMPL, HRESULT, Iid, Object, ROOT_SIGNATURE, Table, This, guid,
};
use crate::resource::PAGEABLE_IIDS;

const ROOT_SIGNATURE_IIDS: [Iid; 3] = [
    guid(
        0xc54a6b66,
        0x72df,
        0x4ee8,
        [0x8b, 0xe5, 0xa9, 0x46, 0xa1, 0x42, 0x92, 0x14],
    ),
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

const CONSOLE_FLAGS: u32 = 0xff00_0000;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Desc {
    parameter_count: u32,
    parameters: *const c_void,
    sampler_count: u32,
    samplers: *const c_void,
    flags: u32,
}

/// Every version's description starts with the fields of [`Desc`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct VersionedDesc {
    version: u32,
    desc: Desc,
}

type Serialize =
    unsafe extern "system" fn(*const Desc, u32, *mut *mut c_void, *mut *mut c_void) -> HRESULT;
type SerializeVersioned =
    unsafe extern "system" fn(*const VersionedDesc, *mut *mut c_void, *mut *mut c_void) -> HRESULT;

/// An export of the host's `d3d12.dll` in System32, looked up once.
fn host_export(cache: &OnceLock<Option<usize>>, name: &CStr) -> Option<usize> {
    *cache.get_or_init(|| {
        use windows_sys::Win32::System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let dll: Vec<u16> = "d3d12.dll".encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated name; System32 only.
        let module = unsafe {
            LoadLibraryExW(
                dll.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return None;
        }
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }.map(|f| f as usize)
    })
}

fn without_console_flags(desc: Desc) -> Desc {
    if desc.flags & CONSOLE_FLAGS != 0 {
        tracing::debug!(
            flags = format_args!("{:#x}", desc.flags),
            "root signature: the console's flags dropped"
        );
    }
    Desc {
        flags: desc.flags & !CONSOLE_FLAGS,
        ..desc
    }
}

/// `d3d12_xs!D3D12SerializeRootSignature`.
pub extern "system" fn serialize(
    desc: *const Desc,
    version: u32,
    blob: *mut *mut c_void,
    error: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) = host_export(&FUNCTION, c"D3D12SerializeRootSignature") else {
        tracing::warn!("root signatures: no host d3d12.dll to serialize them");
        return E_NOTIMPL;
    };
    // SAFETY: the export has this signature; it takes what the title passed.
    unsafe {
        std::mem::transmute::<usize, Serialize>(address)(
            &without_console_flags(desc),
            version,
            blob,
            error,
        )
    }
}

/// `d3d12_xs!D3D12SerializeVersionedRootSignature`.
pub extern "system" fn serialize_versioned(
    desc: *const VersionedDesc,
    blob: *mut *mut c_void,
    error: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(&desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) = host_export(&FUNCTION, c"D3D12SerializeVersionedRootSignature") else {
        tracing::warn!("root signatures: no host d3d12.dll to serialize them");
        return E_NOTIMPL;
    };
    let desc = VersionedDesc {
        desc: without_console_flags(desc.desc),
        ..desc
    };
    // SAFETY: the export has this signature; it takes what the title passed.
    unsafe { std::mem::transmute::<usize, SerializeVersioned>(address)(&desc, blob, error) }
}

type Deserialize =
    unsafe extern "system" fn(*const u8, usize, *const Iid, *mut *mut c_void) -> HRESULT;

/// `d3d12_xs!D3D12CreateRootSignatureDeserializer`: our blobs are the
/// host's serialization, so the host's deserializer reads them, and its
/// object (IUnknown, then the description getter) is laid out as the
/// console's. The title's upscaler asks with the PC interface id.
pub extern "system" fn create_deserializer(
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: *mut *mut c_void,
) -> HRESULT {
    if blob.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    static FUNCTION: OnceLock<Option<usize>> = OnceLock::new();
    let Some(address) = host_export(&FUNCTION, c"D3D12CreateRootSignatureDeserializer") else {
        tracing::warn!("root signatures: no host d3d12.dll to deserialize them");
        return E_NOTIMPL;
    };
    // SAFETY: the export has this signature; it takes what the title passed.
    unsafe { std::mem::transmute::<usize, Deserialize>(address)(blob, size, iid, out) }
}

#[repr(C)]
struct RootSignature {
    object: Object,
    /// The serialized form, kept for translating pipelines later.
    blob: Vec<u8>,
}

/// Device method.
pub(crate) extern "system" fn create(
    _: This,
    _nodes: u32,
    blob: *const u8,
    size: usize,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    if blob.is_null() || size == 0 {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes `size` bytes.
    let blob = unsafe { std::slice::from_raw_parts(blob, size) }.to_vec();
    tracing::debug!(size, "root signature: created");
    let root = Box::new(RootSignature {
        object: Object::new(&FUNCTIONS),
        blob,
    });
    object::hand_out(ROOT_SIGNATURE, root, iid, &ROOT_SIGNATURE_IIDS, out)
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &ROOT_SIGNATURE_IIDS).then_some(this);
    object::answer(ROOT_SIGNATURE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<RootSignature>(this)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<ROOT_SIGNATURE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(flags: u32) -> Desc {
        Desc {
            parameter_count: 3,
            parameters: 0x10 as *const c_void,
            sampler_count: 2,
            samplers: 0x20 as *const c_void,
            flags,
        }
    }

    #[test]
    fn without_console_flags_strips_only_the_console_byte() {
        let cases = [
            (0u32, 0u32),
            (0x5, 0x5),
            (0xff00_0000, 0),
            (0xfd12_3456, 0x0012_3456),
            (0x00ff_ffff, 0x00ff_ffff),
        ];
        for (flags, kept) in cases {
            let out = without_console_flags(desc(flags));
            assert_eq!(out.flags, kept, "{flags:#x}");
            assert_eq!(out.parameter_count, 3);
            assert_eq!(out.parameters, 0x10 as *const c_void);
            assert_eq!(out.sampler_count, 2);
            assert_eq!(out.samplers, 0x20 as *const c_void);
        }
    }

    #[test]
    fn serialize_entry_points_reject_a_null_description() {
        let mut out: *mut c_void = std::ptr::null_mut();
        let err = serialize(std::ptr::null(), 1, &mut out, std::ptr::null_mut());
        assert_eq!(err, E_INVALIDARG);
        let err = serialize_versioned(std::ptr::null(), &mut out, std::ptr::null_mut());
        assert_eq!(err, E_INVALIDARG);
        assert!(out.is_null());
    }

    #[test]
    fn create_deserializer_rejects_null_blob_or_out() {
        let blob = [0u8; 4];
        let iid = ROOT_SIGNATURE_IIDS[0];
        let mut out: *mut c_void = std::ptr::null_mut();
        let err = create_deserializer(std::ptr::null(), 0, &iid, &mut out);
        assert_eq!(err, E_INVALIDARG);
        let err = create_deserializer(blob.as_ptr(), blob.len(), &iid, std::ptr::null_mut());
        assert_eq!(err, E_INVALIDARG);
        assert!(out.is_null());
    }

    #[test]
    fn create_rejects_null_or_empty_blobs() {
        let blob = [1u8, 2, 3, 4];
        let iid = ROOT_SIGNATURE_IIDS[0];
        let mut out: This = std::ptr::null();
        let err = create(std::ptr::null(), 0, std::ptr::null(), 0, &iid, &mut out);
        assert_eq!(err, E_INVALIDARG);
        let err = create(std::ptr::null(), 0, blob.as_ptr(), 0, &iid, &mut out);
        assert_eq!(err, E_INVALIDARG);
        assert!(out.is_null());
    }

    #[test]
    fn create_hands_out_a_root_signature_with_its_known_iids() {
        let blob = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let mut object: This = std::ptr::null();
        let hr = create(
            std::ptr::null(),
            0,
            blob.as_ptr(),
            blob.len(),
            &ROOT_SIGNATURE_IIDS[0],
            &mut object,
        );
        assert_eq!(hr, object::S_OK);
        assert!(!object.is_null());

        // Every known interface answers with the same object and a new reference.
        let mut queried: This = std::ptr::null();
        for iid in &ROOT_SIGNATURE_IIDS[1..] {
            let hr = query(object, iid, &mut queried);
            assert_eq!(hr, object::S_OK);
            assert_eq!(queried, object);
        }

        // An unknown or null iid gives E_NOINTERFACE and a null out.
        let unknown = guid(0x1234_5678, 0x9abc, 0xdef0, [1, 2, 3, 4, 5, 6, 7, 8]);
        let mut none: This = object;
        let hr = query(object, &unknown, &mut none);
        assert_eq!(hr, object::E_NOINTERFACE);
        assert!(none.is_null());
        none = object;
        let hr = query(object, std::ptr::null(), &mut none);
        assert_eq!(hr, object::E_NOINTERFACE);
        assert!(none.is_null());

        // A null out is E_POINTER.
        let hr = query(object, &ROOT_SIGNATURE_IIDS[0], std::ptr::null_mut());
        assert_eq!(hr, object::E_POINTER);

        // A null out with a known iid only asks whether creation would succeed.
        let hr = create(
            std::ptr::null(),
            0,
            blob.as_ptr(),
            blob.len(),
            &ROOT_SIGNATURE_IIDS[0],
            std::ptr::null_mut(),
        );
        assert_eq!(hr, object::S_FALSE);

        // 1 reference from create plus 2 from the known queries, then down to 0.
        assert_eq!(release(queried), 2);
        assert_eq!(release(object), 1);
        assert_eq!(release(object), 0);
    }
}
