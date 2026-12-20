//! Command signatures: the record layout of indirect execution. Kept for
//! translating it later.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use crate::object::{
    self, COMMAND_SIGNATURE, E_INVALIDARG, HRESULT, Iid, Object, Table, This, guid,
};
use crate::resource::PAGEABLE_IIDS;

const SIGNATURE_IIDS: [Iid; 4] = [
    guid(
        0xc36a797c,
        0xec80,
        0x4f0a,
        [0x89, 0x85, 0xa7, 0xb2, 0x47, 0x50, 0x82, 0xd1],
    ),
    PAGEABLE_IIDS[0],
    PAGEABLE_IIDS[1],
    PAGEABLE_IIDS[2],
];

#[repr(C)]
pub(crate) struct Desc {
    stride: u32,
    count: u32,
    /// Each a type and up to three 32-bit fields.
    arguments: *const [u32; 4],
    nodes: u32,
}

#[repr(C)]
struct Signature {
    object: Object,
    stride: u32,
    arguments: Vec<[u32; 4]>,
}

/// Device method.
pub(crate) extern "system" fn create(
    _: This,
    desc: *const Desc,
    _root: This,
    iid: *const Iid,
    out: *mut This,
) -> HRESULT {
    // SAFETY: the title passes a description (null is tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    if desc.arguments.is_null() && desc.count > 0 {
        return E_INVALIDARG;
    }
    let arguments = if desc.count == 0 {
        Vec::new()
    } else {
        // SAFETY: the title passes `count` argument descriptions.
        unsafe { std::slice::from_raw_parts(desc.arguments, desc.count as usize) }.to_vec()
    };
    tracing::debug!(stride = desc.stride, ?arguments, "command signature: created");
    let signature = Box::new(Signature {
        object: Object::new(&FUNCTIONS),
        stride: desc.stride,
        arguments,
    });
    object::hand_out(COMMAND_SIGNATURE, signature, iid, &SIGNATURE_IIDS, out)
}

/// A signature's record stride and arguments (type, then up to three
/// fields each).
pub(crate) fn layout<'a>(this: This) -> Option<(u32, &'a [[u32; 4]])> {
    if this.is_null() {
        return None;
    }
    // SAFETY: the title passes one of our signatures.
    let s = unsafe { &*this.cast::<Signature>() };
    Some((s.stride, &s.arguments))
}

extern "system" fn query(this: This, iid: *const Iid, out: *mut This) -> HRESULT {
    let found = object::is(iid, &SIGNATURE_IIDS).then_some(this);
    object::answer(COMMAND_SIGNATURE, iid, found, out)
}
extern "system" fn release(this: This) -> u32 {
    object::release_boxed::<Signature>(this)
}

/// IUnknown 3, object 4, device child 1.
static FUNCTIONS: Table<24> = {
    let mut f = object::d3d12_object(object::missing_table::<COMMAND_SIGNATURE, 24>());
    f[0] = query as *const ();
    f[2] = release as *const ();
    f[7] = object::parent_device as *const (); // 0x38
    Table(f)
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::{E_INVALIDARG, E_NOINTERFACE, E_POINTER, S_FALSE, S_OK};

    fn sig_desc(stride: u32, count: u32, arguments: *const [u32; 4]) -> Desc {
        Desc {
            stride,
            count,
            arguments,
            nodes: 0,
        }
    }

    #[test]
    fn create_rejects_missing_desc_and_arguments_without_list() {
        let iid = SIGNATURE_IIDS[0];
        let mut out: This = std::ptr::null();
        let hr = create(
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            &iid,
            &mut out,
        );
        assert_eq!(hr, E_INVALIDARG);
        assert!(out.is_null());
        let d = sig_desc(24, 1, std::ptr::null());
        let hr = create(std::ptr::null(), &d, std::ptr::null(), &iid, &mut out);
        assert_eq!(hr, E_INVALIDARG);
        assert!(out.is_null());
        let d = sig_desc(24, 0, std::ptr::null());
        let hr = create(std::ptr::null(), &d, std::ptr::null(), &iid, &mut out);
        assert_eq!(hr, S_OK);
        assert!(!out.is_null());
        assert!(layout(out).is_some_and(|(_, args)| args.is_empty()));
        assert_eq!(release(out), 0);
    }

    #[test]
    fn create_copies_arguments_and_layout_reads_them() {
        let mut args = [[1u32, 2, 3, 4], [9, 0, 0, 0]];
        let d = sig_desc(32, 2, args.as_ptr());
        let mut out: This = std::ptr::null();
        let hr = create(
            std::ptr::null(),
            &d,
            std::ptr::null(),
            &SIGNATURE_IIDS[1],
            &mut out,
        );
        assert_eq!(hr, S_OK);
        args[0][0] = 99;
        let (stride, got) = layout(out).expect("layout of our signature");
        assert_eq!(stride, 32);
        assert_eq!(got, &[[1, 2, 3, 4], [9, 0, 0, 0]]);
        // SAFETY: `out` is our live signature object.
        let table = unsafe { &*out }.table();
        assert_eq!(table, FUNCTIONS.0.as_ptr());
        assert!(layout(std::ptr::null()).is_none());
        assert_eq!(release(out), 0);
    }

    #[test]
    fn unknown_interface_null_probe_and_null_out() {
        let d = sig_desc(16, 0, std::ptr::null());
        let bad = [0xABu8; 16];
        let sentinel: This = std::ptr::NonNull::dangling().as_ptr();
        let mut out: This = sentinel;
        let hr = create(std::ptr::null(), &d, std::ptr::null(), &bad, &mut out);
        assert_eq!(hr, E_NOINTERFACE);
        assert!(out.is_null());
        out = sentinel;
        let hr = create(
            std::ptr::null(),
            &d,
            std::ptr::null(),
            std::ptr::null(),
            &mut out,
        );
        assert_eq!(hr, E_NOINTERFACE);
        assert!(out.is_null());
        let hr = create(
            std::ptr::null(),
            &d,
            std::ptr::null(),
            &SIGNATURE_IIDS[0],
            std::ptr::null_mut(),
        );
        assert_eq!(hr, S_FALSE);
        let hr = create(
            std::ptr::null(),
            &d,
            std::ptr::null(),
            &bad,
            std::ptr::null_mut(),
        );
        assert_eq!(hr, E_POINTER);
    }

    #[test]
    fn query_accepts_every_listed_interface_and_counts_refs() {
        let d = sig_desc(8, 0, std::ptr::null());
        let mut out: This = std::ptr::null();
        let hr = create(
            std::ptr::null(),
            &d,
            std::ptr::null(),
            &SIGNATURE_IIDS[0],
            &mut out,
        );
        assert_eq!(hr, S_OK);
        let object = out;
        let sentinel: This = std::ptr::NonNull::dangling().as_ptr();
        let mut got: This = sentinel;
        assert_eq!(query(object, &[0x11; 16], &mut got), E_NOINTERFACE);
        assert!(got.is_null());
        got = sentinel;
        assert_eq!(query(object, std::ptr::null(), &mut got), E_NOINTERFACE);
        assert!(got.is_null());
        assert_eq!(
            query(object, &SIGNATURE_IIDS[0], std::ptr::null_mut()),
            E_POINTER
        );
        for known in [
            SIGNATURE_IIDS[0],
            PAGEABLE_IIDS[0],
            PAGEABLE_IIDS[1],
            PAGEABLE_IIDS[2],
        ] {
            let mut got: This = std::ptr::null();
            assert_eq!(query(object, &known, &mut got), S_OK);
            assert_eq!(got, object);
        }
        for expected in [4, 3, 2, 1, 0] {
            assert_eq!(release(object), expected);
        }
    }
}
