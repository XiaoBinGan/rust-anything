//! The JS values the bindings hand over as JSON, with the markers `index.cjs` writes for what
//! JSON cannot hold (`undefined`, `NaN`, `-0`, bigints, dates, ill-formed strings, ...).

use num_bigint::BigInt;
use serde_json::Value;

use super::jdate;
use super::jstr::S;

/// A JS value, as far as the adapter's checks and maskito look at one.
#[derive(Clone, Debug)]
pub enum V {
    Undefined,
    Null,
    Bool,
    Num(f64),
    Big(BigInt),
    Str(S),
    /// A `Date`, by its time value (NaN when invalid).
    Date(f64),
    Arr(Vec<V>),
    /// An object other than an array or a date, with its own enumerable keys in
    /// `Object.keys` order.
    Obj(Vec<(String, V)>),
}

impl V {
    /// Decodes what `index.cjs` encoded.
    pub fn from_json(v: &Value) -> V {
        match v {
            Value::Null => V::Null,
            Value::Bool(_) => V::Bool,
            Value::Number(n) => V::Num(n.as_f64().unwrap_or(f64::NAN)),
            Value::String(s) => V::Str(s.encode_utf16().collect()),
            Value::Array(items) => V::Arr(items.iter().map(V::from_json).collect()),
            Value::Object(o) => {
                if let Some((key, inner)) = o.iter().next().filter(|_| o.len() == 1)
                    && let Some(v) = marker(key, inner)
                {
                    return v;
                }
                V::Obj(object_entries(o))
            }
        }
    }

    /// `typeof v === 'string'`.
    pub fn as_str(&self) -> Option<&S> {
        match self {
            V::Str(s) => Some(s),
            _ => None,
        }
    }

    /// `isPlainObject(v)` of the adapter: an object that is not an array or a date.
    pub fn as_obj(&self) -> Option<&[(String, V)]> {
        match self {
            V::Obj(entries) => Some(entries),
            _ => None,
        }
    }

    pub fn is_undefined(&self) -> bool {
        matches!(self, V::Undefined)
    }
}

/// A one-key object that `index.cjs` wrote for a value JSON has no room for.
fn marker(key: &str, inner: &Value) -> Option<V> {
    Some(match key {
        "$undefined" => V::Undefined,
        "$num" => V::Num(match inner.as_str()? {
            "NaN" => f64::NAN,
            "Infinity" => f64::INFINITY, // recorded-literal: the codec spells `String(Infinity)`
            "-Infinity" => f64::NEG_INFINITY, // recorded-literal: and `String(-Infinity)`
            "-0" => -0.0,
            other => other.parse().ok()?,
        }),
        "$bigint" => V::Big(inner.as_str()?.parse().ok()?),
        "$date" => V::Date(match inner.as_str()? {
            "Invalid" => f64::NAN,
            iso => jdate::from_iso_string(iso)?,
        }),
        "$utf16" => V::Str(
            inner
                .as_array()?
                .iter()
                .map(|u| u.as_u64().and_then(|u| u16::try_from(u).ok()))
                .collect::<Option<S>>()?,
        ),
        "$object" => V::Obj(object_entries(inner.as_object()?)),
        // A Map or a Set has no own enumerable keys.
        "$map" | "$set" => V::Obj(Vec::new()),
        // A Buffer or a Uint8Array has one per byte.
        "$bytes" | "$buffer" => V::Obj(
            inner
                .as_array()?
                .iter()
                .enumerate()
                .map(|(i, b)| (i.to_string(), V::Num(b.as_f64().unwrap_or(0.0))))
                .collect(),
        ),
        _ => return None,
    })
}

/// The entries of a decoded object in `Object.keys` order: array indices first, ascending, then
/// the other keys in the order they were written.
fn object_entries(o: &serde_json::Map<String, Value>) -> Vec<(String, V)> {
    // Most objects have no array-index keys: then the order is the written one.
    if !o
        .keys()
        .any(|k| k.starts_with(|c: char| c.is_ascii_digit()))
    {
        return o
            .iter()
            .map(|(k, v)| (k.clone(), V::from_json(v)))
            .collect();
    }
    let mut indexed: Vec<(u32, String, V)> = Vec::new();
    let mut named: Vec<(String, V)> = Vec::new();
    for (k, v) in o {
        match array_index(k) {
            Some(i) => indexed.push((i, k.clone(), V::from_json(v))),
            None => named.push((k.clone(), V::from_json(v))),
        }
    }
    indexed.sort_by_key(|(i, _, _)| *i);
    indexed
        .into_iter()
        .map(|(_, k, v)| (k, v))
        .chain(named)
        .collect()
}

/// A key that is an array index (`0` to `2^32 - 2` written canonically).
fn array_index(key: &str) -> Option<u32> {
    if key.is_empty() || (key.len() > 1 && key.starts_with('0')) {
        return None;
    }
    let n: u32 = key.parse().ok()?;
    (n != u32::MAX && n.to_string() == key).then_some(n)
}

/// `obj[key]` for an own property; `None` when the object does not have it.
pub fn get<'a>(entries: &'a [(String, V)], key: &str) -> Option<&'a V> {
    entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// `obj[key]`, with a missing property and an `undefined` one both `None`, as `??` and
/// destructuring defaults see them.
pub fn defined<'a>(entries: &'a [(String, V)], key: &str) -> Option<&'a V> {
    get(entries, key).filter(|v| !v.is_undefined())
}
