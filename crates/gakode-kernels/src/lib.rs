#![forbid(unsafe_code)]

/// Length of the leading run of bytes in `0x20..=0x7E`.
pub fn printable_ascii_len(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|&&b| (0x20..=0x7E).contains(&b))
        .count()
}

/// Same as [`printable_ascii_len`], also accepting `b'\n'` and `b'\t'`.
pub fn clean_text_len(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take_while(|&&b| (0x20..=0x7E).contains(&b) || b == b'\n' || b == b'\t')
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_input_is_zero() {
        assert_eq!(printable_ascii_len(b""), 0);
        assert_eq!(clean_text_len(b""), 0);
    }

    #[test]
    fn full_run_is_whole_slice() {
        assert_eq!(printable_ascii_len(b"hello"), 5);
        assert_eq!(clean_text_len(b"hello"), 5);
    }

    #[test]
    fn printable_stops_before_newline() {
        assert_eq!(printable_ascii_len(b"ab\nc"), 2);
    }

    #[test]
    fn clean_text_accepts_newline_and_tab() {
        assert_eq!(clean_text_len(b"ab\n\tc\x01d"), 5);
    }

    #[test]
    fn both_stop_at_non_ascii() {
        assert_eq!(printable_ascii_len(b"ab\x80c"), 2);
        assert_eq!(clean_text_len(b"ab\x80c"), 2);
    }

    #[test]
    fn result_never_exceeds_length_and_is_utf8_boundary() {
        for byte in 0u8..=255 {
            let bytes = [b'a', byte, b'b'];
            let n = clean_text_len(&bytes);
            assert!(n <= bytes.len());
            assert!(std::str::from_utf8(&bytes[..n]).is_ok());
        }
    }
}
