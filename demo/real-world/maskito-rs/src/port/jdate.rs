//! JS `Date` as its time value (milliseconds since the epoch, NaN when invalid).
//!
//! maskito uses local-time methods (`getFullYear`, `setHours`, `new Date(y, m, d)`). The port
//! follows them in UTC: the recordings were made, and the port is meant to run, with the process
//! time zone set to UTC (Node's `TZ=UTC`, the default of most servers and CI machines).

use super::err::{JsError, JsResult};
use super::jstr::{self, S};

pub const MS_PER_DAY: f64 = 86_400_000.0;
const MAX_TIME: f64 = 8.64e15;

/// `new Date('0001-01-01T00:00')` in UTC.
pub const DEFAULT_MIN_DATE: f64 = -62_135_596_800_000.0;
/// `new Date('9999-12-31T23:59:59.999')` in UTC.
pub const DEFAULT_MAX_DATE: f64 = 253_402_300_799_999.0;

/// `ToIntegerOrInfinity` for a finite or infinite number (NaN gives 0).
fn to_int(x: f64) -> f64 {
    if x.is_nan() { 0.0 } else { x.trunc() + 0.0 }
}

/// Days from 1970-01-01 to the first day of `month` (1-12) of `year`, proleptic Gregorian.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// (year, month 1-12, day 1-31) of a day number.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `MakeDay`, with V8's limits on the year and month.
pub fn make_day(year: f64, month: f64, date: f64) -> f64 {
    if !year.is_finite() || !month.is_finite() || !date.is_finite() {
        return f64::NAN;
    }
    let (y, m, dt) = (to_int(year), to_int(month), to_int(date));
    if !(-1_000_000.0..=1_000_000.0).contains(&y) || !(-10_000_000.0..=10_000_000.0).contains(&m) {
        return f64::NAN;
    }
    let (y, m) = (y as i64, m as i64);
    let ym = y + m.div_euclid(12);
    let mn = m.rem_euclid(12);
    days_from_civil(ym, mn + 1, 1) as f64 + dt - 1.0
}

/// `MakeTime`.
pub fn make_time(hour: f64, min: f64, sec: f64, ms: f64) -> f64 {
    if !hour.is_finite() || !min.is_finite() || !sec.is_finite() || !ms.is_finite() {
        return f64::NAN;
    }
    to_int(hour) * 3_600_000.0 + to_int(min) * 60_000.0 + to_int(sec) * 1000.0 + to_int(ms)
}

/// `MakeDate`.
pub fn make_date(day: f64, time: f64) -> f64 {
    if !day.is_finite() || !time.is_finite() {
        return f64::NAN;
    }
    let tv = day * MS_PER_DAY + time;
    if tv.is_finite() { tv } else { f64::NAN }
}

/// `TimeClip`.
pub fn time_clip(t: f64) -> f64 {
    if !t.is_finite() || t.abs() > MAX_TIME {
        return f64::NAN;
    }
    to_int(t)
}

/// `new Date(year, month, day, hours, minutes, seconds, ms)` (years 0-99 mean 1900-1999).
pub fn new_local(y: f64, m: f64, d: f64, h: f64, mi: f64, s: f64, ms: f64) -> f64 {
    let year = if y.is_nan() {
        f64::NAN
    } else {
        let yi = to_int(y);
        if (0.0..=99.0).contains(&yi) {
            1900.0 + yi
        } else {
            y
        }
    };
    let local = make_date(make_day(year, m, d), make_time(h, mi, s, ms));
    if local.is_nan() || local.abs() > MAX_TIME + 864_000_000.0 {
        return f64::NAN;
    }
    time_clip(local)
}

/// `new Date(value)` for a number.
pub fn from_number(value: f64) -> f64 {
    time_clip(value)
}

fn day_of(t: f64) -> f64 {
    (t / MS_PER_DAY).floor()
}

/// `TimeWithinDay(t)`: `+0`, never `-0`, at a midnight before 1970 (`rem_euclid` keeps the sign
/// of a zero remainder).
fn time_within_day(t: f64) -> f64 {
    t.rem_euclid(MS_PER_DAY) + 0.0
}

fn ymd(t: f64) -> (i64, i64, i64) {
    civil_from_days(day_of(t) as i64)
}

/// `getFullYear()`.
pub fn year(t: f64) -> f64 {
    if t.is_nan() {
        f64::NAN
    } else {
        ymd(t).0 as f64
    }
}

/// `getMonth()` (0-11).
pub fn month(t: f64) -> f64 {
    if t.is_nan() {
        f64::NAN
    } else {
        (ymd(t).1 - 1) as f64
    }
}

/// `getDate()`.
pub fn date(t: f64) -> f64 {
    if t.is_nan() {
        f64::NAN
    } else {
        ymd(t).2 as f64
    }
}

/// `getHours()`.
pub fn hours(t: f64) -> f64 {
    if t.is_nan() {
        f64::NAN
    } else {
        (time_within_day(t) / 3_600_000.0).floor()
    }
}

/// `getMinutes()`.
pub fn minutes(t: f64) -> f64 {
    if t.is_nan() {
        f64::NAN
    } else {
        (time_within_day(t) / 60_000.0).floor().rem_euclid(60.0)
    }
}

/// `getSeconds()`.
pub fn seconds(t: f64) -> f64 {
    if t.is_nan() {
        f64::NAN
    } else {
        (time_within_day(t) / 1000.0).floor().rem_euclid(60.0)
    }
}

/// `getMilliseconds()`.
pub fn milliseconds(t: f64) -> f64 {
    if t.is_nan() {
        f64::NAN
    } else {
        time_within_day(t).rem_euclid(1000.0)
    }
}

/// `date.setFullYear(year, month, day)`: the new time value (an invalid date counts as +0).
pub fn set_full_year(t: f64, year: f64, month_arg: Option<f64>, date_arg: Option<f64>) -> f64 {
    let t = if t.is_nan() { 0.0 } else { t };
    let m = month_arg.unwrap_or_else(|| month(t));
    let dt = date_arg.unwrap_or_else(|| date(t));
    let new_date = make_date(make_day(year, m, dt), time_within_day(t));
    time_clip(new_date)
}

/// `date.setHours(h, m, s, ms)`: the new time value.
pub fn set_hours(t: f64, h: f64, m: Option<f64>, s: Option<f64>, ms: Option<f64>) -> f64 {
    if t.is_nan() {
        return f64::NAN;
    }
    let m = m.unwrap_or_else(|| minutes(t));
    let s = s.unwrap_or_else(|| seconds(t));
    let ms = ms.unwrap_or_else(|| milliseconds(t));
    let new_date = make_date(day_of(t), make_time(h, m, s, ms));
    time_clip(new_date)
}

/// `date.toISOString()`, or `None` for an invalid date.
pub fn to_iso_string(t: f64) -> Option<String> {
    if t.is_nan() {
        return None;
    }
    let (y, m, d) = ymd(t);
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    Some(format!(
        "{year}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        hours(t),
        minutes(t),
        seconds(t),
        milliseconds(t)
    ))
}

/// The time value of an ISO string as the codec writes it (`toISOString` output).
pub fn from_iso_string(s: &str) -> Option<f64> {
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => (1, s),
    };
    let (date_part, time_part) = rest.split_once('T')?;
    let mut ymd = date_part.split('-');
    let y: i64 = ymd.next()?.parse().ok()?;
    let mo: i64 = ymd.next()?.parse().ok()?;
    let d: i64 = ymd.next()?.parse().ok()?;
    let time_part = time_part.strip_suffix('Z')?;
    let (hms, ms) = time_part.split_once('.').unwrap_or((time_part, "0"));
    let mut hms = hms.split(':');
    let h: f64 = hms.next()?.parse().ok()?;
    let mi: f64 = hms.next()?.parse().ok()?;
    let sec: f64 = hms.next()?.parse().ok()?;
    let ms: f64 = ms.parse().ok()?;
    let day = days_from_civil(sign * y, mo, d) as f64;
    Some(time_clip(make_date(day, make_time(h, mi, sec, ms))))
}

/// The parts `Intl.DateTimeFormat('en-US', {month: '2-digit', day: '2-digit', year: 'numeric'})`
/// gives for a date, as (month, day, year): the year of the era, so 1 BC (year 0) is `1`.
pub fn en_us_parts(t: f64) -> JsResult<(S, S, S)> {
    if t.is_nan() {
        return Err(JsError::range("Invalid time value"));
    }
    let (y, m, d) = ymd(t);
    let era_year = if y >= 1 { y } else { 1 - y };
    Ok((
        jstr::u(&format!("{m:02}")),
        jstr::u(&format!("{d:02}")),
        jstr::u(&era_year.to_string()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructs_like_js() {
        assert_eq!(
            new_local(0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0),
            -2_208_988_800_000.0
        );
        assert_eq!(
            to_iso_string(new_local(2024.0, 1.0, 30.0, 0.0, 0.0, 0.0, 0.0)).as_deref(),
            Some("2024-03-01T00:00:00.000Z")
        );
        assert_eq!(
            to_iso_string(DEFAULT_MIN_DATE).as_deref(),
            Some("0001-01-01T00:00:00.000Z")
        );
        assert_eq!(
            to_iso_string(DEFAULT_MAX_DATE).as_deref(),
            Some("9999-12-31T23:59:59.999Z")
        );
        assert!(new_local(f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0).is_nan());
    }

    #[test]
    fn sets_full_year_without_the_1900_mapping() {
        let t = new_local(0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0);
        let t = set_full_year(t, 5.0, Some(1.0), Some(29.0));
        assert_eq!(
            to_iso_string(t).as_deref(),
            Some("0005-03-01T00:00:00.000Z")
        );
        assert_eq!(
            to_iso_string(from_number(-62_198_755_200_000.0)).as_deref(),
            Some("-000001-01-01T00:00:00.000Z")
        );
    }

    #[test]
    fn round_trips_iso_strings() {
        for t in [
            0.0,
            DEFAULT_MIN_DATE,
            DEFAULT_MAX_DATE,
            -8.64e15,
            8.64e15,
            -62_198_755_200_000.0,
        ] {
            let iso = to_iso_string(t).unwrap();
            assert_eq!(from_iso_string(&iso), Some(t), "{iso}");
        }
    }
}
