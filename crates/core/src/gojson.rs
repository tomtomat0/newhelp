//! serde helpers for JSON as NewHelp has always written it (the format comes
//! from Go's encoding/json): bytes are padded base64, a missing list or byte
//! string may be `null`, and a time that is not set is year 1.

use base64::{engine::general_purpose::STANDARD, Engine};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serializer};

/// The time Go writes for "not set".
pub const ZERO_TIME: &str = "0001-01-01T00:00:00Z";

/// `t` in RFC 3339, with as many fraction digits as it needs.
pub fn format_time(t: &DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// `#[serde(with = "gojson::b64")]` for `Vec<u8>`; reads `null` as empty.
pub mod b64 {
    use super::*;
    pub fn serialize<S: Serializer>(b: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&STANDARD.encode(b))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s: Option<std::borrow::Cow<'de, str>> = Option::deserialize(d)?;
        STANDARD.decode(s.unwrap_or_default().as_bytes()).map_err(serde::de::Error::custom)
    }
}

/// `#[serde(with = "gojson::time")]` for `Option<DateTime<Utc>>`: `None` is
/// written as year 1, and year 1, `null` and "" are read as `None`. Combine
/// with `default` so a missing field is `None` too.
pub mod time {
    use super::*;
    pub fn serialize<S: Serializer>(t: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
        match t {
            Some(t) => s.serialize_str(&format_time(t)),
            None => s.serialize_str(ZERO_TIME),
        }
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
        let s: Option<String> = Option::deserialize(d)?;
        match s.as_deref() {
            None | Some("") => Ok(None),
            Some(s) if s.starts_with("0001-01-01T00:00:00") => Ok(None),
            Some(s) => DateTime::parse_from_rfc3339(s).map(|t| Some(t.to_utc())).map_err(serde::de::Error::custom),
        }
    }
}

/// `#[serde(deserialize_with = "gojson::null_default")]`: `null` is the
/// type's default (Go writes a nil slice as `null`).
pub fn null_default<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

/// For `skip_serializing_if`: Go's `omitempty`.
pub fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Serialize;

    #[derive(Serialize, Deserialize, Debug, PartialEq)]
    struct X {
        #[serde(with = "b64", default)]
        b: Vec<u8>,
        #[serde(with = "time", default)]
        t: Option<DateTime<Utc>>,
        #[serde(deserialize_with = "null_default", default)]
        l: Vec<String>,
    }

    #[test]
    fn go_forms() {
        let x: X = serde_json::from_str(r#"{"b":null,"t":"0001-01-01T00:00:00Z","l":null}"#).unwrap();
        assert_eq!(x, X { b: vec![], t: None, l: vec![] });
        let x: X = serde_json::from_str(r#"{"b":"AQI=","t":"2026-12-01T10:00:00.5+01:00"}"#).unwrap();
        assert_eq!(x.b, [1, 2]);
        assert_eq!(serde_json::to_string(&x).unwrap(), r#"{"b":"AQI=","t":"2026-12-01T09:00:00.500Z","l":[]}"#);
    }
}
