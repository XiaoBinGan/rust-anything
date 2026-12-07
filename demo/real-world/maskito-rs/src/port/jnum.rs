//! JS numbers and BigInts: `String(n)`, `Number(s)`, `BigInt(s)`, mixed comparisons and the one
//! `toLocaleString` maskito calls.

use std::cmp::Ordering;

use num_bigint::BigInt;
use num_traits::{FromPrimitive, Zero};

use super::err::{JsError, JsResult};
use super::jstr::{self, S};

/// `String(n)`.
pub fn to_string(n: f64) -> String {
    crate::js::number_to_string(n)
}

/// `String(n)` as UTF-16.
pub fn to_units(n: f64) -> S {
    jstr::u(&to_string(n))
}

/// `Number(s)` (`StringToNumber`).
pub fn string_to_number(s: &[u16]) -> f64 {
    // Date and time segments are a few ASCII digits: below 2^53 their value is exact.
    if !s.is_empty() && s.len() <= 15 && s.iter().all(|c| (0x30..=0x39).contains(c)) {
        return s.iter().fold(0u64, |n, &c| n * 10 + u64::from(c - 0x30)) as f64;
    }
    let t = jstr::trim(s);
    if t.is_empty() {
        return 0.0;
    }
    if t.iter().any(|&c| c >= 0x80) {
        return f64::NAN;
    }
    let text: String = t.iter().map(|&c| c as u8 as char).collect();
    let bytes = text.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'0' {
        let radix = match bytes[1] {
            b'x' | b'X' => Some(16),
            b'o' | b'O' => Some(8),
            b'b' | b'B' => Some(2),
            _ => None,
        };
        if let Some(radix) = radix {
            return non_decimal(&text[2..], radix);
        }
    }
    let (sign, rest) = match bytes[0] {
        b'+' => (1.0, &text[1..]),
        b'-' => (-1.0, &text[1..]),
        _ => (1.0, text.as_str()),
    };
    let infinite = rest == "Infinity"; // recorded-literal: how `StrUnsignedDecimalLiteral` spells it
    if infinite {
        return sign * f64::INFINITY;
    }
    if !is_decimal_literal(rest.as_bytes()) {
        return f64::NAN;
    }
    rest.parse::<f64>().map_or(f64::NAN, |v| sign * v)
}

/// `StrUnsignedDecimalLiteral` without `Infinity`.
fn is_decimal_literal(b: &[u8]) -> bool {
    let mut i = 0;
    let int_digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    i += int_digits;
    let mut frac_digits = 0;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        frac_digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        i += frac_digits;
    }
    if int_digits == 0 && frac_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
        if exp_digits == 0 {
            return false;
        }
        i += exp_digits;
    }
    i == b.len()
}

fn non_decimal(digits: &str, radix: u32) -> f64 {
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return f64::NAN;
    }
    BigInt::parse_bytes(digits.as_bytes(), radix).map_or(f64::NAN, |n| big_to_f64(&n))
}

/// The double nearest to `n` (ties to even), as `Number(bigint)` gives it.
pub fn big_to_f64(n: &BigInt) -> f64 {
    let text = n.to_string();
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// `BigInt(s)` (`StringToBigInt`); a string that is not an integer literal throws V8's
/// `SyntaxError`.
pub fn string_to_bigint(s: &[u16]) -> JsResult<BigInt> {
    let fail = || JsError::syntax(format!("Cannot convert {} to a BigInt", jstr::lossy(s)));
    let t = jstr::trim(s);
    if t.is_empty() {
        return Ok(BigInt::zero());
    }
    if t.iter().any(|&c| c >= 0x80) {
        return Err(fail());
    }
    let text: String = t.iter().map(|&c| c as u8 as char).collect();
    let bytes = text.as_bytes();
    if bytes.len() > 2 && bytes[0] == b'0' {
        let radix = match bytes[1] {
            b'x' | b'X' => Some(16),
            b'o' | b'O' => Some(8),
            b'b' | b'B' => Some(2),
            _ => None,
        };
        if let Some(radix) = radix {
            let digits = &text[2..];
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return Err(fail());
            }
            return BigInt::parse_bytes(digits.as_bytes(), radix).ok_or_else(fail);
        }
    }
    let (negative, digits) = match bytes[0] {
        b'+' => (false, &text[1..]),
        b'-' => (true, &text[1..]),
        _ => (false, text.as_str()),
    };
    if digits.is_empty() || !digits.bytes().all(|c| c.is_ascii_digit()) {
        return Err(fail());
    }
    let n = BigInt::parse_bytes(digits.as_bytes(), 10).ok_or_else(fail)?;
    Ok(if negative { -n } else { n })
}

/// A JS number or BigInt, where maskito accepts either.
#[derive(Clone, Debug, PartialEq)]
pub enum Numeric {
    Num(f64),
    Big(BigInt),
}

impl Numeric {
    /// `String(x)`.
    pub fn to_js_string(&self) -> S {
        match self {
            Numeric::Num(n) => to_units(*n),
            Numeric::Big(b) => jstr::u(&b.to_string()),
        }
    }

    /// `Boolean(x)`.
    pub fn truthy(&self) -> bool {
        match self {
            Numeric::Num(n) => *n != 0.0 && !n.is_nan(),
            Numeric::Big(b) => !b.is_zero(),
        }
    }

    /// `x === y`.
    pub fn strict_eq(&self, other: &Numeric) -> bool {
        match (self, other) {
            (Numeric::Num(a), Numeric::Num(b)) => a == b,
            (Numeric::Big(a), Numeric::Big(b)) => a == b,
            _ => false,
        }
    }

    /// The order of `x` and `y` as `<` sees it; `None` where either is NaN.
    pub fn compare(&self, other: &Numeric) -> Option<Ordering> {
        match (self, other) {
            (Numeric::Num(a), Numeric::Num(b)) => a.partial_cmp(b),
            (Numeric::Big(a), Numeric::Big(b)) => Some(a.cmp(b)),
            (Numeric::Big(a), Numeric::Num(b)) => compare_big_num(a, *b),
            (Numeric::Num(a), Numeric::Big(b)) => compare_big_num(b, *a).map(Ordering::reverse),
        }
    }

    /// `x < y`.
    pub fn lt(&self, other: &Numeric) -> bool {
        self.compare(other) == Some(Ordering::Less)
    }

    /// `x > y`.
    pub fn gt(&self, other: &Numeric) -> bool {
        self.compare(other) == Some(Ordering::Greater)
    }
}

/// A BigInt against a number, exactly (the spec compares mathematical values).
fn compare_big_num(a: &BigInt, b: f64) -> Option<Ordering> {
    if b.is_nan() {
        return None;
    }
    if b == f64::INFINITY {
        return Some(Ordering::Less);
    }
    if b == f64::NEG_INFINITY {
        return Some(Ordering::Greater);
    }
    let floor = b.floor();
    let floor_big = BigInt::from_f64(floor)?;
    match a.cmp(&floor_big) {
        Ordering::Equal if floor == b => Some(Ordering::Equal),
        Ordering::Equal | Ordering::Less => Some(Ordering::Less),
        Ordering::Greater => Some(Ordering::Greater),
    }
}

/// `n.toLocaleString([], {useGrouping: false})` in Node's default `en-US` locale, for the numbers
/// maskito sends there: finite ones whose `String(n)` has a positive exponent (`|n| >= 1e21`).
/// ICU prints the shortest round-trip digits and fills the rest of the integer with zeros.
pub fn to_locale_string_no_grouping(n: f64) -> S {
    let text = to_string(n);
    let (mantissa, exponent) = match text.split_once('e') {
        Some((m, e)) => (m, e.trim_start_matches('+').parse::<i64>().unwrap_or(0)),
        None => return jstr::u(&text),
    };
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let (int, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let digits = format!("{int}{frac}");
    let zeros = (exponent + 1 - digits.len() as i64).max(0) as usize;
    jstr::u(&format!("{sign}{digits}{}", "0".repeat(zeros)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(s: &str) -> f64 {
        string_to_number(&jstr::u(s))
    }

    #[test]
    fn parses_like_number() {
        assert_eq!(num(""), 0.0);
        assert_eq!(num(" 12 "), 12.0);
        assert_eq!(num("1."), 1.0);
        assert_eq!(num(".5"), 0.5);
        assert!(num(".").is_nan());
        assert!(num("1e").is_nan());
        assert_eq!(num("-Infinity"), f64::NEG_INFINITY);
        assert!(num("inf").is_nan());
        assert_eq!(num("0x1F"), 31.0);
        assert!(num("-0x1F").is_nan());
        assert!(num("1_000").is_nan());
    }

    #[test]
    fn compares_bigint_with_number() {
        let big = |s: &str| Numeric::Big(s.parse().unwrap());
        assert!(big("3").lt(&Numeric::Num(3.5)));
        assert!(big("4").gt(&Numeric::Num(3.5)));
        assert!(!big("3").lt(&Numeric::Num(f64::NAN)));
        assert!(big("-3").lt(&Numeric::Num(-2.5)));
        assert!(big("9007199254740993").gt(&Numeric::Num(9007199254740992.0)));
    }

    #[test]
    fn prints_large_numbers_without_exponent() {
        assert_eq!(
            to_locale_string_no_grouping(2f64.powi(70)),
            jstr::u("1180591620717411300000")
        );
        assert_eq!(
            to_locale_string_no_grouping(-1.2345e25),
            jstr::u("-12345000000000000000000000")
        );
    }
}
