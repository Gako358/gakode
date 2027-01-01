//! x86_64 assembly AVX2 variant, written with `asm!` so that `cc` is only
//! needed for the C variant.

#[cfg(target_arch = "x86_64")]
mod x86 {
    use std::arch::asm;

    #[target_feature(enable = "avx2")]
    unsafe fn chunks_one_range(ptr: *const u8, len: usize, lo: u8, hi: u8) -> usize {
        let mut ptr = ptr;
        let mut len = len;
        let count: usize;
        // SAFETY: `avx2` is enabled on this function and checked by the caller;
        // the loop only reads 32 bytes from `ptr` while `len >= 32`, advancing
        // both together, so it never reads past the original slice.
        unsafe {
            asm!(
                "vmovd xmm0, {lo:e}",
                "vpbroadcastb ymm8, xmm0",
                "vmovd xmm0, {hi:e}",
                "vpbroadcastb ymm9, xmm0",
                "xor {count}, {count}",
                "2:",
                "cmp {len}, 32",
                "jb 3f",
                "vmovdqu ymm0, [{ptr}]",
                "vpmaxub ymm1, ymm0, ymm8",
                "vpminub ymm1, ymm1, ymm9",
                "vpcmpeqb ymm1, ymm1, ymm0",
                "vpmovmskb {mask:e}, ymm1",
                "cmp {mask:e}, -1",
                "jne 3f",
                "add {ptr}, 32",
                "sub {len}, 32",
                "add {count}, 32",
                "jmp 2b",
                "3:",
                ptr = inout(reg) ptr,
                len = inout(reg) len,
                count = out(reg) count,
                lo = in(reg) lo as u32,
                hi = in(reg) hi as u32,
                mask = out(reg) _,
                out("xmm0") _,
                out("ymm1") _,
                out("ymm8") _,
                out("ymm9") _,
                options(nostack),
            );
        }
        let _ = (ptr, len);
        count
    }

    #[target_feature(enable = "avx2")]
    unsafe fn chunks_two_ranges(
        ptr: *const u8,
        len: usize,
        lo1: u8,
        hi1: u8,
        lo2: u8,
        hi2: u8,
    ) -> usize {
        let mut ptr = ptr;
        let mut len = len;
        let count: usize;
        // SAFETY: see chunks_one_range; same bound and feature requirements.
        unsafe {
            asm!(
                "vmovd xmm0, {lo1:e}",
                "vpbroadcastb ymm8, xmm0",
                "vmovd xmm0, {hi1:e}",
                "vpbroadcastb ymm9, xmm0",
                "vmovd xmm0, {lo2:e}",
                "vpbroadcastb ymm10, xmm0",
                "vmovd xmm0, {hi2:e}",
                "vpbroadcastb ymm11, xmm0",
                "xor {count}, {count}",
                "2:",
                "cmp {len}, 32",
                "jb 3f",
                "vmovdqu ymm0, [{ptr}]",
                "vpmaxub ymm1, ymm0, ymm8",
                "vpminub ymm1, ymm1, ymm9",
                "vpcmpeqb ymm1, ymm1, ymm0",
                "vpmaxub ymm2, ymm0, ymm10",
                "vpminub ymm2, ymm2, ymm11",
                "vpcmpeqb ymm2, ymm2, ymm0",
                "vpor ymm1, ymm1, ymm2",
                "vpmovmskb {mask:e}, ymm1",
                "cmp {mask:e}, -1",
                "jne 3f",
                "add {ptr}, 32",
                "sub {len}, 32",
                "add {count}, 32",
                "jmp 2b",
                "3:",
                ptr = inout(reg) ptr,
                len = inout(reg) len,
                count = out(reg) count,
                lo1 = in(reg) lo1 as u32,
                hi1 = in(reg) hi1 as u32,
                lo2 = in(reg) lo2 as u32,
                hi2 = in(reg) hi2 as u32,
                mask = out(reg) _,
                out("xmm0") _,
                out("ymm1") _,
                out("ymm2") _,
                out("ymm8") _,
                out("ymm9") _,
                out("ymm10") _,
                out("ymm11") _,
                options(nostack),
            );
        }
        let _ = (ptr, len);
        count
    }

    pub fn printable_ascii_len(bytes: &[u8]) -> usize {
        if !std::is_x86_feature_detected!("avx2") {
            return crate::chunked::printable_ascii_len(bytes);
        }
        // SAFETY: avx2 checked above.
        let head = unsafe { chunks_one_range(bytes.as_ptr(), bytes.len(), 0x20, 0x7E) };
        head + crate::chunked::printable_ascii_len(&bytes[head..])
    }

    pub fn clean_text_len(bytes: &[u8]) -> usize {
        if !std::is_x86_feature_detected!("avx2") {
            return crate::chunked::clean_text_len(bytes);
        }
        // SAFETY: avx2 checked above.
        let head =
            unsafe { chunks_two_ranges(bytes.as_ptr(), bytes.len(), 0x20, 0x7E, 0x09, 0x0A) };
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
