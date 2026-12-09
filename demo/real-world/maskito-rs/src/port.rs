//! The Rust port of `projects/rust-adapter/src/maskito.ts`: Maskito's `maskitoTransform` and the
//! kit's date, date range, date-time, number, time and pattern masks, with their parse and
//! stringify helpers, as the adapter calls them.
//! Maskito (https://github.com/taiga-family/maskito) is under the Apache License 2.0; see its
//! LICENSE.
//!
//! Strings are UTF-16 code units throughout (`Vec<u16>`), as JS indexes them; results that are
//! strings go back as code units, so a lone surrogate Maskito leaves in a value survives.

// The one exception, `tz::host`, reads the C library's time zone the way ICU does.
#![deny(unsafe_code)]

use serde_json::{Value, json};

mod adapter;
mod core;
mod err;
mod jdate;
mod jnum;
/// A JS regex engine written for this port, vendored as a module (`gate` refuses path
/// dependencies). Its API is wider than the port uses, and its error kinds are JS's names.
#[allow(dead_code, clippy::enum_variant_names)]
mod jsre;
mod jstr;
mod jsv;
mod kdate;
mod knum;
mod kproc;
mod ktime;
mod kutil;
mod rx;
mod tz;
/// ICU's zone data, written by `scripts/tzdata.py`.
#[rustfmt::skip]
mod tzdata;

use jsv::V;

/// Maskito makes its default min and max dates and its `Intl.DateTimeFormat` when its module
/// loads, in the time zone of that moment, and keeps them when `process.env.TZ` changes later; the
/// port takes that zone when its library loads, which is when the app would have loaded Maskito.
#[napi_derive::module_init]
fn take_the_zone_at_load() {
    tz::at_load();
}

fn units(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// A date as `index.cjs` reads one back.
fn date_json(t: f64) -> Value {
    json!({ "$date": jdate::to_iso_string(t).unwrap_or_else(|| "Invalid".into()) })
}

/// Port of `transform` (`projects/rust-adapter/src/maskito.ts:164`).
pub fn transform(spec: Value, value: String) -> Result<Vec<u16>, String> {
    Ok(adapter::transform(&V::from_json(&spec), &units(&value))?)
}

/// `transform` over many values, for `TransformBatch`: the values are kept as code units and the
/// spec is read once per `run`. Each value still gets options of its own, built as `transform`
/// builds them, because a mask's `g` or `y` regex keeps its `lastIndex` from one call to the next.
pub struct TransformIndex {
    items: Vec<Vec<u16>>,
}

impl TransformIndex {
    pub fn new(items: Vec<String>) -> Self {
        Self {
            items: items.iter().map(|s| units(s)).collect(),
        }
    }

    pub fn run(&self, spec: Value) -> Result<Vec<Vec<u16>>, String> {
        use rayon::prelude::*;
        let spec = V::from_json(&spec);
        // In item order, so that the error is the first item's, as a loop of calls gives it.
        self.items
            .par_iter()
            .map(|item| adapter::transform(&spec, item).map_err(String::from))
            .collect::<Vec<_>>()
            .into_iter()
            .collect()
    }
}

/// Port of `transformState` (`projects/rust-adapter/src/maskito.ts:169`).
pub fn transform_state(spec: Value, value: String, from: f64, to: f64) -> Result<Value, String> {
    let state = adapter::transform_state(&V::from_json(&spec), &units(&value), from, to)?;
    Ok(json!({
        "value": crate::js::utf16_string(&state.value),
        "selection": [state.selection.0, state.selection.1],
    }))
}

/// Port of `transformEach` (`projects/rust-adapter/src/maskito.ts:191`).
pub fn transform_each(spec: Value, values: Vec<String>) -> Result<Value, String> {
    let out = adapter::transform_each(&V::from_json(&spec), values.iter().map(String::as_str))?;
    Ok(Value::Array(
        out.iter().map(|s| crate::js::utf16_string(s)).collect(),
    ))
}

/// Port of `parseNumber` (`projects/rust-adapter/src/maskito.ts:199`).
pub fn parse_number(value: String, params: Value) -> Result<f64, String> {
    Ok(
        match adapter::parse_number(&units(&value), &V::from_json(&params), false)? {
            Some(jnum::Numeric::Num(n)) => n,
            _ => f64::NAN,
        },
    )
}

/// Port of `parseNumberBigint` (`projects/rust-adapter/src/maskito.ts:205`).
pub fn parse_number_bigint(value: String, params: Value) -> Result<Option<Value>, String> {
    Ok(
        match adapter::parse_number(&units(&value), &V::from_json(&params), true)? {
            Some(jnum::Numeric::Big(b)) => Some(json!({ "$bigint": b.to_string() })),
            Some(jnum::Numeric::Num(n)) => Some(crate::js::number(n)),
            None => None,
        },
    )
}

/// Port of `stringifyNumber` (`projects/rust-adapter/src/maskito.ts:211`).
pub fn stringify_number(value: Value, params: Value) -> Result<Vec<u16>, String> {
    Ok(adapter::stringify_number(
        &V::from_json(&value),
        &V::from_json(&params),
    )?)
}

/// Port of `parseDate` (`projects/rust-adapter/src/maskito.ts:224`).
pub fn parse_date(value: String, params: Value) -> Result<Option<Value>, String> {
    Ok(adapter::parse_date(&units(&value), &V::from_json(&params))?.map(date_json))
}

/// Port of `stringifyDate` (`projects/rust-adapter/src/maskito.ts:230`).
pub fn stringify_date(date: Value, params: Value) -> Result<Vec<u16>, String> {
    Ok(adapter::stringify_date(
        &V::from_json(&date),
        &V::from_json(&params),
    )?)
}

/// Port of `parseTime` (`projects/rust-adapter/src/maskito.ts:237`).
pub fn parse_time(value: String, params: Value) -> Result<f64, String> {
    Ok(adapter::parse_time(&units(&value), &V::from_json(&params))?)
}

/// Port of `stringifyTime` (`projects/rust-adapter/src/maskito.ts:243`).
pub fn stringify_time(milliseconds: f64, params: Value) -> Result<Vec<u16>, String> {
    Ok(adapter::stringify_time(
        milliseconds,
        &V::from_json(&params),
    )?)
}

/// Port of `parseDateTime` (`projects/rust-adapter/src/maskito.ts:253`).
pub fn parse_date_time(value: String, params: Value) -> Result<Option<Value>, String> {
    Ok(adapter::parse_date_time(&units(&value), &V::from_json(&params))?.map(date_json))
}

/// Port of `stringifyDateTime` (`projects/rust-adapter/src/maskito.ts:259`).
pub fn stringify_date_time(date: Value, params: Value) -> Result<Vec<u16>, String> {
    Ok(adapter::stringify_date_time(
        &V::from_json(&date),
        &V::from_json(&params),
    )?)
}
