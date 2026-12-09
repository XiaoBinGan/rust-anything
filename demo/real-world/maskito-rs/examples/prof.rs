//! Times port functions without the JS crossing: `cargo run --release --example prof -- <name> <n>`.
use maskito_rs::port;
use serde_json::json;
use std::time::Instant;

type Case<'a> = Box<dyn Fn() + 'a>;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let which = args.get(1).map_or("all", String::as_str);
    let n: usize = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(200_000);
    let date_params = json!({"mode": "dd/mm/yyyy", "separator": "."});
    let date_minmax = json!({"mode": "dd/mm/yyyy", "separator": ".", "min": {"$date": "2020-01-01T00:00:00.000Z"}, "max": {"$date": "2030-01-01T00:00:00.000Z"}});
    let time_params = json!({"mode": "HH:MM:SS"});
    let num_params = json!({"thousandSeparator": " ", "maximumFractionDigits": 2});
    let num_spec = json!({"kind": "number", "params": num_params});
    let date_spec = json!({"kind": "date", "params": date_params});
    let d = json!({"source": "\\d"});
    let phone_spec = json!({"kind": "pattern", "params": {"mask": ["+", "7", " ", "(", d, d, d, ")", " ", d, d, d, "-", d, d, "-", d, d]}});
    let phones: Vec<String> = (0..1000u64)
        .map(|i| (79_990_000_000 + i * 7919).to_string())
        .collect();
    let cases: Vec<(&str, Case)> = vec![
        (
            "parseDate",
            Box::new(|| {
                port::parse_date("01.02.2024".into(), date_params.clone()).unwrap();
            }),
        ),
        (
            "parseDateMinMax",
            Box::new(|| {
                port::parse_date("01.02.2024".into(), date_minmax.clone()).unwrap();
            }),
        ),
        (
            "stringifyDate",
            Box::new(|| {
                port::stringify_date(
                    json!({"$date": "2020-01-01T00:00:00.000Z"}),
                    date_params.clone(),
                )
                .unwrap();
            }),
        ),
        (
            "parseTime",
            Box::new(|| {
                port::parse_time("12:34:56".into(), time_params.clone()).unwrap();
            }),
        ),
        (
            "stringifyTime",
            Box::new(|| {
                port::stringify_time(45_296_000.0, time_params.clone()).unwrap();
            }),
        ),
        (
            "parseNumber",
            Box::new(|| {
                port::parse_number("1 234 567.89".into(), num_params.clone()).unwrap();
            }),
        ),
        (
            "stringifyNumber",
            Box::new(|| {
                port::stringify_number(json!(1234567.89), num_params.clone()).unwrap();
            }),
        ),
        (
            "transformNumber",
            Box::new(|| {
                port::transform(num_spec.clone(), "1234567.891".into()).unwrap();
            }),
        ),
        (
            "transformDate",
            Box::new(|| {
                port::transform(date_spec.clone(), "31122024".into()).unwrap();
            }),
        ),
        (
            "transformPhone",
            Box::new(|| {
                port::transform(phone_spec.clone(), "79991234567".into()).unwrap();
            }),
        ),
        (
            "eachPhone1000",
            Box::new(|| {
                port::transform_each(phone_spec.clone(), phones.clone()).unwrap();
            }),
        ),
    ];
    for (name, f) in &cases {
        if which != "all" && which != *name {
            continue;
        }
        for _ in 0..1000 {
            f();
        }
        let t = Instant::now();
        for _ in 0..n {
            f();
        }
        println!(
            "{name:<18} {:>8.0} ns",
            t.elapsed().as_nanos() as f64 / n as f64
        );
    }
}
