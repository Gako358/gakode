use gakode_kernels_experiment::{avx2_asm, avx2_c, avx2_rust, chunked, scalar};

type Variant = fn(&[u8]) -> usize;

const PRINTABLE_VARIANTS: &[(&str, Variant)] = &[
    ("scalar", scalar::printable_ascii_len),
    ("chunked", chunked::printable_ascii_len),
    ("avx2_rust", avx2_rust::printable_ascii_len),
    ("avx2_c", avx2_c::printable_ascii_len),
    ("avx2_asm", avx2_asm::printable_ascii_len),
];

const CLEAN_TEXT_VARIANTS: &[(&str, Variant)] = &[
    ("scalar", scalar::clean_text_len),
    ("chunked", chunked::clean_text_len),
    ("avx2_rust", avx2_rust::clean_text_len),
    ("avx2_c", avx2_c::clean_text_len),
    ("avx2_asm", avx2_asm::clean_text_len),
];

fn assert_all_agree(variants: &[(&str, Variant)], bytes: &[u8]) {
    let expected = variants[0].1(bytes);
    for (name, f) in variants {
        assert_eq!(
            f(bytes),
            expected,
            "{name} disagrees with {} on a {}-byte input",
            variants[0].0,
            bytes.len()
        );
    }
}

#[test]
fn every_byte_value_at_every_offset_0_to_64() {
    let mut buf = [b'a'; 96];
    for offset in 0..=64usize {
        for value in 0u8..=255 {
            let original = buf[offset];
            buf[offset] = value;
            assert_all_agree(PRINTABLE_VARIANTS, &buf);
            assert_all_agree(CLEAN_TEXT_VARIANTS, &buf);
            buf[offset] = original;
        }
    }
}

#[test]
fn unaligned_starts() {
    let buf = [b'a'; 160];
    for start in 0..40usize {
        assert_all_agree(PRINTABLE_VARIANTS, &buf[start..]);
        assert_all_agree(CLEAN_TEXT_VARIANTS, &buf[start..]);
    }
}

#[test]
fn lengths_around_16_32_and_64() {
    let buf = [b'a'; 80];
    for len in [14, 15, 16, 17, 18, 30, 31, 32, 33, 34, 62, 63, 64, 65, 66] {
        assert_all_agree(PRINTABLE_VARIANTS, &buf[..len]);
        assert_all_agree(CLEAN_TEXT_VARIANTS, &buf[..len]);
    }
}
