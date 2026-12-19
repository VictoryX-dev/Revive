//! Accessibility: speech synthesis for the title's narration. No voice is
//! installed here, and every stream is valid WAVE audio of no length, so
//! narration is silent.
// shortcut: silent speech. The host's engine (SAPI through COM, or WinRT
// speech synthesis) needs COM bindings this crate has only in diagnostics
// builds, plus voice enumeration and SSML the title sends (slot 0xa8); the
// title then plays the empty stream and goes on.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::{c_char, c_void};

use super::xgameruntime::{
    Guid, HRESULT, Interface, Methods, Object, S_OK, add_ref, missing, put, text,
};

/// Closed captions, high contrast, speech to text and synthesis.
pub const PROVIDER: Guid = Guid::new(
    0x3e24_1977,
    0x6237,
    0x41e9,
    [0x85, 0x59, 0x10, 0x2c, 0x2d, 0x99, 0x83, 0xf1],
);
/// Unchanged since 2020.
pub const IID: Guid = Guid::new(
    0xd722_b373,
    0x8c4d,
    0x4692,
    [0x9e, 0x51, 0xd6, 0xad, 0x9b, 0x37, 0xaa, 0x7d],
);

pub static OBJECT: Object = Object::new("accessibility", &VTABLE);
pub const INTERFACES: &[Interface] = &[(PROVIDER, IID, &OBJECT)];

/// A WAVE file of 16 kHz mono 16-bit PCM with no samples: RIFF size 36,
/// a 16-byte format chunk (PCM, 1 channel, 16,000 Hz, 32,000 bytes/s,
/// block 2, 16 bits), an empty data chunk.
const SILENCE: [u8; 44] =
    *b"RIFF\x24\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x80\x3e\0\0\0\x7d\0\0\x02\0\x10\0data\0\0\0\0";

/// Synthesizers and streams hold nothing, so their handles are fixed
/// addresses and closing them is free.
static SYNTHESIZER: u8 = 0;
static STREAM: u8 = 0;

type This = *const Object;

/// No voice is installed, so the callback never runs.
extern "system" fn enumerate_voices(
    _: This,
    _context: *mut c_void,
    _callback: *const c_void,
) -> HRESULT {
    S_OK
}
extern "system" fn create(_: This, out: *mut *const u8) -> HRESULT {
    put(out, &raw const SYNTHESIZER)
}
extern "system" fn close(_: This, _: *const u8) -> HRESULT {
    S_OK
}
extern "system" fn set_default_voice(_: This, _: *const u8) -> HRESULT {
    S_OK
}
extern "system" fn set_custom_voice(_: This, _: *const u8, _voice: *const c_char) -> HRESULT {
    S_OK
}
extern "system" fn create_stream(
    _: This,
    _: *const u8,
    words: *const c_char,
    out: *mut *const u8,
) -> HRESULT {
    tracing::debug!(text = text(words).unwrap_or_default(), "speech: silent");
    put(out, &raw const STREAM)
}
extern "system" fn stream_size(_: This, _: *const u8, out: *mut usize) -> HRESULT {
    put(out, SILENCE.len())
}
extern "system" fn stream_data(
    _: This,
    _: *const u8,
    size: usize,
    buffer: *mut u8,
    used: *mut usize,
) -> HRESULT {
    if buffer.is_null() || size < SILENCE.len() {
        return super::xasync::E_NOT_SUFFICIENT_BUFFER;
    }
    // SAFETY: the buffer holds `size` bytes, checked above.
    unsafe { buffer.copy_from_nonoverlapping(SILENCE.as_ptr(), SILENCE.len()) };
    if !used.is_null() {
        // SAFETY: checked non-null.
        unsafe { used.write(SILENCE.len()) };
    }
    S_OK
}

static VTABLE: Methods<22> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),      // 0x18 closed captions
    missing::<4> as *const (),      // 0x20
    missing::<5> as *const (),      // 0x28 high contrast
    missing::<6> as *const (),      // 0x30 speech to text
    missing::<7> as *const (),      // 0x38
    enumerate_voices as *const (),  // 0x40
    create as *const (),            // 0x48
    close as *const (),             // 0x50
    set_default_voice as *const (), // 0x58
    set_custom_voice as *const (),  // 0x60
    create_stream as *const (),     // 0x68 from text
    close as *const (),             // 0x70 a stream
    stream_size as *const (),       // 0x78
    stream_data as *const (),       // 0x80
    missing::<17> as *const (),     // 0x88 speech to text
    missing::<18> as *const (),     // 0x90
    missing::<19> as *const (),     // 0x98
    missing::<20> as *const (),     // 0xa0
    create_stream as *const (),     // 0xa8 from SSML
]);

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};

    use super::super::xasync::E_NOT_SUFFICIENT_BUFFER;

    fn le16(bytes: &[u8], at: usize) -> u16 {
        u16::from_le_bytes([bytes[at], bytes[at + 1]])
    }

    fn le32(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    #[test]
    fn interface_binds_the_accessibility_provider_to_its_object() {
        assert_eq!(INTERFACES.len(), 1);
        let entry = &INTERFACES[0];
        assert_eq!(entry.0, PROVIDER);
        assert_eq!(entry.1, IID);
        assert!(std::ptr::eq(entry.2, &OBJECT));
        assert_ne!(PROVIDER, IID);
    }

    #[test]
    fn synths_and_streams_share_fixed_handles_and_reject_null_outputs() {
        let mut synth = null();
        assert_eq!(create(null(), &mut synth), S_OK);
        assert!(!synth.is_null());
        let mut synth_again = null();
        assert_eq!(create(null(), &mut synth_again), S_OK);
        assert_eq!(synth, synth_again);
        assert_eq!(
            create(null(), null_mut()),
            super::super::xasync::E_INVALIDARG
        );

        let mut stream = null();
        assert_eq!(
            create_stream(null(), synth, c"Hello narration".as_ptr(), &mut stream),
            S_OK
        );
        assert!(!stream.is_null());
        let mut stream_again = null();
        assert_eq!(
            create_stream(null(), synth, null(), &mut stream_again),
            S_OK
        );
        assert_eq!(stream, stream_again);
        assert_eq!(
            create_stream(null(), synth, c"x".as_ptr(), null_mut()),
            super::super::xasync::E_INVALIDARG
        );

        assert_eq!(close(null(), synth), S_OK);
        assert_eq!(close(null(), stream), S_OK);
        assert_eq!(close(null(), null()), S_OK);
        assert_eq!(set_default_voice(null(), synth), S_OK);
        assert_eq!(set_default_voice(null(), null()), S_OK);
        assert_eq!(set_custom_voice(null(), synth, c"voice".as_ptr()), S_OK);
        assert_eq!(set_custom_voice(null(), null(), null()), S_OK);
        assert_eq!(enumerate_voices(null(), null_mut(), null()), S_OK);
    }

    #[test]
    fn stream_size_and_empty_wave_header_are_sixteen_khz_mono_pcm() {
        let mut size = 0usize;
        assert_eq!(stream_size(null(), null(), &mut size), S_OK);
        assert_eq!(size, 44);
        assert_eq!(
            stream_size(null(), null(), null_mut()),
            super::super::xasync::E_INVALIDARG
        );

        let mut bytes = [0xCCu8; 64];
        let mut used = 0usize;
        assert_eq!(
            stream_data(null(), null(), bytes.len(), bytes.as_mut_ptr(), &mut used),
            S_OK
        );
        assert_eq!(used, 44);
        assert!(bytes[44..].iter().all(|&b| b == 0xCC));
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(le32(&bytes, 4), 36);
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(&bytes[12..16], b"fmt ");
        assert_eq!(le32(&bytes, 16), 16);
        assert_eq!(le16(&bytes, 20), 1);
        assert_eq!(le16(&bytes, 22), 1);
        assert_eq!(le32(&bytes, 24), 16_000);
        assert_eq!(le32(&bytes, 28), 32_000);
        assert_eq!(le16(&bytes, 32), 2);
        assert_eq!(le16(&bytes, 34), 16);
        assert_eq!(&bytes[36..40], b"data");
        assert_eq!(le32(&bytes, 40), 0);

        let mut exact = [0u8; 44];
        assert_eq!(
            stream_data(null(), null(), exact.len(), exact.as_mut_ptr(), null_mut()),
            S_OK
        );
        assert_eq!(&exact[..], &bytes[..44]);
    }

    #[test]
    fn stream_data_refuses_a_null_or_short_buffer_without_touching_it() {
        let mut bytes = [0xAAu8; 44];
        let mut used = 0x1234usize;
        assert_eq!(
            stream_data(null(), null(), 43, bytes.as_mut_ptr(), &mut used),
            E_NOT_SUFFICIENT_BUFFER
        );
        assert!(bytes.iter().all(|&b| b == 0xAA));
        assert_eq!(used, 0x1234);
        assert_eq!(
            stream_data(null(), null(), bytes.len(), null_mut(), &mut used),
            E_NOT_SUFFICIENT_BUFFER
        );
        assert_eq!(used, 0x1234);
        assert_eq!(
            stream_data(null(), null(), 100, null_mut(), null_mut()),
            E_NOT_SUFFICIENT_BUFFER
        );
        let mut zero = [0x55u8; 44];
        assert_eq!(
            stream_data(null(), null(), 0, zero.as_mut_ptr(), &mut used),
            E_NOT_SUFFICIENT_BUFFER
        );
        assert!(zero.iter().all(|&b| b == 0x55));
        assert_eq!(used, 0x1234);
    }
}
