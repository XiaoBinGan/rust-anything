//! A hotpath (https://hotpath.rs) workload for the port: every case of `cases.jsonl`, checked
//! against the recording, then `bench.mjs`'s search over 50,000 strings.
//!
//! ```sh
//! cargo run --release --example hotpath_benchmark --features hotpath       # time per function
//! cargo run --release --example hotpath_benchmark --features hotpath-alloc # allocations
//! ```

use relevance_rs::port::{RelevanceIndex, relevance};
use serde_json::{Value, json};

#[hotpath::main(allocator = mimalloc::MiMalloc)]
fn main() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/cases.jsonl");
    let cases = std::fs::read_to_string(path).expect("reading cases.jsonl");
    let (mut checked, mut differ) = (0usize, 0usize);
    for line in cases.lines() {
        let case: Value = serde_json::from_str(line).expect("a JSON line");
        let args = case["args"].as_array().expect("args");
        let (Some(text), Some(pattern)) = (args[0].as_str(), args[1].as_str()) else {
            continue;
        };
        let got = relevance(text.into(), pattern.into(), args[2].clone());
        checked += 1;
        if !same(&got, &case) {
            differ += 1;
            eprintln!("differs from the recording: {line} -> {got:?}");
        }
    }
    assert_eq!(differ, 0, "{differ} of {checked} recorded cases differ");
    eprintln!("{checked} recorded cases match");

    let list = bench_list();
    for _ in 0..7 {
        let index = RelevanceIndex::new(list.clone());
        for query in [
            "mango",
            "riverr",
            "forest ocean",
            "glacer",
            "apple banana cherry",
            "the",
        ] {
            for options in [json!({}), json!({"isCaseSensitive": true})] {
                let _ = std::hint::black_box(index.run(query.into(), options));
            }
        }
    }
}

/// The result `relevance` gave against the case's `ok` or `error`, bit for bit.
fn same(got: &Result<f64, String>, case: &Value) -> bool {
    let want = match (&case["ok"], &case["error"]) {
        (Value::Number(n), _) => Ok(n.as_f64().expect("a number")),
        (Value::Object(marker), _) => Ok(match marker["$num"].as_str() {
            Some("-Infinity") => f64::NEG_INFINITY,
            Some("Infinity") => f64::INFINITY,
            Some("-0") => -0.0,
            other => panic!("unexpected marker {other:?}"),
        }),
        (_, Value::String(message)) => Err(message.as_str()),
        _ => panic!("a case with neither `ok` nor `error`"),
    };
    match (got, want) {
        (Ok(g), Ok(w)) => g.to_bits() == w.to_bits(),
        // The bridge sends the error class apart from the message.
        (Err(g), Err(w)) => g.strip_prefix("TypeError: ").unwrap_or(g) == w,
        _ => false,
    }
}

/// `bench.mjs`'s list: 50,000 strings of 2 to 6 words, from the same generator and seed.
fn bench_list() -> Vec<String> {
    let words: Vec<&str> = "the of and a to in is you that it he was for on are as with his they \
        at be this have from or one had by word but not what all were we when your can said there \
        use an each which she do how their if will up other about out many then them these so \
        some her would make like him into time has look two more write go see number no way could \
        people my than first water been call who oil its now find long down day did get come made \
        may part apple banana cherry orange mango grape lemon peach melon berry river mountain \
        forest ocean desert island valley canyon prairie glacier"
        .split_whitespace()
        .collect();
    let mut seed: u64 = 7;
    let mut next = || {
        seed = seed * 48271 % 2147483647;
        seed as f64 / 2147483647.0
    };
    (0..50_000)
        .map(|_| {
            let n = 2 + (next() * 5.0) as usize;
            (0..n)
                .map(|_| words[(next() * words.len() as f64) as usize])
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}
