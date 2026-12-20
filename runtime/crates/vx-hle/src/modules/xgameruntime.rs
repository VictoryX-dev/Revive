//! `xgameruntime.dll`: the console game runtime (XGame*, XUser*, XTaskQueue*...).
//!
//! Titles rarely import it. A stub linked into the title loads the DLL with
//! `LoadLibraryExA` (answered with a pseudo handle, see `kernel`), looks up
//! the `*ApiImpl` functions and `XErrorReport` with `GetProcAddress`, and
//! initialises. Each runtime API call then asks `QueryApiImpl` for a COM-style
//! object of its area (provider and interface GUIDs), calls one method and
//! releases it. Until an area is implemented its query fails, and the call
//! returns that error without touching the object. An area's interface id
//! changes when its method table does, so each object answers only the ids
//! whose slots we know. Implemented, as an offline retail console with one
//! signed-in user: task queues and async blocks (`xasync`), the user
//! (`xuser`), system information (`xsystem`), title id, feature checks,
//! invites and events (`xgame`), persistent local storage (`storage`), game
//! saves (`xgamesave`), networking (`xnetworking`), the package
//! (`xpackage`), the store (`xstore`), system dialogs (`xgameui`), speech
//! (`speech`), HDR, URIs, display deferrals and screenshots (`display`).
#![allow(non_snake_case)]
// Title code calls these through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{CStr, c_char, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{
    display, speech, storage, xasync, xgame, xgamesave, xgameui, xnetworking, xpackage, xstore,
    xsystem, xuser,
};
use crate::{HleModule, hle_export};

pub type HRESULT = i32;
pub const S_OK: HRESULT = 0;
/// `HRESULT_FROM_WIN32(ERROR_NOT_SUPPORTED)`.
pub const NOT_SUPPORTED: HRESULT = 0x8007_0032_u32 as i32;

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn new(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Guid {
        Guid {
            data1,
            data2,
            data3,
            data4,
        }
    }
}

impl std::fmt::Display for Guid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let d = self.data4;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.data1, self.data2, self.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
        )
    }
}

/// A runtime object as title code calls it: its first word points at the
/// method table. Ours are static, so reference counting is a no-op.
#[repr(C)]
pub struct Object {
    vtable: *const *const (),
    /// Named in the log when a title calls a method we lack.
    area: &'static str,
}

// SAFETY: the table is a static array of function addresses.
unsafe impl Sync for Object {}

impl Object {
    pub const fn new<const N: usize>(area: &'static str, methods: &'static Methods<N>) -> Object {
        Object {
            vtable: methods.0.as_ptr(),
            area,
        }
    }
}

/// An object's method table, by slot (`QueryInterface`, `AddRef`,
/// `Release`, then the area's methods from offset 0x18).
pub struct Methods<const N: usize>(pub [*const (); N]);

// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Methods<N> {}

/// A (provider, interface id) pair a title may ask for, and our object.
pub type Interface = (Guid, Guid, &'static Object);

const AREAS: &[&[Interface]] = &[
    xasync::INTERFACES,
    xuser::INTERFACES,
    xsystem::INTERFACES,
    xgame::INTERFACES,
    storage::INTERFACES,
    xnetworking::INTERFACES,
    xpackage::INTERFACES,
    display::INTERFACES,
    xgamesave::INTERFACES,
    xstore::INTERFACES,
    xgameui::INTERFACES,
    speech::INTERFACES,
];

/// `AddRef` and `Release`.
pub extern "system" fn add_ref(_: *const Object) -> u32 {
    1
}

/// A slot nobody has needed yet; logged with its area. Wrong for a slot
/// that returns `bool` or a value.
pub extern "system" fn missing<const SLOT: usize>(this: *const Object) -> HRESULT {
    // SAFETY: title code calls methods on objects we handed out.
    let area = unsafe { (*this).area };
    tracing::warn!(
        area,
        slot = format_args!("{:#x}", SLOT * 8),
        "runtime: method not implemented"
    );
    xasync::E_NOTIMPL
}

/// Writes `value` through `out` if it is non-null.
pub fn put<T>(out: *mut T, value: T) -> HRESULT {
    if out.is_null() {
        return xasync::E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a `T`.
    unsafe { out.write(value) };
    S_OK
}

/// Copies `text` and a NUL into the title's `size`-byte buffer and reports
/// the bytes used, as the runtime's string getters do.
pub fn put_string(text: &str, size: usize, buffer: *mut u8, used: *mut usize) -> HRESULT {
    let len = text.len() + 1;
    if buffer.is_null() || size < len {
        return xasync::E_NOT_SUFFICIENT_BUFFER;
    }
    // SAFETY: the buffer holds `size` bytes, checked above.
    unsafe {
        buffer.copy_from_nonoverlapping(text.as_ptr(), text.len());
        buffer.add(text.len()).write(0);
    }
    if !used.is_null() {
        // SAFETY: checked non-null.
        unsafe { used.write(len) };
    }
    S_OK
}

/// The title's NUL-terminated string, if any.
pub fn text(s: *const c_char) -> Option<String> {
    // SAFETY: the title passes a NUL-terminated string or null.
    (!s.is_null()).then(|| unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned())
}

/// A new registration token for callbacks we never call (events nobody
/// raises offline).
pub fn token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub extern "system" fn XGameRuntimeInitialize() -> HRESULT {
    tracing::debug!("XGameRuntimeInitialize: called");
    S_OK
}

pub extern "system" fn XGameRuntimeUninitialize() {
    tracing::debug!("XGameRuntimeUninitialize: called");
}

/// The arguments identify the title's build of the stub; not checked.
pub extern "system" fn InitializeApiImpl(version: u64, build: u64) -> HRESULT {
    tracing::debug!(version, build, "InitializeApiImpl: called");
    S_OK
}

pub extern "system" fn InitializeApiImplEx(version: u64, build: u64, flags: u64) -> HRESULT {
    tracing::debug!(version, build, flags, "InitializeApiImplEx: called");
    S_OK
}

/// The stub prefers this one when present. It passes the same three values
/// and a pointer to the title's initialisation options, null unless the
/// title initialises with options (the title does not).
pub extern "system" fn InitializeApiImplEx2(
    version: u64,
    build: u64,
    flags: u64,
    options: *const c_void,
) -> HRESULT {
    tracing::debug!(version, build, flags, ?options, "InitializeApiImplEx2: called");
    S_OK
}

pub extern "system" fn UninitializeApiImpl() {
    tracing::debug!("UninitializeApiImpl: called");
}

/// The object for an implemented (provider, interface id); others fail,
/// each pair logged once.
pub extern "system" fn QueryApiImpl(
    provider: *const Guid,
    iid: *const Guid,
    out: *mut *mut c_void,
) -> HRESULT {
    static QUERIED: Mutex<Vec<(Guid, Guid)>> = Mutex::new(Vec::new());
    // SAFETY: the title passes pointers to GUIDs (null is tolerated).
    let (Some(&provider), Some(&iid)) = (unsafe { provider.as_ref() }, unsafe { iid.as_ref() })
    else {
        return NOT_SUPPORTED;
    };
    #[cfg(feature = "diagnostics")]
    if tracing::enabled!(tracing::Level::DEBUG) {
        // Each runtime call site once: which title code uses which area, when.
        static CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let from = super::kernel::callers();
        let mut calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        if !calls.contains(&from) {
            tracing::debug!(%provider, %iid, %from, "runtime: QueryApiImpl from a new call site");
            calls.push(from);
        }
    }
    let found = AREAS
        .iter()
        .flat_map(|area| area.iter())
        .find(|(p, i, _)| (*p, *i) == (provider, iid));
    if let Some(&(_, _, object)) = found
        && !out.is_null()
    {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write((object as *const Object).cast_mut().cast()) };
        return S_OK;
    }
    let mut queried = QUERIED.lock().unwrap_or_else(|e| e.into_inner());
    if !queried.contains(&(provider, iid)) {
        queried.push((provider, iid));
        tracing::warn!(%provider, %iid, "runtime: API area not implemented");
    }
    NOT_SUPPORTED
}

pub extern "system" fn XErrorReport(hr: HRESULT, message: *const c_char) {
    let message = if message.is_null() {
        "".into()
    } else {
        // SAFETY: a non-null message is a NUL-terminated string.
        unsafe { CStr::from_ptr(message) }.to_string_lossy()
    };
    tracing::warn!(hr = format_args!("{:#010x}", hr as u32), %message, "XErrorReport: the title reports an error");
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "xgameruntime",
        dlls: &["xgameruntime.dll"],
        exports: vec![
            hle_export!(XGameRuntimeInitialize),
            hle_export!(XGameRuntimeUninitialize),
            hle_export!(InitializeApiImpl),
            hle_export!(InitializeApiImplEx),
            hle_export!(InitializeApiImplEx2),
            hle_export!(UninitializeApiImpl),
            hle_export!(QueryApiImpl),
            hle_export!(XErrorReport),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::ptr::{null, null_mut};

    static METHODS: Methods<1> = Methods([missing::<0> as *const ()]);

    #[test]
    fn guid_display_is_lowercase_dashed() {
        let g = Guid::new(
            0xdfcd_4649,
            0x4ff8,
            0x4043,
            [0xba, 0x07, 0x35, 0xd6, 0x07, 0xdf, 0x98, 0xb0],
        );
        assert_eq!(g.to_string(), "dfcd4649-4ff8-4043-ba07-35d607df98b0");
        assert_eq!(
            Guid::new(0xAABB_CCDD, 0x0012, 0x3456, [0, 1, 2, 3, 4, 5, 6, 7]).to_string(),
            "aabbccdd-0012-3456-0001-020304050607"
        );
    }

    #[test]
    fn put_writes_a_value_and_rejects_a_null_out() {
        assert_eq!(put(null_mut::<u32>(), 5), xasync::E_INVALIDARG);
        let mut value = 0u32;
        assert_eq!(put(&mut value, 0x1234_5678), S_OK);
        assert_eq!(value, 0x1234_5678);
        let mut pair = (0i32, 0i32);
        assert_eq!(put(&mut pair, (-1, 2)), S_OK);
        assert_eq!(pair, (-1, 2));
    }

    #[test]
    fn put_string_copies_nul_terminated_bytes_without_touching_the_tail() {
        let mut buffer = [0xAAu8; 8];
        let mut used = 99usize;
        assert_eq!(
            put_string("hi", buffer.len(), buffer.as_mut_ptr(), &mut used),
            S_OK
        );
        assert_eq!(used, 3);
        assert_eq!(&buffer, b"hi\0\xAA\xAA\xAA\xAA\xAA");

        let mut exact = [0x55u8; 3];
        let mut used = 0usize;
        assert_eq!(put_string("hi", 3, exact.as_mut_ptr(), &mut used), S_OK);
        assert_eq!(&exact, b"hi\0");
        assert_eq!(used, 3);

        let mut too_small = [0x77u8; 2];
        let mut used = 42usize;
        assert_eq!(
            put_string("hi", 2, too_small.as_mut_ptr(), &mut used),
            xasync::E_NOT_SUFFICIENT_BUFFER
        );
        assert_eq!(too_small, [0x77u8; 2]);
        assert_eq!(used, 42);
        assert_eq!(
            put_string("hi", 8, null_mut(), &mut used),
            xasync::E_NOT_SUFFICIENT_BUFFER
        );
        assert_eq!(used, 42);
        assert_eq!(
            put_string("", 0, buffer.as_mut_ptr(), &mut used),
            xasync::E_NOT_SUFFICIENT_BUFFER
        );
        let mut empty = [0xFFu8; 2];
        assert_eq!(put_string("", 1, empty.as_mut_ptr(), null_mut()), S_OK);
        assert_eq!(empty, [0, 0xFF]);

        let mut utf8 = [0u8; 4];
        let mut used = 0usize;
        assert_eq!(put_string("é", 4, utf8.as_mut_ptr(), &mut used), S_OK);
        assert_eq!(&utf8[..3], b"\xC3\xA9\0");
        assert_eq!(used, 3);
        assert_eq!(utf8[3], 0);
    }

    #[test]
    fn text_reads_nul_terminated_strings_lossily() {
        assert_eq!(text(null()), None);
        let ascii = CString::new("hello").unwrap();
        assert_eq!(text(ascii.as_ptr()), Some("hello".to_owned()));
        let empty = CString::new("").unwrap();
        assert_eq!(text(empty.as_ptr()), Some(String::new()));
        let bad = [b'a', 0xFF, b'b', 0];
        assert_eq!(text(bad.as_ptr().cast()), Some("a\u{FFFD}b".to_owned()));
    }

    #[test]
    fn token_is_positive_and_increasing_and_add_ref_is_one() {
        let a = token();
        let b = token();
        let c = token();
        assert!(a > 0);
        assert!(a < b && b < c);
        let object = Object::new("test", &METHODS);
        assert_eq!(add_ref(&object), 1);
        assert_eq!(add_ref(&object), 1);
    }

    #[test]
    fn query_api_impl_returns_registered_objects_and_refuses_the_rest() {
        assert_eq!(QueryApiImpl(null(), null(), &mut null_mut()), NOT_SUPPORTED);
        assert_eq!(
            QueryApiImpl(&PROVIDER, null(), &mut null_mut()),
            NOT_SUPPORTED
        );
        let mut out: *mut c_void = null_mut();
        for area in AREAS {
            for &(provider, iid, expected) in *area {
                assert_eq!(QueryApiImpl(&provider, &iid, &mut out), S_OK);
                assert_eq!(out, (expected as *const Object).cast_mut().cast());
                assert_eq!(QueryApiImpl(&provider, &iid, null_mut()), NOT_SUPPORTED);
            }
        }
        let unknown = Guid::new(1, 2, 3, [4; 8]);
        let mut sentinel = 0x1234usize as *mut c_void;
        assert_eq!(
            QueryApiImpl(&unknown, &unknown, &mut sentinel),
            NOT_SUPPORTED
        );
        assert_eq!(sentinel, 0x1234usize as *mut c_void);
        assert_eq!(
            QueryApiImpl(&unknown, &unknown, &mut sentinel),
            NOT_SUPPORTED
        );
        assert_eq!(sentinel, 0x1234usize as *mut c_void);
        assert_eq!(
            QueryApiImpl(&PROVIDER, &unknown, &mut sentinel),
            NOT_SUPPORTED
        );
        assert_eq!(
            QueryApiImpl(&unknown, &PROVIDER, &mut sentinel),
            NOT_SUPPORTED
        );
    }

    #[test]
    fn module_declares_its_exports_and_error_reporting_accepts_null() {
        let module = module();
        assert_eq!(module.name, "xgameruntime");
        assert_eq!(module.dlls, &["xgameruntime.dll"]);
        let names: Vec<_> = module.exports.iter().map(|e| e.name).collect();
        assert_eq!(
            names,
            [
                "XGameRuntimeInitialize",
                "XGameRuntimeUninitialize",
                "InitializeApiImpl",
                "InitializeApiImplEx",
                "InitializeApiImplEx2",
                "UninitializeApiImpl",
                "QueryApiImpl",
                "XErrorReport",
            ]
        );
        assert!(module.exports.iter().all(|e| e.address != 0));
        assert_eq!(
            module.exports[0].address,
            XGameRuntimeInitialize as *const () as usize
        );
        assert_eq!(
            module.exports[6].address,
            QueryApiImpl as *const () as usize
        );
        XErrorReport(0, null());
        let message = CString::new("boom").unwrap();
        XErrorReport(E_FAIL_TEST, message.as_ptr());
    }

    const E_FAIL_TEST: HRESULT = 0x8000_4005u32 as i32;
    const PROVIDER: Guid = Guid::new(0, 0, 0, [0; 8]);
}
