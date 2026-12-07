//! `maskitoTime` and the time utilities the date-time mask shares with it.

use std::rc::Rc;

use super::core::{self, Expr, Item, Mask, Options, Post, Pre, State};
use super::err::JsResult;
use super::jnum;
use super::jstr::w;
use super::jstr::{self, S, u};
use super::kproc;
use super::kutil::{self, Seg, Segs, TimeNums};
use super::rx::{self, Rx};

/// `MaskitoTimeParams` as the adapter accepts them (a missing key and `undefined` are `None`).
#[derive(Clone, Debug, Default)]
pub struct TimeRaw {
    pub mode: S,
    pub separators: Option<Vec<S>>,
    pub day_period: Option<(S, S)>,
    /// `timeSegmentMaxValues`, the keys given.
    pub max: Vec<(Seg, f64)>,
    pub prefix: Option<S>,
    pub postfix: Option<S>,
}

/// `maskitoWithTimeDefaults(params)`, the fields maskito reads when it transforms.
#[derive(Clone, Debug)]
pub struct TimeCfg {
    pub mode: S,
    pub separators: Vec<S>,
    pub day_period: (S, S),
    pub prefix: S,
    pub postfix: S,
    pub max: TimeNums,
}

const NBSP: u16 = kutil::NBSP;

fn is_fixed(c: &[u16]) -> bool {
    c == [u16::from(b':')] || c == [u16::from(b'.')]
}

/// `maskitoWithTimeDefaults(params)`.
pub fn with_time_defaults(raw: &TimeRaw) -> TimeCfg {
    let day_period = if jstr::includes(&raw.mode, w!("AA")) {
        (u("AM"), u("PM"))
    } else {
        raw.day_period.clone().unwrap_or_default()
    };
    let meridiem = kutil::has_day_period(&day_period);
    let plain_mode = jstr::replace_str(&raw.mode, w!(" AA"), &[]);
    let separators = jstr::code_points(&plain_mode)
        .into_iter()
        .filter(|c| is_fixed(c))
        .enumerate()
        .map(|(i, fallback)| {
            raw.separators
                .as_ref()
                .and_then(|s| s.get(i))
                .cloned()
                .unwrap_or_else(|| fallback.to_vec())
        })
        .collect();
    let mut max = kutil::DEFAULT_TIME_MAX;
    if meridiem {
        max.hours = 12.0;
    }
    for (key, value) in &raw.max {
        match key {
            Seg::Hours => max.hours = *value,
            Seg::Minutes => max.minutes = *value,
            Seg::Seconds => max.seconds = *value,
            _ => max.milliseconds = *value,
        }
    }
    TimeCfg {
        mode: raw.mode.clone(),
        separators,
        day_period,
        prefix: raw.prefix.clone().unwrap_or_default(),
        postfix: raw.postfix.clone().unwrap_or_default(),
        max,
    }
}

thread_local! {
    static DIGIT: Rx = rx::new(w!("\\d"), "").expect("a valid regex");
}

/// The `/\d/` of the masks: without flags it keeps no state, so one serves them all.
pub fn digit() -> Rx {
    DIGIT.with(Rx::clone)
}

/// `createTimeMaskExpression({mode, separators, dayPeriod})`.
pub fn time_mask_expression(
    mode: &[u16],
    separators: &[S],
    day_period: &(S, S),
) -> JsResult<Vec<Item>> {
    let plain_mode = jstr::replace_str(mode, w!(" AA"), &[]);
    let mut out = Vec::new();
    let mut separator_index = 0;
    for c in jstr::code_points(&plain_mode) {
        if is_fixed(c) {
            let separator = separators.get(separator_index).cloned().unwrap_or_default();
            separator_index += 1;
            out.extend(
                jstr::code_points(&separator)
                    .into_iter()
                    .map(|p| Item::Fixed(p.to_vec())),
            );
        } else {
            out.push(Item::Re(digit()));
        }
    }
    if kutil::has_day_period(day_period) {
        out.push(Item::Fixed(vec![NBSP]));
        let (am, pm) = day_period;
        for (i, &unit) in am.iter().enumerate() {
            // `escapeRegExp(dayPeriod[1][i])` of a missing unit is `undefined`, written as text.
            let pm_part = match pm.get(i) {
                Some(&p) => kutil::escape_reg_exp(&[p]),
                None => u("undefined"),
            };
            let source = jstr::cat(&[w!("["), &kutil::escape_reg_exp(&[unit]), &pm_part, w!("]")]);
            out.push(Item::Re(rx::new(&source, "i")?));
        }
    }
    Ok(out)
}

/// `createDayPeriodMatchers(dayPeriod)`: `anyDayPeriodCharRE`, `fullDayPeriodRE` and
/// `initialCharRE`, compiled in that order.
pub struct DayPeriodMatchers {
    pub any_char: Rx,
    pub full: Rx,
}

pub fn day_period_matchers(day_period: &(S, S)) -> JsResult<DayPeriodMatchers> {
    let (am, pm) = day_period;
    let mut unique: Vec<&[u16]> = Vec::new();
    for c in jstr::code_points(am)
        .into_iter()
        .chain(jstr::code_points(pm))
    {
        if !unique.contains(&c) {
            unique.push(c);
        }
    }
    let chars: S = unique
        .iter()
        .flat_map(|c| kutil::escape_reg_exp(c))
        .collect();
    let any_char = rx::new(&jstr::cat(&[w!("["), &[NBSP], &chars, w!("]+$")]), "gi")?;
    let full = rx::new(
        &jstr::cat(&[
            &[NBSP],
            w!("(?:"),
            &kutil::escape_reg_exp(am),
            w!("|"),
            &kutil::escape_reg_exp(pm),
            w!(")$"),
        ]),
        "gi",
    )?;
    let first = |s: &S| {
        s.first()
            .map(|&c| kutil::escape_reg_exp(&[c]))
            .unwrap_or_else(|| u("undefined"))
    };
    rx::new(
        &jstr::cat(&[w!("^["), &first(am), &first(pm), w!("]$")]),
        "i",
    )?;
    Ok(DayPeriodMatchers { any_char, full })
}

/// `createMeridiemPreprocessor(dayPeriod)`: with an empty `data` it never changes the state,
/// but it builds its regexes when it is created.
pub fn meridiem_pre(day_period: &(S, S)) -> JsResult<Pre> {
    if kutil::has_day_period(day_period) {
        day_period_matchers(day_period)?;
    }
    Ok(core::identity_pre())
}

/// `createMeridiemPostprocessor(dayPeriod)`.
pub fn meridiem_post(day_period: &(S, S)) -> JsResult<Post> {
    if !kutil::has_day_period(day_period) {
        return Ok(core::identity_post());
    }
    let matchers = day_period_matchers(day_period)?;
    let (am, pm) = day_period.clone();
    Ok(Box::new(move |state: State, initial: &State| {
        let State { value, selection } = state;
        if !rx::matches(&value, &matchers.any_char)?
            || jstr::includes(&value, &am)
            || jstr::includes(&value, &pm)
        {
            return Ok(State { value, selection });
        }
        let (from, to) = selection;
        if rx::matches(&initial.value, &matchers.full)? {
            let new_value = rx::replace(&value, &matchers.any_char, &[])?;
            let len = new_value.len() as i64;
            return Ok(State {
                value: new_value,
                selection: (from.min(len), to.min(len)),
            });
        }
        let full_meridiem = jstr::cat(&[&[NBSP], &pick_meridiem(&value, &am, &pm)]);
        let new_value = rx::replace_fn(&value, &matchers.any_char, |x| {
            if x == [NBSP] {
                x.to_vec()
            } else {
                full_meridiem.clone()
            }
        })?;
        let len = new_value.len() as i64;
        let selection = if to >= jstr::index_of(&new_value, &full_meridiem) {
            (len, len)
        } else {
            selection
        };
        Ok(State {
            value: new_value,
            selection,
        })
    }))
}

/// `pickMeridiem(value, am, pm)`: compares the two by code unit, lowercased.
fn pick_meridiem(value: &[u16], am: &[u16], pm: &[u16]) -> S {
    let value_lc = jstr::to_lower(value);
    for i in 0..am.len().min(pm.len()) {
        let am_lc = jstr::to_lower(&am[i..=i]);
        let pm_lc = jstr::to_lower(&pm[i..=i]);
        if am_lc == pm_lc {
            continue;
        }
        return if jstr::includes(&value_lc, &pm_lc) {
            pm.to_vec()
        } else {
            am.to_vec()
        };
    }
    am.to_vec()
}

/// `padStartTimeSegments` of the max values: `String(value).padStart(length, '0')`.
fn padded_max(max: &TimeNums, key: Seg) -> JsResult<S> {
    jstr::pad_start(&jnum::to_units(max.get(key)), key.time_length(), w!("0"))
}

/// `enrichTimeSegmentsWithZeroes({value, selection}, {mode, separators, timeSegmentMaxValues})`.
pub fn enrich_time_segments_with_zeroes(
    value: &[u16],
    (from, to): (i64, i64),
    mode: &[u16],
    separators: &[S],
    max: &TimeNums,
) -> JsResult<State> {
    let parsed = kutil::parse_time_string(value, mode);
    let mut validated = Segs::default();
    let mut padded_zeroes = 0i64;
    for (name, segment) in &parsed.0 {
        let (v, zeroes) = kutil::pad_with_zeroes_until_valid(segment, &padded_max(max, *name)?)?;
        padded_zeroes += zeroes as i64;
        validated.set(*name, v);
    }
    // `value.match(/^\D+(?=\d)/g)` and `value.match(/\D+$/g)`.
    let first_digit = value.iter().position(|&c| kutil::is_digit(c));
    let leading: &[u16] = match first_digit {
        Some(k) if k > 0 => &value[..k],
        _ => &[],
    };
    let trailing_start = value
        .iter()
        .rposition(|&c| kutil::is_digit(c))
        .map_or(0, |i| i + 1);
    let trailing = &value[trailing_start..];
    let time = kutil::to_time_string(&validated, mode, separators);
    let validated_time = jstr::cat(&[leading, &time, trailing]);
    let inner = jstr::slice(
        &validated_time,
        leading.len() as i64,
        validated_time.len() as i64 - trailing.len() as i64,
    );
    let mut unique: Vec<&[u16]> = Vec::new();
    for c in jstr::code_points(&inner) {
        if !(c.len() == 1 && kutil::is_digit(c[0])) && !unique.contains(&c) {
            unique.push(c);
        }
    }
    let added = (validated_time.len() as i64 - value.len() as i64 - padded_zeroes).max(0);
    let mut new_from = from + padded_zeroes + added;
    let mut new_to = to + padded_zeroes + added;
    if new_from == new_to && padded_zeroes > 0 && !unique.is_empty() {
        let chars: S = unique
            .iter()
            .flat_map(|c| kutil::escape_reg_exp(c))
            .collect();
        let re = rx::new(&jstr::cat(&[w!("["), &chars, w!("]$")]), "")?;
        let head = jstr::slice(&validated_time, 0, new_to + 1);
        if rx::matches(&head, &re)? {
            new_from += 1;
            new_to += 1;
        }
    }
    Ok(State {
        value: validated_time,
        selection: (new_from, new_to),
    })
}

/// `cutExpression(expression, value)` of the time mask with a postfix.
fn cut_expression(expression: &[Item], value: &[u16]) -> Vec<Item> {
    let regexes = expression
        .iter()
        .filter(|x| matches!(x, Item::Re(_)))
        .count();
    let digits = value.iter().filter(|&&c| kutil::is_digit(c)).count();
    let mut count = digits.min(regexes);
    if count == 0 {
        count = 1;
    }
    let mut seen = 0;
    let after_last_digit = expression
        .iter()
        .position(|x| {
            if matches!(x, Item::Re(_)) {
                seen += 1;
                seen == count
            } else {
                false
            }
        })
        .map_or(0, |i| i + 1);
    expression[..after_last_digit].to_vec()
}

/// `maskitoTime(params)`.
pub fn time_options(raw: &TimeRaw) -> JsResult<Options> {
    let cfg = with_time_defaults(raw);
    let mut expression: Vec<Item> = jstr::code_points(&cfg.prefix)
        .into_iter()
        .map(|c| Item::Fixed(c.to_vec()))
        .collect();
    expression.extend(time_mask_expression(
        &cfg.mode,
        &cfg.separators,
        &cfg.day_period,
    )?);
    let mask = if cfg.postfix.is_empty() {
        Mask::Expr(Expr::Pattern(Rc::new(expression)))
    } else {
        let postfix: Vec<Item> = jstr::code_points(&cfg.postfix)
            .into_iter()
            .map(|c| Item::Fixed(c.to_vec()))
            .collect();
        Mask::Fn(Box::new(move |state: &State| {
            let mut cut = cut_expression(&expression, &state.value);
            cut.extend(postfix.iter().cloned());
            Ok(Expr::Pattern(Rc::new(cut)))
        }))
    };
    let preprocessors = vec![
        kproc::full_width_to_half_width(),
        kproc::colon_convert(),
        kproc::zero_placeholders(cfg.postfix.clone()),
        meridiem_pre(&cfg.day_period)?,
    ];
    let (mode, separators, max) = (cfg.mode.clone(), cfg.separators.clone(), cfg.max);
    let postprocessors = vec![
        meridiem_post(&cfg.day_period)?,
        Box::new(move |state: State, _: &State| {
            enrich_time_segments_with_zeroes(
                &state.value,
                state.selection,
                &mode,
                &separators,
                &max,
            )
        }) as Post,
        kproc::prefix_post(cfg.prefix.clone()),
        kproc::postfix_post(cfg.postfix.clone()),
    ];
    Ok(Options {
        mask,
        preprocessors,
        postprocessors,
    })
}

/// `String(n).padStart(length, '0')` for each segment.
fn pad_start_numbers(segments: &[(Seg, f64)]) -> JsResult<Segs> {
    let mut out = Segs::default();
    for (key, value) in segments {
        out.0.push((
            *key,
            jstr::pad_start(&jnum::to_units(*value), key.time_length(), w!("0"))?,
        ));
    }
    Ok(out)
}

/// The milliseconds in a second, a minute and an hour under the max values.
fn units(max: &TimeNums) -> (f64, f64, f64) {
    let second = max.milliseconds + 1.0;
    let minute = (max.seconds + 1.0) * second;
    let hour = (max.minutes + 1.0) * minute;
    (second, minute, hour)
}

/// `maskitoParseTime(maskedTime, params)`.
pub fn parse_time(masked: &[u16], raw: &TimeRaw) -> JsResult<f64> {
    let cfg = with_time_defaults(raw);
    let (second, minute, hour) = units(&cfg.max);
    let parsed = kutil::pad_time_segments(&kutil::parse_time_string(masked, &cfg.mode), true)?;
    let num = |k: Seg| jnum::string_to_number(parsed.get(k).map_or(&[][..], |v| v));
    let mut hours = num(Seg::Hours);
    if kutil::has_day_period(&cfg.day_period) && hours.is_finite() {
        if jstr::includes(masked, &cfg.day_period.1) {
            hours = if hours < 12.0 { hours + 12.0 } else { hours };
        } else {
            hours = if hours == 12.0 { 0.0 } else { hours };
        }
    }
    Ok(hours * hour
        + num(Seg::Minutes) * minute
        + num(Seg::Seconds) * second
        + num(Seg::Milliseconds))
}

/// `maskitoStringifyTime(milliseconds, params)`.
pub fn stringify_time(milliseconds: f64, raw: &TimeRaw) -> JsResult<S> {
    let cfg = with_time_defaults(raw);
    let meridiem = kutil::has_day_period(&cfg.day_period);
    let (second, minute, hour) = units(&cfg.max);
    let mut ms = milliseconds;
    let hours = (ms / hour).trunc();
    ms -= hours * hour;
    let minutes = (ms / minute).trunc();
    ms -= minutes * minute;
    let seconds = (ms / second).trunc();
    ms -= seconds * second;
    let shown_hours = if meridiem {
        let h = hours % 12.0;
        if h == 0.0 || h.is_nan() { 12.0 } else { h }
    } else {
        hours
    };
    let result = pad_start_numbers(&[
        (Seg::Hours, shown_hours),
        (Seg::Minutes, minutes),
        (Seg::Seconds, seconds),
        (Seg::Milliseconds, ms),
    ])?;
    let time = kutil::to_time_string(&result, &cfg.mode, &cfg.separators);
    if meridiem {
        let period = if hours >= 12.0 {
            &cfg.day_period.1
        } else {
            &cfg.day_period.0
        };
        return Ok(jstr::cat(&[&time, &[NBSP], period]));
    }
    Ok(time)
}
