//! `std::arch` AVX2 variant: count whole leading 32-byte chunks that match,
//! then hand the remainder (including any chunk containing a mismatch) to
//! the safe chunked variant, which finds the exact boundary.

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    unsafe fn chunks_one_range(bytes: &[u8], lo: u8, hi: u8) -> usize {
        // SAFETY: AVX2 intrinsics used below require the `avx2` target feature,
        // enabled on this function; every load reads exactly 32 bytes starting
        // within `rest`, which is only entered while `rest.len() >= 32`.
        unsafe {
            let lo_v = _mm256_set1_epi8(lo as i8);
            let hi_v = _mm256_set1_epi8(hi as i8);
            let mut total = 0usize;
            let mut rest = bytes;
            while rest.len() >= 32 {
                let data = _mm256_loadu_si256(rest.as_ptr().cast());
                let clamped = _mm256_min_epu8(_mm256_max_epu8(data, lo_v), hi_v);
                let eq = _mm256_cmpeq_epi8(clamped, data);
                let mask = _mm256_movemask_epi8(eq) as u32;
                if mask != 0xFFFF_FFFF {
                    break;
                }
                total += 32;
                rest = &rest[32..];
            }
            total
        }
    }

    #[target_feature(enable = "avx2")]
    unsafe fn chunks_two_ranges(bytes: &[u8], lo1: u8, hi1: u8, lo2: u8, hi2: u8) -> usize {
        // SAFETY: see chunks_one_range; same bound and feature requirements.
        unsafe {
            let lo1_v = _mm256_set1_epi8(lo1 as i8);
            let hi1_v = _mm256_set1_epi8(hi1 as i8);
            let lo2_v = _mm256_set1_epi8(lo2 as i8);
            let hi2_v = _mm256_set1_epi8(hi2 as i8);
            let mut total = 0usize;
            let mut rest = bytes;
            while rest.len() >= 32 {
                let data = _mm256_loadu_si256(rest.as_ptr().cast());
                let c1 = _mm256_cmpeq_epi8(_mm256_min_epu8(_mm256_max_epu8(data, lo1_v), hi1_v), data);
                let c2 = _mm256_cmpeq_epi8(_mm256_min_epu8(_mm256_max_epu8(data, lo2_v), hi2_v), data);
                let eq = _mm256_or_si256(c1, c2);
                let mask = _mm256_movemask_epi8(eq) as u32;
                if mask != 0xFFFF_FFFF {
                    break;
                }
                total += 32;
                rest = &rest[32..];
            }
            total
        }
    }

    pub fn printable_ascii_len(bytes: &[u8]) -> usize {
        if !std::is_x86_feature_detected!("avx2") {
            return crate::chunked::printable_ascii_len(bytes);
        }
        // SAFETY: avx2 checked above.
        let head = unsafe { chunks_one_range(bytes, 0x20, 0x7E) };
        head + crate::chunked::printable_ascii_len(&bytes[head..])
    }

    pub fn clean_text_len(bytes: &[u8]) -> usize {
        if !std::is_x86_feature_detected!("avx2") {
            return crate::chunked::clean_text_len(bytes);
        }
        // SAFETY: avx2 checked above.
        let head = unsafe { chunks_two_ranges(bytes, 0x20, 0x7E, 0x09, 0x0A) };
        head + crate::chunked::clean_text_len(&bytes[head..])
    }
}

#[cfg(target_arch = "x86_64")]
pub use x86::{clean_text_len, printable_ascii_len};

#[cfg(not(target_arch = "x86_64"))]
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
