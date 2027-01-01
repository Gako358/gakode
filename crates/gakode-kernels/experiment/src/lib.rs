#[path = "../../src/lib.rs"]
mod safe;

/// The naive byte-by-byte baseline, identical to the shipped `gakode-kernels` crate.
pub mod scalar {
    pub use crate::safe::{clean_text_len, printable_ascii_len};
}

pub mod avx2_asm;
pub mod avx2_c;
pub mod avx2_rust;
pub mod chunked;
