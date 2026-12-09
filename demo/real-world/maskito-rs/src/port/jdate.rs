//! JS `Date` as its time value (milliseconds since the epoch, NaN when invalid).
//!
//! maskito reads and builds dates in local time (`getFullYear`, `setHours`, `new Date(y, m, d)`).
//! The port follows the process's time zone as V8 does: `tz` finds the zone ICU finds and gives
//! ICU's offsets, and the functions here run V8's builtins around them (`ToLocal`, `ToUTC` with
//! V8's range check, `TimeClip`).

use std::sync::OnceLock;

use super::err::{JsError, JsResult};
use super::jstr::{self, S};
use super::tz::{self, Zone};

pub const MS_PER_DAY: f64 = 86_400_000.0;
const MAX_TIME: f64 = 8.64e15;
/// V8's `kMaxTimeBeforeUTCInMs`: a local time further out is NaN before it is made UTC.
const MAX_TIME_BEFORE_UTC: f64 = MAX_TIME + 30.0 * MS_PER_DAY;

/// maskito's `DEFAULT_MIN_DATE`, `new Date('0001-01-01T00:00')`: a local time, made when the
/// module loads, in the zone of that moment.
pub fn default_min_date() -> f64 {
    static MIN: OnceLock<f64> = OnceLock::new();
    *MIN.get_or_init(|| from_local(&tz::at_load(), make_date(make_day(1.0, 0.0, 1.0), 0.0)))
}

/// maskito's `DEFAULT_MAX_DATE`, `new Date('9999-12-31T23:59:59.999')`.
pub fn default_max_date() -> f64 {
    static MAX: OnceLock<f64> = OnceLock::new();
    *MAX.get_or_init(|| {
        let local = make_date(
            make_day(9999.0, 11.0, 31.0),
            make_time(23.0, 59.0, 59.0, 999.0),
        );
        from_local(&tz::at_load(), local)
    })
}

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
    (days_from_civil(ym, mn + 1, 1) - 1) as f64 + dt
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

/// V8's `DateCache::ToLocal`: the local time of a time value.
fn to_local(zone: &Zone, t: f64) -> f64 {
    t + zone.offset(t)
}

/// The end of V8's `Date` constructor and of `SetLocalDateValue`: a local time value, range
/// checked, made UTC (`DateCache::ToUTC`) and clipped.
fn from_local(zone: &Zone, local: f64) -> f64 {
    if (-MAX_TIME_BEFORE_UTC..=MAX_TIME_BEFORE_UTC).contains(&local) {
        time_clip(local - zone.offset_from_local(local))
    } else {
        f64::NAN
    }
}

/// `new Date(year, month, day, hours, minutes, seconds, ms)` (years 0-99 mean 1900-1999).
pub fn new_local(y: f64, m: f64, d: f64, h: f64, mi: f64, s: f64, ms: f64) -> f64 {
    new_local_in(&tz::current(), y, m, d, h, mi, s, ms)
}

#[allow(clippy::too_many_arguments)]
fn new_local_in(zone: &Zone, y: f64, m: f64, d: f64, h: f64, mi: f64, s: f64, ms: f64) -> f64 {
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
    from_local(
        zone,
        make_date(make_day(year, m, d), make_time(h, mi, s, ms)),
    )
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

/// The fields of a time value: of its local time from `local`, of UTC from `fields`.
pub struct Fields {
    pub year: f64,
    /// 0-11.
    pub month: f64,
    pub date: f64,
    pub hours: f64,
    pub minutes: f64,
    pub seconds: f64,
    pub milliseconds: f64,
}

fn fields(t: f64) -> Fields {
    if t.is_nan() {
        return Fields {
            year: f64::NAN,
            month: f64::NAN,
            date: f64::NAN,
            hours: f64::NAN,
            minutes: f64::NAN,
            seconds: f64::NAN,
            milliseconds: f64::NAN,
        };
    }
    let (y, m, d) = civil_from_days(day_of(t) as i64);
    let within = time_within_day(t);
    Fields {
        year: y as f64,
        month: (m - 1) as f64,
        date: d as f64,
        hours: (within / 3_600_000.0).floor(),
        minutes: (within / 60_000.0).floor().rem_euclid(60.0),
        seconds: (within / 1000.0).floor().rem_euclid(60.0),
        milliseconds: within.rem_euclid(1000.0),
    }
}

/// `getFullYear()`, `getMonth()`, `getDate()`, `getHours()` and the rest, NaN for an invalid
/// date.
pub fn local(t: f64) -> Fields {
    local_in(&tz::current(), t)
}

fn local_in(zone: &Zone, t: f64) -> Fields {
    if t.is_nan() {
        return fields(t);
    }
    fields(to_local(zone, t))
}

/// `date.setFullYear(year, month, day)`: the new time value (an invalid date counts as +0).
pub fn set_full_year(t: f64, year: f64, month_arg: Option<f64>, date_arg: Option<f64>) -> f64 {
    set_full_year_in(&tz::current(), t, year, month_arg, date_arg)
}

fn set_full_year_in(
    zone: &Zone,
    t: f64,
    year: f64,
    month_arg: Option<f64>,
    date_arg: Option<f64>,
) -> f64 {
    let (month, date, within) = if t.is_nan() {
        (0.0, 1.0, 0.0)
    } else {
        let local = to_local(zone, t);
        let f = fields(local);
        (f.month, f.date, time_within_day(local))
    };
    let month = month_arg.unwrap_or(month);
    let date = date_arg.unwrap_or(date);
    from_local(zone, make_date(make_day(year, month, date), within))
}

/// `date.setHours(h, m, s, ms)`: the new time value.
pub fn set_hours(t: f64, h: f64, m: Option<f64>, s: Option<f64>, ms: Option<f64>) -> f64 {
    set_hours_in(&tz::current(), t, h, m, s, ms)
}

fn set_hours_in(
    zone: &Zone,
    t: f64,
    h: f64,
    m: Option<f64>,
    s: Option<f64>,
    ms: Option<f64>,
) -> f64 {
    if t.is_nan() {
        return f64::NAN;
    }
    let local = to_local(zone, t);
    let f = fields(local);
    let time = make_time(
        h,
        m.unwrap_or(f.minutes),
        s.unwrap_or(f.seconds),
        ms.unwrap_or(f.milliseconds),
    );
    from_local(zone, make_date(day_of(local), time))
}

/// `date.toISOString()`, or `None` for an invalid date.
pub fn to_iso_string(t: f64) -> Option<String> {
    if t.is_nan() {
        return None;
    }
    let f = fields(t);
    let y = f.year as i64;
    let year = if (0..=9999).contains(&y) {
        format!("{y:04}")
    } else if y < 0 {
        format!("-{:06}", -y)
    } else {
        format!("+{y:06}")
    };
    Some(format!(
        "{year}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        f.month + 1.0,
        f.date,
        f.hours,
        f.minutes,
        f.seconds,
        f.milliseconds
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

/// The parts maskito's `Intl.DateTimeFormat('en-US', {month: '2-digit', day: '2-digit', year:
/// 'numeric'})` gives for a date, as (month, day, year): the year of the era, so 1 BC (year 0) is
/// `1`. The formatter was made when the module loaded and keeps that moment's zone; ICU's calendar
/// takes its offset straight from the zone, without V8's cache.
pub fn en_us_parts(t: f64) -> JsResult<(S, S, S)> {
    en_us_parts_in(&tz::at_load(), t)
}

fn en_us_parts_in(zone: &Zone, t: f64) -> JsResult<(S, S, S)> {
    if t.is_nan() {
        return Err(JsError::range("Invalid time value"));
    }
    let f = fields(to_local(zone, t));
    let y = f.year as i64;
    let era_year = if y >= 1 { y } else { 1 - y };
    Ok((
        jstr::u(&format!("{:02}", f.month + 1.0)),
        jstr::u(&format!("{:02}", f.date)),
        jstr::u(&era_year.to_string()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc() -> Zone {
        Zone::named(b"UTC").unwrap()
    }

    #[test]
    fn constructs_like_js() {
        let z = utc();
        assert_eq!(
            new_local_in(&z, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0),
            -2_208_988_800_000.0
        );
        assert_eq!(
            to_iso_string(new_local_in(&z, 2024.0, 1.0, 30.0, 0.0, 0.0, 0.0, 0.0)).as_deref(),
            Some("2024-03-01T00:00:00.000Z")
        );
        assert!(new_local_in(&z, f64::NAN, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0).is_nan());
    }

    #[test]
    fn sets_full_year_without_the_1900_mapping() {
        let z = utc();
        let t = new_local_in(&z, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0);
        let t = set_full_year_in(&z, t, 5.0, Some(1.0), Some(29.0));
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
    fn follows_the_zone() {
        // Node with TZ=America/New_York: new Date(2024, 2, 10, 2, 30) is 2024-03-10T07:30Z (the
        // gap reads with the offset before it), new Date(2024, 10, 3, 1, 30) the earlier 05:30Z.
        let ny = Zone::named(b"America/New_York").unwrap();
        let gap = new_local_in(&ny, 2024.0, 2.0, 10.0, 2.0, 30.0, 0.0, 0.0);
        assert_eq!(
            to_iso_string(gap).as_deref(),
            Some("2024-03-10T07:30:00.000Z")
        );
        let f = local_in(&ny, gap);
        assert_eq!((f.date, f.hours, f.minutes), (10.0, 3.0, 30.0));
        let twice = new_local_in(&ny, 2024.0, 10.0, 3.0, 1.0, 30.0, 0.0, 0.0);
        assert_eq!(
            to_iso_string(twice).as_deref(),
            Some("2024-11-03T05:30:00.000Z")
        );
        // setHours(0, 0, 0, 0) on that day, and setFullYear keeping the local time of day.
        let midnight = set_hours_in(&ny, twice, 0.0, Some(0.0), Some(0.0), Some(0.0));
        assert_eq!(
            to_iso_string(midnight).as_deref(),
            Some("2024-11-03T04:00:00.000Z")
        );
        let moved = set_full_year_in(&ny, twice, 2023.0, None, None);
        assert_eq!(
            to_iso_string(moved).as_deref(),
            Some("2023-11-03T05:30:00.000Z")
        );
        // 0001-01-01T00:00 local is LMT there, -4:56:02.
        assert_eq!(
            to_iso_string(from_local(&ny, make_date(make_day(1.0, 0.0, 1.0), 0.0))).as_deref(),
            Some("0001-01-01T04:56:02.000Z")
        );
        assert_eq!(
            en_us_parts_in(&ny, 0.0).unwrap(),
            (jstr::u("12"), jstr::u("31"), jstr::u("1969"))
        );
    }

    /// V8's answers for every zone ID ICU knows and for `TZ` values ICU reads another way (unset,
    /// empty, a POSIX rule, a path...), at every transition of ICU's data and of the final rules,
    /// and at random instants and local times, each with V8's cache emptied:
    /// `scripts/tz-oracle.js` writes them, on the machine that runs this. Run with
    /// `MASKITO_TZ_ORACLE=oracle.jsonl cargo test --release zone_oracle -- --ignored --test-threads=1`.
    #[test]
    #[ignore = "needs MASKITO_TZ_ORACLE"]
    #[allow(unsafe_code)]
    fn zone_oracle() {
        let Some(path) = std::env::var_os("MASKITO_TZ_ORACLE") else {
            panic!("set MASKITO_TZ_ORACLE to the output of scripts/tz-oracle.js");
        };
        let text = std::fs::read_to_string(path).expect("oracle file");
        let (mut zones, mut checked, mut failed) = (0, 0, Vec::new());
        for line in text.lines() {
            let case: serde_json::Value = serde_json::from_str(line).expect("oracle line");
            let value = case["tz"].as_str();
            let name = value.map_or("(unset)".to_string(), |v| format!("{v:?}"));
            // SAFETY: the test runs alone (`--test-threads=1`); nothing else reads the environment.
            unsafe {
                match value {
                    Some(v) => std::env::set_var("TZ", v),
                    None => std::env::remove_var("TZ"),
                }
            }
            let zone = tz::current();
            zones += 1;
            let probes = |key: &str| case[key].as_array().expect("probes").clone();
            for p in probes("utc") {
                let t = p[0].as_f64().expect("t");
                let want = p[1].as_f64().unwrap_or(f64::NAN);
                checked += 1;
                let got = zone.offset(t);
                if got != want {
                    failed.push(format!("{name} offset at {t}: {got}, V8 {want}"));
                }
            }
            for p in probes("local") {
                let local = p[0].as_f64().expect("local");
                let want = p[1].as_f64().unwrap_or(f64::NAN);
                checked += 1;
                let got = from_local(&zone, local);
                if !(got == want || got.is_nan() && want.is_nan()) {
                    failed.push(format!("{name} local {local}: {got}, V8 {want}"));
                }
            }
        }
        eprintln!("{zones} zones, {checked} probes, {} differ", failed.len());
        assert!(checked > 0, "the oracle file holds no probes");
        assert!(
            failed.is_empty(),
            "{}",
            failed[..failed.len().min(30)].join("\n")
        );
    }

    #[test]
    fn round_trips_iso_strings() {
        for t in [
            0.0,
            -62_135_596_800_000.0,
            253_402_300_799_999.0,
            -8.64e15,
            8.64e15,
            -62_198_755_200_000.0,
        ] {
            let iso = to_iso_string(t).unwrap();
            assert_eq!(from_iso_string(&iso), Some(t), "{iso}");
        }
    }
}
