//! The calls the maskito number and date masks make most often (as counted
//! in the port of a number transform: thousand separator ' ', two fraction
//! digits, value "1234567.891"), timed one by one.
//!
//!   cargo run --release --example speed              # ns per call
//!   cargo run --release --example speed -- instr     # instructions per call (callgrind)
//!   cargo run --release --example speed -- startup   # instructions of a first compile
//!
//! `instr` runs this binary under `valgrind --tool=callgrind` twice per
//! case, with two iteration counts, and divides the difference of the two
//! totals by the difference in calls: what is left is the cost of one call,
//! without process start, compilation or the first call's allocations.

use std::hint::black_box;
use std::process::Command;
use std::time::Instant;

use jsre::RegExp;

#[derive(Clone, Copy)]
enum Op {
    /// No call (the harness alone).
    Nothing,
    /// `re.exec(input)`.
    Exec,
    /// `input.match(re)`.
    Match,
    /// `input.replace(re, text)`.
    Replace(&'static str),
}

struct Case {
    pattern: &'static str,
    flags: &'static str,
    op: Op,
    inputs: &'static [&'static str],
}

const NUMBER_PREFIXES: &[&str] = &[
    "1",
    "12",
    "123",
    "1234",
    "12345",
    "123456",
    "1234567",
    "1234567.",
    "1234567.8",
    "1234567.89",
    "1234567.891",
];

const CASES: &[Case] = &[
    Case {
        pattern: r"^[\,\б\ю\.]",
        flags: "",
        op: Op::Exec,
        inputs: &[""],
    },
    Case {
        pattern: r"[\,\б\ю\.]$",
        flags: "",
        op: Op::Exec,
        inputs: &[""],
    },
    Case {
        pattern: r"^([\−\-\–\—\ー])?(.*)",
        flags: "",
        op: Op::Exec,
        inputs: &["1234567"],
    },
    Case {
        pattern: r"[\.,бю]",
        flags: "i",
        op: Op::Exec,
        inputs: &["1234567.891"],
    },
    Case {
        pattern: r"[-–—ー]",
        flags: "gi",
        op: Op::Replace("\u{2212}"),
        inputs: &["1234567.891"],
    },
    Case {
        pattern: r"[,бю]",
        flags: "gi",
        op: Op::Replace("."),
        inputs: &["1234567.891"],
    },
    Case {
        pattern: r"^([−\-\–\—\ー]?|[−\-\–\—\ー]?)[\d\s]*([\.,бю]\d{0,2})?$",
        flags: "",
        op: Op::Match,
        inputs: NUMBER_PREFIXES,
    },
    Case {
        pattern: r"\d",
        flags: "",
        op: Op::Match,
        inputs: &["3"],
    },
    Case {
        pattern: r"\d",
        flags: "",
        op: Op::Match,
        inputs: &["."],
    },
    Case {
        pattern: r"(\D*\d[^\d\s]*){1,8}",
        flags: "g",
        op: Op::Match,
        inputs: &["31.12.2024"],
    },
];

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// A compiled case: the regex, the inputs and the replacement.
struct Ready {
    re: RegExp,
    inputs: Vec<Vec<u16>>,
    text: Vec<u16>,
    op: Op,
}

impl Ready {
    fn new(case: &Case) -> Ready {
        let re = match RegExp::from_str(case.pattern, case.flags) {
            Ok(re) => re,
            Err(e) => {
                eprintln!("/{}/{}: {e}", case.pattern, case.flags);
                std::process::exit(2);
            }
        };
        let text = match case.op {
            Op::Replace(t) => utf16(t),
            _ => Vec::new(),
        };
        Ready {
            re,
            inputs: case.inputs.iter().map(|s| utf16(s)).collect(),
            text,
            op: case.op,
        }
    }

    /// One call on each input.
    #[inline(never)]
    fn round(&mut self) {
        for input in &self.inputs {
            let input = black_box(input.as_slice());
            let out = match self.op {
                Op::Nothing => call_nothing(&mut self.re, input),
                Op::Exec => call_exec(&mut self.re, input),
                Op::Match => call_match(&mut self.re, input),
                Op::Replace(_) => call_replace(&mut self.re, input, &self.text),
            };
            black_box(out);
        }
    }
}

// One function per call, as a caller would make it (the `try_` functions,
// as the maskito port calls them): the result is read and dropped inside,
// so its cost counts.

#[inline(never)]
fn call_exec(re: &mut RegExp, input: &[u16]) -> usize {
    match re.try_exec(input) {
        Ok(Some(m)) => m.end + m.captures.len(),
        _ => 0,
    }
}

#[inline(never)]
fn call_match(re: &mut RegExp, input: &[u16]) -> usize {
    match jsre::try_match(input, re) {
        Ok(Some(jsre::MatchResult::Single(m))) => m.end + m.captures.len(),
        Ok(Some(jsre::MatchResult::All(all))) => all.len(),
        _ => 0,
    }
}

/// What the harness costs without a call: subtracted from `instr`.
#[inline(never)]
fn call_nothing(_re: &mut RegExp, input: &[u16]) -> usize {
    input.len()
}

#[inline(never)]
fn call_replace(re: &mut RegExp, input: &[u16], text: &[u16]) -> usize {
    jsre::try_replace(input, re, text).map_or(0, |out| out.len())
}

fn describe(case: &Case) -> String {
    let call = match case.op {
        Op::Nothing => "nothing",
        Op::Exec => "exec",
        Op::Match => "match",
        Op::Replace(_) => "replace",
    };
    let inputs = if case.inputs.len() == 1 {
        format!("{:?}", case.inputs[0])
    } else {
        format!(
            "{:?} .. {:?} ({} inputs)",
            case.inputs[0],
            case.inputs[case.inputs.len() - 1],
            case.inputs.len()
        )
    };
    format!("{call} /{}/{} on {inputs}", case.pattern, case.flags)
}

fn time_case(case: &Case, harness_only: bool) -> f64 {
    let mut ready = Ready::new(case);
    if harness_only {
        ready.op = Op::Nothing;
    }
    let calls_per_round = case.inputs.len() as f64;
    let mut rounds: u32 = 1000;
    loop {
        let t = Instant::now();
        for _ in 0..rounds {
            ready.round();
        }
        if t.elapsed().as_millis() >= 20 || rounds >= 1 << 26 {
            break;
        }
        rounds *= 2;
    }
    let mut best = f64::INFINITY;
    for _ in 0..7 {
        let t = Instant::now();
        for _ in 0..rounds {
            ready.round();
        }
        let ns = t.elapsed().as_nanos() as f64 / (f64::from(rounds) * calls_per_round);
        best = best.min(ns);
    }
    best
}

fn time_compile(case: &Case) -> f64 {
    let n = 20_000u32;
    let mut best = f64::INFINITY;
    for _ in 0..5 {
        let t = Instant::now();
        for _ in 0..n {
            black_box(RegExp::from_str(black_box(case.pattern), case.flags).is_ok());
        }
        best = best.min(t.elapsed().as_nanos() as f64 / f64::from(n));
    }
    best
}

/// Instructions callgrind counts for `speed count <case> <rounds>`.
fn instructions(exe: &str, args: &[String]) -> Option<u64> {
    let out = Command::new("valgrind")
        .args(["--tool=callgrind", "--callgrind-out-file=/dev/null"])
        .arg(exe)
        .args(args)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stderr);
    text.lines()
        .find_map(|l| l.split("Collected :").nth(1))
        .and_then(|n| n.trim().parse().ok())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let exe = args.first().cloned().unwrap_or_default();
    match args.get(1).map(String::as_str) {
        None | Some("time") => {
            println!("ns per call (best of 7 runs, harness subtracted), ns per compile:");
            for case in CASES {
                let net = time_case(case, false) - time_case(case, true);
                println!(
                    "{net:8.1} ns  compile {:6.0} ns  {}",
                    time_compile(case),
                    describe(case)
                );
            }
        }
        Some("count") => {
            // count <case> <rounds> [nothing]: compile the case, then call
            // it (or only run the harness).
            let i: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
            let rounds: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
            let Some(case) = CASES.get(i) else { return };
            let mut ready = Ready::new(case);
            if args.get(4).is_some_and(|a| a == "nothing") {
                ready.op = Op::Nothing;
            }
            for _ in 0..rounds {
                ready.round();
            }
        }
        Some("compile") => {
            // compile <case> <times>
            let i: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
            let times: u32 = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
            let Some(case) = CASES.get(i) else { return };
            for _ in 0..times {
                black_box(RegExp::from_str(black_box(case.pattern), case.flags).is_ok());
            }
        }
        Some("instr") => {
            let (n1, n2) = (2_000u32, 4_000u32);
            println!("instructions per call (callgrind, harness subtracted), per compile:");
            for (i, case) in CASES.iter().enumerate() {
                let count = |mode: &str, n: u32, extra: &[&str]| {
                    let mut a = vec![mode.to_string(), i.to_string(), n.to_string()];
                    a.extend(extra.iter().map(|s| s.to_string()));
                    instructions(&exe, &a)
                };
                let per_call = |extra: &[&str]| {
                    let (a, b) = (count("count", n1, extra)?, count("count", n2, extra)?);
                    let calls = f64::from(n2 - n1) * case.inputs.len() as f64;
                    Some(b.saturating_sub(a) as f64 / calls)
                };
                let (Some(gross), Some(harness)) = (per_call(&[]), per_call(&["nothing"])) else {
                    eprintln!("valgrind did not run (is it installed?)");
                    std::process::exit(2);
                };
                let (c1, c2) = (count("compile", 200, &[]), count("compile", 400, &[]));
                let per_compile = match (c1, c2) {
                    (Some(a), Some(b)) => b.saturating_sub(a) as f64 / 200.0,
                    _ => f64::NAN,
                };
                println!(
                    "{:8.0} instr  compile {per_compile:7.0} instr  {}",
                    gross - harness,
                    describe(case)
                );
            }
        }
        Some("startup") => {
            // The first compile pays for any table built on first use.
            let base = instructions(&exe, &["compile".into(), "0".into(), "0".into()]);
            for (i, case) in CASES.iter().enumerate() {
                let once = instructions(&exe, &["compile".into(), i.to_string(), "1".into()]);
                if let (Some(a), Some(b)) = (base, once) {
                    println!(
                        "{:9} instr  first compile of /{}/{}",
                        b.saturating_sub(a),
                        case.pattern,
                        case.flags
                    );
                }
            }
        }
        Some(other) => {
            eprintln!("unknown mode {other}; use time, instr or startup");
            std::process::exit(2);
        }
    }
}
