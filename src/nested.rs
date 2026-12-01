use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use crate::bridge::RType;
use crate::harness::{JSON_VALUES, Rng, trap_values, value};

const MAX_DEPTH: usize = 3;
const MAX_LEAVES: usize = 64;
const INNER_LIMIT: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Codec {
    Json,
    Base64 { url: bool, pad: bool },
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn base64_encode(bytes: &[u8], url: bool, pad: bool) -> String {
    let table = if url { URL_SAFE } else { STANDARD };
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for k in 0..=chunk.len() {
            out.push(char::from(table[((n >> (18 - 6 * k)) & 0x3f) as usize]));
        }
        if pad {
            for _ in chunk.len()..3 {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(s: &str) -> Option<(Vec<u8>, bool, bool)> {
    let pad = s.ends_with('=');
    let body = s.trim_end_matches('=');
    if body.len() < 4 || s.len() - body.len() > 2 || (pad && !s.len().is_multiple_of(4)) {
        return None;
    }
    let has = |set: &[u8]| body.bytes().any(|b| set.contains(&b));
    let url = match (has(b"-_"), has(b"+/")) {
        (true, true) => return None,
        (true, false) => true,
        (false, true) => false,
        (false, false) => !pad,
    };
    let table = if url { URL_SAFE } else { STANDARD };
    let (mut acc, mut bits, mut out) = (0u32, 0u32, Vec::new());
    for c in body.bytes() {
        let v = table.iter().position(|&x| x == c)? as u32;
        acc = ((acc << 6) | v) & 0xFFFF;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    (base64_encode(&out, url, pad) == s).then_some((out, url, pad))
}

fn decode(s: &str) -> Option<(Codec, Value)> {
    let structured = |v: &Value| v.is_object() || v.is_array();
    let start = s.trim_start();
    if start.starts_with('{') || start.starts_with('[') {
        let v: Value = serde_json::from_str(s).ok()?;
        return structured(&v).then_some((Codec::Json, v));
    }
    let (bytes, url, pad) = base64_decode(s)?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    structured(&v).then_some((Codec::Base64 { url, pad }, v))
}

fn encode(v: &Value, codec: Codec) -> String {
    let text = serde_json::to_string(v).unwrap_or_default();
    match codec {
        Codec::Json => text,
        Codec::Base64 { url, pad } => base64_encode(text.as_bytes(), url, pad),
    }
}

fn leaves(v: &Value, path: &str, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                let key = k.replace('~', "~0").replace('/', "~1");
                leaves(x, &format!("{path}/{key}"), out);
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                leaves(x, &format!("{path}/{i}"), out);
            }
        }
        _ if out.len() < MAX_LEAVES => out.push(path.to_string()),
        _ => {}
    }
}

fn looks_like_date(s: &str) -> bool {
    static NUMERIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*(?:[+-]?\d{4,6}-\d{1,2}|\d{1,4}/\d{1,2}/\d{1,4})").expect("valid regex")
    });
    static MONTH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\b(?:jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?(?:\s|,|$)")
            .expect("valid regex")
    });
    s.len() <= 80
        && s.bytes().any(|b| b.is_ascii_digit())
        && (NUMERIC.is_match(s) || MONTH.is_match(s))
}

#[derive(Clone, Copy)]
struct Parts {
    y: i64,
    mo: i64,
    d: i64,
    h: i64,
    mi: i64,
    s: i64,
    ms: i64,
}

const DEFAULT_PARTS: Parts = Parts {
    y: 2026,
    mo: 11,
    d: 25,
    h: 10,
    mi: 0,
    s: 0,
    ms: 0,
};

fn parts(s: &str) -> Parts {
    static ISO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(\d{4})-(\d{1,2})-(\d{1,2})(?:[Tt ](\d{1,2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?)?",
        )
        .expect("valid regex")
    });
    let Some(c) = ISO.captures(s) else {
        return DEFAULT_PARTS;
    };
    let n = |i: usize, default: i64| {
        c.get(i)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(default)
    };
    Parts {
        y: n(1, DEFAULT_PARTS.y),
        mo: n(2, DEFAULT_PARTS.mo).clamp(1, 12),
        d: n(3, DEFAULT_PARTS.d).clamp(1, 31),
        h: n(4, 0).clamp(0, 23),
        mi: n(5, 0).clamp(0, 59),
        s: n(6, 0).clamp(0, 59),
        ms: n(7, 0).clamp(0, 999),
    }
}

fn weekday(y: i64, m: i64, d: i64) -> usize {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    usize::try_from((days + 4).rem_euclid(7)).unwrap_or(0)
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

const DATE_EDGES: &[&str] = &[
    "2026-02-29",
    "2024-02-29T12:00:00Z",
    "2026-13-01T00:00:00Z",
    "2026-11-31T00:00:00Z",
    "2026-11-25T24:00:00Z",
    "2026-11-25T23:59:60Z",
    "1969-12-31T23:59:59.999Z",
    "0000-01-01T00:00:00Z",
    "-000001-01-01T00:00:00Z",
    "+275760-09-13T00:00:00.000Z",
    "+275760-09-13T00:00:00.001Z",
    "not a date",
];

fn dates(p: Parts, local: bool) -> Vec<String> {
    let Parts {
        y,
        mo,
        d,
        h,
        mi,
        s,
        ms,
    } = p;
    let long = MONTHS[usize::try_from(mo - 1).unwrap_or(0) % 12];
    let mon = &long[..3];
    let wd = WEEKDAYS[weekday(y, mo, d)];
    let yy = y.rem_euclid(100);
    let date = format!("{y:04}-{mo:02}-{d:02}");
    let time = format!("{h:02}:{mi:02}:{s:02}");
    let mut out = vec![
        format!("{date}T{time}Z"),
        format!("{date}T{time}.{ms:03}Z"),
        format!("{date}T{time}+05:30"),
        format!("{date}T{time}.{ms:03}-08:00"),
        format!("{date}T{h:02}:{mi:02}Z"),
        date.clone(),
        format!("{y:04}-{mo:02}"),
        format!("{y:04}"),
        format!("{date}T{time}.{ms:03}123Z"),
        format!("{date} {time}Z"),
        format!("{date}t{time}z"),
        format!("{date}T{time}+0530"),
        format!("+{y:06}-{mo:02}-{d:02}T{time}Z"),
        format!("{wd}, {d:02} {mon} {y:04} {time} GMT"),
        format!("{wd} {mon} {d:02} {y:04} {time} GMT+0000 (Coordinated Universal Time)"),
        format!("{mon} {d}, {y:04} {time} UTC"),
        format!("{long} {d}, {y:04} {h:02}:{mi:02} GMT"),
        format!("{d} {mon} {y:04} {time} +0000"),
        format!("{mon} {d}, {yy:02} {h:02}:{mi:02} GMT"),
        format!("{y:04}/{mo:02}/{d:02} {time} GMT"),
        format!("{y:04}-{mo}-{d}T{h}:{mi:02}:{s:02}Z"),
    ];
    if local {
        let sept = if mo == 9 { "Sept" } else { long };
        out.extend([
            format!("{date}T{time}"),
            format!("{date} {time}"),
            format!("{mon} {d}, {y:04}"),
            format!("{y:04}/{mo}/{d}"),
            format!("{mo}/{d}/{y:04}"),
            format!("{sept} {d}, {yy:02}"),
            format!("{wd} {mon} {d} {y:04} {time} (Coordinated Universal Time)"),
        ]);
    }
    out.extend(DATE_EDGES.iter().map(|e| e.to_string()));
    out
}

fn random_date(seed: &str, local: bool, rng: &mut Rng) -> String {
    const YEARS: [i64; 10] = [1900, 1969, 1970, 1999, 2000, 2021, 2026, 2038, 2100, 9999];
    let mut p = parts(seed);
    if rng.below(4) != 0 {
        p = Parts {
            y: YEARS[rng.below(YEARS.len())],
            mo: 1 + rng.below(12) as i64,
            d: 1 + rng.below(31) as i64,
            h: rng.below(24) as i64,
            mi: rng.below(60) as i64,
            s: rng.below(60) as i64,
            ms: rng.below(1000) as i64,
        };
    }
    let all = dates(p, local);
    all[rng.below(all.len())].clone()
}

fn numbers() -> Vec<Value> {
    trap_values(&RType::Int, false)
        .into_iter()
        .chain(trap_values(&RType::F64, false))
        .filter(Value::is_number)
        .collect()
}

fn candidates(leaf: &Value, local: bool, depth: usize) -> Vec<Value> {
    let mut out = match leaf {
        Value::String(s) => {
            let inner = if depth < MAX_DEPTH {
                variants_at(s, local, depth + 1, INNER_LIMIT)
            } else {
                Vec::new()
            };
            if !inner.is_empty() {
                inner.into_iter().map(Value::String).collect()
            } else if looks_like_date(s) {
                dates(parts(s), local)
                    .into_iter()
                    .map(Value::String)
                    .collect()
            } else {
                trap_values(&RType::Str, false)
            }
        }
        Value::Number(_) => numbers(),
        Value::Bool(b) => vec![Value::Bool(!b)],
        Value::Null => serde_json::from_str::<Vec<Value>>(JSON_VALUES).unwrap_or_default(),
        _ => Vec::new(),
    };
    out.push(Value::Null);
    out.retain(|c| c != leaf);
    out
}

fn variants_at(s: &str, local: bool, depth: usize, limit: usize) -> Vec<String> {
    let Some((codec, decoded)) = decode(s) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    leaves(&decoded, "", &mut paths);
    let options: Vec<Vec<Value>> = paths
        .iter()
        .map(|p| {
            decoded
                .pointer(p)
                .map_or_else(Vec::new, |leaf| candidates(leaf, local, depth))
        })
        .collect();
    let longest = options.iter().map(Vec::len).max().unwrap_or(0);
    let mut seen = HashSet::from([s.to_string()]);
    let mut out = Vec::new();
    for k in 0..longest {
        for (path, choices) in paths.iter().zip(&options) {
            let Some(choice) = choices.get(k) else {
                continue;
            };
            let mut changed = decoded.clone();
            if let Some(slot) = changed.pointer_mut(path) {
                *slot = choice.clone();
            }
            let text = encode(&changed, codec);
            if seen.insert(text.clone()) {
                out.push(text);
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

fn random_leaf(leaf: &Value, local: bool, rng: &mut Rng, depth: usize) -> Value {
    if rng.below(12) == 0 {
        return Value::Null;
    }
    let pick = |all: Vec<Value>, rng: &mut Rng| all[rng.below(all.len())].clone();
    match leaf {
        Value::String(s) => {
            if depth < MAX_DEPTH
                && let Some(inner) = random_variant(s, local, rng, depth + 1)
            {
                Value::String(inner)
            } else if looks_like_date(s) && rng.below(5) != 0 {
                Value::String(random_date(s, local, rng))
            } else if rng.below(2) == 0 {
                pick(trap_values(&RType::Str, false), rng)
            } else {
                value(&RType::Str, rng, false)
            }
        }
        Value::Number(_) => {
            let v = value(&RType::F64, rng, false);
            if v.is_number() && rng.below(2) == 0 {
                v
            } else {
                pick(numbers(), rng)
            }
        }
        Value::Bool(_) => Value::Bool(rng.below(2) == 0),
        _ => value(&RType::Json, rng, false),
    }
}

fn random_variant(s: &str, local: bool, rng: &mut Rng, depth: usize) -> Option<String> {
    let (codec, mut decoded) = decode(s)?;
    let mut paths = Vec::new();
    leaves(&decoded, "", &mut paths);
    if paths.is_empty() {
        return None;
    }
    for _ in 0..1 + rng.below(2) {
        let path = &paths[rng.below(paths.len())];
        if let Some(slot) = decoded.pointer_mut(path) {
            *slot = random_leaf(slot, local, rng, depth);
        }
    }
    Some(encode(&decoded, codec))
}

fn with_arg(seed: &Value, index: usize, text: String) -> Value {
    let mut args = seed["args"].as_array().cloned().unwrap_or_default();
    args[index] = Value::String(text);
    let mut case = json!({ "fn": seed["fn"], "args": args });
    if seed["kwargs"].as_object().is_some_and(|k| !k.is_empty()) {
        case["kwargs"] = seed["kwargs"].clone();
    }
    case
}

pub(crate) fn cases(seeds: &[Value], count: usize, salt: u64, local: bool) -> Vec<Value> {
    if count == 0 {
        return Vec::new();
    }
    let mut slots: BTreeMap<&str, Vec<(&Value, usize)>> = BTreeMap::new();
    for seed in seeds {
        let (Some(name), Some(args)) = (seed["fn"].as_str(), seed["args"].as_array()) else {
            continue;
        };
        for (i, arg) in args.iter().enumerate() {
            if arg.as_str().is_some_and(|s| decode(s).is_some()) {
                slots.entry(name).or_default().push((seed, i));
            }
        }
    }
    let mut out = Vec::new();
    for (name, slots) in slots {
        let mut seen = HashSet::new();
        let mut made = Vec::new();
        if salt == 0 {
            let each = count.div_ceil(slots.len()).max(1);
            let lists: Vec<Vec<Value>> = slots
                .iter()
                .map(|&(seed, i)| {
                    variants_at(seed["args"][i].as_str().unwrap_or_default(), local, 0, each)
                        .into_iter()
                        .map(|text| with_arg(seed, i, text))
                        .collect()
                })
                .collect();
            let longest = lists.iter().map(Vec::len).max().unwrap_or(0);
            'all: for k in 0..longest {
                for case in lists.iter().filter_map(|l| l.get(k)) {
                    if seen.insert(case.to_string()) {
                        made.push(case.clone());
                        if made.len() >= count {
                            break 'all;
                        }
                    }
                }
            }
        } else {
            let mut rng = Rng::new(
                name.bytes().fold(0xA076_1D64_78BD_642F, |h, b| {
                    (h ^ u64::from(b)).wrapping_mul(0x100_0000_01B3)
                }) ^ salt,
            );
            let mut attempts = 0;
            while made.len() < count && attempts < count * 4 {
                attempts += 1;
                let (seed, i) = slots[rng.below(slots.len())];
                let original = seed["args"][i].as_str().unwrap_or_default();
                if let Some(text) = random_variant(original, local, &mut rng, 0)
                    && text != original
                {
                    let case = with_arg(seed, i, text);
                    if seen.insert(case.to_string()) {
                        made.push(case);
                    }
                }
            }
        }
        out.extend(made);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAYLOAD: &str = "eyJhdCI6IjIwMjYtMTEtMjVUMTA6MDA6MDBaIn0";

    fn inner_at(text: &str) -> String {
        let (_, v) = decode(text).unwrap();
        v["at"].as_str().unwrap_or_default().to_string()
    }

    #[test]
    fn base64_and_base64url_json_decode_and_encode_back_the_same_way() {
        let (codec, v) = decode(PAYLOAD).unwrap();
        assert_eq!(
            codec,
            Codec::Base64 {
                url: true,
                pad: false
            }
        );
        assert_eq!(v, json!({ "at": "2026-11-25T10:00:00Z" }));
        assert_eq!(encode(&v, codec), PAYLOAD);
        let padded = "eyJhIjpbMSwyXX0=";
        let (codec, v) = decode(padded).unwrap();
        assert_eq!(
            codec,
            Codec::Base64 {
                url: false,
                pad: true
            }
        );
        assert_eq!(encode(&v, codec), padded);
        assert_eq!(decode(r#"{"a": 1}"#).unwrap().0, Codec::Json);
        for plain in [
            "",
            "abc",
            "hello",
            "abcd",
            "null",
            "42",
            "\"x\"",
            "{not json",
            "ünï",
        ] {
            assert!(decode(plain).is_none(), "{plain}");
        }
    }

    #[test]
    fn a_recorded_payload_gets_its_date_in_other_shapes() {
        let seed = json!({ "fn": "payloadDate", "args": [PAYLOAD], "ok": "x" });
        let made = cases(std::slice::from_ref(&seed), 200, 0, false);
        let ats: Vec<String> = made
            .iter()
            .map(|c| inner_at(c["args"][0].as_str().unwrap()))
            .collect();
        for shape in [
            "2026-11-25T10:00:00+05:30",
            "2026-11-25",
            "Wed, 25 Nov 2026 10:00:00 GMT",
            "Nov 25, 26 10:00 GMT",
        ] {
            assert!(ats.iter().any(|a| a == shape), "{shape}: {ats:?}");
        }
        assert!(
            made.iter()
                .all(|c| c.get("ok").is_none() && c["fn"] == "payloadDate")
        );
        assert!(
            !ats.iter().any(|a| a == "Nov 25, 2026"),
            "local shapes need a pinned clock"
        );
        let pinned = cases(std::slice::from_ref(&seed), 200, 0, true);
        assert!(
            pinned
                .iter()
                .any(|c| inner_at(c["args"][0].as_str().unwrap()) == "Nov 25, 2026")
        );
    }

    #[test]
    fn numbers_strings_and_nested_payloads_change_too() {
        let inner = base64_encode(br#"{"n":5}"#, false, true);
        let outer =
            serde_json::to_string(&json!({ "name": "x", "token": inner, "on": true })).unwrap();
        let seed = json!({ "fn": "f", "args": [1, outer] });
        let made = cases(std::slice::from_ref(&seed), 500, 0, false);
        let decoded: Vec<Value> = made
            .iter()
            .map(|c| decode(c["args"][1].as_str().unwrap()).unwrap().1)
            .collect();
        assert!(made.iter().all(|c| c["args"][0] == 1));
        assert!(decoded.iter().any(|v| v["on"] == false));
        assert!(decoded.iter().any(|v| v["name"] == "İstanbul"));
        assert!(decoded.iter().any(|v| {
            v["token"]
                .as_str()
                .and_then(decode)
                .is_some_and(|(_, t)| t["n"] == json!(i64::MAX))
        }));
    }

    #[test]
    fn fuzz_salts_give_other_valid_payloads_and_replay() {
        let seed = json!({ "fn": "payloadDate", "args": [PAYLOAD] });
        let one = cases(std::slice::from_ref(&seed), 50, 7, false);
        assert_eq!(one, cases(std::slice::from_ref(&seed), 50, 7, false));
        assert_ne!(one, cases(std::slice::from_ref(&seed), 50, 8, false));
        assert!(one.len() >= 25, "{}", one.len());
        assert!(
            one.iter()
                .all(|c| decode(c["args"][0].as_str().unwrap()).is_some())
        );
        assert!(cases(&[json!({ "fn": "f", "args": ["plain"] })], 50, 7, false).is_empty());
    }

    #[test]
    fn a_count_of_zero_makes_no_cases() {
        let seed = json!({ "fn": "payloadDate", "args": [PAYLOAD] });
        assert!(cases(std::slice::from_ref(&seed), 0, 0, false).is_empty());
        assert!(cases(std::slice::from_ref(&seed), 0, 7, false).is_empty());
    }
}
