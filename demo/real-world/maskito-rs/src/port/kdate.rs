//! `maskitoDate`, `maskitoDateRange`, `maskitoDateTime` and their parse/stringify functions.

use std::rc::Rc;

use super::core::{self, Expr, Item, Mask, Options, Post, State};
use super::err::JsResult;
use super::jdate;
use super::jstr::w;
use super::jstr::{self, S, u};
use super::kproc;
use super::ktime::{self, TimeRaw};
use super::kutil::{self, Seg, Segs};

/// `MaskitoDateParams` as the adapter accepts them.
#[derive(Clone, Debug, Default)]
pub struct DateRaw {
    pub mode: Option<S>,
    pub separator: Option<S>,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

/// `maskitoWithDateDefaults(params)`.
#[derive(Clone, Debug)]
pub struct DateCfg {
    pub mode: S,
    pub separator: S,
    pub min: f64,
    pub max: f64,
}

pub fn with_date_defaults(raw: &DateRaw) -> DateCfg {
    let mode = raw.mode.clone().unwrap_or_else(|| u("dd/mm/yyyy"));
    let min = raw.min.unwrap_or_else(|| {
        if jstr::includes(&mode, w!("y")) {
            jdate::default_min_date()
        } else {
            kutil::segments_to_date(&Segs(vec![(Seg::Year, u("0"))]), None)
        }
    });
    DateCfg {
        separator: raw.separator.clone().unwrap_or_else(|| u(".")),
        min,
        max: raw.max.unwrap_or_else(jdate::default_max_date),
        mode,
    }
}

/// `mode.split('/').join(separator)`.
fn template_of(mode: &[u16], separator: &[u16]) -> S {
    jstr::join(&jstr::split(mode, w!("/")), separator)
}

/// `Array.from(template).map((char) => separator.includes(char) ? char : /\d/)`.
fn date_mask(template: &[u16], separator: &[u16]) -> Vec<Item> {
    jstr::code_points(template)
        .into_iter()
        .map(|c| {
            if jstr::includes(separator, c) {
                Item::Fixed(c.to_vec())
            } else {
                Item::Re(ktime::digit())
            }
        })
        .collect()
}

/// `maskitoDate(params)`.
pub fn date_options(raw: &DateRaw) -> JsResult<Options> {
    let cfg = with_date_defaults(raw);
    let template = template_of(&cfg.mode, &cfg.separator);
    let mask = Mask::Expr(Expr::Pattern(Rc::new(date_mask(&template, &cfg.separator))));
    let postprocessors: Vec<Post> = vec![
        kproc::date_segments_zero_padding(
            template.clone(),
            cfg.separator.clone(),
            Box::new(|value| Ok((vec![value.to_vec()], Vec::new()))),
            Box::new(|dates, _| dates.first().cloned().unwrap_or_default()),
        ),
        kproc::min_max_date(template, cfg.min, cfg.max, cfg.separator, Vec::new()),
    ];
    Ok(Options {
        mask,
        preprocessors: vec![
            kproc::full_width_to_half_width(),
            kproc::zero_placeholders(Vec::new()),
        ],
        postprocessors,
    })
}

/// `MaskitoDateRangeParams` as the adapter accepts them.
#[derive(Clone, Debug, Default)]
pub struct DateRangeRaw {
    pub mode: Option<S>,
    pub date_separator: Option<S>,
    pub range_separator: Option<S>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// `minLength` and `maxLength`: `None` when not given, else the keys given.
    pub min_length: Option<Vec<(Seg, f64)>>,
    pub max_length: Option<Vec<(Seg, f64)>>,
}

/// `isEmpty(entity)`.
fn is_empty(length: &Option<Vec<(Seg, f64)>>) -> bool {
    length.as_ref().is_none_or(Vec::is_empty)
}

/// `{day = 0, month = 0, year = 0}` of a length.
fn length_parts(length: &Option<Vec<(Seg, f64)>>) -> (f64, f64, f64) {
    let get = |k: Seg| {
        length
            .as_ref()
            .and_then(|l| l.iter().find(|(s, _)| *s == k).map(|(_, v)| *v))
            .unwrap_or(0.0)
    };
    (get(Seg::Day), get(Seg::Month), get(Seg::Year))
}

/// `maskitoDateRange(params)`.
pub fn date_range_options(raw: &DateRangeRaw) -> JsResult<Options> {
    let cfg = with_date_defaults(&DateRaw {
        mode: raw.mode.clone(),
        separator: raw.date_separator.clone(),
        min: raw.min,
        max: raw.max,
    });
    let range_separator = raw
        .range_separator
        .clone()
        .unwrap_or_else(|| vec![kutil::NBSP, kutil::CHAR_EN_DASH, kutil::NBSP]);
    let template = template_of(&cfg.mode, &cfg.separator);
    let date_mask = date_mask(&template, &cfg.separator);
    let mut mask = date_mask.clone();
    mask.extend(
        jstr::code_points(&range_separator)
            .into_iter()
            .map(|c| Item::Fixed(c.to_vec())),
    );
    mask.extend(date_mask);
    let preprocessors = vec![
        kproc::full_width_to_half_width(),
        kproc::first_date_end_separator(template.clone(), range_separator.clone()),
        kproc::zero_placeholders(Vec::new()),
    ];
    let (t, r) = (template.clone(), range_separator.clone());
    let r2 = range_separator.clone();
    let mut postprocessors: Vec<Post> = vec![
        kproc::date_segments_zero_padding(
            template.clone(),
            cfg.separator.clone(),
            Box::new(move |value| Ok((kutil::parse_date_range_string(value, &t, &r)?, Vec::new()))),
            Box::new(move |dates, initial| {
                let mut out = Vec::new();
                for (i, d) in dates.iter().enumerate() {
                    out.extend_from_slice(d);
                    if i == 0 && jstr::includes(initial, &r2) {
                        out.extend_from_slice(&r2);
                    }
                }
                out
            }),
        ),
        kproc::min_max_date(
            template.clone(),
            cfg.min,
            cfg.max,
            cfg.separator.clone(),
            range_separator.clone(),
        ),
    ];
    postprocessors.push(min_max_range_length(
        template.clone(),
        range_separator.clone(),
        raw.min_length.clone(),
        raw.max_length.clone(),
        cfg.max,
    ));
    postprocessors.push(swap_dates(template, range_separator));
    Ok(Options {
        mask: Mask::Expr(Expr::Pattern(Rc::new(mask))),
        preprocessors,
        postprocessors,
    })
}

/// `createMinMaxRangeLengthPostprocessor({dateModeTemplate, rangeSeparator, minLength, maxLength, max})`.
fn min_max_range_length(
    template: S,
    range_separator: S,
    min_length: Option<Vec<(Seg, f64)>>,
    max_length: Option<Vec<(Seg, f64)>>,
    max: f64,
) -> Post {
    if is_empty(&min_length) && is_empty(&max_length) {
        return core::identity_post();
    }
    Box::new(move |state: State, _| {
        let date_strings =
            kutil::parse_date_range_string(&state.value, &template, &range_separator)?;
        if date_strings.len() != 2
            || date_strings
                .iter()
                .any(|d| !kutil::is_date_string_complete(d, &template))
        {
            return Ok(state);
        }
        let from_date =
            kutil::segments_to_date(&kutil::parse_date_string(&date_strings[0], &template), None);
        let to_date =
            kutil::segments_to_date(&kutil::parse_date_string(&date_strings[1], &template), None);
        let (d, m, y) = length_parts(&min_length);
        let min_distant = kutil::append_date(from_date, d, m, y);
        let max_distant = if is_empty(&max_length) {
            max
        } else {
            let (d, m, y) = length_parts(&max_length);
            kutil::append_date(from_date, d, m, y)
        };
        let clamped = kutil::clamp_date(to_date, min_distant, max);
        let result = if clamped > max_distant {
            max_distant
        } else {
            clamped
        };
        let value = jstr::cat(&[
            &date_strings[0],
            &range_separator,
            &kutil::to_date_string(&kutil::date_to_segments(result)?, &template, None)?,
        ]);
        Ok(State {
            selection: state.selection,
            value,
        })
    })
}

/// `createSwapDatesPostprocessor({dateModeTemplate, rangeSeparator})`.
fn swap_dates(template: S, range_separator: S) -> Post {
    Box::new(move |state: State, _| {
        let date_strings =
            kutil::parse_date_range_string(&state.value, &template, &range_separator)?;
        let complete = date_strings.len() == 2
            && date_strings
                .iter()
                .all(|d| kutil::is_date_string_complete(d, &template));
        let (from, to) = state.selection;
        let len = state.value.len() as i64;
        let caret_at_the_end = from >= len;
        let all_selected = from == 0 && to >= len;
        if !(caret_at_the_end || all_selected) || !complete {
            return Ok(state);
        }
        let from_date =
            kutil::segments_to_date(&kutil::parse_date_string(&date_strings[0], &template), None);
        let to_date =
            kutil::segments_to_date(&kutil::parse_date_string(&date_strings[1], &template), None);
        let value = if from_date > to_date {
            jstr::cat(&[&date_strings[1], &range_separator, &date_strings[0]])
        } else {
            state.value
        };
        Ok(State {
            selection: state.selection,
            value,
        })
    })
}

/// `MaskitoDateTimeParams` as the adapter accepts them.
#[derive(Clone, Debug, Default)]
pub struct DateTimeRaw {
    pub date_mode: Option<S>,
    pub time_mode: Option<S>,
    pub date_separator: Option<S>,
    pub time_separators: Option<Vec<S>>,
    pub date_time_separator: Option<S>,
    pub day_period: Option<(S, S)>,
    pub min: Option<f64>,
    /// Whether `min` is an own key: `{...dateParams, ...timeParams}` takes it from the params
    /// even when it is `undefined`.
    pub has_min_key: bool,
    pub max: Option<f64>,
}

struct DateTimeCfg {
    date: DateCfg,
    time: ktime::TimeCfg,
    template: S,
    date_time_separator: S,
}

fn date_time_cfg(raw: &DateTimeRaw) -> DateTimeCfg {
    let date = with_date_defaults(&DateRaw {
        mode: raw.date_mode.clone(),
        separator: raw.date_separator.clone(),
        min: raw.min,
        max: raw.max,
    });
    let time = ktime::with_time_defaults(&TimeRaw {
        mode: raw.time_mode.clone().unwrap_or_else(|| u("HH:MM")),
        separators: raw.time_separators.clone(),
        day_period: raw.day_period.clone(),
        ..TimeRaw::default()
    });
    let template = template_of(&date.mode, &date.separator);
    DateTimeCfg {
        date,
        time,
        template,
        date_time_separator: raw.date_time_separator.clone().unwrap_or_else(|| u(", ")),
    }
}

/// `splitDateTimeString(dateTime, dateModeTemplate)`.
pub fn split_date_time_string(value: &[u16], template: &[u16]) -> (S, S) {
    let letters = template
        .iter()
        .filter(|&&c| c == u16::from(b'd') || c == u16::from(b'm') || c == u16::from(b'y'))
        .count();
    // `(\d[^\d]*){0,letters - 1}\d?`, greedy from the start.
    let mut i = 0;
    let mut reps = 0;
    while reps + 1 < letters && i < value.len() && kutil::is_digit(value[i]) {
        i += 1;
        while i < value.len() && !kutil::is_digit(value[i]) {
            i += 1;
        }
        reps += 1;
    }
    if i < value.len() && kutil::is_digit(value[i]) {
        i += 1;
    }
    let date = value[..i].to_vec();
    let rest = &value[i..];
    let separator = rest
        .iter()
        .position(|&c| kutil::is_digit(c))
        .unwrap_or(rest.len());
    (date, rest[separator..].to_vec())
}

/// `isDateTimeStringComplete(value, {dateMode, timeMode, timeSeparators, dateTimeSeparator})`.
fn is_date_time_string_complete(value: &[u16], cfg: &DateTimeCfg) -> bool {
    let time_template = kutil::time_mode_template(&cfg.time.mode, &cfg.time.separators);
    if (value.len()) < cfg.template.len() + time_template.len() + cfg.date_time_separator.len() {
        return false;
    }
    let first = jstr::split(value, &cfg.date_time_separator)
        .into_iter()
        .next()
        .unwrap_or_default();
    kutil::split_non_digit(&first)
        .iter()
        .all(|s| !kutil::all_zeroes(s))
}

/// `maskitoDateTime(params)`.
pub fn date_time_options(raw: &DateTimeRaw) -> JsResult<Options> {
    let cfg = date_time_cfg(raw);
    let mut mask = date_mask(&cfg.template, &cfg.date.separator);
    mask.extend(
        cfg.date_time_separator
            .iter()
            .map(|&c| Item::Fixed(vec![c])),
    );
    mask.extend(ktime::time_mask_expression(
        &cfg.time.mode,
        &cfg.time.separators,
        &cfg.time.day_period,
    )?);
    let preprocessors = vec![
        kproc::full_width_to_half_width(),
        kproc::colon_convert(),
        kproc::first_date_end_separator(cfg.template.clone(), cfg.date_time_separator.clone()),
        kproc::zero_placeholders(Vec::new()),
        ktime::meridiem_pre(&cfg.time.day_period)?,
    ];
    let template = cfg.template.clone();
    let separator = cfg.date_time_separator.clone();
    let min = if raw.has_min_key {
        raw.min.unwrap_or_else(jdate::default_min_date)
    } else {
        cfg.date.min
    };
    let max = cfg.date.max;
    let postprocessors: Vec<Post> = vec![
        ktime::meridiem_post(&cfg.time.day_period)?,
        kproc::date_segments_zero_padding(
            cfg.template.clone(),
            cfg.date.separator.clone(),
            Box::new(move |value| {
                let (date, time) = split_date_time_string(value, &template);
                Ok((vec![date], time))
            }),
            Box::new(move |dates, initial| {
                let mut out = dates.first().cloned().unwrap_or_default();
                if jstr::includes(initial, &separator) {
                    out.extend_from_slice(&separator);
                }
                out
            }),
        ),
        min_max_date_time(cfg, min, max),
    ];
    Ok(Options {
        mask: Mask::Expr(Expr::Pattern(Rc::new(mask))),
        preprocessors,
        postprocessors,
    })
}

/// `createMinMaxDateTimePostprocessor(...)`.
fn min_max_date_time(cfg: DateTimeCfg, min: f64, max: f64) -> Post {
    Box::new(move |state: State, _| {
        let value = &state.value;
        let (date_string, time_string) = split_date_time_string(value, &cfg.template);
        let parsed_date = kutil::parse_date_string(&date_string, &cfg.template);
        let parsed_time = kutil::parse_time_string(&time_string, &cfg.time.mode);
        let time = Some((
            &cfg.date_time_separator[..],
            &cfg.time.mode[..],
            &cfg.time.separators[..],
        ));
        if !is_date_time_string_complete(value, &cfg) {
            let fixed = kutil::raise_segment_value_to_min(&parsed_date, &cfg.template)?;
            let date_part = if kutil::is_date_string_complete(&date_string, &cfg.template) {
                kutil::date_to_segments(kutil::clamp_date(
                    kutil::segments_to_date(&fixed, None),
                    min,
                    max,
                ))?
            } else {
                fixed
            };
            let mut segments = Segs::default();
            for key in [Seg::Year, Seg::Month, Seg::Day] {
                if let Some(v) = date_part.get(key) {
                    segments.set(key, v.clone());
                }
            }
            for (k, v) in &parsed_time.0 {
                segments.set(*k, v.clone());
            }
            let fixed_value = kutil::to_date_string(&segments, &cfg.template, time)?;
            let tail = jstr::slice_from(value, fixed_value.len() as i64);
            return Ok(State {
                selection: state.selection,
                value: jstr::cat(&[&fixed_value, &tail]),
            });
        }
        let date = kutil::segments_to_date(&parsed_date, Some(&parsed_time));
        let clamped = kutil::clamp_date(date, min, max);
        let trailing_start = value
            .iter()
            .rposition(|&c| kutil::is_digit(c))
            .map_or(0, |i| i + 1);
        let validated = jstr::cat(&[
            &kutil::to_date_string(&kutil::date_to_segments(clamped)?, &cfg.template, time)?,
            &value[trailing_start..],
        ]);
        Ok(State {
            selection: state.selection,
            value: validated,
        })
    })
}

/// `maskitoParseDate(value, params)`: the time value, or `None` for `null`.
pub fn parse_date(value: &[u16], raw: &DateRaw) -> Option<f64> {
    let cfg = with_date_defaults(raw);
    let letters = cfg
        .mode
        .iter()
        .filter(|&&c| c == u16::from(b'd') || c == u16::from(b'm') || c == u16::from(b'y'))
        .count();
    if kutil::only_digits(value).len() != letters {
        return None;
    }
    let parsed = kutil::segments_to_date(&kutil::parse_date_string(value, &cfg.mode), None);
    Some(if jstr::includes(&cfg.mode, w!("y")) {
        kutil::clamp_date(parsed, cfg.min, cfg.max)
    } else {
        parsed
    })
}

/// `maskitoStringifyDate(date, params)`.
pub fn stringify_date(date: f64, raw: &DateRaw) -> JsResult<S> {
    let cfg = with_date_defaults(raw);
    let (month, day, year) = jdate::en_us_parts(kutil::clamp_date(date, cfg.min, cfg.max))?;
    let year = jstr::pad_start(&year, kutil::count_unit(&cfg.mode, b'y') as f64, w!("0"))?;
    let segments = Segs(vec![
        (Seg::Month, month),
        (Seg::Day, day),
        (Seg::Year, year),
    ]);
    kutil::to_date_string(
        &segments,
        &jstr::replace_all_str(&cfg.mode, w!("/"), &cfg.separator),
        None,
    )
}

/// `maskitoParseDateTime(value, params)`.
pub fn parse_date_time(value: &[u16], raw: &DateTimeRaw) -> JsResult<Option<f64>> {
    let cfg = date_time_cfg(raw);
    let mut parts = jstr::split(value, &cfg.date_time_separator).into_iter();
    let date_segment = parts.next().unwrap_or_default();
    let time_segment = jstr::join(&parts.collect::<Vec<_>>(), &cfg.date_time_separator);
    let pattern = cfg
        .time
        .mode
        .iter()
        .filter(|&&c| c == u16::from(b'H') || c == u16::from(b'M') || c == u16::from(b'S'))
        .count();
    if kutil::only_digits(&time_segment).len() != pattern {
        return Ok(None);
    }
    let date = parse_date(
        &date_segment,
        &DateRaw {
            mode: Some(cfg.date.mode.clone()),
            separator: Some(cfg.date.separator.clone()),
            min: None,
            max: None,
        },
    );
    let time = ktime::parse_time(&time_segment, &time_raw(raw, &cfg))?;
    let Some(date) = date else {
        return Ok(None);
    };
    let date_time = jdate::from_number(date + time);
    Ok(Some(if jstr::includes(&cfg.date.mode, w!("y")) {
        kutil::clamp_date(date_time, cfg.date.min, cfg.date.max)
    } else {
        date_time
    }))
}

fn time_raw(raw: &DateTimeRaw, cfg: &DateTimeCfg) -> TimeRaw {
    TimeRaw {
        mode: cfg.time.mode.clone(),
        separators: raw.time_separators.clone(),
        day_period: raw.day_period.clone(),
        ..TimeRaw::default()
    }
}

/// `maskitoStringifyDateTime(date, params)`.
pub fn stringify_date_time(date: f64, raw: &DateTimeRaw) -> JsResult<S> {
    let cfg = date_time_cfg(raw);
    let validated = kutil::clamp_date(date, cfg.date.min, cfg.date.max);
    let date_string = stringify_date(
        validated,
        &DateRaw {
            mode: Some(cfg.date.mode.clone()),
            separator: Some(cfg.date.separator.clone()),
            min: Some(cfg.date.min),
            max: Some(cfg.date.max),
        },
    )?;
    let midnight = jdate::set_hours(validated, 0.0, Some(0.0), Some(0.0), Some(0.0));
    let time_string = ktime::stringify_time(validated - midnight, &time_raw(raw, &cfg))?;
    Ok(jstr::cat(&[
        &date_string,
        &cfg.date_time_separator,
        &time_string,
    ]))
}
