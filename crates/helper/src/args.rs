//! The command line: the one-time helper's flags, those of the subcommands,
//! and the arguments a copy with administrator rights is started with.
//!
//! These hidden flags carry the start screen's choice to that copy:
//!
//! - `--started`: the one-time helper skips the start screen;
//! - `--at X,Y`: the window's top-left corner in pixels;
//! - `--wizard`: install and uninstall show their pages.

use nh_core::{
    flags::{FlagError, Flags},
    i18n,
    version::DEFAULT_RELAY,
};
use std::fmt;

/// What this program is called.
const PROGRAM: &str = if cfg!(windows) { "helper.exe" } else { "helper" };
const LANG_USAGE: &str = "language: de or en (default: the display language)";
const AT_USAGE: &str = "window position X,Y in pixels (internal)";

/// The one-time helper's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OneTime {
    /// The relay's URL, "" for none.
    pub relay: String,
    /// "de" or "en".
    pub lang: &'static str,
    /// Uses the console instead of the window.
    pub console: bool,
    /// Does not ask for administrator rights.
    pub no_admin: bool,
    /// Supporters in the local network can connect directly.
    pub lan: bool,
    /// The start screen is done.
    pub started: bool,
    pub at: Option<At>,
}

impl OneTime {
    /// The error is a text to show.
    pub fn parse(args: &[String]) -> Result<OneTime, String> {
        let flags = Flags::new("helper")
            .string("relay", DEFAULT_RELAY, "relay URL (wss://, ws://, https:// or http://)")
            .string("lang", "", LANG_USAGE)
            .boolean("console", "use the console instead of the window (no screen view)")
            .boolean("no-admin", "do not ask for administrator rights (for testing)")
            .boolean("no-lan", "do not let supporters in the local network connect directly")
            .boolean("started", "the start screen is done (internal)")
            .string("at", "", AT_USAGE);
        let usage = || flags.usage().replace('\t', ""); // a dialog has no tab stops
        let bad = |message: String| format!("{message}\n{}", usage());
        let p = flags.parse(args).map_err(|e| match e {
            FlagError::Help => usage(),
            FlagError::Bad(message) => bad(message),
        })?;
        Ok(OneTime {
            relay: p.get("relay").into(),
            at: position(p.get("at")).map_err(bad)?,
            lang: language(p.get("lang"))?,
            console: p.is_set("console"),
            no_admin: p.is_set("no-admin"),
            lan: !p.is_set("no-lan"),
            started: p.is_set("started"),
        })
    }
}

/// `helper.exe install`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Install {
    pub lang: &'static str,
    /// For the Start menu entry, "" for none.
    pub relay: String,
    /// False: the Start menu entry gets `--no-lan`, the firewall no rule.
    pub lan: bool,
    pub wizard: bool,
    pub at: Option<At>,
}

impl Install {
    pub fn parse(args: &[String]) -> Result<Install, String> {
        let flags = Flags::new("helper install")
            .string("lang", "", LANG_USAGE)
            .string("relay", DEFAULT_RELAY, "relay URL for the Start menu entry")
            .boolean("no-lan", "the Start menu entry does not use the local network")
            .boolean("wizard", "show the install pages (internal)")
            .string("at", "", AT_USAGE);
        let p = subcommand("install", &flags, args)?;
        Ok(Install {
            lang: language(p.get("lang"))?,
            relay: p.get("relay").into(),
            lan: !p.is_set("no-lan"),
            wizard: p.is_set("wizard"),
            at: position(p.get("at")).map_err(|_| bad_arguments("install", args))?,
        })
    }
}

/// `helper.exe uninstall`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Uninstall {
    pub lang: &'static str,
    pub wizard: bool,
    pub at: Option<At>,
}

impl Uninstall {
    pub fn parse(args: &[String]) -> Result<Uninstall, String> {
        let flags = Flags::new("helper uninstall")
            .string("lang", "", LANG_USAGE)
            .boolean("wizard", "show the removal pages (internal)")
            .string("at", "", AT_USAGE);
        let p = subcommand("uninstall", &flags, args)?;
        Ok(Uninstall {
            lang: language(p.get("lang"))?,
            wizard: p.is_set("wizard"),
            at: position(p.get("at")).map_err(|_| bad_arguments("uninstall", args))?,
        })
    }
}

/// `helper.exe finish-uninstall`, the hidden last step of an uninstall on
/// Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FinishUninstall {
    pub lang: &'static str,
    /// The program folder to remove.
    pub dir: String,
    /// The uninstaller's process ID.
    pub wait: u32,
    /// No dialog at the end: the removal wizard has said it.
    pub quiet: bool,
}

impl FinishUninstall {
    pub fn parse(args: &[String]) -> Result<FinishUninstall, String> {
        const NAME: &str = "finish-uninstall";
        let flags = Flags::new("helper finish-uninstall")
            .string("lang", "", LANG_USAGE)
            .string("dir", "", "the program folder to remove")
            .string("wait", "0", "the uninstaller's process ID")
            .boolean("quiet", "no dialog at the end: the removal wizard says it (internal)");
        let p = subcommand(NAME, &flags, args)?;
        Ok(FinishUninstall {
            lang: language(p.get("lang"))?,
            dir: p.get("dir").into(),
            wait: p.get("wait").parse().map_err(|_| bad_arguments(NAME, args))?,
            quiet: p.is_set("quiet"),
        })
    }

    /// The arguments of the step that removes `dir` once the process `pid` has
    /// ended.
    pub fn args(dir: &str, pid: u32, lang: &str, quiet: bool) -> Vec<String> {
        let pid = pid.to_string();
        let mut args = strings(&["finish-uninstall", "--dir", dir, "--wait", &pid, "--lang", lang]);
        if quiet {
            args.push("--quiet".into());
        }
        args
    }
}

/// `helper.exe agent`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub lang: &'static str,
    /// Turns permanent access off (the Start menu entry).
    pub turn_off: bool,
    /// The session's pipe, named by the service.
    pub pipe: String,
}

impl Agent {
    pub fn parse(args: &[String]) -> Result<Agent, String> {
        let flags = Flags::new("helper agent")
            .string("lang", "", LANG_USAGE)
            .boolean("turn-off", "turn permanent access off")
            .string("pipe", "", "the session's pipe (set by the service)");
        let p = subcommand("agent", &flags, args)?;
        Ok(Agent { lang: language(p.get("lang"))?, turn_off: p.is_set("turn-off"), pipe: p.get("pipe").into() })
    }
}

/// Parses a subcommand's flags; it takes no other arguments.
fn subcommand(name: &str, flags: &Flags, args: &[String]) -> Result<nh_core::flags::Parsed, String> {
    match flags.parse(args) {
        Ok(p) if p.args.is_empty() => Ok(p),
        _ => Err(bad_arguments(name, args)),
    }
}

fn bad_arguments(name: &str, args: &[String]) -> String {
    format!("{PROGRAM} {name}: bad arguments {args:?}")
}

fn language(lang: &str) -> Result<&'static str, String> {
    match lang {
        "" => Ok(i18n::detect()),
        "de" => Ok("de"),
        "en" => Ok("en"),
        _ => Err(format!("--lang must be de or en, not {lang:?}")),
    }
}

/// A window position in pixels. It is negative on a monitor left of or above
/// the primary one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct At {
    pub x: i32,
    pub y: i32,
}

impl fmt::Display for At {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{}", self.x, self.y)
    }
}

/// `--at`'s value; "" is none.
fn position(s: &str) -> Result<Option<At>, String> {
    if s.is_empty() {
        return Ok(None);
    }
    let at = s.split_once(',').and_then(|(x, y)| Some(At { x: x.trim().parse().ok()?, y: y.trim().parse().ok()? }));
    at.map(Some).ok_or_else(|| format!("--at wants X,Y, not {s:?}"))
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

/// `orig` without any earlier `--started` and `--at`, plus `--started --at`:
/// the arguments of the one-time helper that "Get help now" starts with
/// administrator rights.
pub fn started_args(orig: &[String], at: At) -> Vec<String> {
    let mut out = Vec::with_capacity(orig.len() + 3);
    let mut args = orig.iter();
    while let Some(arg) = args.next() {
        let flag = arg.strip_prefix('-').map(|f| f.strip_prefix('-').unwrap_or(f));
        match flag.map(|f| f.split_once('=').map_or((f, false), |(name, _)| (name, true))) {
            Some(("started", _)) | Some(("at", true)) => {}
            Some(("at", false)) => drop(args.next()), // and its value
            _ => out.push(arg.clone()),
        }
    }
    out.extend(strings(&["--started", "--at", &at.to_string()]));
    out
}

/// The arguments of the install wizard with administrator rights; `--relay`
/// only when `relay` is not the built-in one.
pub fn install_wizard_args(relay: &str, builtin: &str, lan: bool, lang: &str, at: At) -> Vec<String> {
    let mut args = strings(&["install", "--wizard", "--lang", lang, "--at", &at.to_string()]);
    if relay != builtin {
        args.extend(strings(&["--relay", relay]));
    }
    if !lan {
        args.push("--no-lan".into());
    }
    args
}

/// The arguments of the uninstall wizard with administrator rights.
pub fn uninstall_wizard_args(lang: &str, at: At) -> Vec<String> {
    strings(&["uninstall", "--wizard", "--lang", lang, "--at", &at.to_string()])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: i32, y: i32) -> At {
        At { x, y }
    }

    #[test]
    fn one_time_flags() {
        let p = |args: &[&str]| OneTime::parse(&strings(args));
        let default = p(&["--lang", "en"]).unwrap();
        let want = OneTime {
            relay: DEFAULT_RELAY.into(),
            lang: "en",
            console: false,
            no_admin: false,
            lan: true,
            started: false,
            at: None,
        };
        assert_eq!(default, want);
        assert_eq!(p(&[]).unwrap().lang, i18n::detect());
        let all =
            p(&["-relay", "ws://x", "--lang=de", "-console", "--no-admin", "-no-lan", "--started", "--at", "-5,6"])
                .unwrap();
        let want = OneTime {
            relay: "ws://x".into(),
            lang: "de",
            console: true,
            no_admin: true,
            lan: false,
            started: true,
            at: Some(at(-5, 6)),
        };
        assert_eq!(all, want);
        assert!(p(&["--nope"]).unwrap_err().contains("not defined: -nope\nUsage of helper:"));
        assert!(p(&["-h"]).unwrap_err().starts_with("Usage of helper:"));
        assert!(p(&["--at", "1"]).unwrap_err().starts_with("--at wants X,Y"));
        assert_eq!(p(&["--lang", "fr"]).unwrap_err(), "--lang must be de or en, not \"fr\"");
    }

    #[test]
    fn subcommand_flags() {
        let i = Install::parse(&strings(&["--wizard", "-lang", "de", "--at=1,2", "--relay", "ws://r"])).unwrap();
        assert_eq!(i, Install { lang: "de", relay: "ws://r".into(), lan: true, wizard: true, at: Some(at(1, 2)) });
        assert!(!Install::parse(&strings(&["--no-lan"])).unwrap().lan);
        let u = Uninstall::parse(&strings(&["--lang", "en"])).unwrap();
        assert_eq!(u, Uninstall { lang: "en", wizard: false, at: None });
        let a = Agent::parse(&strings(&["--pipe", "p", "--turn-off", "--lang", "en"])).unwrap();
        assert_eq!(a, Agent { lang: "en", turn_off: true, pipe: "p".into() });

        let args = FinishUninstall::args(r"C:\p", 42, "de", false);
        assert_eq!(args, ["finish-uninstall", "--dir", r"C:\p", "--wait", "42", "--lang", "de"]);
        let quiet = FinishUninstall::args(r"C:\p", 42, "de", true);
        assert_eq!(quiet, [&args[..], &["--quiet".to_string()]].concat());
        let want = FinishUninstall { lang: "de", dir: r"C:\p".into(), wait: 42, quiet: true };
        assert_eq!(FinishUninstall::parse(&quiet[1..]).unwrap(), want);

        assert!(FinishUninstall::parse(&strings(&["--wait", "-1"])).is_err());
        assert_eq!(Install::parse(&strings(&["x"])).unwrap_err(), format!("{PROGRAM} install: bad arguments [\"x\"]"));
        assert!(Uninstall::parse(&strings(&["--relay", "x"])).is_err());
        assert!(Agent::parse(&strings(&["-h"])).is_err());
        assert!(Agent::parse(&strings(&["--lang", "fr"])).unwrap_err().starts_with("--lang must be"));
    }

    #[test]
    fn positions() {
        for (s, x, y) in [("10,20", 10, 20), ("-1920,-5", -1920, -5), ("0,0", 0, 0)] {
            assert_eq!(position(s), Ok(Some(at(x, y))));
            assert_eq!(at(x, y).to_string(), s);
        }
        for s in ["a,b", "1", "1,", ",2", "1,2,3"] {
            assert!(position(s).is_err(), "{s}");
        }
    }

    #[test]
    fn relaunch_arguments() {
        for (orig, want) in [
            (
                &["--relay", "ws://x", "--started", "--at", "1,2"][..],
                &["--relay", "ws://x", "--started", "--at", "10,20"][..],
            ),
            (&[], &["--started", "--at", "10,20"]),
            (
                &["--lang", "de", "-at=3,4", "-started", "--no-lan"],
                &["--lang", "de", "--no-lan", "--started", "--at", "10,20"],
            ),
            (
                &["--at", "-5,-6", "--relay", "ws://y", "--started=true"],
                &["--relay", "ws://y", "--started", "--at", "10,20"],
            ),
        ] {
            assert_eq!(started_args(&strings(orig), at(10, 20)), want);
        }
        let args = install_wizard_args("wss://b", "wss://b", true, "de", at(1, -2));
        assert_eq!(args, ["install", "--wizard", "--lang", "de", "--at", "1,-2"]);
        let args = install_wizard_args("ws://other", "wss://b", false, "en", at(1, 2));
        assert_eq!(args[6..], ["--relay", "ws://other", "--no-lan"]);
        assert!(!Install::parse(&args[1..]).unwrap().lan);
        assert_eq!(uninstall_wizard_args("en", at(5, 6)), ["uninstall", "--wizard", "--lang", "en", "--at", "5,6"]);
    }
}
