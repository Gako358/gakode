//! Safe, allocation-free chunked variant (SWAR byte-range test), 8 bytes at a time.

const LO_MASK: u64 = 0x0101_0101_0101_0101;
const HI_MASK: u64 = 0x8080_8080_8080_8080;

/// Per-byte lane: `0x80` when that byte is strictly less than `n`, else `0x00`. Requires `n <= 127`.
fn hasless(x: u64, n: u8) -> u64 {
    x.wrapping_sub(LO_MASK * n as u64) & !x & HI_MASK
}

/// Per-byte lane: `0x80` when that byte is strictly greater than `n`, else `0x00`. Requires `n <= 127`.
fn hasmore(x: u64, n: u8) -> u64 {
    (x.wrapping_add(LO_MASK * (127 - n as u64)) | x) & HI_MASK
}

fn reject_one_range(chunk: u64, lo: u8, hi: u8) -> u64 {
    hasless(chunk, lo) | hasmore(chunk, hi)
}

fn run_len_one_range(bytes: &[u8], lo: u8, hi: u8, tail: fn(&[u8]) -> usize) -> usize {
    let mut total = 0usize;
    let mut rest = bytes;
    while rest.len() >= 8 {
        let chunk = u64::from_le_bytes(rest[..8].try_into().expect("8-byte slice"));
        let reject = reject_one_range(chunk, lo, hi);
        if reject != 0 {
            return total + (reject.trailing_zeros() / 8) as usize;
        }
        total += 8;
        rest = &rest[8..];
    }
    total + tail(rest)
}

fn run_len_two_ranges(
    bytes: &[u8],
    lo1: u8,
    hi1: u8,
    lo2: u8,
    hi2: u8,
    tail: fn(&[u8]) -> usize,
) -> usize {
    let mut total = 0usize;
    let mut rest = bytes;
    while rest.len() >= 8 {
        let chunk = u64::from_le_bytes(rest[..8].try_into().expect("8-byte slice"));
        let reject = reject_one_range(chunk, lo1, hi1) & reject_one_range(chunk, lo2, hi2);
        if reject != 0 {
            return total + (reject.trailing_zeros() / 8) as usize;
        }
        total += 8;
        rest = &rest[8..];
    }
    total + tail(rest)
}

pub fn printable_ascii_len(bytes: &[u8]) -> usize {
    run_len_one_range(bytes, 0x20, 0x7E, crate::scalar::printable_ascii_len)
}

pub fn clean_text_len(bytes: &[u8]) -> usize {
    run_len_two_ranges(bytes, 0x20, 0x7E, 0x09, 0x0A, crate::scalar::clean_text_len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agrees_with_scalar_on_fixtures() {
        for input in [
            &b""[..],
            b"hello",
            b"hello world, this is more than eight bytes",
            b"ab\nc",
            b"ab\n\tc\x01d",
            b"ab\x80c",
            b"12345678901234567890123456789012345678",
        ] {
            assert_eq!(
                printable_ascii_len(input),
                crate::scalar::printable_ascii_len(input)
            );
            assert_eq!(clean_text_len(input), crate::scalar::clean_text_len(input));
        }
    }
}
