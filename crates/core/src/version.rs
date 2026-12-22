//! NewHelp's program version, set at build time, and the major.minor.patch
//! numbers updates compare.

use std::fmt;

/// The program's version, baked in from `NEWHELP_VERSION` at build time;
/// "0.0.0" is a developer build, which never updates itself.
pub const VERSION: &str = match option_env!("NEWHELP_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => "0.0.0",
};

/// The relay address baked in from `NEWHELP_RELAY` at build time, "" if none:
/// the program then works in the local network only (or with `--relay URL`).
pub const DEFAULT_RELAY: &str = match option_env!("NEWHELP_RELAY") {
    Some(v) => v,
    None => "",
};

/// A version major.minor.patch, each 0–99999.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct V {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("version: want major.minor.patch, three numbers 0–99999")]
pub struct InvalidVersion;

/// Reads exactly three dot-separated decimal numbers, each 0–99999, such as
/// "1.4.0". Signs, prefixes, suffixes and spaces are errors.
pub fn parse(s: &str) -> Result<V, InvalidVersion> {
    let mut parts = [0u32; 3];
    let mut it = s.split('.');
    for p in &mut parts {
        let part = it.next().ok_or(InvalidVersion)?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(InvalidVersion);
        }
        *p = part.parse().ok().filter(|n| *n <= 99_999).ok_or(InvalidVersion)?;
    }
    if it.next().is_some() {
        return Err(InvalidVersion);
    }
    Ok(V { major: parts[0], minor: parts[1], patch: parts[2] })
}

/// [`VERSION`] parsed; 0.0.0 if it is not a valid version.
pub fn current() -> V {
    parse(VERSION).unwrap_or_default()
}

impl fmt::Display for V {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_orders() {
        assert_eq!(parse("1.4.0").unwrap().to_string(), "1.4.0");
        assert!(parse("1.10.0").unwrap() > parse("1.9.99").unwrap());
        for bad in ["", "1", "1.2", "1.2.3.4", "v1.2.3", "1.2.3-rc", " 1.2.3", "1..3", "+1.2.3", "1.2.100000", "1.2."] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }
}
