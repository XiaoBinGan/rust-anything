//! `maskitoNumber`, `maskitoParseNumber` and `maskitoStringifyNumber`.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::core::{self, Expr, Mask, Options, Post, Pre, PreState, State};
use super::err::{JsError, JsResult};
use super::jnum::{self, Numeric};
use super::jstr::w;
use super::jstr::{self, S, u};
use super::kproc;
use super::kutil;
use super::rx::{self, Rx};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NegativePattern {
    MinusFirst,
    PrefixFirst,
}

/// `MaskitoNumberParams` as the adapter accepts them (a missing key and `undefined` are `None`).
#[derive(Clone, Debug, Default)]
pub struct NumRaw {
    pub min: Option<Numeric>,
    pub max: Option<Numeric>,
    pub decimal_separator: Option<S>,
    pub decimal_pseudo_separators: Option<Vec<S>>,
    pub thousand_separator: Option<S>,
    pub prefix: Option<S>,
    pub postfix: Option<S>,
    pub minus_sign: Option<S>,
    pub minus_pseudo_signs: Option<Vec<S>>,
    pub maximum_fraction_digits: Option<f64>,
    pub minimum_fraction_digits: Option<f64>,
    pub negative_pattern: Option<NegativePattern>,
}

/// `Required<MaskitoNumberParams>`, with the regexes `toNumberParts` builds from them.
pub struct NumParams {
    pub min: Numeric,
    pub max: Numeric,
    pub thousand_separator: S,
    pub postfix: S,
    pub minus_sign: S,
    pub minus_pseudo_signs: Vec<S>,
    pub maximum_fraction_digits: f64,
    pub decimal_pseudo_separators: Vec<S>,
    pub negative_pattern: NegativePattern,
    pub decimal_separator: S,
    pub prefix: S,
    pub minimum_fraction_digits: f64,
    parts_rx: OnceCell<Rc<Result<PartsRx, JsError>>>,
}

/// A compiled [`PartsRx`] and the params it was built from.
struct PartsEntry {
    inputs: [S; 4],
    minus_pseudo_signs: Vec<S>,
    decimal_pseudo_separators: Vec<S>,
    decimal_allowed: bool,
    made: Rc<Result<PartsRx, JsError>>,
}

thread_local! {
    static PARTS: RefCell<HashMap<u64, Vec<PartsEntry>>> = RefCell::new(HashMap::new());
}

/// Entries kept before the cache starts over.
const PARTS_LIMIT: usize = 1024;

/// The regexes of `extractAffixes` and `toNumberParts`. Each call builds them in this order from
/// the params alone, so the first one that does not compile is the error of every call.
struct PartsRx {
    prefix: Option<Rx>,
    postfix: Option<Rx>,
    /// `^[separators]` and `[separators]$`, when a decimal part is allowed.
    leading_decimal: Option<Rx>,
    trailing_decimal: Option<Rx>,
    minus: Rx,
    /// The separator `toNumberParts` reports, when a decimal part is allowed.
    decimal: Option<Rx>,
}

const DEFAULT_PSEUDO_MINUSES: [u16; 5] = [
    kutil::CHAR_HYPHEN,
    kutil::CHAR_EN_DASH,
    kutil::CHAR_EM_DASH,
    kutil::CHAR_JP_HYPHEN,
    kutil::CHAR_MINUS,
];

/// `Math.min(a, b)`.
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a == b {
        if a.is_sign_negative() { a } else { b }
    } else {
        a.min(b)
    }
}

/// `x` in a boolean context.
fn truthy(x: f64) -> bool {
    x != 0.0 && !x.is_nan()
}

/// `maskitoWithNumberDefaults(params)`.
pub fn with_number_defaults(raw: &NumRaw) -> NumParams {
    let max = raw.max.clone().unwrap_or(Numeric::Num(f64::INFINITY));
    let min = raw.min.clone().unwrap_or(Numeric::Num(f64::NEG_INFINITY));
    let thousand_separator = raw
        .thousand_separator
        .clone()
        .unwrap_or_else(|| vec![kutil::NBSP]);
    let decimal_separator = raw.decimal_separator.clone().unwrap_or_else(|| u("."));
    let prefix = raw.prefix.clone().unwrap_or_default();
    let postfix = raw.postfix.clone().unwrap_or_default();
    let minus_sign = raw
        .minus_sign
        .clone()
        .unwrap_or_else(|| vec![kutil::CHAR_MINUS]);
    let minus_pseudo_signs = raw.minus_pseudo_signs.clone().unwrap_or_else(|| {
        DEFAULT_PSEUDO_MINUSES
            .iter()
            .map(|&c| vec![c])
            .filter(|c| *c != thousand_separator && *c != decimal_separator && *c != minus_sign)
            .collect()
    });
    let maximum_fraction_digits = raw.maximum_fraction_digits.unwrap_or(0.0);
    let minimum_fraction_digits = raw.minimum_fraction_digits.unwrap_or(0.0);
    let negative_pattern = raw.negative_pattern.unwrap_or(NegativePattern::PrefixFirst);
    let decimal_pseudo_separators = raw
        .decimal_pseudo_separators
        .clone()
        .unwrap_or_else(|| [".", ",", "б", "ю"].iter().map(|s| u(s)).collect())
        .into_iter()
        .filter(|c| *c != thousand_separator && *c != decimal_separator)
        .collect();
    let prefix = if jstr::ends_with(&prefix, &decimal_separator) && maximum_fraction_digits > 0.0 {
        jstr::cat(&[&prefix, &[kutil::CHAR_ZERO_WIDTH_SPACE]])
    } else {
        prefix
    };
    let decimal_separator =
        if maximum_fraction_digits <= 0.0 && decimal_separator == thousand_separator {
            Vec::new()
        } else {
            decimal_separator
        };
    NumParams {
        min,
        max,
        thousand_separator,
        postfix,
        minus_sign,
        minus_pseudo_signs,
        decimal_pseudo_separators,
        negative_pattern,
        decimal_separator,
        prefix,
        minimum_fraction_digits: js_min(minimum_fraction_digits, maximum_fraction_digits),
        maximum_fraction_digits,
        parts_rx: OnceCell::new(),
    }
}

/// The parts of a masked number.
#[derive(Clone, Debug, Default)]
pub struct NumberParts {
    pub prefix: S,
    pub minus: S,
    pub integer_part: S,
    pub decimal_part: S,
    pub decimal_separator: S,
    pub postfix: S,
}

/// `` `\\${x}` `` for each, joined: every character of every string escaped with a backslash.
fn backslashed(items: &[&S]) -> S {
    let mut out = Vec::new();
    for x in items {
        out.push(u16::from(b'\\'));
        out.extend_from_slice(x);
    }
    out
}

/// `str.split('').map(escapeRegExp).join('?')` followed by `?`.
fn optional_units(s: &[u16]) -> S {
    let mut out = Vec::new();
    for (i, &c) in s.iter().enumerate() {
        if i > 0 {
            out.push(u16::from(b'?'));
        }
        out.extend(kutil::escape_reg_exp(&[c]));
    }
    out.push(u16::from(b'?'));
    out
}

impl NumParams {
    /// The params as `maskitoWithNumberDefaults` gets them back when maskito passes the
    /// already completed params to a function that completes them again.
    pub fn to_raw(&self) -> NumRaw {
        NumRaw {
            min: Some(self.min.clone()),
            max: Some(self.max.clone()),
            decimal_separator: Some(self.decimal_separator.clone()),
            decimal_pseudo_separators: Some(self.decimal_pseudo_separators.clone()),
            thousand_separator: Some(self.thousand_separator.clone()),
            prefix: Some(self.prefix.clone()),
            postfix: Some(self.postfix.clone()),
            minus_sign: Some(self.minus_sign.clone()),
            minus_pseudo_signs: Some(self.minus_pseudo_signs.clone()),
            maximum_fraction_digits: Some(self.maximum_fraction_digits),
            minimum_fraction_digits: Some(self.minimum_fraction_digits),
            negative_pattern: Some(self.negative_pattern),
        }
    }

    fn decimal_allowed(&self) -> bool {
        !self.decimal_separator.is_empty() && self.maximum_fraction_digits > 0.0
    }

    fn parts_rx(&self) -> JsResult<&PartsRx> {
        self.parts_rx
            .get_or_init(|| self.shared_parts_rx())
            .as_ref()
            .as_ref()
            .map_err(Clone::clone)
    }

    /// The fields [`compile_parts_rx`](Self::compile_parts_rx) reads, in a fixed order.
    fn parts_inputs(&self) -> [&[u16]; 4] {
        [
            &self.prefix,
            &self.postfix,
            &self.minus_sign,
            &self.decimal_separator,
        ]
    }

    /// `compile_parts_rx`, once per thread for each set of inputs. Its regexes have neither `g`
    /// nor `y`, so they keep no `lastIndex` between uses and one copy serves every call.
    fn shared_parts_rx(&self) -> Rc<Result<PartsRx, JsError>> {
        let allowed = self.decimal_allowed();
        let mut h = rx::Fx::default();
        for part in self.parts_inputs() {
            h.add(part);
        }
        for list in [&self.minus_pseudo_signs, &self.decimal_pseudo_separators] {
            h.add_count(list.len());
            for item in list {
                h.add(item);
            }
        }
        h.add_count(usize::from(allowed));
        let key = h.finish();
        PARTS.with(|cell| {
            let mut cache = cell.borrow_mut();
            if let Some(found) = cache.get(&key).and_then(|list| {
                list.iter().find(|e| {
                    e.inputs
                        .iter()
                        .zip(self.parts_inputs())
                        .all(|(a, b)| a == b)
                        && e.minus_pseudo_signs == self.minus_pseudo_signs
                        && e.decimal_pseudo_separators == self.decimal_pseudo_separators
                        && e.decimal_allowed == allowed
                })
            }) {
                return found.made.clone();
            }
            let made = Rc::new(self.compile_parts_rx());
            if cache.values().map(Vec::len).sum::<usize>() >= PARTS_LIMIT {
                cache.clear();
            }
            cache.entry(key).or_default().push(PartsEntry {
                inputs: self.parts_inputs().map(<[u16]>::to_vec),
                minus_pseudo_signs: self.minus_pseudo_signs.clone(),
                decimal_pseudo_separators: self.decimal_pseudo_separators.clone(),
                decimal_allowed: allowed,
                made: made.clone(),
            });
            made
        })
    }

    fn compile_parts_rx(&self) -> Result<PartsRx, JsError> {
        let pseudo_then_sign: Vec<&S> = self
            .minus_pseudo_signs
            .iter()
            .chain(std::iter::once(&self.minus_sign))
            .collect();
        let prefix = if self.prefix.is_empty() {
            None
        } else {
            let source = jstr::cat(&[
                w!("^(["),
                &backslashed(&pseudo_then_sign),
                w!("])?("),
                &optional_units(&self.prefix),
                w!(")"),
            ]);
            Some(rx::new(&source, "")?)
        };
        let postfix = if self.postfix.is_empty() {
            None
        } else {
            Some(rx::new(
                &jstr::cat(&[&optional_units(&self.postfix), w!("$")]),
                "",
            )?)
        };
        let separators: Vec<&S> = self
            .decimal_pseudo_separators
            .iter()
            .chain(std::iter::once(&self.decimal_separator))
            .collect();
        let class = backslashed(&separators);
        let (leading_decimal, trailing_decimal) = if self.decimal_allowed() {
            let leading = rx::new(&jstr::cat(&[w!("^["), &class, w!("]")]), "")?;
            let trailing = rx::new(&jstr::cat(&[w!("["), &class, w!("]$")]), "")?;
            (Some(leading), Some(trailing))
        } else {
            (None, None)
        };
        let sign_then_pseudo: Vec<&S> = std::iter::once(&self.minus_sign)
            .chain(self.minus_pseudo_signs.iter())
            .collect();
        let minus = rx::new(
            &jstr::cat(&[w!("^(["), &backslashed(&sign_then_pseudo), w!("])?(.*)")]),
            "",
        )?;
        let decimal = if self.decimal_allowed() {
            let escaped: S = std::iter::once(&self.decimal_separator)
                .chain(self.decimal_pseudo_separators.iter())
                .flat_map(|x| kutil::escape_reg_exp(x))
                .collect();
            Some(rx::new(&jstr::cat(&[w!("["), &escaped, w!("]")]), "i")?)
        } else {
            None
        };
        Ok(PartsRx {
            prefix,
            postfix,
            leading_decimal,
            trailing_decimal,
            minus,
            decimal,
        })
    }

    /// `extractAffixes(value, params)`: the prefix, the postfix and what is between.
    fn extract_affixes(&self, value: &[u16]) -> JsResult<(S, S, S)> {
        let r = self.parts_rx()?;
        let (extracted_prefix, clean) = match &r.prefix {
            Some(re) => {
                let found = rx::exec_match(re, value)?;
                let prefix = found
                    .as_ref()
                    .and_then(|m| m.text(value, 2))
                    .unwrap_or_default();
                (prefix, rx::replace(value, re, w!("$1"))?)
            }
            None => (Vec::new(), value.to_vec()),
        };
        let (extracted_postfix, clean) = match &r.postfix {
            Some(re) => {
                let found = rx::exec_match(re, value)?;
                let postfix = found
                    .as_ref()
                    .and_then(|m| m.text(value, 0))
                    .unwrap_or_default();
                (postfix, rx::replace(&clean, re, &[])?)
            }
            None => (Vec::new(), clean),
        };
        let leading_digits = !jstr::ends_with(value, &self.postfix);
        let trailing_digits = !jstr::starts_with(value, &self.prefix);
        let first_match = |re: &Option<Rx>, s: &[u16]| -> JsResult<Option<(usize, usize)>> {
            match re {
                Some(re) => Ok(rx::exec_match(re, s)?.map(|m| (m.index, m.end))),
                None => Ok(None),
            }
        };
        // `extractedPrefix.replace(trailingDecimalSeparatorRE, '').replace(trailingDigitsRE, '')`.
        let mut prefix_out = extracted_prefix.clone();
        if let Some((a, b)) = first_match(&r.trailing_decimal, &prefix_out)? {
            prefix_out.drain(a..b);
        }
        if trailing_digits {
            let keep = digits_end_start(&prefix_out);
            prefix_out.truncate(keep);
        }
        let mut postfix_out = extracted_postfix.clone();
        if let Some((a, b)) = first_match(&r.leading_decimal, &postfix_out)? {
            postfix_out.drain(a..b);
        }
        if leading_digits {
            let run = digits_run(&postfix_out);
            postfix_out.drain(..run);
        }
        let mut clean_out = Vec::with_capacity(clean.len() + 4);
        if trailing_digits {
            clean_out.extend_from_slice(&extracted_prefix[digits_end_start(&extracted_prefix)..]);
        }
        if let Some((a, b)) = first_match(&r.trailing_decimal, &extracted_prefix)? {
            clean_out.extend_from_slice(&extracted_prefix[a..b]);
        }
        clean_out.extend_from_slice(&clean);
        if leading_digits {
            clean_out.extend_from_slice(&extracted_postfix[..digits_run(&extracted_postfix)]);
        }
        if let Some((a, b)) = first_match(&r.leading_decimal, &extracted_postfix)? {
            clean_out.extend_from_slice(&extracted_postfix[a..b]);
        }
        Ok((prefix_out, postfix_out, clean_out))
    }

    /// `toNumberParts(value, params)`.
    pub fn to_number_parts(&self, value: &[u16]) -> JsResult<NumberParts> {
        let (prefix, postfix, clean) = self.extract_affixes(value)?;
        let r = self.parts_rx()?;
        let (integer_with_minus, decimal_part) = if self.decimal_separator.is_empty() {
            (clean.clone(), Vec::new())
        } else {
            let mut pieces = jstr::split(&clean, &self.decimal_separator).into_iter();
            (
                pieces.next().unwrap_or_default(),
                pieces.next().unwrap_or_default(),
            )
        };
        let found = rx::exec_match(&r.minus, &integer_with_minus)?;
        let (minus, integer_part) = match &found {
            Some(m) => (
                m.text(&integer_with_minus, 1).unwrap_or_default(),
                m.text(&integer_with_minus, 2).unwrap_or_default(),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let decimal_separator = match &r.decimal {
            Some(re) => rx::exec_match(re, &clean)?
                .map(|m| clean[m.index..m.end].to_vec())
                .unwrap_or_default(),
            None => Vec::new(),
        };
        Ok(NumberParts {
            prefix,
            minus,
            integer_part,
            decimal_part,
            decimal_separator,
            postfix,
        })
    }

    /// `fromNumberParts(parts, params)`.
    pub fn join_parts(&self, p: &NumberParts) -> S {
        let separator: &[u16] = if p.decimal_part.is_empty() {
            &p.decimal_separator
        } else {
            &self.decimal_separator
        };
        let beginning: [&[u16]; 2] = match self.negative_pattern {
            NegativePattern::MinusFirst => [&p.minus, &p.prefix],
            NegativePattern::PrefixFirst => [&p.prefix, &p.minus],
        };
        jstr::cat(&[
            beginning[0],
            beginning[1],
            &p.integer_part,
            separator,
            &p.decimal_part,
            &p.postfix,
        ])
    }
}

/// Where the run of digits that ends `s` starts (`s.length` when `s` does not end in a digit).
fn digits_end_start(s: &[u16]) -> usize {
    s.iter()
        .rposition(|&c| !kutil::is_digit(c))
        .map_or(0, |i| i + 1)
}

/// The length of the run of digits that starts `s`.
fn digits_run(s: &[u16]) -> usize {
    s.iter()
        .position(|&c| !kutil::is_digit(c))
        .unwrap_or(s.len())
}

/// `computeAllOptionalCharsRegExp(str)`.
fn all_optional(s: &[u16]) -> S {
    let mut out = Vec::new();
    for &c in s {
        out.extend(kutil::escape_reg_exp(&[c]));
        out.push(u16::from(b'?'));
    }
    out
}

/// What `generateMaskExpression` reads.
struct MaskSource<'a> {
    decimal_pseudo_separators: &'a [S],
    decimal_separator: &'a [u16],
    maximum_fraction_digits: f64,
    min: &'a Numeric,
    minus_sign: &'a [u16],
    minus_pseudo_signs: &'a [S],
    postfix: &'a [u16],
    prefix: &'a [u16],
    thousand_separator: &'a [u16],
}

/// `generateMaskExpression(params)`.
fn generate_mask_expression(m: &MaskSource) -> JsResult<Rx> {
    let negative = m.min.lt(&Numeric::Num(0.0));
    let computed_prefix = if negative
        && (m.minus_sign == m.prefix || m.minus_pseudo_signs.iter().any(|x| x == m.prefix))
    {
        Vec::new()
    } else {
        all_optional(m.prefix)
    };
    let optional_minus = if negative {
        let pseudo: Vec<&S> = m.minus_pseudo_signs.iter().collect();
        jstr::cat(&[w!("["), m.minus_sign, &backslashed(&pseudo), w!("]?")])
    } else {
        Vec::new()
    };
    let integer_part = if m.thousand_separator.is_empty() {
        u("[\\d]*")
    } else {
        let mut escaped = Vec::new();
        for c in kutil::escape_reg_exp(m.thousand_separator) {
            if jstr::is_js_space(c) {
                escaped.extend(u("\\s"));
            } else {
                escaped.push(c);
            }
        }
        jstr::cat(&[w!("[\\d"), &escaped, w!("]*")])
    };
    let precision = if m.maximum_fraction_digits.is_finite() {
        jnum::to_units(m.maximum_fraction_digits)
    } else {
        Vec::new()
    };
    let decimal_part = if m.maximum_fraction_digits > 0.0 {
        let pseudo: S = m
            .decimal_pseudo_separators
            .iter()
            .flat_map(|x| kutil::escape_reg_exp(x))
            .collect();
        jstr::cat(&[
            w!("(["),
            &kutil::escape_reg_exp(m.decimal_separator),
            &pseudo,
            w!("]\\d{0,"),
            &precision,
            w!("})?"),
        ])
    } else {
        Vec::new()
    };
    let computed_postfix = all_optional(m.postfix);
    let source = jstr::cat(&[
        w!("^("),
        &optional_minus,
        &computed_prefix,
        w!("|"),
        &computed_prefix,
        &optional_minus,
        w!(")"),
        &integer_part,
        &decimal_part,
        &computed_postfix,
        w!("$"),
    ]);
    rx::new(&source, "")
}

/// `maskitoParseNumber(value, {...params, bigint})` for params that are already complete:
/// `None` is `null`.
pub fn parse_number(value: &[u16], p: &NumParams, bigint: bool) -> JsResult<Option<Numeric>> {
    let parts = p.to_number_parts(value)?;
    let mut unmasked = kutil::only_digits(&parts.integer_part);
    if !parts.decimal_part.is_empty() || !parts.decimal_separator.is_empty() {
        unmasked.push(u16::from(b'.'));
    }
    unmasked.extend_from_slice(&parts.decimal_part);
    if unmasked.is_empty() {
        return Ok(if bigint {
            None
        } else {
            Some(Numeric::Num(f64::NAN))
        });
    }
    let signed = if parts.minus.is_empty() {
        unmasked
    } else {
        jstr::cat(&[w!("-"), &unmasked])
    };
    Ok(Some(if bigint {
        Numeric::Big(jnum::string_to_bigint(&signed)?)
    } else {
        Numeric::Num(jnum::string_to_number(&signed))
    }))
}

/// What the number mask's options are made of, shared by its processors.
struct Ctx {
    p: NumParams,
    /// The params completed a second time, as `maskitoParseNumber(value, params)` gets them.
    again: NumParams,
}

/// `maskitoNumber(params)` for raw params.
pub fn number_options(raw: &NumRaw) -> JsResult<Options> {
    number_options_for(with_number_defaults(raw))
}

fn number_options_for(p: NumParams) -> JsResult<Options> {
    let mask_re = generate_mask_expression(&MaskSource {
        decimal_pseudo_separators: &p.decimal_pseudo_separators,
        decimal_separator: &p.decimal_separator,
        maximum_fraction_digits: p.maximum_fraction_digits,
        min: &p.min,
        minus_sign: &p.minus_sign,
        minus_pseudo_signs: &p.minus_pseudo_signs,
        postfix: &p.postfix,
        prefix: &p.prefix,
        thousand_separator: &p.thousand_separator,
    })?;
    let clean_mask = generate_mask_expression(&MaskSource {
        decimal_pseudo_separators: &p.decimal_pseudo_separators,
        decimal_separator: &p.decimal_separator,
        maximum_fraction_digits: f64::INFINITY,
        min: &Numeric::Num(f64::NEG_INFINITY),
        minus_sign: &p.minus_sign,
        minus_pseudo_signs: &p.minus_pseudo_signs,
        postfix: &[],
        prefix: &[],
        thousand_separator: &[],
    })?;
    let class = |items: &[S]| jstr::cat(&[w!("["), &items.concat(), w!("]")]);
    let minus_pseudo = rx::new(&class(&p.minus_pseudo_signs), "gi")?;
    let decimal_pseudo = rx::new(&class(&p.decimal_pseudo_separators), "gi")?;
    let zero_precision_re = if p.maximum_fraction_digits > 0.0 || p.decimal_separator.is_empty() {
        None
    } else {
        Some(rx::new(
            &jstr::cat(&[&kutil::escape_reg_exp(&p.decimal_separator), w!(".*$")]),
            "g",
        )?)
    };
    let again = with_number_defaults(&p.to_raw());
    let ctx = Rc::new(Ctx { p, again });
    let mut preprocessors: Vec<Pre> = vec![
        kproc::full_width_to_half_width(),
        initialization_only(ctx.clone(), clean_mask),
        pseudo_characters(ctx.clone(), ctx.p.minus_sign.clone(), minus_pseudo),
        pseudo_characters(ctx.clone(), ctx.p.decimal_separator.clone(), decimal_pseudo),
    ];
    if let Some(re) = zero_precision_re {
        preprocessors.push(zero_precision(ctx.clone(), re));
    }
    let postprocessors: Vec<Post> = vec![
        min_max(ctx.clone()),
        number_prefix(ctx.clone()),
        kproc::postfix_post(ctx.p.postfix.clone()),
        thousand_separator(ctx.clone()),
        decimal_zero_padding(ctx.clone()),
        empty(ctx),
    ];
    Ok(Options {
        mask: Mask::Expr(Expr::Re(mask_re)),
        preprocessors,
        postprocessors,
    })
}

/// The parts of `value` without its prefix and postfix, put back together.
fn only_number(p: &NumParams, parts: &NumberParts) -> S {
    p.join_parts(&NumberParts {
        prefix: Vec::new(),
        postfix: Vec::new(),
        ..parts.clone()
    })
}

/// `createInitializationOnlyPreprocessor(params)`: runs on the first call of its options only.
fn initialization_only(ctx: Rc<Ctx>, clean_mask: Rx) -> Pre {
    let first = Cell::new(true);
    let clean_options = core::Options::with_mask(Mask::Expr(Expr::Re(clean_mask)));
    Box::new(move |mut pre: PreState, _| {
        if !first.get() {
            return Ok(pre);
        }
        first.set(false);
        let p = &ctx.p;
        let State { value, selection } = &pre.element_state;
        let (from, to) = *selection;
        let parts = p.to_number_parts(value)?;
        let only = only_number(p, &parts);
        let prefix_len = parts.prefix.len() as i64;
        let clean = core::transform(
            &State::new(
                only.clone(),
                (from - prefix_len).max(0),
                (to - prefix_len).max(0),
            ),
            &clean_options,
        )?;
        let moved = |position: i64, clean_end: i64| {
            let kept = jstr::slice(&only, 0, (position - prefix_len).max(0)).len() as i64;
            let deleted = kept - jstr::slice(&clean.value, 0, clean_end).len() as i64;
            (position - deleted).max(0)
        };
        let selection = (moved(from, clean.selection.0), moved(to, clean.selection.1));
        let mut clean_parts = p.to_number_parts(&clean.value)?;
        clean_parts.prefix = if parts.prefix.is_empty() {
            Vec::new()
        } else {
            p.prefix.clone()
        };
        clean_parts.postfix = if parts.postfix.is_empty() {
            Vec::new()
        } else {
            p.postfix.clone()
        };
        pre.element_state = State {
            selection,
            value: p.join_parts(&clean_parts),
        };
        Ok(pre)
    })
}

/// `createPseudoCharactersPreprocessor({validCharacter, pseudoCharacters, ...params})`.
fn pseudo_characters(ctx: Rc<Ctx>, valid: S, re: Rx) -> Pre {
    Box::new(move |mut pre: PreState, _| {
        let p = &ctx.p;
        let parts = p.to_number_parts(&pre.element_state.value)?;
        let only = rx::replace(&only_number(p, &parts), &re, &valid)?;
        let mut again = p.to_number_parts(&only)?;
        again.prefix = parts.prefix;
        again.postfix = parts.postfix;
        pre.element_state.value = p.join_parts(&again);
        Ok(pre)
    })
}

/// `createZeroPrecisionPreprocessor(params)` when the precision is zero.
fn zero_precision(ctx: Rc<Ctx>, re: Rx) -> Pre {
    Box::new(move |mut pre: PreState, _| {
        let p = &ctx.p;
        let (from, to) = pre.element_state.selection;
        let parts = p.to_number_parts(&pre.element_state.value)?;
        let only = rx::replace(&only_number(p, &parts), &re, &[])?;
        let mut again = p.to_number_parts(&only)?;
        again.prefix = parts.prefix;
        again.postfix = parts.postfix;
        let new_value = p.join_parts(&again);
        let len = new_value.len() as i64;
        pre.element_state = State {
            selection: (from.min(len), to.min(len)),
            value: new_value,
        };
        Ok(pre)
    })
}

/// `createMinMaxPostprocessor(params)`.
fn min_max(ctx: Rc<Ctx>) -> Post {
    Box::new(move |state: State, _| {
        let p = &ctx.p;
        let bigint = !truthy(p.maximum_fraction_digits)
            && !jstr::includes(&state.value, &p.decimal_separator);
        let parsed =
            parse_number(&state.value, &ctx.again, bigint)?.unwrap_or(Numeric::Num(f64::NAN));
        let limited = if parsed.gt(&Numeric::Num(0.0)) {
            kutil::clamp_num(&parsed, None, Some(&p.max))
        } else {
            kutil::clamp_num(&parsed, Some(&p.min), None)
        };
        if parsed.truthy() && !limited.strict_eq(&parsed) {
            let text = jstr::replace_str(&limited.to_js_string(), w!("."), &p.decimal_separator);
            let new_value = jstr::replace_str(&text, w!("-"), &p.minus_sign);
            let len = new_value.len() as i64;
            return Ok(State {
                value: new_value,
                selection: (len, len),
            });
        }
        Ok(state)
    })
}

/// `createNumberPrefixPostprocessor(params)`.
fn number_prefix(ctx: Rc<Ctx>) -> Post {
    Box::new(move |state: State, initial: &State| {
        let p = &ctx.p;
        let minus_first = p.negative_pattern == NegativePattern::MinusFirst;
        let prefix = if jstr::includes(&state.value, &p.minus_sign) && minus_first {
            jstr::cat(&[&p.minus_sign, &p.prefix])
        } else {
            p.prefix.clone()
        };
        let prefix_minus = jstr::cat(&[&p.prefix, &p.minus_sign]);
        let value = if minus_first && jstr::starts_with(&state.value, &prefix_minus) {
            jstr::replace_str(
                &state.value,
                &prefix_minus,
                &jstr::cat(&[&p.minus_sign, &p.prefix]),
            )
        } else {
            state.value
        };
        let state = State {
            value,
            selection: state.selection,
        };
        if prefix.is_empty() {
            return Ok(state);
        }
        Ok(kproc::add_prefix(state, initial, &prefix))
    })
}

/// `DEFAULT_THOUSAND_SEPARATOR_PATTERN(digits)`: `digits.match(/\d{1,3}(?=(?:\d{3})*$)/g)`.
fn thousand_groups(digits: &[u16]) -> Vec<S> {
    let run = digits.len() - digits_end_start(digits).min(digits.len());
    let start = digits.len() - run;
    let mut groups = Vec::new();
    if run == 0 {
        return groups;
    }
    let first = (run - 1) % 3 + 1;
    groups.push(digits[start..start + first].to_vec());
    let mut at = start + first;
    while at < digits.len() {
        groups.push(digits[at..at + 3].to_vec());
        at += 3;
    }
    groups
}

/// `createThousandSeparatorPostprocessor(params)`.
fn thousand_separator(ctx: Rc<Ctx>) -> Post {
    if ctx.p.thousand_separator.is_empty() {
        return core::identity_post();
    }
    let whitespace = ctx
        .p
        .thousand_separator
        .iter()
        .any(|&c| jstr::is_js_space(c));
    Box::new(move |state: State, _| {
        let p = &ctx.p;
        let separator = &p.thousand_separator;
        let strip = |s: &[u16]| -> S {
            if whitespace {
                s.iter()
                    .copied()
                    .filter(|&c| !jstr::is_js_space(c))
                    .collect()
            } else {
                jstr::replace_all_str(s, separator, &[])
            }
        };
        let is_separator = |c: Option<u16>| match c {
            Some(c) if whitespace => jstr::is_js_space(c),
            Some(c) => separator.as_slice() == [c],
            None => separator.is_empty(),
        };
        let (initial_from, initial_to) = state.selection;
        let (mut from, mut to) = state.selection;
        let parts = p.to_number_parts(&state.value)?;
        let raw_length = parts.minus.len()
            + parts.integer_part.len()
            + if parts.decimal_separator.is_empty() {
                0
            } else {
                parts.decimal_separator.len() + parts.decimal_part.len()
            };
        let normalized_length = p
            .join_parts(&NumberParts {
                minus: parts.minus.clone(),
                integer_part: parts.integer_part.clone(),
                decimal_separator: parts.decimal_separator.clone(),
                decimal_part: parts.decimal_part.clone(),
                ..NumberParts::default()
            })
            .len();
        let deleted = normalized_length as i64 - raw_length as i64;
        if deleted > 0 && initial_from != 0 && initial_from <= deleted {
            from -= deleted;
        }
        if deleted > 0 && initial_to != 0 && initial_to <= deleted {
            to -= deleted;
        }
        let integer_start = (parts.prefix.len() + parts.minus.len()) as i64;
        let groups = thousand_groups(&strip(&parts.integer_part));
        let mut digit_at: Vec<i64> = Vec::new();
        let mut pos = 0i64;
        for (i, group) in groups.iter().enumerate() {
            if i > 0 {
                pos += separator.len() as i64;
            }
            for j in 0..group.len() as i64 {
                digit_at.push(pos + j);
            }
            pos += group.len() as i64;
        }
        let formatted = jstr::join(&groups, separator);
        let integer_len = parts.integer_part.len() as i64;
        let map_cursor = |cursor: i64| -> i64 {
            let offset = cursor - integer_start;
            if offset <= 0 {
                return cursor;
            }
            if offset >= integer_len {
                return cursor + formatted.len() as i64 - integer_len;
            }
            let digit_count = strip(&parts.integer_part[..offset as usize]).len() as i64;
            let prev_was_separator = is_separator(jstr::at(&parts.integer_part, offset - 1));
            if prev_was_separator {
                integer_start
                    + digit_at
                        .get(digit_count as usize)
                        .copied()
                        .unwrap_or(formatted.len() as i64)
            } else {
                let before = if digit_count >= 1 {
                    digit_at
                        .get(digit_count as usize - 1)
                        .copied()
                        .unwrap_or(-1)
                } else {
                    -1
                };
                integer_start + before + 1
            }
        };
        let selection = (map_cursor(from), map_cursor(to));
        let value = p.join_parts(&NumberParts {
            integer_part: formatted.clone(),
            ..parts
        });
        Ok(State { value, selection })
    })
}

/// `createDecimalZeroPaddingPostprocessor(params)`.
fn decimal_zero_padding(ctx: Rc<Ctx>) -> Post {
    if !truthy(ctx.p.minimum_fraction_digits) {
        return core::identity_post();
    }
    Box::new(move |state: State, _| {
        let p = &ctx.p;
        let parsed = parse_number(&state.value, &ctx.again, false)?;
        if matches!(parsed, Some(Numeric::Num(n)) if n.is_nan()) {
            return Ok(state);
        }
        let mut parts = p.to_number_parts(&state.value)?;
        parts.decimal_part =
            jstr::pad_end(&parts.decimal_part, p.minimum_fraction_digits, w!("0"))?;
        Ok(State {
            value: p.join_parts(&parts),
            selection: state.selection,
        })
    })
}

/// `emptyPostprocessor(params)`.
fn empty(ctx: Rc<Ctx>) -> Post {
    Box::new(move |state: State, _| {
        let p = &ctx.p;
        let caret = state.selection.0;
        let parts = p.to_number_parts(&state.value)?;
        let alone_decimal_separator = parts.integer_part.is_empty()
            && parts.decimal_part.is_empty()
            && !parts.decimal_separator.is_empty();
        let no_number = parts.integer_part.is_empty()
            && !truthy(jnum::string_to_number(&parts.decimal_part))
            && caret == (parts.minus.len() + parts.prefix.len()) as i64;
        if no_number || alone_decimal_separator {
            let value = p.join_parts(&NumberParts {
                prefix: parts.prefix,
                minus: parts.minus,
                postfix: parts.postfix,
                ..NumberParts::default()
            });
            return Ok(State {
                selection: state.selection,
                value,
            });
        }
        Ok(state)
    })
}

/// The params `stringifyNumberWithoutExp` reads a number's parts with.
fn exp_params() -> NumParams {
    NumParams {
        min: Numeric::Num(f64::NEG_INFINITY),
        max: Numeric::Num(f64::INFINITY),
        thousand_separator: Vec::new(),
        postfix: Vec::new(),
        minus_sign: u("-"),
        minus_pseudo_signs: Vec::new(),
        maximum_fraction_digits: f64::INFINITY,
        decimal_pseudo_separators: Vec::new(),
        negative_pattern: NegativePattern::PrefixFirst,
        decimal_separator: u("."),
        prefix: Vec::new(),
        minimum_fraction_digits: 0.0,
        parts_rx: OnceCell::new(),
    }
}

/// `stringifyNumberWithoutExp(value)`.
fn stringify_without_exp(value: &Numeric) -> JsResult<S> {
    let text = value.to_js_string();
    let mut pieces = jstr::split(&text, w!("e")).into_iter();
    let number_part = pieces.next().unwrap_or_default();
    let exponent = pieces.next().unwrap_or_default();
    if exponent.is_empty() {
        return Ok(text);
    }
    if !jstr::starts_with(&exponent, w!("-")) {
        return Ok(match value {
            Numeric::Num(n) => jnum::to_locale_string_no_grouping(*n),
            Numeric::Big(_) => text,
        });
    }
    let parts = exp_params().to_number_parts(&number_part)?;
    let digits = jstr::cat(&[&parts.integer_part, &parts.decimal_part]);
    let shift = jnum::string_to_number(&exponent).abs();
    let total_zeros = shift - parts.integer_part.len() as f64;
    let result = if total_zeros >= 0.0 {
        jstr::cat(&[w!("0."), &jstr::repeat(w!("0"), total_zeros)?, &digits])
    } else {
        let index = parts.integer_part.len() as f64 - shift;
        jstr::cat(&[
            &jstr::slice_f(&digits, 0.0, Some(index)),
            w!("."),
            &jstr::slice_f(&digits, index, None),
        ])
    };
    Ok(jstr::cat(&[&parts.minus, &result]))
}

/// `maskitoStringifyNumber(number, params)`: `None` is `null`.
pub fn stringify_number(number: Option<&Numeric>, raw: &NumRaw) -> JsResult<S> {
    let number = match number {
        None => return Ok(Vec::new()),
        Some(Numeric::Num(n)) if n.is_nan() => return Ok(Vec::new()),
        Some(n) => n,
    };
    let p = with_number_defaults(raw);
    let clamped = kutil::clamp_num(number, Some(&p.min), Some(&p.max));
    let value = jstr::replace_str(
        &stringify_without_exp(&clamped)?,
        w!("."),
        &p.decimal_separator,
    );
    let options = number_options(&p.to_raw())?;
    core::transform_value(&value, &options)
}

/// `maskitoParseNumber(value, {...params, bigint})` for the params the adapter passes.
pub fn parse_number_raw(value: &[u16], raw: &NumRaw, bigint: bool) -> JsResult<Option<Numeric>> {
    parse_number(value, &with_number_defaults(raw), bigint)
}
