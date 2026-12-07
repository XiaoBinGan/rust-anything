//! Character data for non-Unicode-mode regular expressions: the
//! case-insensitive `Canonicalize` of ECMA-262 (22.2.2.7.3, the non-Unicode
//! branch), the `\s`, `\w` and line terminator sets, and the identifier
//! tables used by capture group names.

use super::unicode_tables::{CANON_BY_UNIT, CANON_BY_VALUE, ID_CONTINUE, ID_START};

/// `Canonicalize(rer, ch)` for `rer.[[IgnoreCase]] = true` and
/// `rer.[[Unicode]] = false`: the single-code-unit `toUpperCase` of `ch`,
/// unless that is not exactly one code unit, or it would map a non-ASCII
/// unit to an ASCII one. Read from [`CANON_BY_UNIT`], which
/// `oracle/gen_tables.js` takes from V8 and checks against what `/c/i`
/// matches there for every code unit.
#[inline]
pub(super) fn canonicalize(ch: u16) -> u16 {
    if ch < 0x80 {
        return if (0x61..=0x7A).contains(&ch) {
            ch - 0x20
        } else {
            ch
        };
    }
    match CANON_BY_UNIT.binary_search_by_key(&ch, |&(u, _)| u) {
        Ok(i) => CANON_BY_UNIT.get(i).map_or(ch, |&(_, c)| c),
        Err(_) => ch,
    }
}

/// Every code unit whose canonical value differs from itself, with that
/// value, sorted by code unit (`by_unit`, as `(unit, canon)`) and by
/// canonical value (`by_canon`, as `(canon, unit)`). Both are static
/// tables: nothing is built at run time.
pub(super) struct CaseTable {
    by_unit: &'static [(u16, u16)],
    by_canon: &'static [(u16, u16)],
}

static TABLE: CaseTable = CaseTable {
    by_unit: CANON_BY_UNIT,
    by_canon: CANON_BY_VALUE,
};

pub(super) fn case_table() -> &'static CaseTable {
    &TABLE
}

/// The entries of `table` (sorted by their first element) whose first
/// element is in `lo..=hi`.
fn entries_in(table: &[(u16, u16)], lo: u16, hi: u16) -> &[(u16, u16)] {
    let from = table.partition_point(|&(k, _)| k < lo);
    let to = table.partition_point(|&(k, _)| k <= hi);
    table.get(from..to).unwrap_or_default()
}

impl CaseTable {
    /// All code units `x` with `canonicalize(x) == canonicalize(ch)`, `ch`
    /// included, sorted.
    pub(super) fn equivalents(&self, ch: u16) -> Vec<u16> {
        let canon = canonicalize(ch);
        let mut out = vec![canon];
        out.extend(
            entries_in(self.by_canon, canon, canon)
                .iter()
                .map(|&(_, u)| u),
        );
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Closes a set of code units (sorted, disjoint, inclusive ranges) over
    /// case-insensitive equivalence: the result holds every `x` such that
    /// `canonicalize(x) == canonicalize(c)` for some `c` in the set.
    pub(super) fn close_over(&self, ranges: &[(u16, u16)]) -> Vec<(u16, u16)> {
        // Canonical values of the members that are not their own canonical
        // value. (Canonical values are fixed points, so a member that is its
        // own canonical value is already in the set.)
        let mut images: Vec<u16> = Vec::new();
        for &(lo, hi) in ranges {
            images.extend(entries_in(self.by_unit, lo, hi).iter().map(|&(_, c)| c));
        }
        images.sort_unstable();
        images.dedup();
        // Every unit whose canonical value is a member or one of those
        // images (the images themselves are their own canonical values).
        let mut extra: Vec<u16> = images.clone();
        for &(lo, hi) in ranges {
            extra.extend(entries_in(self.by_canon, lo, hi).iter().map(|&(_, u)| u));
        }
        for &c in &images {
            extra.extend(entries_in(self.by_canon, c, c).iter().map(|&(_, u)| u));
        }
        let mut all: Vec<(u16, u16)> = ranges.to_vec();
        all.extend(extra.into_iter().map(|x| (x, x)));
        normalize_ranges(&mut all);
        all
    }
}

/// Sorts and merges inclusive ranges in place.
pub(super) fn normalize_ranges(ranges: &mut Vec<(u16, u16)>) {
    ranges.sort_unstable();
    let mut out: Vec<(u16, u16)> = Vec::with_capacity(ranges.len());
    for &(lo, hi) in ranges.iter() {
        if let Some(last) = out.last_mut()
            && u32::from(lo) <= u32::from(last.1) + 1
        {
            if hi > last.1 {
                last.1 = hi;
            }
            continue;
        }
        out.push((lo, hi));
    }
    *ranges = out;
}

/// The complement of sorted, merged ranges within `0..=0xFFFF`.
pub(super) fn negate_ranges(ranges: &[(u16, u16)]) -> Vec<(u16, u16)> {
    let mut out = Vec::with_capacity(ranges.len() + 1);
    let mut next: u32 = 0;
    for &(lo, hi) in ranges {
        if u32::from(lo) > next {
            out.push((next as u16, lo - 1));
        }
        next = u32::from(hi) + 1;
    }
    if next <= 0xFFFF {
        out.push((next as u16, 0xFFFF));
    }
    out
}

/// `\s`: WhiteSpace and LineTerminator code points (all in the BMP).
pub(super) const SPACE_RANGES: &[(u16, u16)] = &[
    (0x0009, 0x000D),
    (0x0020, 0x0020),
    (0x00A0, 0x00A0),
    (0x1680, 0x1680),
    (0x2000, 0x200A),
    (0x2028, 0x2029),
    (0x202F, 0x202F),
    (0x205F, 0x205F),
    (0x3000, 0x3000),
    (0xFEFF, 0xFEFF),
];

/// `\w` without the Unicode flag.
pub(super) const WORD_RANGES: &[(u16, u16)] =
    &[(0x30, 0x39), (0x41, 0x5A), (0x5F, 0x5F), (0x61, 0x7A)];

/// `\d`.
pub(super) const DIGIT_RANGES: &[(u16, u16)] = &[(0x30, 0x39)];

/// LineTerminator: what `.` excludes and where `^`/`$` match with `m`.
pub(super) const LINE_TERMINATOR_RANGES: &[(u16, u16)] =
    &[(0x0A, 0x0A), (0x0D, 0x0D), (0x2028, 0x2029)];

#[inline]
pub(super) fn is_line_terminator(c: u16) -> bool {
    c == 0x0A || c == 0x0D || c == 0x2028 || c == 0x2029
}

#[inline]
pub(super) fn is_word_char(c: u16) -> bool {
    c < 0x80 && (c as u8 == b'_' || (c as u8).is_ascii_alphanumeric())
}

fn in_table(table: &[(u32, u32)], c: u32) -> bool {
    let i = table.partition_point(|&(_, hi)| hi < c);
    i < table.len() && table[i].0 <= c
}

/// V8's `IsIdentifierStart` (ID_Start, `$`, `_`), for capture group names.
pub(super) fn is_identifier_start(c: u32) -> bool {
    in_table(ID_START, c)
}

/// V8's `IsIdentifierPart` (ID_Continue, `$`, `_`, ZWNJ, ZWJ).
pub(super) fn is_identifier_part(c: u32) -> bool {
    in_table(ID_CONTINUE, c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalize_is_idempotent() {
        for ch in 0..=0xFFFFu16 {
            let c = canonicalize(ch);
            assert_eq!(canonicalize(c), c, "{ch:#x}");
        }
    }

    #[test]
    fn canonicalize_rules() {
        assert_eq!(canonicalize(u16::from(b'a')), u16::from(b'A'));
        // LATIN SMALL LETTER LONG S uppercases to ASCII 'S': kept.
        assert_eq!(canonicalize(0x017F), 0x017F);
        // SHARP S uppercases to "SS": kept.
        assert_eq!(canonicalize(0x00DF), 0x00DF);
        // KELVIN SIGN is its own uppercase.
        assert_eq!(canonicalize(0x212A), 0x212A);
        assert_eq!(canonicalize(0x00B5), 0x039C);
    }

    #[test]
    fn case_tables_agree() {
        // CANON_BY_UNIT: sorted by unit, one entry per unit, every value a
        // fixed point, no non-ASCII unit mapped to ASCII.
        assert!(CANON_BY_UNIT.windows(2).all(|w| w[0].0 < w[1].0));
        for &(u, c) in CANON_BY_UNIT {
            assert_ne!(u, c);
            assert_eq!(canonicalize(c), c, "{u:#x}");
            assert!(u < 0x80 || c >= 0x80, "{u:#x}");
        }
        // CANON_BY_VALUE: the same pairs, flipped and sorted.
        let mut flipped: Vec<(u16, u16)> = CANON_BY_UNIT.iter().map(|&(u, c)| (c, u)).collect();
        flipped.sort_unstable();
        assert_eq!(flipped, CANON_BY_VALUE);
    }

    #[test]
    fn close_over_basics() {
        let t = case_table();
        assert_eq!(
            t.close_over(&[(0x61, 0x61)]),
            vec![(0x41, 0x41), (0x61, 0x61)]
        );
        assert_eq!(t.equivalents(0x00B5), vec![0x00B5, 0x039C, 0x03BC]);
        assert_eq!(t.equivalents(0x212A), vec![0x212A]);
    }
}
