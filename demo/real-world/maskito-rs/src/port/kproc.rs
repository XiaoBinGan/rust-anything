//! The processors of `@maskito/kit` that more than one mask uses, as they run in
//! `maskitoTransform` (action `validation`, empty `data`).
//!
//! A preprocessor that only changes `data` in that action is left out where it is used: `data`
//! never reaches the element state, and every regex such a processor builds on the way is one an
//! earlier processor of the same mask has already built from the same params.

use super::core::{Post, Pre, PreState, State};
use super::err::JsResult;
use super::jstr::{self, S, u};
use super::kutil::{self, Seg, Segs};

/// `createFullWidthToHalfWidthPreprocessor()`.
pub fn full_width_to_half_width() -> Pre {
    Box::new(|mut pre: PreState, _| {
        pre.element_state.value = kutil::to_half_width_number(&pre.element_state.value);
        Ok(pre)
    })
}

/// `createColonConvertPreprocessor()`.
pub fn colon_convert() -> Pre {
    Box::new(|mut pre: PreState, _| {
        pre.element_state.value = kutil::to_half_width_colon(&pre.element_state.value);
        Ok(pre)
    })
}

/// `createZeroPlaceholdersPreprocessor(postfix)`: selected digits become zeros.
pub fn zero_placeholders(postfix: S) -> Pre {
    Box::new(move |mut pre: PreState, _| {
        let State { value, selection } = &pre.element_state;
        let (from, to) = *selection;
        if value.is_empty() || to >= value.len() as i64 - postfix.len() as i64 {
            return Ok(pre);
        }
        let zeroes: S = jstr::slice(value, from, to)
            .into_iter()
            .map(|c| {
                if kutil::is_digit(c) {
                    u16::from(b'0')
                } else {
                    c
                }
            })
            .collect();
        if !zeroes.iter().any(|&c| kutil::is_digit(c)) {
            return Ok(pre);
        }
        let new_value = jstr::cat(&[
            &jstr::slice(value, 0, from),
            &zeroes,
            &jstr::slice_from(value, to),
        ]);
        pre.element_state.value = new_value;
        Ok(pre)
    })
}

/// `maskitoPrefixPostprocessorGenerator(prefix)`.
pub fn prefix_post(prefix: S) -> Post {
    if prefix.is_empty() {
        return super::core::identity_post();
    }
    Box::new(move |state: State, initial: &State| Ok(add_prefix(state, initial, &prefix)))
}

/// The body of the prefix postprocessor, for a prefix that is not empty.
pub fn add_prefix(state: State, initial: &State, prefix: &[u16]) -> State {
    let State { value, selection } = state;
    if jstr::starts_with(&value, prefix)
        || (value.is_empty() && !jstr::starts_with(&initial.value, prefix))
    {
        return State { value, selection };
    }
    let (from, to) = selection;
    // `Array.from(prefix)` walks code points while `modifiedValue[i]` reads a code unit.
    let mut modified = value.clone();
    for (i, c) in jstr::code_points(prefix).into_iter().enumerate() {
        let i = i as i64;
        let same = jstr::at(&modified, i).is_some_and(|unit| c == [unit]);
        if !same {
            modified = jstr::cat(&[
                &jstr::slice(&modified, 0, i),
                c,
                &jstr::slice_from(&modified, i),
            ]);
        }
    }
    let added = modified.len() as i64 - value.len() as i64;
    State {
        selection: (from + added, to + added),
        value: modified,
    }
}

/// `maskitoPostfixPostprocessorGenerator(postfix)`.
///
/// Its two regexes are the escaped postfix (`postfix$`) and the alternation of the postfix's
/// leading code units (`(p0|p0p1|...)$`): literal text, so they are matched as text here.
pub fn postfix_post(postfix: S) -> Post {
    if postfix.is_empty() {
        return super::core::identity_post();
    }
    Box::new(move |state: State, initial: &State| Ok(add_postfix(state, initial, &postfix)))
}

fn add_postfix(state: State, initial: &State, postfix: &[u16]) -> State {
    let State { value, selection } = state;
    let initial_ends = jstr::ends_with(&initial.value, postfix);
    if value.is_empty() && !initial_ends {
        return State { value, selection };
    }
    let incomplete = (1..=postfix.len()).any(|k| jstr::ends_with(&value, &postfix[..k]));
    if !incomplete && !initial_ends {
        return State {
            selection,
            value: jstr::cat(&[&value, postfix]),
        };
    }
    let before_postfix = if initial_ends {
        &initial.value[..initial.value.len() - postfix.len()]
    } else {
        &initial.value[..]
    };
    let postfix_was_modified = initial.selection.1 > before_postfix.len() as i64;
    let existed = kutil::find_common_beginning_substr(before_postfix, &value);
    let mut new_value = value;
    for (index, c) in jstr::code_points(postfix).into_iter().rev().enumerate() {
        let i = new_value.len() as i64 - 1 - index as i64;
        let mirrored =
            jstr::at(&existed, i).is_some_and(|unit| c == [unit]) && postfix_was_modified;
        let same = jstr::at(&new_value, i).is_some_and(|unit| c == [unit]);
        if !same || mirrored {
            new_value = jstr::cat(&[
                &jstr::slice(&new_value, 0, i + 1),
                c,
                &jstr::slice_from(&new_value, i + 1),
            ]);
        }
    }
    State {
        selection,
        value: new_value,
    }
}

/// `createFirstDateEndSeparatorPreprocessor(...)`: what it does to the element state.
pub fn first_date_end_separator(template: S, first_date_end_separator: S) -> Pre {
    Box::new(move |mut pre: PreState, _| {
        let value = &pre.element_state.value;
        let (from, to) = pre.element_state.selection;
        let complete = kutil::first_complete_date(value, &template)?;
        if complete.is_empty() || value.len() <= complete.len() {
            return Ok(pre);
        }
        let rest = &value[complete.len()..];
        // `rest.replace(/^\D*/, separator)`.
        let run = rest
            .iter()
            .position(|&c| kutil::is_digit(c))
            .unwrap_or(rest.len());
        let mut new_value = complete.clone();
        jstr::substitute(&mut new_value, rest, 0, run, &first_date_end_separator);
        new_value.extend_from_slice(&rest[run..]);
        let shift = new_value.len() as i64 - value.len() as i64;
        pre.element_state = State {
            selection: (from + shift, to + shift),
            value: new_value,
        };
        Ok(pre)
    })
}

/// How a mask splits its value into dates, and joins the validated dates back.
pub type SplitFn = Box<dyn Fn(&[u16]) -> JsResult<(Vec<S>, S)>>;
pub type UniteFn = Box<dyn Fn(&[S], &[u16]) -> S>;

/// `createDateSegmentsZeroPaddingPostprocessor({dateModeTemplate, dateSeparator, splitFn, uniteFn})`.
pub fn date_segments_zero_padding(
    template: S,
    separator: S,
    split: SplitFn,
    unite: UniteFn,
) -> Post {
    Box::new(move |state: State, _| {
        let (from, to) = state.selection;
        let (date_strings, rest) = split(&state.value)?;
        let mut validated_dates = Vec::with_capacity(date_strings.len());
        let mut shift = 0.0;
        for date_string in &date_strings {
            let parsed = kutil::parse_date_string(date_string, &template);
            let mut validated = Segs::default();
            for (name, value) in &parsed.0 {
                let max = jnum_units(name.date_max());
                let (segment, zeroes) = kutil::pad_with_zeroes_until_valid(value, &max)?;
                shift += zeroes;
                validated.set(*name, segment);
            }
            validated_dates.push(kutil::to_date_string(&validated, &template, None)?);
        }
        let tail: &[u16] = match date_strings.last() {
            Some(last) if jstr::ends_with(last, &separator) => &separator,
            _ => &[],
        };
        let validated_value = jstr::cat(&[&unite(&validated_dates, &state.value), tail, &rest]);
        if shift != 0.0 {
            let at = to as f64 + shift;
            let next = jstr::slice_f(&validated_value, at, Some(at + separator.len() as f64));
            if next == separator {
                shift += separator.len() as f64;
            }
        }
        let shift = shift as i64;
        Ok(State {
            selection: (from + shift, to + shift),
            value: validated_value,
        })
    })
}

fn jnum_units(n: f64) -> S {
    super::jnum::to_units(n)
}

/// `createMinMaxDatePostprocessor({dateModeTemplate, min, max, dateSeparator, rangeSeparator})`.
pub fn min_max_date(
    template: S,
    min: f64,
    max: f64,
    date_separator: S,
    range_separator: S,
) -> Post {
    Box::new(move |state: State, _| {
        let value = &state.value;
        let ends_with_range_separator =
            !range_separator.is_empty() && jstr::ends_with(value, &range_separator);
        let date_strings = kutil::parse_date_range_string(value, &template, &range_separator)?;
        let mut validated: S = Vec::new();
        for date_string in &date_strings {
            if !validated.is_empty() {
                validated.extend_from_slice(&range_separator);
            }
            let parsed = kutil::parse_date_string(date_string, &template);
            if !kutil::is_date_string_complete(date_string, &template) {
                let fixed = kutil::raise_segment_value_to_min(&parsed, &template)?;
                validated.extend(kutil::to_date_string(&fixed, &template, None)?);
                if jstr::ends_with(date_string, &date_separator) {
                    validated.extend_from_slice(&date_separator);
                }
                continue;
            }
            let mut with_year = Segs(vec![(Seg::Year, u("1972"))]);
            for (k, v) in &parsed.0 {
                with_year.set(*k, v.clone());
            }
            let date = kutil::segments_to_date(&with_year, None);
            let clamped = kutil::clamp_date(date, min, max);
            validated.extend(kutil::to_date_string(
                &kutil::date_to_segments(clamped)?,
                &template,
                None,
            )?);
        }
        if ends_with_range_separator {
            validated.extend_from_slice(&range_separator);
        }
        Ok(State {
            selection: state.selection,
            value: validated,
        })
    })
}
