//! Offline libHttpClient. Handles are opaque, process-local tokens. The table
//! owns each call until its last close. Pointers returned to the caller borrow
//! the call's allocations until the corresponding field changes or it closes.
//! No request, including a retry, is forwarded to the host network.
#![allow(non_snake_case)]

use super::xasync::{self, AsyncBlock, E_INVALIDARG};
use super::xgameruntime::{HRESULT, S_OK, put};
use super::xnetworking::UNREACHABLE;
use crate::{HleModule, hle_export};
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};
use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::null;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

const E_HC_NOT_INITIALISED: HRESULT = 0x8923_5001u32 as i32;
const E_HC_PERFORM_ALREADY_CALLED: HRESULT = 0x8923_5003u32 as i32;
const E_HC_NO_NETWORK: HRESULT = 0x8923_5006u32 as i32;

type Handle = usize;
type Text = *const c_char;

#[derive(Clone, Copy)]
struct Settings {
    retry: bool,
    delay: u32,
    timeout: u32,
    window: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            retry: true,
            delay: 2,
            timeout: 30,
            window: 20,
        }
    }
}

#[derive(Default)]
struct Call {
    refs: usize,
    method: CString,
    url: CString,
    body: Vec<u8>,
    // ASCII case-insensitive lookup and enumeration, retaining the original spelling.
    headers: BTreeMap<Vec<u8>, (CString, CString)>,
    settings: Settings,
    retry_cache_id: u32,
    trace: bool,
    performed: bool,
}

#[derive(Default)]
struct Library {
    clients: usize,
    defaults: Settings,
    next: Handle,
    calls: HashMap<Handle, Call>,
}
static LIB: LazyLock<Mutex<Library>> = LazyLock::new(Default::default);
static ETW: AtomicBool = AtomicBool::new(false);

extern "system" fn HCInitialize(_args: *const c_void) -> HRESULT {
    LIB.lock().clients += 1;
    S_OK
}

fn cleanup() -> HRESULT {
    let mut lib = LIB.lock();
    if lib.clients == 0 {
        return E_HC_NOT_INITIALISED;
    }
    lib.clients -= 1;
    if lib.clients == 0 {
        lib.defaults = Settings::default();
    }
    S_OK
}

extern "system" fn HCCleanup() {
    cleanup();
}

extern "system" fn HCCleanupAsync(block: *mut AsyncBlock) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    // Only consume the initialization reference once XAsync accepts the block.
    extern "system" fn provider(op: u32, data: *const xasync::ProviderData) -> HRESULT {
        if op == 0 {
            // SAFETY: XAsync owns this provider data for the duration of Begin.
            let block = unsafe { (*data).block };
            xasync::XAsyncComplete(block, cleanup(), 0);
        }
        S_OK
    }
    xasync::XAsyncBegin(
        block,
        std::ptr::null_mut(),
        HCCleanupAsync as *const () as *const c_void,
        null(),
        Some(provider),
    )
}

extern "system" fn HCHttpCallCreate(out: *mut Handle) -> HRESULT {
    if out.is_null() {
        return E_INVALIDARG;
    }
    put(out, 0);
    let mut lib = LIB.lock();
    if lib.clients == 0 {
        return E_HC_NOT_INITIALISED;
    }
    lib.next += 1;
    let id = lib.next;
    let settings = lib.defaults;
    lib.calls.insert(
        id,
        Call {
            refs: 1,
            settings,
            trace: true,
            ..Call::default()
        },
    );
    put(out, id)
}

extern "system" fn HCHttpCallDuplicateHandle(id: Handle) -> Handle {
    let mut lib = LIB.lock();
    let Some(c) = lib.calls.get_mut(&id) else {
        return 0;
    };
    c.refs += 1;
    id
}

extern "system" fn HCHttpCallCloseHandle(id: Handle) -> HRESULT {
    let mut lib = LIB.lock();
    let Some(c) = lib.calls.get_mut(&id) else {
        return E_INVALIDARG;
    };
    c.refs -= 1;
    if c.refs == 0 {
        lib.calls.remove(&id);
    }
    S_OK
}

fn read(id: Handle, f: impl FnOnce(&Call) -> HRESULT) -> HRESULT {
    let lib = LIB.lock();
    let Some(c) = lib.calls.get(&id) else {
        return E_INVALIDARG;
    };
    f(c)
}

fn update(id: Handle, f: impl FnOnce(&mut Call)) -> HRESULT {
    let mut lib = LIB.lock();
    if id == 0 {
        return E_INVALIDARG;
    }
    if lib.clients == 0 {
        return E_HC_NOT_INITIALISED;
    }
    let Some(c) = lib.calls.get_mut(&id) else {
        return E_INVALIDARG;
    };
    if c.performed {
        return E_HC_PERFORM_ALREADY_CALLED;
    }
    f(c);
    S_OK
}

fn copy_text(p: Text) -> Option<CString> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the ABI requires a NUL-terminated string valid for this call.
    Some(unsafe { CStr::from_ptr(p) }.to_owned())
}

extern "system" fn HCHttpCallRequestSetUrl(id: Handle, method: Text, url: Text) -> HRESULT {
    let (Some(method), Some(url)) = (copy_text(method), copy_text(url)) else {
        return E_INVALIDARG;
    };
    update(id, |c| {
        c.method = method;
        c.url = url;
    })
}

extern "system" fn HCHttpCallRequestGetUrl(
    id: Handle,
    method: *mut Text,
    url: *mut Text,
) -> HRESULT {
    if method.is_null() || url.is_null() {
        return E_INVALIDARG;
    }
    read(id, |c| {
        put(method, c.method.as_ptr());
        put(url, c.url.as_ptr())
    })
}

extern "system" fn HCHttpCallGetRequestUrl(id: Handle, url: *mut Text) -> HRESULT {
    read(id, |c| put(url, c.url.as_ptr()))
}

extern "system" fn HCHttpCallRequestSetRequestBodyBytes(
    id: Handle,
    bytes: *const u8,
    size: u32,
) -> HRESULT {
    if bytes.is_null() || size == 0 {
        return E_INVALIDARG;
    }
    update(id, |c| {
        // SAFETY: the title supplies size readable bytes. Copy before replacing
        // the previous allocation in case the source is the current body.
        c.body = unsafe { std::slice::from_raw_parts(bytes, size as usize) }.to_vec();
    })
}

extern "system" fn HCHttpCallRequestSetRequestBodyString(id: Handle, text: Text) -> HRESULT {
    if text.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title supplies a NUL-terminated string.
    let bytes = unsafe { CStr::from_ptr(text) }.to_bytes();
    let Ok(size) = u32::try_from(bytes.len()) else {
        return E_INVALIDARG;
    };
    HCHttpCallRequestSetRequestBodyBytes(id, bytes.as_ptr(), size)
}

extern "system" fn HCHttpCallRequestGetRequestBodyBytes(
    id: Handle,
    bytes: *mut *const u8,
    size: *mut u32,
) -> HRESULT {
    if bytes.is_null() || size.is_null() {
        return E_INVALIDARG;
    }
    read(id, |c| {
        put(
            bytes,
            if c.body.is_empty() {
                null()
            } else {
                c.body.as_ptr()
            },
        );
        put(size, c.body.len() as u32)
    })
}

extern "system" fn HCHttpCallRequestSetHeader(
    id: Handle,
    name: Text,
    value: Text,
    _trace: bool,
) -> HRESULT {
    let (Some(name), Some(value)) = (copy_text(name), copy_text(value)) else {
        return E_INVALIDARG;
    };
    update(id, |c| {
        let entry = c
            .headers
            .entry(name.as_bytes().to_ascii_lowercase())
            .or_insert_with(|| (name, CString::default()));
        entry.1 = value;
    })
}

extern "system" fn HCHttpCallRequestGetNumHeaders(id: Handle, count: *mut u32) -> HRESULT {
    read(id, |c| put(count, c.headers.len() as u32))
}

extern "system" fn HCHttpCallRequestGetHeaderAtIndex(
    id: Handle,
    i: u32,
    name: *mut Text,
    value: *mut Text,
) -> HRESULT {
    if name.is_null() || value.is_null() {
        return E_INVALIDARG;
    }
    read(id, |c| {
        let (n, v) = c
            .headers
            .values()
            .nth(i as usize)
            .map_or((null(), null()), |(n, v)| (n.as_ptr(), v.as_ptr()));
        put(name, n);
        put(value, v)
    })
}

// A null call selects the library defaults. New handles snapshot those values.
macro_rules! setting {
    ($get:ident,$set:ident,$field:ident,$ty:ty) => {
        extern "system" fn $get(id: Handle, out: *mut $ty) -> HRESULT {
            if id != 0 {
                return read(id, |c| put(out, c.settings.$field));
            }
            let lib = LIB.lock();
            if lib.clients == 0 {
                return E_HC_NOT_INITIALISED;
            }
            put(out, lib.defaults.$field)
        }
        extern "system" fn $set(id: Handle, value: $ty) -> HRESULT {
            if id != 0 {
                return update(id, |c| c.settings.$field = value);
            }
            let mut lib = LIB.lock();
            if lib.clients == 0 {
                return E_HC_NOT_INITIALISED;
            }
            lib.defaults.$field = value;
            S_OK
        }
    };
}

setting!(
    HCHttpCallRequestGetRetryAllowed,
    HCHttpCallRequestSetRetryAllowed,
    retry,
    bool
);
setting!(
    HCHttpCallRequestGetTimeout,
    HCHttpCallRequestSetTimeout,
    timeout,
    u32
);
setting!(
    HCHttpCallRequestGetTimeoutWindow,
    HCHttpCallRequestSetTimeoutWindow,
    window,
    u32
);
setting!(
    HCHttpCallRequestGetRetryDelay,
    HCHttpCallRequestSetRetryDelay,
    delay,
    u32
);

extern "system" fn HCHttpCallRequestGetRetryCacheId(id: Handle, out: *mut u32) -> HRESULT {
    read(id, |c| put(out, c.retry_cache_id))
}
extern "system" fn HCHttpCallRequestSetRetryCacheId(id: Handle, value: u32) -> HRESULT {
    update(id, |c| c.retry_cache_id = value)
}

extern "system" fn HCHttpCallPerformAsync(id: Handle, block: *mut AsyncBlock) -> HRESULT {
    if block.is_null() {
        return E_INVALIDARG;
    }
    let hr = update(id, |c| {
        c.performed = true;
        if c.trace && ETW.load(Ordering::Relaxed) {
            tracing::trace!(id, "HTTP request completed offline");
        }
    });
    if hr != S_OK {
        return hr;
    }
    // The operation completes successfully. The transport error belongs to
    // the response. Release the table lock before any immediate callback.
    let hr = xasync::finished(
        block,
        HCHttpCallPerformAsync as *const () as *const c_void,
        S_OK,
    );
    if hr < 0
        && let Some(c) = LIB.lock().calls.get_mut(&id)
    {
        c.performed = false;
    }
    hr
}

extern "system" fn HCHttpCallResponseGetNetworkErrorCode(
    id: Handle,
    error: *mut HRESULT,
    platform: *mut u32,
) -> HRESULT {
    if error.is_null() || platform.is_null() {
        return E_INVALIDARG;
    }
    read(id, |c| {
        // The second field is the underlying Win32 ERROR_NETWORK_UNREACHABLE.
        put(error, if c.performed { E_HC_NO_NETWORK } else { S_OK });
        put(
            platform,
            if c.performed {
                UNREACHABLE as u32 & 0xffff
            } else {
                0
            },
        )
    })
}

extern "system" fn HCHttpCallResponseGetPlatformNetworkErrorMessage(
    id: Handle,
    out: *mut Text,
) -> HRESULT {
    read(id, |c| {
        put(
            out,
            if c.performed {
                c"Network unreachable".as_ptr()
            } else {
                c"".as_ptr()
            },
        )
    })
}

// No response was received. In particular there is no HTTP status or body.
extern "system" fn HCHttpCallResponseGetStatusCode(id: Handle, out: *mut u32) -> HRESULT {
    read(id, |_| put(out, 0))
}
extern "system" fn HCHttpCallResponseGetNumHeaders(id: Handle, out: *mut u32) -> HRESULT {
    read(id, |_| put(out, 0))
}
extern "system" fn HCHttpCallResponseGetHeader(id: Handle, name: Text, out: *mut Text) -> HRESULT {
    if name.is_null() {
        return E_INVALIDARG;
    }
    read(id, |_| put(out, null()))
}
extern "system" fn HCHttpCallResponseGetHeaderAtIndex(
    id: Handle,
    _i: u32,
    name: *mut Text,
    value: *mut Text,
) -> HRESULT {
    if name.is_null() || value.is_null() {
        return E_INVALIDARG;
    }
    read(id, |_| {
        put(name, null());
        put(value, null());
        E_INVALIDARG
    })
}
extern "system" fn HCHttpCallResponseGetResponseString(id: Handle, out: *mut Text) -> HRESULT {
    read(id, |_| put(out, c"".as_ptr()))
}
extern "system" fn HCHttpCallResponseGetResponseBodyBytesSize(
    id: Handle,
    out: *mut usize,
) -> HRESULT {
    read(id, |_| put(out, 0))
}
extern "system" fn HCHttpCallResponseGetResponseBodyBytes(
    id: Handle,
    _size: usize,
    _buffer: *mut u8,
    used: *mut usize,
) -> HRESULT {
    read(id, |_| if used.is_null() { S_OK } else { put(used, 0) })
}

extern "system" fn HCHttpCallSetTracing(id: Handle, enabled: bool) -> HRESULT {
    update(id, |c| c.trace = enabled)
}

extern "system" fn HCTraceSetEtwEnabled(enabled: bool) {
    ETW.store(enabled, Ordering::Relaxed);
}

extern "system" fn HCSettingsGetTraceLevel(out: *mut u32) -> HRESULT {
    put(
        out,
        if tracing::enabled!(tracing::Level::TRACE) {
            5
        } else {
            0
        },
    )
}

// Win64 passes the fixed prefix in the same registers for variadic calls.
// Route metadata only. Never interpret guest printf arguments or record
// request data, which may contain private headers.
extern "C" fn HCTraceImplMessage(_area: *const c_void, level: u32, _format: Text) {
    if ETW.load(Ordering::Relaxed) && (1..=5).contains(&level) {
        tracing::trace!(level, "HTTP client trace event");
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "httpclient",
        dlls: &["libhttpclient.gdk.dll"],
        exports: vec![
            hle_export!(HCCleanup),
            hle_export!(HCCleanupAsync),
            hle_export!(HCHttpCallCloseHandle),
            hle_export!(HCHttpCallCreate),
            hle_export!(HCHttpCallDuplicateHandle),
            hle_export!(HCHttpCallGetRequestUrl),
            hle_export!(HCHttpCallPerformAsync),
            hle_export!(HCHttpCallRequestGetHeaderAtIndex),
            hle_export!(HCHttpCallRequestGetNumHeaders),
            hle_export!(HCHttpCallRequestGetRequestBodyBytes),
            hle_export!(HCHttpCallRequestGetRetryAllowed),
            hle_export!(HCHttpCallRequestGetRetryCacheId),
            hle_export!(HCHttpCallRequestGetRetryDelay),
            hle_export!(HCHttpCallRequestGetTimeout),
            hle_export!(HCHttpCallRequestGetTimeoutWindow),
            hle_export!(HCHttpCallRequestGetUrl),
            hle_export!(HCHttpCallRequestSetHeader),
            hle_export!(HCHttpCallRequestSetRequestBodyBytes),
            hle_export!(HCHttpCallRequestSetRequestBodyString),
            hle_export!(HCHttpCallRequestSetRetryAllowed),
            hle_export!(HCHttpCallRequestSetRetryCacheId),
            hle_export!(HCHttpCallRequestSetRetryDelay),
            hle_export!(HCHttpCallRequestSetTimeout),
            hle_export!(HCHttpCallRequestSetTimeoutWindow),
            hle_export!(HCHttpCallRequestSetUrl),
            hle_export!(HCHttpCallResponseGetHeader),
            hle_export!(HCHttpCallResponseGetHeaderAtIndex),
            hle_export!(HCHttpCallResponseGetNetworkErrorCode),
            hle_export!(HCHttpCallResponseGetNumHeaders),
            hle_export!(HCHttpCallResponseGetPlatformNetworkErrorMessage),
            hle_export!(HCHttpCallResponseGetResponseBodyBytes),
            hle_export!(HCHttpCallResponseGetResponseBodyBytesSize),
            hle_export!(HCHttpCallResponseGetResponseString),
            hle_export!(HCHttpCallResponseGetStatusCode),
            hle_export!(HCHttpCallSetTracing),
            hle_export!(HCInitialize),
            hle_export!(HCSettingsGetTraceLevel),
            hle_export!(HCTraceImplMessage),
            hle_export!(HCTraceSetEtwEnabled),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::null_mut;
    use std::sync::atomic::AtomicU32;

    static SERIAL: Mutex<()> = Mutex::new(());
    fn create() -> Handle {
        let mut handle = 0;
        assert_eq!(HCHttpCallCreate(&mut handle), S_OK);
        assert_ne!(handle, 0);
        handle
    }

    #[test]
    fn registry_follows_switch() {
        let enabled = vx_core::switch::on_unless_off("REVIVE_HLE_HTTPCLIENT");
        let modules = super::super::all_with(false);
        let found = modules.iter().find(|m| m.serves("libHttpClient.GDK.dll"));
        assert_eq!(found.is_some(), enabled);
        let m = module();
        assert_eq!(m.exports.len(), 39);
        assert!(m.exports.iter().all(|v| v.address != 0));
        assert!(m.exports.windows(2).all(|pair| pair[0].name < pair[1].name));
    }

    #[test]
    fn initialization_and_handles_are_reference_counted() {
        let _guard = SERIAL.lock();
        let mut id = 1;
        assert_eq!(HCHttpCallCreate(&mut id), E_HC_NOT_INITIALISED);
        assert_eq!(id, 0);
        assert_eq!(HCInitialize(null()), S_OK);
        assert_eq!(HCInitialize(null()), S_OK);
        HCCleanup();
        let id = create();
        let dup = HCHttpCallDuplicateHandle(id);
        assert_eq!(dup, id);
        assert_eq!(HCHttpCallCloseHandle(id), S_OK);
        assert_eq!(HCHttpCallRequestSetRetryCacheId(dup, 37), S_OK);
        let mut value = 0;
        assert_eq!(HCHttpCallRequestGetRetryCacheId(dup, &mut value), S_OK);
        assert_eq!(value, 37);
        assert_eq!(HCHttpCallCloseHandle(dup), S_OK);
        assert_eq!(HCHttpCallDuplicateHandle(id), 0);
        assert_eq!(HCHttpCallCloseHandle(id), E_INVALIDARG);
        HCCleanup();
        assert_eq!(LIB.lock().clients, 0);
    }

    #[test]
    fn request_owns_bytes_and_case_insensitive_headers() {
        let _guard = SERIAL.lock();
        HCInitialize(null());
        let id = create();
        assert_eq!(
            HCHttpCallRequestSetUrl(id, c"POST".as_ptr(), c"https://example.invalid".as_ptr()),
            S_OK
        );
        let (mut method, mut url, mut direct) = (null(), null(), null());
        assert_eq!(HCHttpCallRequestGetUrl(id, &mut method, &mut url), S_OK);
        assert_eq!(HCHttpCallGetRequestUrl(id, &mut direct), S_OK);
        assert_eq!(direct, url);
        assert_eq!(copy_text(method).unwrap().as_c_str(), c"POST");
        assert_eq!(
            copy_text(url).unwrap().as_c_str(),
            c"https://example.invalid"
        );
        let (mut n, mut v, mut count) = (null(), null(), 0);
        for (name, value) in [(c"Accept", c"A"), (c"ACCEPT", c"B")] {
            assert_eq!(
                HCHttpCallRequestSetHeader(id, name.as_ptr(), value.as_ptr(), false),
                S_OK
            );
        }
        assert_eq!(HCHttpCallRequestGetNumHeaders(id, &mut count), S_OK);
        assert_eq!(count, 1);
        assert_eq!(
            HCHttpCallRequestGetHeaderAtIndex(id, 0, &mut n, &mut v),
            S_OK
        );
        assert_eq!(copy_text(n).unwrap().as_c_str(), c"Accept");
        assert_eq!(copy_text(v).unwrap().as_c_str(), c"B");
        assert_eq!(
            HCHttpCallRequestGetHeaderAtIndex(id, 1, &mut n, &mut v),
            S_OK
        );
        assert!(n.is_null() && v.is_null());

        let mut body = [1, 0, 254];
        let mut bytes = null();
        assert_eq!(
            HCHttpCallRequestSetRequestBodyBytes(id, body.as_ptr(), 3),
            S_OK
        );
        body.fill(42);
        assert_eq!(
            HCHttpCallRequestGetRequestBodyBytes(id, &mut bytes, &mut count),
            S_OK
        );
        assert_eq!(count, 3);
        // SAFETY: this live call owns the three bytes until the next setter.
        assert_eq!(unsafe { std::slice::from_raw_parts(bytes, 3) }, [1, 0, 254]);
        assert_eq!(
            HCHttpCallRequestSetRequestBodyString(id, c"ok".as_ptr()),
            S_OK
        );
        assert_eq!(
            HCHttpCallRequestGetRequestBodyBytes(id, &mut bytes, &mut count),
            S_OK
        );
        assert_eq!(count, 2);
        // SAFETY: this live call owns the returned bytes.
        assert_eq!(unsafe { std::slice::from_raw_parts(bytes, 2) }, b"ok");
        assert_eq!(
            HCHttpCallRequestSetRequestBodyBytes(id, null(), 3),
            E_INVALIDARG
        );
        assert_eq!(
            HCHttpCallRequestGetUrl(id, null_mut(), &mut url),
            E_INVALIDARG
        );
        HCHttpCallCloseHandle(id);
        HCCleanup();
    }

    #[test]
    fn defaults_are_copied_at_creation_and_reset_at_cleanup() {
        let _guard = SERIAL.lock();
        HCInitialize(null());
        let first = create();
        assert_eq!(HCHttpCallRequestSetTimeout(0, 47), S_OK);
        let next = create();
        assert_eq!(HCHttpCallRequestSetRetryAllowed(next, false), S_OK);
        assert_eq!(HCHttpCallRequestSetRetryDelay(next, 5), S_OK);
        assert_eq!(HCHttpCallRequestSetTimeoutWindow(next, 15), S_OK);
        let (mut v, mut retry) = (0, true);
        assert_eq!(HCHttpCallRequestGetTimeout(first, &mut v), S_OK);
        assert_eq!(v, 30);
        assert_eq!(HCHttpCallRequestGetTimeout(next, &mut v), S_OK);
        assert_eq!(v, 47);
        assert_eq!(HCHttpCallRequestGetTimeoutWindow(next, &mut v), S_OK);
        assert_eq!(v, 15);
        assert_eq!(HCHttpCallRequestGetRetryDelay(next, &mut v), S_OK);
        assert_eq!(v, 5);
        assert_eq!(HCHttpCallRequestGetRetryAllowed(next, &mut retry), S_OK);
        assert!(!retry);
        HCHttpCallCloseHandle(first);
        HCHttpCallCloseHandle(next);
        HCCleanup();
        HCInitialize(null());
        assert_eq!(HCHttpCallRequestGetTimeout(0, &mut v), S_OK);
        assert_eq!(v, 30);
        HCCleanup();
    }

    #[test]
    fn offline_response_and_cleanup_complete_on_the_requested_port() {
        let _guard = SERIAL.lock();
        static DONE: AtomicU32 = AtomicU32::new(0);
        extern "system" fn done(_: *mut AsyncBlock) {
            DONE.fetch_add(1, Ordering::Relaxed);
        }
        let mut queue = null();
        assert_eq!(xasync::XTaskQueueCreate(0, 0, &mut queue), S_OK);
        let mut block = AsyncBlock {
            queue,
            context: null_mut(),
            callback: Some(done),
            internal: [0; 4],
        };
        HCInitialize(null());
        let id = create();
        let (mut err, mut code) = (1, 1);
        assert_eq!(
            HCHttpCallResponseGetNetworkErrorCode(id, &mut err, &mut code),
            S_OK
        );
        assert_eq!((err, code), (S_OK, 0));
        assert_eq!(HCHttpCallPerformAsync(id, null_mut()), E_INVALIDARG);
        assert_eq!(HCHttpCallPerformAsync(id, &mut block), S_OK);
        assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);
        assert_eq!(DONE.load(Ordering::Relaxed), 0);
        assert!(xasync::XTaskQueueDispatch(queue, 1, 0));
        assert_eq!(DONE.load(Ordering::Relaxed), 1);
        assert_eq!(
            HCHttpCallPerformAsync(id, &mut block),
            E_HC_PERFORM_ALREADY_CALLED
        );
        assert_eq!(
            HCHttpCallRequestSetTimeout(id, 1),
            E_HC_PERFORM_ALREADY_CALLED
        );
        assert_eq!(
            HCHttpCallResponseGetNetworkErrorCode(id, &mut err, &mut code),
            S_OK
        );
        assert_eq!((err, code), (E_HC_NO_NETWORK, 1231));
        assert_eq!(HCHttpCallResponseGetStatusCode(id, &mut code), S_OK);
        assert_eq!(code, 0);
        let mut used = usize::MAX;
        assert_eq!(
            HCHttpCallResponseGetResponseBodyBytesSize(id, &mut used),
            S_OK
        );
        assert_eq!(used, 0);
        let mut guard = [0xab];
        assert_eq!(
            HCHttpCallResponseGetResponseBodyBytes(id, 1, guard.as_mut_ptr(), &mut used),
            S_OK
        );
        assert_eq!(guard, [0xab]);
        let mut s = null();
        assert_eq!(HCHttpCallResponseGetResponseString(id, &mut s), S_OK);
        assert_eq!(copy_text(s).unwrap().as_c_str(), c"");
        assert_eq!(
            HCHttpCallResponseGetHeader(id, c"Date".as_ptr(), &mut s),
            S_OK
        );
        assert!(s.is_null());
        HCHttpCallCloseHandle(id);
        assert_eq!(HCCleanupAsync(&mut block), S_OK);
        assert_eq!(xasync::XAsyncGetStatus(&mut block, true), S_OK);
        assert!(xasync::XTaskQueueDispatch(queue, 1, 0));
        assert_eq!(DONE.load(Ordering::Relaxed), 2);
        assert!(!xasync::XTaskQueueDispatch(queue, 1, 0));
        xasync::XTaskQueueCloseHandle(queue);
        assert_eq!(LIB.lock().clients, 0);
    }
}
