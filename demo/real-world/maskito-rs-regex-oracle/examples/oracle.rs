//! The Rust side of the differential test against Node (see
//! `oracle/diff.js`).
//!
//! `oracle cases` reads cases as JSON lines on stdin and writes one result
//! line per case, in the format `oracle/diff.js` writes for Node.
//! `oracle bmp` writes the case-insensitive match sets for every BMP code
//! unit. `oracle bench` times a few patterns.

use std::io::{self, BufRead, BufWriter, Write};
use std::time::Instant;

use jsre::{ErrorKind, Match, MatchResult, RegExp};
use serde_json::{Map, Value, json};

fn units(v: &Value) -> Vec<u16> {
    v.as_array()
        .map(|a| a.iter().map(|x| x.as_u64().unwrap_or(0) as u16).collect())
        .unwrap_or_default()
}

fn jv(s: &[u16]) -> Value {
    Value::Array(s.iter().map(|&c| json!(c)).collect())
}

fn kind_name(k: ErrorKind) -> &'static str {
    match k {
        ErrorKind::SyntaxError => "SyntaxError",
        ErrorKind::TypeError => "TypeError",
        ErrorKind::RangeError => "RangeError",
    }
}

fn err_json(e: &jsre::JsError) -> Value {
    json!({ "err": [kind_name(e.kind), e.message] })
}

/// A match with positions (the `d` flag's `indices`).
fn pos_match(m: &Option<Match>) -> Value {
    let Some(m) = m else { return Value::Null };
    let caps: Vec<Value> = m
        .captures
        .iter()
        .map(|c| c.map_or(Value::Null, |(s, e)| json!([s, e])))
        .collect();
    let groups = m.groups.as_ref().map_or(Value::Null, |g| {
        Value::Array(
            g.iter()
                .map(|(n, v)| json!([jv(n), v.map_or(Value::Null, |(s, e)| json!([s, e]))]))
                .collect(),
        )
    });
    json!({ "i": m.index, "c": caps, "g": groups })
}

/// A match with texts (what `match`, `matchAll` and callbacks see).
fn str_match(m: &Match, s: &[u16]) -> Value {
    let caps: Vec<Value> = (0..m.captures.len())
        .map(|i| m.group(s, i).map_or(Value::Null, jv))
        .collect();
    let groups = m.groups.as_ref().map_or(Value::Null, |g| {
        Value::Array(
            g.iter()
                .map(|(n, v)| {
                    json!([
                        jv(n),
                        v.and_then(|(a, b)| s.get(a..b)).map_or(Value::Null, jv)
                    ])
                })
                .collect(),
        )
    });
    json!({ "i": m.index, "c": caps, "g": groups })
}

/// Every match of a global expression over all code units, and over the
/// Latin-1 units only (`oracle/gen.js classes`).
fn run_scan_case(case: &Value, id: Value) -> Value {
    let p = units(&case["p"]);
    let f = case["f"].as_str().unwrap_or("");
    let mut re = match RegExp::new(&p, f) {
        Ok(r) => r,
        Err(e) => {
            let mut v = err_json(&e);
            v["id"] = id;
            return v;
        }
    };
    let all: Vec<u16> = (0..=0xFFFFu16).collect();
    let mut scan = Vec::new();
    for input in [&all[..], &all[..0x100]] {
        re.last_index = 0;
        let mut out = Vec::new();
        while let Some(m) = re.exec(input) {
            out.push(m.index);
            if m.index == m.end {
                re.last_index += 1;
            }
        }
        scan.push(json!(out));
    }
    json!({ "id": id, "scan": scan })
}

/// String patterns (`oracle/gen.js str`).
fn run_str_case(case: &Value, id: Value) -> Value {
    let s = units(&case["s"]);
    let tpls: Vec<Vec<u16>> = case["tpl"]
        .as_array()
        .map(|a| a.iter().map(units).collect())
        .unwrap_or_default();
    let mut out = Vec::new();
    for pat in case["pats"].as_array().into_iter().flatten() {
        let pat = units(pat);
        let mut calls = Vec::new();
        let replaced_fn = jsre::replace_str_fn(&s, &pat, &mut |offset, input| {
            calls.push(json!([
                jv(input.get(offset..offset + pat.len()).unwrap_or_default()),
                offset
            ]));
            format!("<{offset}>").encode_utf16().collect()
        });
        let split: Vec<Value> = [None, Some(0), Some(1), Some(2), Some(5)]
            .into_iter()
            .map(|lim| {
                Value::Array(
                    jsre::split_str(&s, &pat, lim)
                        .iter()
                        .map(|x| jv(x))
                        .collect(),
                )
            })
            .collect();
        out.push(json!({
            "replace": tpls.iter().map(|t| jv(&jsre::replace_str(&s, &pat, t))).collect::<Vec<_>>(),
            "replaceAll": tpls.iter().map(|t| jv(&jsre::replace_all_str(&s, &pat, t))).collect::<Vec<_>>(),
            "replaceFn": [jv(&replaced_fn), calls],
            "split": split,
        }));
    }
    json!({ "id": id, "str": out })
}

fn run_case(case: &Value) -> Value {
    let id = case.get("id").cloned().unwrap_or(Value::Null);
    match case.get("mode").and_then(Value::as_str) {
        Some("str") => return run_str_case(case, id),
        Some("scan") => return run_scan_case(case, id),
        _ => {}
    }
    let p = units(&case["p"]);
    let f = case["f"].as_str().unwrap_or("");
    let mode = case.get("mode").and_then(Value::as_str).unwrap_or("full");
    let mut re = match RegExp::new(&p, f) {
        Ok(r) => r,
        Err(e) => {
            let mut v = err_json(&e);
            v["id"] = id;
            return v;
        }
    };
    let mut out = Map::new();
    out.insert("id".into(), id);
    out.insert("src".into(), jv(&re.source()));
    out.insert("flags".into(), json!(re.flags()));
    if mode == "compile" {
        return Value::Object(out);
    }
    let lis: Vec<usize> = case["li"]
        .as_array()
        .map(|a| a.iter().map(|x| x.as_u64().unwrap_or(0) as usize).collect())
        .unwrap_or_else(|| vec![0]);
    let li0 = lis.first().copied().unwrap_or(0);
    let tpls: Vec<Vec<u16>> = case["tpl"]
        .as_array()
        .map(|a| a.iter().map(units).collect())
        .unwrap_or_default();
    let mut res = Vec::new();
    for input in case["inputs"].as_array().into_iter().flatten() {
        let s = units(input);
        let mut r = Map::new();
        let mut exec = Vec::new();
        for &li in &lis {
            re.last_index = li;
            match re.try_exec(&s) {
                Ok(m) => exec.push(json!([pos_match(&m), re.last_index])),
                Err(e) => exec.push(err_json(&e)),
            }
        }
        r.insert("exec".into(), Value::Array(exec));
        if mode == "full" {
            full_ops(&mut re, &s, &lis, li0, &tpls, &mut r);
        }
        res.push(Value::Object(r));
    }
    out.insert("res".into(), Value::Array(res));
    Value::Object(out)
}

fn full_ops(
    re: &mut RegExp,
    s: &[u16],
    lis: &[usize],
    li0: usize,
    tpls: &[Vec<u16>],
    r: &mut Map<String, Value>,
) {
    if re.global() || re.sticky() {
        re.last_index = 0;
        let mut iter = Vec::new();
        for _ in 0..4 {
            match re.try_exec(s) {
                Ok(m) => {
                    let done = m.is_none();
                    iter.push(json!([pos_match(&m), re.last_index]));
                    if done {
                        break;
                    }
                }
                Err(e) => {
                    iter.push(err_json(&e));
                    break;
                }
            }
        }
        r.insert("iter".into(), Value::Array(iter));
    }
    re.last_index = lis.get(1 % lis.len().max(1)).copied().unwrap_or(0);
    match re.try_test(s) {
        Ok(t) => r.insert("test".into(), json!([t, re.last_index])),
        Err(e) => r.insert("test".into(), err_json(&e)),
    };

    let mut rep = Vec::new();
    for t in tpls {
        re.last_index = li0;
        match jsre::try_replace(s, re, t) {
            Ok(v) => rep.push(json!([jv(&v), re.last_index])),
            Err(e) => rep.push(err_json(&e)),
        }
    }
    r.insert("replace".into(), Value::Array(rep));

    let mut rep_all = Vec::new();
    for t in tpls {
        re.last_index = li0;
        match jsre::replace_all(s, re, t) {
            Ok(v) => rep_all.push(json!([jv(&v), re.last_index])),
            Err(e) => rep_all.push(err_json(&e)),
        }
    }
    r.insert("replaceAll".into(), Value::Array(rep_all));

    re.last_index = li0;
    let mut calls = Vec::new();
    let replaced = jsre::try_replace_fn(s, re, &mut |m, input| {
        let sm = str_match(m, input);
        calls.push(sm);
        format!("<{}>", m.index).encode_utf16().collect()
    });
    match replaced {
        Ok(v) => r.insert("replaceFn".into(), json!([jv(&v), calls, re.last_index])),
        Err(e) => r.insert("replaceFn".into(), err_json(&e)),
    };

    re.last_index = li0;
    let mv = match jsre::try_match(s, re) {
        Ok(None) => Value::Null,
        Ok(Some(MatchResult::Single(m))) => json!({ "s": str_match(&m, s) }),
        Ok(Some(MatchResult::All(all))) => {
            json!({ "a": all.iter().map(|x| jv(x)).collect::<Vec<_>>() })
        }
        Err(e) => err_json(&e),
    };
    r.insert("match".into(), json!([mv, re.last_index]));

    re.last_index = li0;
    let ma = match jsre::match_all(s, re) {
        Ok(all) => Value::Array(all.iter().map(|m| str_match(m, s)).collect()),
        Err(e) => err_json(&e),
    };
    r.insert("matchAll".into(), json!([ma, re.last_index]));

    re.last_index = li0;
    let sr = match jsre::try_search(s, re) {
        Ok(i) => json!(i),
        Err(e) => err_json(&e),
    };
    r.insert("search".into(), json!([sr, re.last_index]));

    let mut sp = Vec::new();
    for lim in [None, Some(0), Some(1), Some(2), Some(3)] {
        re.last_index = li0;
        match jsre::try_split(s, re, lim) {
            Ok(parts) => sp.push(json!([
                parts
                    .iter()
                    .map(|x| x.as_ref().map_or(Value::Null, |v| jv(v)))
                    .collect::<Vec<_>>(),
                re.last_index
            ])),
            Err(e) => sp.push(err_json(&e)),
        }
    }
    r.insert("split".into(), Value::Array(sp));
}

/// For every code unit `c`: the units matched by `/c/i`, by `/[c]/i`, the
/// units not matched by `/[^c]/i`, and the units `u` for which
/// `/(?-i:(c))\1/i` matches `c u`; each over all code units and over the
/// Latin-1 units only (a one-byte string in V8).
fn bmp() -> io::Result<()> {
    let all: Vec<u16> = (0..=0xFFFFu16).collect();
    let latin1: Vec<u16> = (0..=0xFFu16).collect();
    let mut out = BufWriter::new(io::stdout());
    let hex = |c: u16| format!("\\u{c:04x}");
    for c in 0..=0xFFFFu16 {
        let mut line = Map::new();
        line.insert("c".into(), json!(c));
        let shapes = [
            ("char", hex(c), false),
            ("class", format!("[{}]", hex(c)), false),
            ("negclass", format!("[^{}]", hex(c)), true),
        ];
        for (name, pat, negate) in shapes {
            let Ok(mut re) = RegExp::from_str(&pat, "gi") else {
                line.insert(name.into(), json!("compile error"));
                continue;
            };
            for (suffix, input) in [("", &all), ("1", &latin1)] {
                re.last_index = 0;
                let mut hits = Vec::new();
                while let Some(m) = re.exec(input) {
                    hits.push(m.index);
                }
                let set: Vec<usize> = if negate {
                    let mut miss = Vec::new();
                    let mut k = 0;
                    for i in 0..input.len() {
                        if k < hits.len() && hits[k] == i {
                            k += 1;
                        } else {
                            miss.push(i);
                        }
                    }
                    miss
                } else {
                    hits
                };
                line.insert(format!("{name}{suffix}"), json!(set));
            }
        }
        let pat = format!("(?-i:({}))\\1", hex(c));
        if let Ok(mut re) = RegExp::from_str(&pat, "gi") {
            for (suffix, units) in [("", &all), ("1", &latin1)] {
                let mut input = Vec::with_capacity(units.len() * 2);
                for &u in units.iter() {
                    input.push(c);
                    input.push(u);
                }
                re.last_index = 0;
                let mut hits = Vec::new();
                while let Some(m) = re.exec(&input) {
                    if m.index % 2 == 0 {
                        hits.push(m.index / 2);
                    }
                }
                line.insert(format!("backref{suffix}"), json!(hits));
            }
        }
        writeln!(out, "{}", Value::Object(line))?;
    }
    Ok(())
}

/// The cases `oracle bench` and `oracle/bench.js` time.
const NUMBER_MASK: &str = "^([\u{2212}\\-\\\u{2013}\\\u{2014}\\\u{30FC}]?\\$?|\\$?[\u{2212}\\-\\\u{2013}\\\u{2014}\\\u{30FC}]?)[\\d\\s]*([\\.,\u{431}\u{44E}]\\d{0,2})?$";

fn bench() {
    let cases: [(&str, &str, &str); 8] = [
        (r"^\d{2}\/\d{2}$", "", "12/34abcde"),
        (r"^\d{2}\/\d{2}$", "", "1234567890"),
        (r"^\d{2}\/\d{2}$", "", "12/34"),
        (r"^-?\d*(?:[.,]\d*)?$", "", "-12345.678"),
        (NUMBER_MASK, "", "\u{2212}$1 234 567.89"),
        (NUMBER_MASK, "", "1 234 567,8"),
        (r"(?<=\d)(?=(\d{3})+(?!\d))", "g", "1234567.89"),
        (r"\D", "g", "+7 (999) 123-45-67"),
    ];
    let time = |n: u32, f: &mut dyn FnMut() -> usize| {
        let mut sink = 0usize;
        for _ in 0..n / 10 {
            sink = sink.wrapping_add(f());
        }
        let t = Instant::now();
        for _ in 0..n {
            sink = sink.wrapping_add(f());
        }
        (t.elapsed().as_nanos() as f64 / f64::from(n), sink)
    };
    for (p, f, input) in cases {
        let Ok(mut re) = RegExp::from_str(p, f) else {
            continue;
        };
        let s: Vec<u16> = input.encode_utf16().collect();
        let (exec_ns, hits) = time(2_000_000, &mut || {
            re.last_index = 0;
            re.exec(&s).map_or(0, |m| m.end + 1)
        });
        let (test_ns, _) = time(2_000_000, &mut || {
            re.last_index = 0;
            usize::from(re.test(&s))
        });
        let (compile_ns, _) = time(200_000, &mut || {
            RegExp::from_str(p, f).map_or(0, |r| r.capture_count())
        });
        let mut line = format!(
            "/{p}/{f} on {input:?} ({} units): exec {exec_ns:.1} ns, test {test_ns:.1} ns (check {hits}), compile {compile_ns:.0} ns",
            s.len()
        );
        if re.global() {
            let rep: Vec<u16> = " ".encode_utf16().collect();
            let (ns, total) = time(500_000, &mut || jsre::replace(&s, &mut re, &rep).len());
            line.push_str(&format!(", replace(re, ' ') {ns:.1} ns (check {total})"));
        }
        println!("{line}");
    }
}

fn main() -> io::Result<()> {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "cases".into());
    match mode.as_str() {
        "bmp" => return bmp(),
        "bench" => {
            bench();
            return Ok(());
        }
        _ => {}
    }
    let stdin = io::stdin();
    let mut out = BufWriter::new(io::stdout());
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let v = match serde_json::from_str::<Value>(&line) {
            Ok(case) => run_case(&case),
            Err(e) => json!({ "parse_error": e.to_string() }),
        };
        writeln!(out, "{v}")?;
    }
    Ok(())
}
