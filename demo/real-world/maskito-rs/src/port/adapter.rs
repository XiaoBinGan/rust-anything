//! `projects/rust-adapter/src/maskito.ts`: the checks at the top of each function, with the
//! adapter's messages and in its order, and the options each mask spec stands for.

use std::rc::Rc;

use super::core::{self, Expr, Item, Mask, Options, State};
use super::err::{JsError, JsResult};
use super::jnum::Numeric;
use super::jstr::{S, u};
use super::jsv::{self, V};
use super::kdate::{self, DateRangeRaw, DateRaw, DateTimeRaw};
use super::knum::{self, NegativePattern, NumRaw};
use super::kproc;
use super::ktime::{self, TimeRaw};
use super::kutil::Seg;
use super::rx;

type Entries = [(String, V)];

/// What a field must hold.
enum Check {
    Str,
    Num,
    Bound,
    Date,
    Strs,
    Pair,
    OneOf(&'static [&'static str]),
    Fields(&'static [(&'static str, Check)]),
    Mask,
}

const DATE_MODES: &[&str] = &[
    "dd/mm",
    "dd/mm/yyyy",
    "mm/dd",
    "mm/dd/yyyy",
    "mm/yy",
    "mm/yyyy",
    "yyyy",
    "yyyy/mm",
    "yyyy/mm/dd",
];

const TIME_MODES: &[&str] = &[
    "HH AA",
    "HH:MM AA",
    "HH:MM:SS AA",
    "HH:MM:SS.MSS AA",
    "HH:MM:SS.MSS",
    "HH:MM:SS",
    "HH:MM",
    "HH",
    "MM:SS.MSS",
    "MM:SS",
    "SS.MSS",
];

const TIME_SEGMENTS: Check = Check::Fields(&[
    ("hours", Check::Num),
    ("minutes", Check::Num),
    ("seconds", Check::Num),
    ("milliseconds", Check::Num),
]);

const DATE_SEGMENTS: Check = Check::Fields(&[
    ("day", Check::Num),
    ("month", Check::Num),
    ("year", Check::Num),
]);

const NUMBER_PARAMS: &[(&str, Check)] = &[
    ("min", Check::Bound),
    ("max", Check::Bound),
    ("decimalSeparator", Check::Str),
    ("decimalPseudoSeparators", Check::Strs),
    ("thousandSeparator", Check::Str),
    ("prefix", Check::Str),
    ("postfix", Check::Str),
    ("minusSign", Check::Str),
    ("minusPseudoSigns", Check::Strs),
    ("maximumFractionDigits", Check::Num),
    ("minimumFractionDigits", Check::Num),
    (
        "negativePattern",
        Check::OneOf(&["minusFirst", "prefixFirst"]),
    ),
];

const DATE_PARAMS: &[(&str, Check)] = &[
    ("mode", Check::OneOf(DATE_MODES)),
    ("separator", Check::Str),
    ("min", Check::Date),
    ("max", Check::Date),
];

const TIME_PARAMS: &[(&str, Check)] = &[
    ("mode", Check::OneOf(TIME_MODES)),
    ("separators", Check::Strs),
    ("dayPeriod", Check::Pair),
    ("timeSegmentMaxValues", TIME_SEGMENTS),
    ("timeSegmentMinValues", TIME_SEGMENTS),
    ("step", Check::Num),
    ("prefix", Check::Str),
    ("postfix", Check::Str),
];

const DATE_TIME_PARAMS: &[(&str, Check)] = &[
    ("dateMode", Check::OneOf(DATE_MODES)),
    ("timeMode", Check::OneOf(TIME_MODES)),
    ("dateSeparator", Check::Str),
    ("timeSeparators", Check::Strs),
    ("dateTimeSeparator", Check::Str),
    ("dayPeriod", Check::Pair),
    ("timeStep", Check::Num),
    ("min", Check::Date),
    ("max", Check::Date),
];

const DATE_RANGE_PARAMS: &[(&str, Check)] = &[
    ("mode", Check::OneOf(DATE_MODES)),
    ("dateSeparator", Check::Str),
    ("rangeSeparator", Check::Str),
    ("min", Check::Date),
    ("max", Check::Date),
    ("minLength", DATE_SEGMENTS),
    ("maxLength", DATE_SEGMENTS),
];

const PATTERN_PARAMS: &[(&str, Check)] = &[
    ("mask", Check::Mask),
    ("overwriteMode", Check::OneOf(&["replace", "shift"])),
    ("prefix", Check::Str),
    ("postfix", Check::Str),
];

const REGEX_FIELDS: &[(&str, Check)] = &[("source", Check::Str), ("flags", Check::Str)];

fn type_error(message: String) -> JsError {
    JsError::type_error(message)
}

/// Where a checked value sits (`params.min`, `params.mask[2]`), spelled out only for a message.
#[derive(Clone, Copy)]
enum Name<'a> {
    Root(&'a str),
    Key(&'a Name<'a>, &'a str),
    Index(&'a Name<'a>, usize),
}

impl std::fmt::Display for Name<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Name::Root(s) => f.write_str(s),
            Name::Key(parent, key) => write!(f, "{parent}.{key}"),
            Name::Index(parent, i) => write!(f, "{parent}[{i}]"),
        }
    }
}

fn check(c: &Check, v: &V, name: &Name) -> JsResult<()> {
    match c {
        Check::Str => match v {
            V::Str(_) => Ok(()),
            _ => Err(type_error(format!("{name} must be a string"))),
        },
        Check::Num => match v {
            V::Num(_) => Ok(()),
            _ => Err(type_error(format!("{name} must be a number"))),
        },
        Check::Bound => match v {
            V::Num(_) | V::Big(_) => Ok(()),
            _ => Err(type_error(format!("{name} must be a number or a bigint"))),
        },
        Check::Date => check_date(v, name),
        Check::Strs => check_strings(v, name),
        Check::Pair => {
            check_strings(v, name)?;
            match v {
                V::Arr(items) if items.len() == 2 => Ok(()),
                _ => Err(type_error(format!("{name} must hold two strings"))),
            }
        }
        Check::OneOf(allowed) => match v {
            V::Str(s)
                if allowed
                    .iter()
                    .any(|a| a.encode_utf16().eq(s.iter().copied())) =>
            {
                Ok(())
            }
            _ => Err(type_error(format!(
                "{name} must be one of {}",
                allowed.join(", ")
            ))),
        },
        Check::Fields(spec) => fields(spec, v, name).map(|_| ()),
        Check::Mask => match v {
            V::Arr(items) => {
                for (i, item) in items.iter().enumerate() {
                    if !matches!(item, V::Str(_)) {
                        check_regex(item, &Name::Index(name, i))?;
                    }
                }
                Ok(())
            }
            _ => check_regex(v, name),
        },
    }
}

/// The entries of an object checked against `spec`: no other key, no `null`, each defined value
/// of the kind its key wants.
fn fields<'a>(spec: &[(&str, Check)], v: &'a V, name: &Name) -> JsResult<&'a Entries> {
    let Some(entries) = v.as_obj() else {
        return Err(type_error(format!("{name} must be an object")));
    };
    check_keys(entries, |k| spec.iter().any(|(s, _)| *s == k), name)?;
    for (key, c) in spec {
        if let Some(value) = jsv::defined(entries, key) {
            check(c, value, &Name::Key(name, key))?;
        }
    }
    Ok(entries)
}

fn check_keys(entries: &Entries, allowed: impl Fn(&str) -> bool, name: &Name) -> JsResult<()> {
    for (key, value) in entries {
        if !allowed(key) {
            return Err(type_error(format!("{name}.{key} is not supported")));
        }
        if matches!(value, V::Null) {
            return Err(type_error(format!("{name}.{key} must not be null")));
        }
    }
    Ok(())
}

fn check_date(v: &V, name: &Name) -> JsResult<()> {
    match v {
        V::Date(_) => Ok(()),
        _ => Err(type_error(format!("{name} must be a Date"))),
    }
}

fn check_strings(v: &V, name: &Name) -> JsResult<()> {
    match v {
        V::Arr(items) if items.iter().all(|x| matches!(x, V::Str(_))) => Ok(()),
        _ => Err(type_error(format!("{name} must be an array of strings"))),
    }
}

/// `/^(?!.*(.).*\1)[gimsy]*$/.test(flags)`: distinct flags of `gimsy`.
fn distinct_flags(flags: &[u16]) -> bool {
    flags
        .iter()
        .enumerate()
        .all(|(i, &c)| c < 0x80 && b"gimsy".contains(&(c as u8)) && !flags[..i].contains(&c))
}

fn check_regex(v: &V, name: &Name) -> JsResult<()> {
    let entries = fields(REGEX_FIELDS, v, name)?;
    if jsv::defined(entries, "source").is_none() {
        return Err(type_error(format!("{name}.source is required")));
    }
    let flags = jsv::defined(entries, "flags").and_then(V::as_str);
    if !flags.is_none_or(|f| distinct_flags(f)) {
        return Err(type_error(format!(
            "{name}.flags must be distinct flags of gimsy"
        )));
    }
    Ok(())
}

/// `required(params, key)`.
fn required(params: &V, key: &str) -> JsResult<()> {
    if let Some(entries) = params.as_obj()
        && jsv::defined(entries, key).is_none()
    {
        return Err(type_error(format!("params.{key} is required")));
    }
    Ok(())
}

fn checked<'a>(params: &'a V, key: Option<&str>, spec: &[(&str, Check)]) -> JsResult<&'a Entries> {
    if let Some(key) = key {
        required(params, key)?;
    }
    fields(spec, params, &Name::Root("params"))
}

/* What a checked object holds. */

fn str_of(e: &Entries, key: &str) -> Option<S> {
    jsv::defined(e, key).and_then(V::as_str).cloned()
}

fn strs_of(e: &Entries, key: &str) -> Option<Vec<S>> {
    match jsv::defined(e, key) {
        Some(V::Arr(items)) => Some(items.iter().filter_map(V::as_str).cloned().collect()),
        _ => None,
    }
}

fn pair_of(e: &Entries, key: &str) -> Option<(S, S)> {
    let mut items = strs_of(e, key)?.into_iter();
    Some((items.next()?, items.next()?))
}

fn num_of(e: &Entries, key: &str) -> Option<f64> {
    match jsv::defined(e, key) {
        Some(V::Num(n)) => Some(*n),
        _ => None,
    }
}

fn numeric_of(e: &Entries, key: &str) -> Option<Numeric> {
    match jsv::defined(e, key) {
        Some(V::Num(n)) => Some(Numeric::Num(*n)),
        Some(V::Big(b)) => Some(Numeric::Big(b.clone())),
        _ => None,
    }
}

fn date_of(e: &Entries, key: &str) -> Option<f64> {
    match jsv::defined(e, key) {
        Some(V::Date(t)) => Some(*t),
        _ => None,
    }
}

/// The segments an object of numbers gives, in the order of `names`.
fn segments_of(e: &Entries, key: &str, names: &[(&str, Seg)]) -> Option<Vec<(Seg, f64)>> {
    let inner = jsv::defined(e, key)?.as_obj()?;
    Some(
        names
            .iter()
            .filter_map(|(name, seg)| num_of(inner, name).map(|n| (*seg, n)))
            .collect(),
    )
}

const TIME_SEGMENT_NAMES: &[(&str, Seg)] = &[
    ("hours", Seg::Hours),
    ("minutes", Seg::Minutes),
    ("seconds", Seg::Seconds),
    ("milliseconds", Seg::Milliseconds),
];

const DATE_SEGMENT_NAMES: &[(&str, Seg)] = &[
    ("day", Seg::Day),
    ("month", Seg::Month),
    ("year", Seg::Year),
];

fn num_raw(e: &Entries) -> NumRaw {
    NumRaw {
        min: numeric_of(e, "min"),
        max: numeric_of(e, "max"),
        decimal_separator: str_of(e, "decimalSeparator"),
        decimal_pseudo_separators: strs_of(e, "decimalPseudoSeparators"),
        thousand_separator: str_of(e, "thousandSeparator"),
        prefix: str_of(e, "prefix"),
        postfix: str_of(e, "postfix"),
        minus_sign: str_of(e, "minusSign"),
        minus_pseudo_signs: strs_of(e, "minusPseudoSigns"),
        maximum_fraction_digits: num_of(e, "maximumFractionDigits"),
        minimum_fraction_digits: num_of(e, "minimumFractionDigits"),
        negative_pattern: str_of(e, "negativePattern").map(|p| {
            if p == u("minusFirst") {
                NegativePattern::MinusFirst
            } else {
                NegativePattern::PrefixFirst
            }
        }),
    }
}

fn date_raw(e: &Entries) -> DateRaw {
    DateRaw {
        mode: str_of(e, "mode"),
        separator: str_of(e, "separator"),
        min: date_of(e, "min"),
        max: date_of(e, "max"),
    }
}

fn time_raw(e: &Entries) -> TimeRaw {
    TimeRaw {
        mode: str_of(e, "mode").unwrap_or_default(),
        separators: strs_of(e, "separators"),
        day_period: pair_of(e, "dayPeriod"),
        max: segments_of(e, "timeSegmentMaxValues", TIME_SEGMENT_NAMES).unwrap_or_default(),
        prefix: str_of(e, "prefix"),
        postfix: str_of(e, "postfix"),
    }
}

fn date_time_raw(e: &Entries) -> DateTimeRaw {
    DateTimeRaw {
        date_mode: str_of(e, "dateMode"),
        time_mode: str_of(e, "timeMode"),
        date_separator: str_of(e, "dateSeparator"),
        time_separators: strs_of(e, "timeSeparators"),
        date_time_separator: str_of(e, "dateTimeSeparator"),
        day_period: pair_of(e, "dayPeriod"),
        min: date_of(e, "min"),
        has_min_key: jsv::get(e, "min").is_some(),
        max: date_of(e, "max"),
    }
}

fn date_range_raw(e: &Entries) -> DateRangeRaw {
    DateRangeRaw {
        mode: str_of(e, "mode"),
        date_separator: str_of(e, "dateSeparator"),
        range_separator: str_of(e, "rangeSeparator"),
        min: date_of(e, "min"),
        max: date_of(e, "max"),
        min_length: segments_of(e, "minLength", DATE_SEGMENT_NAMES),
        max_length: segments_of(e, "maxLength", DATE_SEGMENT_NAMES),
    }
}

/// `patternOptions(params)`: the regexes are built in the mask's order.
fn pattern_options(e: &Entries) -> JsResult<Options> {
    let to_rx = |item: &V| -> JsResult<rx::Rx> {
        let spec = item.as_obj().unwrap_or_default();
        let source = str_of(spec, "source").unwrap_or_default();
        let flags = String::from_utf16_lossy(&str_of(spec, "flags").unwrap_or_default());
        rx::new(&source, &flags)
    };
    let expr = match jsv::defined(e, "mask") {
        Some(V::Arr(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(match item {
                    V::Str(s) => Item::Fixed(s.clone()),
                    other => Item::Re(to_rx(other)?),
                });
            }
            Expr::Pattern(Rc::new(out))
        }
        Some(other) => Expr::Re(to_rx(other)?),
        None => Expr::Pattern(Rc::new(Vec::new())),
    };
    Ok(Options {
        mask: Mask::Expr(expr),
        preprocessors: Vec::new(),
        postprocessors: vec![
            kproc::prefix_post(str_of(e, "prefix").unwrap_or_default()),
            kproc::postfix_post(str_of(e, "postfix").unwrap_or_default()),
        ],
    })
}

/// `optionsOf(spec)`.
pub fn options_of(spec: &V) -> JsResult<Options> {
    let Some(entries) = spec.as_obj() else {
        return Err(type_error("spec must be an object".into()));
    };
    check_keys(
        entries,
        |k| k == "kind" || k == "params",
        &Name::Root("spec"),
    )?;
    let params = jsv::get(entries, "params").unwrap_or(&V::Undefined);
    let kind = match jsv::get(entries, "kind") {
        Some(V::Str(s)) => String::from_utf16(s).unwrap_or_default(),
        _ => String::new(),
    };
    match kind.as_str() {
        "date" => kdate::date_options(&date_raw(checked(params, Some("mode"), DATE_PARAMS)?)),
        "dateRange" => kdate::date_range_options(&date_range_raw(checked(
            params,
            Some("mode"),
            DATE_RANGE_PARAMS,
        )?)),
        "dateTime" => kdate::date_time_options(&date_time_raw(checked(
            params,
            Some("dateMode"),
            DATE_TIME_PARAMS,
        )?)),
        "number" => knum::number_options(&num_raw(checked(params, None, NUMBER_PARAMS)?)),
        "pattern" => pattern_options(checked(params, Some("mask"), PATTERN_PARAMS)?),
        "time" => ktime::time_options(&time_raw(checked(params, Some("mode"), TIME_PARAMS)?)),
        _ => Err(type_error("spec.kind is not a known mask".into())),
    }
}

/// `checkSelection(value, from, to)` for a string value.
fn check_selection(value: &[u16], from: f64, to: f64) -> JsResult<()> {
    for (name, position) in [("from", from), ("to", to)] {
        let integer = position.is_finite() && position.trunc() == position;
        if !integer || (position == 0.0 && position.is_sign_negative()) {
            return Err(JsError::range(format!("{name} must be an integer")));
        }
    }
    if from < 0.0 || from > to || to > value.len() as f64 {
        return Err(JsError::range(
            "selection must satisfy 0 <= from <= to <= value.length",
        ));
    }
    Ok(())
}

pub fn transform(spec: &V, value: &[u16]) -> JsResult<S> {
    core::transform_value(value, &options_of(spec)?)
}

pub fn transform_state(spec: &V, value: &[u16], from: f64, to: f64) -> JsResult<State> {
    let options = options_of(spec)?;
    check_selection(value, from, to)?;
    core::transform(
        &State::new(value.to_vec(), from as i64, to as i64),
        &options,
    )
}

pub fn transform_each<'a>(spec: &V, values: impl Iterator<Item = &'a str>) -> JsResult<Vec<S>> {
    let options = options_of(spec)?;
    values
        .map(|value| core::transform_value(&value.encode_utf16().collect::<S>(), &options))
        .collect()
}

pub fn parse_number(value: &[u16], params: &V, bigint: bool) -> JsResult<Option<Numeric>> {
    knum::parse_number_raw(
        value,
        &num_raw(checked(params, None, NUMBER_PARAMS)?),
        bigint,
    )
}

pub fn stringify_number(value: &V, params: &V) -> JsResult<S> {
    let raw = num_raw(checked(params, None, NUMBER_PARAMS)?);
    let number = match value {
        V::Null => None,
        V::Num(n) => Some(Numeric::Num(*n)),
        V::Big(b) => Some(Numeric::Big(b.clone())),
        _ => {
            return Err(type_error(
                "value must be a number, a bigint or null".into(),
            ));
        }
    };
    knum::stringify_number(number.as_ref(), &raw)
}

pub fn parse_date(value: &[u16], params: &V) -> JsResult<Option<f64>> {
    Ok(kdate::parse_date(
        value,
        &date_raw(checked(params, Some("mode"), DATE_PARAMS)?),
    ))
}

fn date_value(date: &V) -> JsResult<f64> {
    check_date(date, &Name::Root("date"))?;
    Ok(match date {
        V::Date(t) => *t,
        _ => f64::NAN,
    })
}

pub fn stringify_date(date: &V, params: &V) -> JsResult<S> {
    let raw = date_raw(checked(params, Some("mode"), DATE_PARAMS)?);
    kdate::stringify_date(date_value(date)?, &raw)
}

pub fn parse_time(value: &[u16], params: &V) -> JsResult<f64> {
    ktime::parse_time(
        value,
        &time_raw(checked(params, Some("mode"), TIME_PARAMS)?),
    )
}

pub fn stringify_time(milliseconds: f64, params: &V) -> JsResult<S> {
    ktime::stringify_time(
        milliseconds,
        &time_raw(checked(params, Some("mode"), TIME_PARAMS)?),
    )
}

pub fn parse_date_time(value: &[u16], params: &V) -> JsResult<Option<f64>> {
    kdate::parse_date_time(
        value,
        &date_time_raw(checked(params, Some("dateMode"), DATE_TIME_PARAMS)?),
    )
}

pub fn stringify_date_time(date: &V, params: &V) -> JsResult<S> {
    let raw = date_time_raw(checked(params, Some("dateMode"), DATE_TIME_PARAMS)?);
    kdate::stringify_date_time(date_value(date)?, &raw)
}
