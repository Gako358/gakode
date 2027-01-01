use std::hint::black_box;
use std::time::Instant;

use gakode_kernels_experiment::{avx2_asm, avx2_c, avx2_rust, chunked, scalar};

type KernelFn = fn(&[u8]) -> usize;

struct ClassSpec {
    name: &'static str,
    len: usize,
    iterations: u32,
}

const CLASSES: &[ClassSpec] = &[
    ClassSpec { name: "0-15", len: 15, iterations: 500_000 },
    ClassSpec { name: "16-63", len: 63, iterations: 200_000 },
    ClassSpec { name: "64-255", len: 255, iterations: 50_000 },
    ClassSpec { name: "256-4095", len: 4095, iterations: 5_000 },
    ClassSpec { name: "4096-1048576", len: 1_048_576, iterations: 10 },
];

const SCENARIOS: &[&str] = &["clean", "early_stop", "non_ascii"];

const ROUNDS: u32 = 7;

fn scenario_bytes(scenario: &str, len: usize) -> Vec<u8> {
    match scenario {
        "clean" => vec![b'a'; len],
        "early_stop" => {
            let mut v = vec![b'a'; len];
            if len > 3 {
                v[3] = 0x01;
            }
            v
        }
        "non_ascii" => {
            const PATTERN: &[u8] =
                "caf\u{e9} au lait, na\u{ef}ve fa\u{e7}ade \u{2014} text with accents.\n".as_bytes();
            let mut v = Vec::with_capacity(len);
            while v.len() < len {
                let take = (len - v.len()).min(PATTERN.len());
                v.extend_from_slice(&PATTERN[..take]);
            }
            v
        }
        other => panic!("unknown scenario {other}"),
    }
}

fn main() {
    let printable_variants: &[(&str, KernelFn)] = &[
        ("scalar", scalar::printable_ascii_len),
        ("chunked", chunked::printable_ascii_len),
        ("avx2_rust", avx2_rust::printable_ascii_len),
        ("avx2_c", avx2_c::printable_ascii_len),
        ("avx2_asm", avx2_asm::printable_ascii_len),
    ];
    let clean_text_variants: &[(&str, KernelFn)] = &[
        ("scalar", scalar::clean_text_len),
        ("chunked", chunked::clean_text_len),
        ("avx2_rust", avx2_rust::clean_text_len),
        ("avx2_c", avx2_c::clean_text_len),
        ("avx2_asm", avx2_asm::clean_text_len),
    ];
    let functions: &[(&str, &[(&str, KernelFn)])] = &[
        ("printable_ascii_len", printable_variants),
        ("clean_text_len", clean_text_variants),
    ];

    #[cfg(target_arch = "x86_64")]
    let avx2_available = std::is_x86_feature_detected!("avx2");
    #[cfg(not(target_arch = "x86_64"))]
    let avx2_available = false;

    let mut rounds_json = String::new();
    let mut first = true;

    for (fn_name, variants) in functions {
        for class in CLASSES {
            for scenario in SCENARIOS {
                let data = scenario_bytes(scenario, class.len);
                let iterations = if *scenario == "clean" {
                    class.iterations
                } else {
                    class.iterations.saturating_mul(50)
                };
                for (variant_name, f) in *variants {
                    for round in 1..=ROUNDS {
                        let start = Instant::now();
                        let mut acc = 0usize;
                        for _ in 0..iterations {
                            acc = acc.wrapping_add(f(black_box(&data)));
                        }
                        black_box(acc);
                        let elapsed = start.elapsed();
                        let ns_per_call = elapsed.as_nanos() / iterations as u128;

                        if !first {
                            rounds_json.push(',');
                        }
                        first = false;
                        rounds_json.push_str(&format!(
                            "{{\"function\":\"{fn_name}\",\"class\":\"{}\",\"scenario\":\"{scenario}\",\"variant\":\"{variant_name}\",\"round\":{round},\"ns\":{ns_per_call}}}",
                            class.name,
                        ));
                    }
                }
            }
        }
    }

    println!(
        "{{\"schema\":1,\"avx2_available\":{avx2_available},\"classes\":[{}],\"scenarios\":[{}],\"variants\":[{}],\"rounds\":[{}]}}",
        CLASSES
            .iter()
            .map(|c| format!("\"{}\"", c.name))
            .collect::<Vec<_>>()
            .join(","),
        SCENARIOS
            .iter()
            .map(|s| format!("\"{s}\""))
            .collect::<Vec<_>>()
            .join(","),
        printable_variants
            .iter()
            .map(|(n, _)| format!("\"{n}\""))
            .collect::<Vec<_>>()
            .join(","),
        rounds_json,
    );
}
