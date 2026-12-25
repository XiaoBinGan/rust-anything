//! JS strings as UTF-16 code units, with the `String.prototype` methods ports call most.
//!
//! JS indexes, slices and measures strings in UTF-16 units and can cut a surrogate pair in two,
//! so every string here is `Vec<u16>` and the functions follow the spec's algorithms (clamping,
//! negative indexes, `ToLength`, V8's maximum string length).

use crate::error::{JsError, JsResult};

/// A JS string.
pub type S = Vec<u16>;

/// V8's maximum string length on 64-bit platforms (`String::kMaxLength`).
pub const MAX_LENGTH: f64 = 536_870_888.0;

/// The UTF-16 units of a Rust string literal.
pub fn u(s: &str) -> S {
    s.encode_utf16().collect()
}

/// The length of `s` in UTF-16 units, at compile time.
pub const fn utf16_len(s: &str) -> usize {
    let b = s.as_bytes();
    let (mut i, mut n) = (0, 0);
    while i < b.len() {
        let c = b[i];
        let (len, units) = if c < 0x80 {
            (1, 1)
        } else if c < 0xE0 {
            (2, 1)
        } else if c < 0xF0 {
            (3, 1)
        } else {
            (4, 2)
        };
        i += len;
        n += units;
    }
    n
}

/// `s` as UTF-16 units, at compile time; `N` is [`utf16_len`]`(s)`.
pub const fn utf16<const N: usize>(s: &str) -> [u16; N] {
    let b = s.as_bytes();
    let mut out = [0u16; N];
    let (mut i, mut j) = (0, 0);
    while i < b.len() {
        let c = b[i] as u32;
        let (cp, len) = if c < 0x80 {
            (c, 1)
        } else if c < 0xE0 {
            (((c & 0x1F) << 6) | (b[i + 1] as u32 & 0x3F), 2)
        } else if c < 0xF0 {
            (
                ((c & 0x0F) << 12) | ((b[i + 1] as u32 & 0x3F) << 6) | (b[i + 2] as u32 & 0x3F),
                3,
            )
        } else {
            (
                ((c & 0x07) << 18)
                    | ((b[i + 1] as u32 & 0x3F) << 12)
                    | ((b[i + 2] as u32 & 0x3F) << 6)
                    | (b[i + 3] as u32 & 0x3F),
                4,
            )
        };
        if cp >= 0x10000 {
            let v = cp - 0x10000;
            out[j] = (0xD800 + (v >> 10)) as u16;
            out[j + 1] = (0xDC00 + (v & 0x3FF)) as u16;
            j += 2;
        } else {
            out[j] = cp as u16;
            j += 1;
        }
        i += len;
    }
    out
}

/// A string literal as `&'static [u16]`, converted at compile time (`u` converts per call).
#[macro_export]
macro_rules! w {
    ($s:literal) => {{
        const N: usize = $crate::string::utf16_len($s);
        static A: [u16; N] = $crate::string::utf16::<N>($s);
        &A[..]
    }};
}

/// Concatenation of several strings (template literals, `+`).
pub fn cat(parts: &[&[u16]]) -> S {
    let mut out = Vec::with_capacity(parts.iter().map(|p| p.len()).sum());
    for p in parts {
        out.extend_from_slice(p);
    }
    out
}

/// A string as Rust text: lone surrogates become U+FFFD (for error messages only).
pub fn lossy(s: &[u16]) -> String {
    String::from_utf16_lossy(s)
}

/// `ToIntegerOrInfinity` of a relative index, resolved against `len` as `slice` does.
fn relative(index: f64, len: usize) -> usize {
    let len_f = len as f64;
    let index = if index.is_nan() { 0.0 } else { index.trunc() };
    if index < 0.0 {
        (len_f + index).max(0.0) as usize
    } else {
        index.min(len_f) as usize
    }
}

/// `s.slice(start, end)`; `end` absent is `None`.
pub fn slice_f(s: &[u16], start: f64, end: Option<f64>) -> S {
    let from = relative(start, s.len());
    let to = end.map_or(s.len(), |e| relative(e, s.len()));
    if from >= to {
        Vec::new()
    } else {
        s[from..to].to_vec()
    }
}

/// `s.slice(start, end)` with integer arguments (negative counts from the end).
pub fn slice(s: &[u16], start: i64, end: i64) -> S {
    slice_f(s, start as f64, Some(end as f64))
}

/// `s.slice(start)`.
pub fn slice_from(s: &[u16], start: i64) -> S {
    slice_f(s, start as f64, None)
}

/// `s[i]`: one code unit, or `undefined`.
pub fn at(s: &[u16], i: i64) -> Option<u16> {
    if i < 0 {
        None
    } else {
        s.get(i as usize).copied()
    }
}

/// `s.indexOf(search, from)`.
pub fn index_of_from(s: &[u16], search: &[u16], from: usize) -> i64 {
    let start = from.min(s.len());
    if search.is_empty() {
        return start as i64;
    }
    if search.len() > s.len() {
        return -1;
    }
    let last = s.len() - search.len();
    let first = search[0];
    let mut i = start;
    while i <= last {
        if s[i] == first && &s[i..i + search.len()] == search {
            return i as i64;
        }
        i += 1;
    }
    -1
}

/// `s.indexOf(search)`.
pub fn index_of(s: &[u16], search: &[u16]) -> i64 {
    index_of_from(s, search, 0)
}

/// `s.lastIndexOf(search)`.
pub fn last_index_of(s: &[u16], search: &[u16]) -> i64 {
    if search.len() > s.len() {
        return -1;
    }
    let mut i = s.len() - search.len();
    loop {
        if &s[i..i + search.len()] == search {
            return i as i64;
        }
        if i == 0 {
            return -1;
        }
        i -= 1;
    }
}

/// `s.includes(search)`.
pub fn includes(s: &[u16], search: &[u16]) -> bool {
    index_of(s, search) >= 0
}

/// `s.startsWith(search)`.
pub fn starts_with(s: &[u16], search: &[u16]) -> bool {
    s.starts_with(search)
}

/// `s.endsWith(search)`.
pub fn ends_with(s: &[u16], search: &[u16]) -> bool {
    s.ends_with(search)
}

/// `ToLength` of a `padStart`/`padEnd` length.
fn to_length(n: f64) -> f64 {
    if n.is_nan() || n <= 0.0 {
        0.0
    } else {
        n.trunc().min(9_007_199_254_740_991.0)
    }
}

fn pad(s: &[u16], max_length: f64, fill: &[u16], at_start: bool) -> JsResult<S> {
    let int_max = to_length(max_length);
    let len = s.len() as f64;
    if int_max <= len || fill.is_empty() {
        return Ok(s.to_vec());
    }
    if int_max > MAX_LENGTH {
        return Err(JsError::range("Invalid string length"));
    }
    let fill_len = int_max as usize - s.len();
    let mut filler = Vec::with_capacity(fill_len);
    while filler.len() < fill_len {
        let take = (fill_len - filler.len()).min(fill.len());
        filler.extend_from_slice(&fill[..take]);
    }
    Ok(if at_start {
        cat(&[&filler, s])
    } else {
        cat(&[s, &filler])
    })
}

/// `s.padStart(maxLength, fill)`.
pub fn pad_start(s: &[u16], max_length: f64, fill: &[u16]) -> JsResult<S> {
    pad(s, max_length, fill, true)
}

/// `s.padEnd(maxLength, fill)`.
pub fn pad_end(s: &[u16], max_length: f64, fill: &[u16]) -> JsResult<S> {
    pad(s, max_length, fill, false)
}

/// `s.repeat(count)`.
pub fn repeat(s: &[u16], count: f64) -> JsResult<S> {
    let n = if count.is_nan() { 0.0 } else { count.trunc() };
    if n < 0.0 || n.is_infinite() {
        return Err(JsError::range(format!(
            "Invalid count value: {}",
            crate::number::to_string(count)
        )));
    }
    if s.is_empty() || n == 0.0 {
        return Ok(Vec::new());
    }
    if s.len() as f64 * n > MAX_LENGTH {
        return Err(JsError::range("Invalid string length"));
    }
    Ok(s.repeat(n as usize))
}

/// `s.split(separator)` with a string separator and no limit.
pub fn split(s: &[u16], sep: &[u16]) -> Vec<S> {
    if sep.is_empty() {
        return s.iter().map(|&c| vec![c]).collect();
    }
    let mut out = Vec::new();
    let mut start = 0usize;
    loop {
        let found = index_of_from(s, sep, start);
        if found < 0 {
            out.push(s[start..].to_vec());
            return out;
        }
        let at = found as usize;
        out.push(s[start..at].to_vec());
        start = at + sep.len();
    }
}

/// `parts.join(sep)`.
pub fn join(parts: &[S], sep: &[u16]) -> S {
    let mut out = Vec::new();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(sep);
        }
        out.extend_from_slice(p);
    }
    out
}

/// `Array.from(s)` / `[...s]`: code points, a surrogate pair as one element.
pub fn code_points(s: &[u16]) -> Vec<&[u16]> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let pair = is_high(s[i]) && i + 1 < s.len() && is_low(s[i + 1]);
        let n = if pair { 2 } else { 1 };
        out.push(&s[i..i + n]);
        i += n;
    }
    out
}

pub fn is_high(u: u16) -> bool {
    (0xd800..=0xdbff).contains(&u)
}

pub fn is_low(u: u16) -> bool {
    (0xdc00..=0xdfff).contains(&u)
}

/// Splits `s` into runs that are well-formed text and single lone surrogates.
fn segments(s: &[u16]) -> Vec<Result<String, u16>> {
    let mut out = Vec::new();
    let mut text = String::new();
    for c in char::decode_utf16(s.iter().copied()) {
        match c {
            Ok(c) => text.push(c),
            Err(e) => {
                if !text.is_empty() {
                    out.push(Ok(std::mem::take(&mut text)));
                }
                out.push(Err(e.unpaired_surrogate()));
            }
        }
    }
    if !text.is_empty() {
        out.push(Ok(text));
    }
    out
}

/// `s.toLowerCase()`: full Unicode mapping (final sigma included); lone surrogates stay.
/// The properties and the mapping are V8 13.6's (Unicode 17): the compiler's
/// `char::to_lowercase` may know a newer Unicode, where a code point V8 leaves
/// unchanged (U+1DF7C) lowercases and counts as cased next to a final sigma.
pub fn to_lower(s: &[u16]) -> S {
    if s.iter().all(|&c| c < 0x80) {
        return s
            .iter()
            .map(|&c| (c as u8).to_ascii_lowercase() as u16)
            .collect();
    }
    let mut out = Vec::with_capacity(s.len());
    for seg in segments(s) {
        match seg {
            Ok(text) => lower_segment(&text, &mut out),
            Err(unit) => out.push(unit),
        }
    }
    out
}

/// A well-formed run of `s`, lowercased by V8's Unicode 17 properties.
fn lower_segment(text: &str, out: &mut S) {
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        if c == 'Σ' && final_sigma(&chars, i) {
            push_char(out, 'ς');
        } else if crate::jsre::has_unicode_property("Changes_When_Lowercased", c) {
            for lower in c.to_lowercase() {
                push_char(out, lower);
            }
        } else {
            push_char(out, c);
        }
    }
}

/// Is the `Σ` at `at` a Final_Sigma in V8's Cased / Case_Ignorable properties?
fn final_sigma(chars: &[char], at: usize) -> bool {
    let cased = |c: &char| crate::jsre::has_unicode_property("Cased", *c);
    let ignorable = |c: &char| crate::jsre::has_unicode_property("Case_Ignorable", *c);
    let before = chars[..at].iter().rev().find(|c| !ignorable(c));
    let after = chars[at + 1..].iter().find(|c| !ignorable(c));
    before.is_some_and(cased) && !after.is_some_and(cased)
}

fn push_char(out: &mut S, c: char) {
    let mut buf = [0u16; 2];
    out.extend_from_slice(c.encode_utf16(&mut buf));
}

/// Whether `c` is JS `WhiteSpace` or `LineTerminator` (what `trim` and `\s` take).
pub fn is_js_space(c: u16) -> bool {
    matches!(
        c,
        0x09 | 0x0a | 0x0b | 0x0c | 0x0d | 0x20 | 0xa0 | 0x1680 | 0x2000
            ..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff
    )
}

/// `s.trim()`.
pub fn trim(s: &[u16]) -> &[u16] {
    let start = s.iter().position(|&c| !is_js_space(c)).unwrap_or(s.len());
    let end = s
        .iter()
        .rposition(|&c| !is_js_space(c))
        .map_or(start, |i| i + 1);
    &s[start..end.max(start)]
}

/// `s.replace(search, replacement)` with a string pattern: the first occurrence, through
/// `GetSubstitution` (so `$&`, `` $` `` and `$'` in `replacement` are expanded).
pub fn replace_str(s: &[u16], search: &[u16], replacement: &[u16]) -> S {
    let found = index_of(s, search);
    if found < 0 {
        return s.to_vec();
    }
    let at = found as usize;
    let mut out = s[..at].to_vec();
    substitute(&mut out, s, at, at + search.len(), replacement);
    out.extend_from_slice(&s[at + search.len()..]);
    out
}

/// `s.replaceAll(search, replacement)` with a string pattern.
pub fn replace_all_str(s: &[u16], search: &[u16], replacement: &[u16]) -> S {
    let mut positions = Vec::new();
    let advance = search.len().max(1);
    let mut pos = index_of_from(s, search, 0);
    while pos >= 0 {
        positions.push(pos as usize);
        pos = index_of_from(s, search, pos as usize + advance);
        if search.is_empty() && positions.last().is_some_and(|&p| p >= s.len()) {
            break;
        }
    }
    let mut out = Vec::with_capacity(s.len());
    let mut end_of_last = 0usize;
    for p in positions {
        out.extend_from_slice(&s[end_of_last.min(p)..p]);
        substitute(&mut out, s, p, p + search.len(), replacement);
        end_of_last = p + search.len();
    }
    if end_of_last < s.len() {
        out.extend_from_slice(&s[end_of_last..]);
    }
    out
}

/// `GetSubstitution` for a string pattern (no captures): appends the expansion of
/// `replacement` for the match `s[start..end]`.
pub fn substitute(out: &mut S, s: &[u16], start: usize, end: usize, replacement: &[u16]) {
    let dollar = u16::from(b'$');
    if !replacement.contains(&dollar) {
        out.extend_from_slice(replacement);
        return;
    }
    let mut i = 0;
    while i < replacement.len() {
        let c = replacement[i];
        if c == dollar && i + 1 < replacement.len() {
            let next = replacement[i + 1];
            if next == dollar {
                out.push(dollar);
                i += 2;
                continue;
            }
            if next == u16::from(b'&') {
                out.extend_from_slice(&s[start..end]);
                i += 2;
                continue;
            }
            if next == u16::from(b'`') {
                out.extend_from_slice(&s[..start]);
                i += 2;
                continue;
            }
            if next == u16::from(b'\'') {
                out.extend_from_slice(&s[end..]);
                i += 2;
                continue;
            }
        }
        out.push(c);
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slices_like_js() {
        let s = u("abcdef");
        assert_eq!(slice(&s, 1, -1), u("bcde"));
        assert_eq!(slice_from(&s, -2), u("ef"));
        assert_eq!(slice(&s, 4, 2), u(""));
        assert_eq!(slice_f(&s, f64::NAN, Some(f64::INFINITY)), s);
    }

    #[test]
    fn replaces_with_substitution() {
        assert_eq!(replace_str(w!("a.b.c"), w!("."), w!("[$&]")), u("a[.]b.c"));
        assert_eq!(replace_all_str(w!("a.b.c"), w!("."), w!("$$")), u("a$b$c"));
        assert_eq!(replace_all_str(w!("ab"), w!(""), w!("-")), u("-a-b-"));
    }

    #[test]
    fn pads_and_repeats() {
        assert_eq!(pad_start(w!("7"), 3.0, w!("0")).ok(), Some(u("007")));
        assert!(pad_end(w!("a"), f64::INFINITY, w!("0")).is_err());
        assert!(repeat(w!("a"), -1.0).is_err());
    }

    #[test]
    fn lowercases_by_v8s_unicode_version() {
        // Unassigned in Unicode 17 (V8 13.6, Node 24), so `toLowerCase` leaves
        // them unchanged; a newer Unicode in the compiler maps them.
        for c in ['\u{A7DD}', '\u{A7E2}', '\u{AB6C}', '\u{1DF40}', '\u{1DF7C}'] {
            let s = u(&c.to_string());
            assert_eq!(to_lower(&s), s, "{:x}", c as u32);
        }
        // Such a code point is not cased in V8: the sigma before it is final.
        assert_eq!(to_lower(&u("ΑΣ\u{1DF4A}")), u("ας\u{1DF4A}"));
        assert_eq!(to_lower(&u("ΑΣ")), u("ας"));
    }
}
