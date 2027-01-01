//! C AVX2 variant, compiled by `build.rs` only on `x86_64` (see `have_c_avx2`).

#[cfg(have_c_avx2)]
mod ffi {
    unsafe extern "C" {
        pub fn gakode_kernels_chunks_one_range(ptr: *const u8, len: usize, lo: u8, hi: u8) -> usize;
        pub fn gakode_kernels_chunks_two_ranges(
            ptr: *const u8,
            len: usize,
            lo1: u8,
            hi1: u8,
            lo2: u8,
            hi2: u8,
        ) -> usize;
    }
}

#[cfg(have_c_avx2)]
pub fn printable_ascii_len(bytes: &[u8]) -> usize {
    if !std::is_x86_feature_detected!("avx2") {
        return crate::chunked::printable_ascii_len(bytes);
    }
    // SAFETY: avx2 checked above; the C routine reads only whole 32-byte
    // chunks starting at `ptr` and never advances past `len`.
    let head = unsafe { ffi::gakode_kernels_chunks_one_range(bytes.as_ptr(), bytes.len(), 0x20, 0x7E) };
    head + crate::chunked::printable_ascii_len(&bytes[head..])
}

#[cfg(have_c_avx2)]
pub fn clean_text_len(bytes: &[u8]) -> usize {
    if !std::is_x86_feature_detected!("avx2") {
        return crate::chunked::clean_text_len(bytes);
    }
    // SAFETY: see printable_ascii_len above.
    let head = unsafe {
        ffi::gakode_kernels_chunks_two_ranges(bytes.as_ptr(), bytes.len(), 0x20, 0x7E, 0x09, 0x0A)
    };
    head + crate::chunked::clean_text_len(&bytes[head..])
}

#[cfg(not(have_c_avx2))]
pub use crate::chunked::{clean_text_len, printable_ascii_len};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agrees_with_scalar_on_fixtures() {
        for input in [
            &b""[..],
            b"hello",
            b"0123456789012345678901234567890123456789",
            b"ab\nc",
            b"ab\n\tc\x01d",
            b"ab\x80c",
        ] {
            assert_eq!(
                printable_ascii_len(input),
                crate::scalar::printable_ascii_len(input)
            );
            assert_eq!(clean_text_len(input), crate::scalar::clean_text_len(input));
        }
    }
}
