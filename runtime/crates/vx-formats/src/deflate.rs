//! Whole-buffer DEFLATE/zlib decompression, compression, and IEEE CRC-32
//! backed by Eric Biggers' `libdeflate`.
//!
//! DirectStorage requests and `SGD5` shader records already hold the entire
//! compressed stream in memory and know the destination buffer size up front,
//! so a non-streaming decompressor avoids the 32 KiB sliding-window state and
//! per-call framing overhead of streaming zlib.

use std::cell::RefCell;
use std::ffi::c_void;
use std::fmt;
use std::ptr::NonNull;

/// Failure returned by whole-buffer DEFLATE or zlib decompression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The compressed stream or its header/checksum is corrupt or truncated.
    BadData,
    /// The stream ended with fewer bytes than the exact expected output length.
    ShortOutput,
    /// The output buffer is smaller than the decompressed stream.
    InsufficientSpace,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadData => f.write_str("corrupt or truncated deflate stream"),
            Self::ShortOutput => f.write_str("deflate stream ended short of expected size"),
            Self::InsufficientSpace => f.write_str("deflate output exceeds destination buffer"),
        }
    }
}

impl std::error::Error for Error {}

struct Decompressor(NonNull<libdeflate_sys::libdeflate_decompressor>);

impl Decompressor {
    fn new() -> Self {
        // SAFETY: allocates a self-contained libdeflate decompressor state.
        let ptr = unsafe { libdeflate_sys::libdeflate_alloc_decompressor() };
        Self(NonNull::new(ptr).expect("libdeflate_alloc_decompressor returned null"))
    }
}

impl Drop for Decompressor {
    fn drop(&mut self) {
        // SAFETY: pointer was created by `libdeflate_alloc_decompressor` and is owned uniquely.
        unsafe { libdeflate_sys::libdeflate_free_decompressor(self.0.as_ptr()) };
    }
}

thread_local! {
    static DECOMPRESSOR: RefCell<Decompressor> = RefCell::new(Decompressor::new());
}

fn map_result(code: libdeflate_sys::libdeflate_result) -> Result<(), Error> {
    match code {
        libdeflate_sys::libdeflate_result_LIBDEFLATE_SUCCESS => Ok(()),
        libdeflate_sys::libdeflate_result_LIBDEFLATE_SHORT_OUTPUT => Err(Error::ShortOutput),
        libdeflate_sys::libdeflate_result_LIBDEFLATE_INSUFFICIENT_SPACE => {
            Err(Error::InsufficientSpace)
        }
        _ => Err(Error::BadData),
    }
}

/// Decompresses an RFC 1950 zlib stream from `source` into `out`, returning
/// the number of bytes written.
///
/// Streams that end shorter than `out` succeed and return the actual byte
/// count; trailing bytes after the zlib Adler-32 footer are ignored.
pub fn zlib_decompress(source: &[u8], out: &mut [u8]) -> Result<usize, Error> {
    DECOMPRESSOR.with_borrow_mut(|dec| {
        let mut written = 0usize;
        // SAFETY: `dec` is exclusively borrowed on this thread; `source` and `out`
        // are valid for `source.len()` and `out.len()` bytes respectively, and
        // non-null even when empty.
        let res = unsafe {
            libdeflate_sys::libdeflate_zlib_decompress(
                dec.0.as_ptr(),
                source.as_ptr().cast::<c_void>(),
                source.len(),
                out.as_mut_ptr().cast::<c_void>(),
                out.len(),
                &mut written,
            )
        };
        map_result(res)?;
        debug_assert!(written <= out.len());
        Ok(written)
    })
}

/// Decompresses an RFC 1950 zlib stream into `out` (cleared and reused,
/// preserving capacity) of up to `max_out` bytes without zero-initializing
/// the output memory first.
///
/// Streams shorter than `max_out` succeed with the actual decompressed length;
/// streams longer than `max_out` fail with [`Error::InsufficientSpace`].
/// On error `out` is left empty.
pub fn zlib_decompress_into_vec(
    source: &[u8],
    out: &mut Vec<u8>,
    max_out: usize,
) -> Result<usize, Error> {
    out.clear();
    out.reserve(max_out);
    let written = DECOMPRESSOR.with_borrow_mut(|dec| {
        let mut written = 0usize;
        // SAFETY: `libdeflate_zlib_decompress` only writes to `out[..max_out]` and
        // bounds-checks every back-reference against already-written bytes before
        // computing Adler-32 over `out[..written]`. On `LIBDEFLATE_SUCCESS`,
        // `out[..written]` is fully initialized and `written <= max_out`.
        let res = unsafe {
            libdeflate_sys::libdeflate_zlib_decompress(
                dec.0.as_ptr(),
                source.as_ptr().cast::<c_void>(),
                source.len(),
                out.as_mut_ptr().cast::<c_void>(),
                max_out,
                &mut written,
            )
        };
        map_result(res)?;
        Ok(written)
    })?;
    debug_assert!(written <= max_out);
    // SAFETY: `libdeflate_zlib_decompress` returned `LIBDEFLATE_SUCCESS` and
    // initialized exactly `written <= max_out <= out.capacity()` bytes.
    unsafe { out.set_len(written) };
    Ok(written)
}

/// Decompresses an RFC 1950 zlib stream into a freshly allocated buffer of up
/// to `max_out` bytes without zero-initializing the output memory first.
///
/// Streams shorter than `max_out` succeed with the actual decompressed length;
/// streams longer than `max_out` fail with [`Error::InsufficientSpace`].
pub fn zlib_decompress_vec(source: &[u8], max_out: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    zlib_decompress_into_vec(source, &mut out, max_out)?;
    Ok(out)
}

/// Decompresses a raw RFC 1951 DEFLATE stream whose exact uncompressed size is
/// `expected`, without zero-initializing the output buffer up front.
///
/// Rejects streams that are corrupt, truncated, shorter than `expected`, or
/// longer than `expected`.
pub fn deflate_decompress_exact_vec(source: &[u8], expected: usize) -> Result<Vec<u8>, Error> {
    let mut out = Vec::<u8>::with_capacity(expected);
    DECOMPRESSOR.with_borrow_mut(|dec| {
        // SAFETY: passing `NULL` for `actual_out_nbytes_ret` instructs libdeflate
        // to require `actual_out == expected`, returning `SHORT_OUTPUT` or
        // `INSUFFICIENT_SPACE` otherwise. On `LIBDEFLATE_SUCCESS`, all `expected`
        // bytes of `out` have been initialized.
        let res = unsafe {
            libdeflate_sys::libdeflate_deflate_decompress(
                dec.0.as_ptr(),
                source.as_ptr().cast::<c_void>(),
                source.len(),
                out.as_mut_ptr().cast::<c_void>(),
                expected,
                std::ptr::null_mut(),
            )
        };
        map_result(res)
    })?;
    // SAFETY: `libdeflate_deflate_decompress` returned `LIBDEFLATE_SUCCESS`
    // with `actual_out_nbytes_ret == NULL`, so `expected` bytes are initialized.
    unsafe { out.set_len(expected) };
    Ok(out)
}

/// Compresses `data` into an RFC 1950 zlib stream at `level` (0..=12, clamped).
pub fn zlib_compress(data: &[u8], level: i32) -> Vec<u8> {
    let level = level.clamp(0, 12);
    // SAFETY: `level` is in 0..=12, so `libdeflate_alloc_compressor` succeeds unless OOM.
    let comp = NonNull::new(unsafe { libdeflate_sys::libdeflate_alloc_compressor(level) })
        .expect("libdeflate_alloc_compressor returned null");
    // SAFETY: `comp` is valid; returns an upper bound on the compressed zlib size.
    let bound = unsafe { libdeflate_sys::libdeflate_zlib_compress_bound(comp.as_ptr(), data.len()) };
    let mut out = Vec::<u8>::with_capacity(bound);
    // SAFETY: `out` has capacity `bound` bytes and `data` has `data.len()` bytes.
    let written = unsafe {
        libdeflate_sys::libdeflate_zlib_compress(
            comp.as_ptr(),
            data.as_ptr().cast::<c_void>(),
            data.len(),
            out.as_mut_ptr().cast::<c_void>(),
            bound,
        )
    };
    // SAFETY: `comp` is owned exclusively and freed here.
    unsafe { libdeflate_sys::libdeflate_free_compressor(comp.as_ptr()) };
    assert!(
        written > 0 && written <= bound,
        "libdeflate_zlib_compress failed (written={written}, bound={bound})"
    );
    // SAFETY: `libdeflate_zlib_compress` initialized `written <= bound` bytes.
    unsafe { out.set_len(written) };
    out
}

/// Computes the IEEE 802.3 CRC-32 checksum of `data`, continuing from `init`.
#[inline]
pub fn crc32(init: u32, data: &[u8]) -> u32 {
    // SAFETY: `data.as_ptr()` is valid for `data.len()` bytes (and non-null when empty).
    unsafe { libdeflate_sys::libdeflate_crc32(init, data.as_ptr().cast::<c_void>(), data.len()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_zlib_and_edge_cases() {
        let payload: Vec<u8> = (0..131_072)
            .map(|i| ((i * 31) ^ (i >> 5) ^ ((i / 17) * 7)) as u8)
            .collect();
        let packed = zlib_compress(&payload, 6);
        assert!(packed.len() < payload.len());

        // Exact buffer
        let mut out = vec![0u8; payload.len()];
        assert_eq!(zlib_decompress(&packed, &mut out), Ok(payload.len()));
        assert_eq!(out, payload);

        // Oversized buffer (short stream allowed, as DirectStorage requires)
        let mut bigger = vec![0xAAu8; payload.len() + 4096];
        assert_eq!(zlib_decompress(&packed, &mut bigger), Ok(payload.len()));
        assert_eq!(&bigger[..payload.len()], payload.as_slice());

        // Trailing padding bytes after the zlib footer (allowed, matching zlib-rs)
        let mut padded = packed.clone();
        padded.extend_from_slice(&[0u8; 64]);
        let mut out2 = vec![0u8; payload.len()];
        assert_eq!(zlib_decompress(&padded, &mut out2), Ok(payload.len()));
        assert_eq!(out2, payload);

        // Uninitialized Vec fast path + reusable buffer fast path
        let unpacked_vec = zlib_decompress_vec(&packed, payload.len() + 1024).unwrap();
        assert_eq!(unpacked_vec, payload);
        let mut reused = Vec::with_capacity(payload.len() + 4096);
        let base_ptr = reused.as_ptr();
        let n = zlib_decompress_into_vec(&packed, &mut reused, payload.len() + 1024).unwrap();
        assert_eq!(n, payload.len());
        assert_eq!(reused, payload);
        assert_eq!(reused.as_ptr(), base_ptr, "reused Vec should not reallocate");
        assert_eq!(
            zlib_decompress_into_vec(&packed, &mut reused, payload.len() - 1),
            Err(Error::InsufficientSpace)
        );
        assert!(reused.is_empty(), "failed decompress leaves output empty");

        // Insufficient space rejected
        let mut too_small = vec![0u8; payload.len() - 1];
        assert_eq!(
            zlib_decompress(&packed, &mut too_small),
            Err(Error::InsufficientSpace)
        );
        assert_eq!(
            zlib_decompress_vec(&packed, payload.len() - 1),
            Err(Error::InsufficientSpace)
        );

        // Empty stream into 0-byte buffer succeeds; non-empty into 0-byte buffer fails
        let empty_packed = zlib_compress(&[], 3);
        assert_eq!(zlib_decompress(&empty_packed, &mut []), Ok(0));
        assert_eq!(zlib_decompress_vec(&empty_packed, 0), Ok(Vec::new()));
        assert_eq!(
            zlib_decompress(&packed, &mut []),
            Err(Error::InsufficientSpace)
        );

        // Corrupt checksum rejected
        let mut bad_crc = packed.clone();
        *bad_crc.last_mut().unwrap() ^= 1;
        assert_eq!(zlib_decompress(&bad_crc, &mut out), Err(Error::BadData));
    }

    #[test]
    fn raw_deflate_exact_checks_length() {
        let payload: Vec<u8> = (0..65_536)
            .map(|i| ((i & 0xFF) ^ ((i >> 7) * 13)) as u8)
            .collect();
        // Strip the 2-byte zlib header and 4-byte Adler-32 footer to get raw DEFLATE.
        let zlib = zlib_compress(&payload, 6);
        let raw = &zlib[2..zlib.len() - 4];

        assert_eq!(
            deflate_decompress_exact_vec(raw, payload.len()),
            Ok(payload.clone())
        );
        assert_eq!(
            deflate_decompress_exact_vec(raw, payload.len() + 1),
            Err(Error::ShortOutput)
        );
        assert_eq!(
            deflate_decompress_exact_vec(raw, payload.len() - 1),
            Err(Error::InsufficientSpace)
        );
        assert_eq!(
            deflate_decompress_exact_vec(&[0xFF, 0xFF, 0xFF], 64 << 20),
            Err(Error::BadData)
        );

        // Empty raw deflate stream
        let empty_zlib = zlib_compress(&[], 3);
        let empty_raw = &empty_zlib[2..empty_zlib.len() - 4];
        assert_eq!(deflate_decompress_exact_vec(empty_raw, 0), Ok(Vec::new()));
        assert_eq!(
            deflate_decompress_exact_vec(empty_raw, 1),
            Err(Error::ShortOutput)
        );
    }

    #[test]
    fn crc32_matches_zlib_rs() {
        assert_eq!(crc32(0, &[]), 0);
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
        let buf: Vec<u8> = (0..100_000).map(|i| (i * 17 + (i >> 3)) as u8).collect();
        assert_eq!(crc32(0, &buf), zlib_rs::crc32::crc32(0, &buf));
        let split = 37_123;
        let combined = crc32(crc32(0, &buf[..split]), &buf[split..]);
        assert_eq!(combined, zlib_rs::crc32::crc32(0, &buf));
    }
}
