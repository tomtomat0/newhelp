//! The pairing code: 8 digits, of which the first 4 (the channel) say which
//! helper is meant and the last 4 (the secret) key the handshake. Only the
//! channel is ever sent to a relay or on the network.

use rand::Rng;

#[derive(Debug, thiserror::Error, PartialEq, Eq, Clone, Copy)]
#[error("code must be 8 digits")]
pub struct BadCode;

/// The code the helpee reads out, e.g. "4829 1355".
pub fn format_code(channel: &str, secret: &str) -> String {
    format!("{channel} {secret}")
}

/// Splits a code typed by the supporter into channel and secret. Spaces and
/// dashes are ignored; exactly 8 digits must remain.
pub fn parse_code(s: &str) -> Result<(String, String), BadCode> {
    let digits: String = s.trim().chars().filter(|c| *c != ' ' && *c != '-').collect();
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(BadCode);
    }
    Ok((digits[..4].to_string(), digits[4..].to_string()))
}

/// 4 random decimal digits: a secret, or the channel of a code that works in
/// the local network only.
pub fn new_digits() -> String {
    format!("{:04}", rand::rng().random_range(0..10_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        assert_eq!(parse_code(&format_code("4829", "0055")).unwrap(), ("4829".into(), "0055".into()));
        assert_eq!(parse_code(" 48-29 00 55 ").unwrap().1, "0055");
        for bad in ["", "1234567", "123456789", "1234567a", "１２３４５６７８"] {
            assert!(parse_code(bad).is_err(), "{bad:?}");
        }
        assert_eq!(new_digits().len(), 4);
    }
}
