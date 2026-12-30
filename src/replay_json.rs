//! JSON used as replay evidence. A map would silently drop all but the
//! last occurrence of a key, even when the two names use different escapes.
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;

pub(crate) fn parse(bytes: &[u8]) -> serde_json::Result<Value> {
    // A document may start with a UTF-8 BOM, as Windows editors save it; serde_json does
    // not skip it. One BOM only, and only at the start: before a later value it is not space.
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    serde_json::from_slice::<Unique>(bytes).map(|v| v.0)
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Json).map(Unique)
    }
}

struct Json;

impl<'de> Visitor<'de> for Json {
    type Value = Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON with unique object keys")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut input: M) -> Result<Value, M::Error> {
        let mut map = serde_json::Map::new();
        while let Some(key) = input.next_key::<String>()? {
            if map.contains_key(&key) {
                return Err(M::Error::custom("duplicate JSON key"));
            }
            map.insert(key, input.next_value::<Unique>()?.0);
        }
        Ok(Value::Object(map))
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut input: S) -> Result<Value, S::Error> {
        let mut items = Vec::new();
        while let Some(Unique(value)) = input.next_element()? {
            items.push(value);
        }
        Ok(Value::Array(items))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_valid_values_and_rejects_ambiguous_input() {
        let valid = br#"[{"id":18446744073709551615},{"id":-1},true,null,0.25,"text"]"#;
        assert_eq!(
            parse(valid).unwrap(),
            serde_json::from_slice::<Value>(valid).unwrap()
        );
        for bad in [
            r#"{"a":1,"a":1}"#,
            r#"{"x":[{"a":false,"\u0061":null}]}"#,
            "{} {}",
            "[1,]",
        ] {
            assert!(parse(bad.as_bytes()).is_err());
        }
    }

    #[test]
    fn a_document_that_starts_with_a_utf8_bom_is_read() {
        let document = br#"{"id":"a","rows":[1,{"id":"b"}]}"#;
        let mut with_bom = b"\xef\xbb\xbf".to_vec();
        with_bom.extend_from_slice(document);
        assert_eq!(parse(&with_bom).unwrap(), parse(document).unwrap());
        // A BOM is read once and only at the start, and duplicate keys stay ambiguous.
        assert!(parse(b"\xef\xbb\xbf\xef\xbb\xbf{}").is_err());
        assert!(parse(b" \xef\xbb\xbf{}").is_err());
        assert!(parse(b"\xef\xbb\xbf{\"a\":1,\"a\":2}").is_err());
    }
}
