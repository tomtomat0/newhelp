//! Command-line flags in the forms the programs have always taken: `-name
//! value`, `--name value`, `-name=value` and `--name=value`; a yes/no flag is
//! `-name` or `-name=true|false`. Flags end at the first argument that is not
//! one, or after `--`.

use std::{collections::HashMap, fmt::Write};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FlagError {
    /// `-h` or `--help`: show [`Flags::usage`].
    #[error("flag: help requested")]
    Help,
    #[error("{0}")]
    Bad(String),
}

struct Flag {
    name: &'static str,
    default: &'static str,
    usage: &'static str,
    boolean: bool,
}

/// The flags a command takes.
pub struct Flags {
    command: String,
    flags: Vec<Flag>,
}

/// The flags a command got.
#[derive(Debug)]
pub struct Parsed {
    values: HashMap<&'static str, String>,
    /// What came after the flags.
    pub args: Vec<String>,
}

impl Flags {
    /// `command` is only shown, in [`Flags::usage`].
    pub fn new(command: impl Into<String>) -> Flags {
        Flags { command: command.into(), flags: Vec::new() }
    }

    /// Adds a flag with a value.
    pub fn string(mut self, name: &'static str, default: &'static str, usage: &'static str) -> Flags {
        self.flags.push(Flag { name, default, usage, boolean: false });
        self
    }

    /// Adds a yes/no flag, which is no unless given.
    pub fn boolean(mut self, name: &'static str, usage: &'static str) -> Flags {
        self.flags.push(Flag { name, default: "false", usage, boolean: true });
        self
    }

    pub fn usage(&self) -> String {
        let mut s = format!("Usage of {}:\n", self.command);
        let mut flags: Vec<_> = self.flags.iter().collect();
        flags.sort_by_key(|f| f.name);
        for f in flags {
            let _ = write!(s, "  -{}{}\n    \t{}", f.name, if f.boolean { "" } else { " string" }, f.usage);
            if !f.boolean && !f.default.is_empty() {
                let _ = write!(s, " (default {:?})", f.default);
            }
            s.push('\n');
        }
        s
    }

    /// Reads `args` (without the program and command names). The last of
    /// several values for one flag counts.
    pub fn parse<I>(&self, args: I) -> Result<Parsed, FlagError>
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        let bad = |s: String| Err(FlagError::Bad(s));
        let mut values: HashMap<_, _> = self.flags.iter().map(|f| (f.name, f.default.to_string())).collect();
        let mut it = args.into_iter().map(Into::into);
        let mut rest = Vec::new();
        while let Some(arg) = it.next() {
            let Some(flag) = arg.strip_prefix('-').filter(|f| !f.is_empty()) else {
                rest.push(arg);
                break;
            };
            if flag == "-" {
                break;
            }
            let flag = flag.strip_prefix('-').unwrap_or(flag);
            if flag.starts_with(['-', '=']) {
                return bad(format!("bad flag syntax: {arg}"));
            }
            let (name, value) = match flag.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (flag, None),
            };
            let Some(f) = self.flags.iter().find(|f| f.name == name) else {
                if name == "h" || name == "help" {
                    return Err(FlagError::Help);
                }
                return bad(format!("flag provided but not defined: -{name}"));
            };
            let value = match (f.boolean, value) {
                (true, None) => "true".into(),
                (true, Some(v)) => match v.as_str() {
                    "1" | "t" | "T" | "true" | "TRUE" | "True" => "true".into(),
                    "0" | "f" | "F" | "false" | "FALSE" | "False" => "false".into(),
                    _ => return bad(format!("invalid boolean value {v:?} for -{name}")),
                },
                (false, Some(v)) => v,
                (false, None) => match it.next() {
                    Some(v) => v,
                    None => return bad(format!("flag needs an argument: -{name}")),
                },
            };
            values.insert(f.name, value);
        }
        rest.extend(it);
        Ok(Parsed { values, args: rest })
    }
}

impl Parsed {
    /// The value of the flag `name`, or its default. Panics if the command
    /// has no such flag.
    pub fn get(&self, name: &str) -> &str {
        self.values.get(name).unwrap_or_else(|| panic!("no flag {name}"))
    }

    /// Whether the yes/no flag `name` is set. Panics like [`Parsed::get`].
    pub fn is_set(&self, name: &str) -> bool {
        self.get(name) == "true"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags() -> Flags {
        Flags::new("x")
            .string("db", "a.json", "accounts file")
            .string("listen", "", "address")
            .boolean("no-lan", "no LAN")
    }

    #[test]
    fn forms() {
        let p = flags().parse(["-db", "x", "--listen=:80", "-no-lan"]).unwrap();
        assert_eq!((p.get("db"), p.get("listen"), p.is_set("no-lan")), ("x", ":80", true));
        let p = flags().parse(["--db", "-odd", "--no-lan=false", "rest", "--db", "y"]).unwrap();
        assert_eq!((p.get("db"), p.is_set("no-lan")), ("-odd", false));
        assert_eq!(p.args, ["rest", "--db", "y"]);
        let p = flags().parse(["--db=a=b", "--", "-x"]).unwrap();
        assert_eq!((p.get("db"), p.args.as_slice()), ("a=b", &["-x".to_string()][..]));
        assert_eq!(flags().parse(["-"]).unwrap().args, ["-"]);
        assert_eq!(flags().parse(Vec::<String>::new()).unwrap().get("db"), "a.json");
    }

    #[test]
    fn errors() {
        for a in [&["-nope"][..], &["-db"], &["---db", "x"], &["-=x"], &["-no-lan=maybe"]] {
            assert!(matches!(flags().parse(a.iter().copied()), Err(FlagError::Bad(_))), "{a:?}");
        }
        assert_eq!(flags().parse(["-h"]).unwrap_err(), FlagError::Help);
        assert_eq!(flags().parse(["--help"]).unwrap_err(), FlagError::Help);
        assert!(flags().usage().contains("-db string\n    \taccounts file (default \"a.json\")"));
    }
}
