//! `@maskito/kit` utilities shared by the masks: segments, escaping, padding, clamping.

use super::err::{JsError, JsResult};
use super::jdate;
use super::jnum::{self, Numeric};
use super::jstr::w;
use super::jstr::{self, S, u};
use super::rx;

pub const NBSP: u16 = 0x00a0;
pub const CHAR_EN_DASH: u16 = 0x2013;
pub const CHAR_EM_DASH: u16 = 0x2014;
pub const CHAR_HYPHEN: u16 = 0x002d;
pub const CHAR_MINUS: u16 = 0x2212;
pub const CHAR_JP_HYPHEN: u16 = 0x30fc;
pub const CHAR_ZERO_WIDTH_SPACE: u16 = 0x200b;

/// A date or time segment name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seg {
    Day,
    Month,
    Year,
    Hours,
    Minutes,
    Seconds,
    Milliseconds,
}

impl Seg {
    pub fn name(self) -> &'static str {
        match self {
            Seg::Day => "day",
            Seg::Month => "month",
            Seg::Year => "year",
            Seg::Hours => "hours",
            Seg::Minutes => "minutes",
            Seg::Seconds => "seconds",
            Seg::Milliseconds => "milliseconds",
        }
    }

    /// `DATE_SEGMENTS_MAX_VALUES`.
    pub fn date_max(self) -> f64 {
        match self {
            Seg::Day => 31.0,
            Seg::Month => 12.0,
            _ => 9999.0,
        }
    }

    /// `TIME_SEGMENT_VALUE_LENGTHS`.
    pub fn time_length(self) -> f64 {
        match self {
            Seg::Milliseconds => 3.0,
            _ => 2.0,
        }
    }
}

/// A JS object of segments: keys in insertion order, as `Object.entries` lists them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Segs(pub Vec<(Seg, S)>);

impl Segs {
    pub fn get(&self, key: Seg) -> Option<&S> {
        self.0.iter().find(|(k, _)| *k == key).map(|(_, v)| v)
    }

    /// `obj[key] = value`: replaces in place, or appends a new key.
    pub fn set(&mut self, key: Seg, value: S) {
        match self.0.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => self.0.push((key, value)),
        }
    }
}

/// Time segments as numbers (`MaskitoTimeSegments<number>`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimeNums {
    pub hours: f64,
    pub minutes: f64,
    pub seconds: f64,
    pub milliseconds: f64,
}

impl TimeNums {
    pub fn get(&self, key: Seg) -> f64 {
        match key {
            Seg::Hours => self.hours,
            Seg::Minutes => self.minutes,
            Seg::Seconds => self.seconds,
            _ => self.milliseconds,
        }
    }
}

pub const DEFAULT_TIME_MAX: TimeNums = TimeNums {
    hours: 23.0,
    minutes: 59.0,
    seconds: 59.0,
    milliseconds: 999.0,
};

pub fn is_digit(c: u16) -> bool {
    (u16::from(b'0')..=u16::from(b'9')).contains(&c)
}

fn is_word(c: u16) -> bool {
    is_digit(c)
        || (u16::from(b'a')..=u16::from(b'z')).contains(&c)
        || (u16::from(b'A')..=u16::from(b'Z')).contains(&c)
        || c == u16::from(b'_')
}

/// `s.replaceAll(/\D/g, '')` (and `/\D+/g`).
pub fn only_digits(s: &[u16]) -> S {
    s.iter().copied().filter(|&c| is_digit(c)).collect()
}

/// `countDigits(s)`: `s.replaceAll(/\W/g, '').length`.
pub fn count_digits(s: &[u16]) -> usize {
    s.iter().filter(|&&c| is_word(c)).count()
}

/// `/^0+$/.exec(s)` as a truth value.
pub fn all_zeroes(s: &[u16]) -> bool {
    !s.is_empty() && s.iter().all(|&c| c == u16::from(b'0'))
}

/// `s.split(/\D/)`.
pub fn split_non_digit(s: &[u16]) -> Vec<S> {
    let mut out = vec![Vec::new()];
    for &c in s {
        if is_digit(c) {
            if let Some(last) = out.last_mut() {
                last.push(c);
            }
        } else {
            out.push(Vec::new());
        }
    }
    out
}

/// `s.replace(/^\D*/, '')`.
pub fn trim_leading_non_digits(s: &[u16]) -> &[u16] {
    let start = s.iter().position(|&c| is_digit(c)).unwrap_or(s.len());
    &s[start..]
}

/// `s.replace(/\D*$/, '')`.
pub fn trim_trailing_non_digits(s: &[u16]) -> &[u16] {
    let end = s.iter().rposition(|&c| is_digit(c)).map_or(0, |i| i + 1);
    &s[..end]
}

/// `escapeRegExp(s)`.
pub fn escape_reg_exp(s: &[u16]) -> S {
    const SPECIAL: &[u8] = b"\\^$.*+?()[]{}|";
    let mut out = Vec::with_capacity(s.len());
    for &c in s {
        if c < 0x80 && SPECIAL.contains(&(c as u8)) {
            out.push(u16::from(b'\\'));
        }
        out.push(c);
    }
    out
}

/// `findCommonBeginningSubstr(a, b)`.
pub fn find_common_beginning_substr(a: &[u16], b: &[u16]) -> S {
    let n = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    a[..n].to_vec()
}

/// `toHalfWidthNumber(s)`.
pub fn to_half_width_number(s: &[u16]) -> S {
    s.iter()
        .map(|&c| {
            if (0xff10..=0xff19).contains(&c) {
                c - 0xfee0
            } else {
                c
            }
        })
        .collect()
}

/// `toHalfWidthColon(s)`.
pub fn to_half_width_colon(s: &[u16]) -> S {
    s.iter()
        .map(|&c| if c == 0xff1a { u16::from(b':') } else { c })
        .collect()
}

/// `clamp(value, min, max)` over numbers and BigInts.
pub fn clamp_num(value: &Numeric, min: Option<&Numeric>, max: Option<&Numeric>) -> Numeric {
    // max(minimum ?? value, value): reduce((a, b) => (a > b ? a : b), minimum ?? value)
    let first = min.unwrap_or(value);
    let min_clamped = if first.gt(value) { first } else { value };
    // min(maximum ?? minClamped, minClamped): reduce((a, b) => (a < b ? a : b), ...)
    let first = max.unwrap_or(min_clamped);
    if first.lt(min_clamped) {
        first.clone()
    } else {
        min_clamped.clone()
    }
}

/// `clamp(date, min, max)` over Date time values (`>`/`<` compare their values; NaN never wins).
pub fn clamp_date(value: f64, min: f64, max: f64) -> f64 {
    let min_clamped = if min > value { min } else { value };
    if max < min_clamped { max } else { min_clamped }
}

/// `padWithZeroesUntilValid(segmentValue, paddedMaxValue)`.
///
/// Maskito recurses, and each step depends on the segment alone: a segment seen before means
/// the recursion never ends (a negative or `NaN` maximum), which V8 reports as a stack
/// overflow.
pub fn pad_with_zeroes_until_valid(segment: &[u16], padded_max: &[u16]) -> JsResult<(S, f64)> {
    let mut segment = segment.to_vec();
    let mut prefixed = 0.0;
    let mut seen: Vec<S> = Vec::new();
    loop {
        if seen.contains(&segment) {
            return Err(JsError::range("Maximum call stack size exceeded"));
        }
        seen.push(segment.clone());
        let padded = jstr::pad_end(&segment, padded_max.len() as f64, w!("0"))?;
        if jnum::string_to_number(&padded) <= jnum::string_to_number(padded_max) {
            return Ok((segment, prefixed));
        }
        let keep = padded_max.len() as i64 - 1;
        if padded.last() == Some(&u16::from(b'0')) {
            segment = jstr::cat(&[w!("0"), &jstr::slice(&segment, 0, keep)]);
            prefixed += 1.0;
            continue;
        }
        let without_last = jstr::slice(&segment, 0, keep);
        if all_zeroes(&without_last) {
            return Ok((Vec::new(), prefixed));
        }
        segment = jstr::cat(&[&without_last, w!("0")]);
    }
}

// ---- dates -----------------------------------------------------------------------------------

/// `str.match(/x/g)?.length ?? 0` for a single letter.
pub fn count_unit(s: &[u16], letter: u8) -> usize {
    s.iter().filter(|&&c| c == u16::from(letter)).count()
}

/// `getDateSegmentValueLength(template)[segment]`.
pub fn date_segment_length(template: &[u16], seg: Seg) -> f64 {
    let letter = match seg {
        Seg::Day => b'd',
        Seg::Month => b'm',
        _ => b'y',
    };
    count_unit(template, letter) as f64
}

/// `dateToSegments(date)`.
pub fn date_to_segments(t: f64) -> JsResult<Segs> {
    let two = |n: f64| jstr::pad_start(&jnum::to_units(n), 2.0, w!("0"));
    let local = jdate::local(t);
    Ok(Segs(vec![
        (Seg::Day, two(local.date)?),
        (Seg::Month, two(local.month + 1.0)?),
        (
            Seg::Year,
            jstr::pad_start(&jnum::to_units(local.year), 4.0, w!("0"))?,
        ),
        (Seg::Hours, two(local.hours)?),
        (Seg::Minutes, two(local.minutes)?),
        (Seg::Seconds, two(local.seconds)?),
        (
            Seg::Milliseconds,
            jstr::pad_start(&jnum::to_units(local.milliseconds), 3.0, w!("0"))?,
        ),
    ]))
}

/// `getFirstCompleteDate(dateString, template)`.
pub fn first_complete_date(date_string: &[u16], template: &[u16]) -> JsResult<S> {
    let digits = count_digits(template);
    let re = rx::new(&u(&format!("(\\D*\\d){{{digits}}}")), "")?;
    Ok(rx::exec(&re, date_string)?
        .and_then(|m| m.group(0))
        .unwrap_or_default())
}

/// `isDateStringComplete(dateString, template)`.
pub fn is_date_string_complete(date_string: &[u16], template: &[u16]) -> bool {
    if date_string.len() < template.len() {
        return false;
    }
    split_non_digit(date_string).iter().all(|s| !all_zeroes(s))
}

/// `parseDateRangeString(dateRange, template, rangeSeparator)`.
pub fn parse_date_range_string(
    range: &[u16],
    template: &[u16],
    range_separator: &[u16],
) -> JsResult<Vec<S>> {
    let digits = count_digits(template);
    let removed = jstr::replace_str(range, range_separator, &[]);
    let re = rx::new(&u(&format!("(\\D*\\d[^\\d\\s]*){{1,{digits}}}")), "g")?;
    Ok(rx::str_match(&removed, &re)?
        .map(|m| m.into_iter().map(Option::unwrap_or_default).collect())
        .unwrap_or_default())
}

/// `parseDateString(dateString, fullMode)`.
pub fn parse_date_string(date_string: &[u16], full_mode: &[u16]) -> Segs {
    let clean_mode: S = full_mode
        .iter()
        .copied()
        .filter(|&c| c == u16::from(b'd') || c == u16::from(b'm') || c == u16::from(b'y'))
        .collect();
    let digits = only_digits(date_string);
    let part = |letter: u8| {
        let l = [u16::from(letter)];
        jstr::slice(
            &digits,
            jstr::index_of(&clean_mode, &l),
            jstr::last_index_of(&clean_mode, &l) + 1,
        )
    };
    let mut entries: Vec<(Seg, S)> = [
        (Seg::Day, part(b'd')),
        (Seg::Month, part(b'm')),
        (Seg::Year, part(b'y')),
    ]
    .into_iter()
    .filter(|(_, v)| !v.is_empty())
    .collect();
    let lower = jstr::to_lower(full_mode);
    let pos = |s: Seg| jstr::index_of(&lower, &[u16::from(s.name().as_bytes()[0])]);
    crate::js::sort(
        &mut entries,
        |(a, _), (b, _)| if pos(*a) > pos(*b) { 1.0 } else { -1.0 },
    );
    Segs(entries)
}

/// `raiseSegmentValueToMin(segments, fullMode)`.
pub fn raise_segment_value_to_min(segments: &Segs, full_mode: &[u16]) -> JsResult<Segs> {
    let mut out = Vec::with_capacity(segments.0.len());
    for (key, value) in &segments.0 {
        let length = date_segment_length(full_mode, *key);
        let v = if value.len() as f64 == length && all_zeroes(value) {
            jstr::pad_start(w!("1"), length, w!("0"))?
        } else {
            value.clone()
        };
        out.push((*key, v));
    }
    Ok(Segs(out))
}

/// `segmentsToDate(parsedDate, parsedTime)`.
pub fn segments_to_date(date: &Segs, time: Option<&Segs>) -> f64 {
    let year = match date.get(Seg::Year) {
        Some(y) if y.len() == 2 => Some(jstr::cat(&[w!("20"), y])),
        other => other.cloned(),
    };
    let num = |v: Option<&S>, default: &str| match v {
        Some(v) => jnum::string_to_number(v),
        None => jnum::string_to_number(&u(default)),
    };
    let t = jdate::new_local(0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0);
    let t = jdate::set_full_year(
        t,
        num(year.as_ref(), "0"),
        Some(num(date.get(Seg::Month), "1") - 1.0),
        Some(num(date.get(Seg::Day), "1")),
    );
    let tget = |k: Seg| time.and_then(|t| t.get(k));
    jdate::set_hours(
        t,
        num(tget(Seg::Hours), "0"),
        Some(num(tget(Seg::Minutes), "0")),
        Some(num(tget(Seg::Seconds), "0")),
        Some(num(tget(Seg::Milliseconds), "0")),
    )
}

/// Replaces every maximal run of `letter` in `s` with `with` (`s.replaceAll(/x+/g, with)`),
/// expanding `$` patterns of `with` as `GetSubstitution` does.
fn replace_runs(s: &[u16], letter: u8, with: &[u16]) -> S {
    let l = u16::from(letter);
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == l {
            let start = i;
            while i < s.len() && s[i] == l {
                i += 1;
            }
            jstr::substitute(&mut out, s, start, i, with);
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}

/// `toDateString(segments, {dateMode, dateTimeSeparator, timeMode, timeSeparators})`.
pub fn to_date_string(
    segments: &Segs,
    date_mode: &[u16],
    time: Option<(&[u16], &[u16], &[S])>,
) -> JsResult<S> {
    let year_length = count_unit(date_mode, b'y') as i64;
    let day = segments.get(Seg::Day).cloned().unwrap_or_default();
    let month = segments.get(Seg::Month).cloned().unwrap_or_default();
    let year = segments
        .get(Seg::Year)
        .map(|y| jstr::slice_from(y, -year_length))
        .unwrap_or_default();
    let date = replace_runs(
        &replace_runs(&replace_runs(date_mode, b'd', &day), b'm', &month),
        b'y',
        &year,
    );
    let time_part = match time {
        Some((separator, mode, separators)) => {
            let mut time_segments = Segs::default();
            for key in [Seg::Hours, Seg::Minutes, Seg::Seconds, Seg::Milliseconds] {
                if let Some(v) = segments.get(key) {
                    time_segments.set(key, v.clone());
                }
            }
            jstr::cat(&[separator, &to_time_string(&time_segments, mode, separators)])
        }
        None => Vec::new(),
    };
    let joined = jstr::cat(&[&date, &time_part]);
    Ok(trim_trailing_non_digits(trim_leading_non_digits(&joined)).to_vec())
}

/// `appendDate(date, {day, month, year})`.
pub fn append_date(t: f64, day: f64, month: f64, year: f64) -> f64 {
    if day == 0.0 && month == 0.0 && year == 0.0 {
        return t;
    }
    let local = jdate::local(t);
    let (initial_year, initial_month, initial_date) = (local.year, local.month, local.date);
    let total_months = (initial_year + year) * 12.0 + initial_month + month;
    let mut years = (total_months / 12.0).floor();
    let mut months = total_months % 12.0;
    let month_days = month_days_count(months, is_leap_year(years));
    let current_month_days = month_days_count(initial_month, is_leap_year(years));
    let mut days = day;
    if initial_date >= month_days {
        days += initial_date - (current_month_days - month_days);
    } else if current_month_days < month_days && initial_date == current_month_days {
        days += initial_date + (month_days - current_month_days);
    } else {
        days += initial_date;
    }
    while days > month_days_count(months, is_leap_year(years)) {
        days -= month_days_count(months, is_leap_year(years));
        if months == 11.0 {
            years += 1.0;
            months = 0.0;
        } else {
            months += 1.0;
        }
    }
    while days < 1.0 {
        if months == 0.0 {
            years -= 1.0;
            months = 11.0;
        } else {
            months -= 1.0;
        }
        days += month_days_count(months, is_leap_year(years));
    }
    days = if day < 0.0 || month < 0.0 || year < 0.0 {
        days + 1.0
    } else {
        days - 1.0
    };
    jdate::new_local(years, months, days, 0.0, 0.0, 0.0, 0.0)
}

fn month_days_count(month: f64, leap: bool) -> f64 {
    if month == 3.0 || month == 5.0 || month == 10.0 || month == 8.0 {
        30.0
    } else if month == 1.0 {
        if leap { 29.0 } else { 28.0 }
    } else {
        31.0
    }
}

fn is_leap_year(year: f64) -> bool {
    year % 400.0 == 0.0 || (year % 4.0 == 0.0 && year % 100.0 != 0.0)
}

// ---- time ------------------------------------------------------------------------------------

/// `createTimeModeTemplate({mode, separators})`.
pub fn time_mode_template(mode: &[u16], separators: &[S]) -> S {
    let mut index = 0;
    let mut out = Vec::with_capacity(mode.len());
    for &c in mode {
        if c == u16::from(b':') || c == u16::from(b'.') {
            match separators.get(index) {
                Some(s) => out.extend_from_slice(s),
                None => out.push(c),
            }
            index += 1;
        } else {
            out.push(c);
        }
    }
    out
}

/// `parseTimeString(timeString, timeMode)`.
pub fn parse_time_string(time_string: &[u16], mode: &[u16]) -> Segs {
    let digits = only_digits(time_string);
    let mut offset = 0i64;
    let mut out = Segs::default();
    let mut word: S = Vec::new();
    let mut words = Vec::new();
    for &c in mode {
        if is_word(c) {
            word.push(c);
        } else {
            words.push(std::mem::take(&mut word));
        }
    }
    words.push(word);
    for abbr in words {
        let key = match String::from_utf16_lossy(&abbr).as_str() {
            "HH" => Seg::Hours,
            "MM" => Seg::Minutes,
            "SS" => Seg::Seconds,
            "MSS" => Seg::Milliseconds,
            _ => continue,
        };
        let value = jstr::slice(&digits, offset, offset + abbr.len() as i64);
        offset += abbr.len() as i64;
        out.0.push((key, value));
    }
    out
}

/// `toTimeString(segments, {mode, separators})`.
pub fn to_time_string(segments: &Segs, mode: &[u16], separators: &[S]) -> S {
    let template = time_mode_template(mode, separators);
    let get = |k: Seg| segments.get(k).cloned().unwrap_or_default();
    let s = replace_runs(&template, b'H', &get(Seg::Hours));
    let s = jstr::replace_all_str(&s, w!("MSS"), &get(Seg::Milliseconds));
    let s = replace_runs(&s, b'M', &get(Seg::Minutes));
    let s = replace_runs(&s, b'S', &get(Seg::Seconds));
    trim_trailing_non_digits(trim_leading_non_digits(&s)).to_vec()
}

/// `padStartTimeSegments(segments)` / `padEndTimeSegments`.
pub fn pad_time_segments(segments: &Segs, at_start: bool) -> JsResult<Segs> {
    let mut out = Segs::default();
    for (key, value) in &segments.0 {
        let padded = if at_start {
            jstr::pad_start(value, key.time_length(), w!("0"))?
        } else {
            jstr::pad_end(value, key.time_length(), w!("0"))?
        };
        out.0.push((*key, padded));
    }
    Ok(out)
}

/// `hasDayPeriod(dayPeriod)`.
pub fn has_day_period(day_period: &(S, S)) -> bool {
    !day_period.0.is_empty() && !day_period.1.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_dollar_patterns() {
        assert_eq!(replace_runs(w!("dd.mm"), b'd', w!("0$&")), u("0dd.mm"));
        assert_eq!(replace_runs(w!("dd.mm"), b'm', w!("[$`]")), u("dd.[dd.]"));
        assert_eq!(replace_runs(w!("xddx"), b'd', w!("$'")), u("xxx"));
    }
}
