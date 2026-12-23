//! Where the desktop and the user's configuration are, on Linux: in environment
//! variables. Whoever starts the MCP server may leave them out, so they are taken
//! from the programs it was started by.

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    path::Path,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
};

/// The X display, the Wayland one, and what lets this user in there. They
/// belong together.
const DISPLAY: &str = "DISPLAY";
const WAYLAND: &str = "WAYLAND_DISPLAY";
const XAUTHORITY: &str = "XAUTHORITY";
const DBUS: &str = "DBUS_SESSION_BUS_ADDRESS";

/// The folder of the user's configuration, if it is not the usual one: without it
/// the supporter would have another key there, no relay and no paired PCs.
const CONFIG: &str = "XDG_CONFIG_HOME";

/// How far up the programs are looked at.
const MAX_ANCESTORS: usize = 64;

type Env = HashMap<OsString, OsString>;

/// Sets what is missing of the variables, as the nearest program above this one
/// that runs as the same user has them. First thing in `main`: no other thread
/// may read the environment meanwhile.
pub fn adopt() {
    let own: Env = std::env::vars_os().collect();
    for (name, value) in missing(&own, ancestors()) {
        std::env::set_var(name, value);
    }
}

fn get<'a>(env: &'a Env, name: &str) -> Option<&'a OsString> {
    env.get(OsStr::new(name)).filter(|v| !v.is_empty())
}

/// The configuration folder; only a full path counts, as its specification says.
fn config(env: &Env) -> Option<&OsString> {
    get(env, CONFIG).filter(|v| Path::new(v).is_absolute())
}

/// What `own` lacks and the first of `above` that has it.
fn missing(own: &Env, above: impl Iterator<Item = Env>) -> Vec<(&'static str, OsString)> {
    let mut found = vec![];
    let has_display = |e: &Env| get(e, DISPLAY).is_some() || get(e, WAYLAND).is_some();
    let mut need_display = !has_display(own);
    // Without it X looks in the home folder, which many desktops do not use.
    let mut need_authority = !need_display && get(own, DISPLAY).is_some() && get(own, XAUTHORITY).is_none();
    let mut need_dbus = get(own, DBUS).is_none();
    let mut need_config = config(own).is_none();
    for env in above {
        let mut take = |names: &[&'static str]| {
            found.extend(names.iter().filter_map(|n| get(&env, n).map(|v| (*n, v.clone()))));
        };
        if need_display && has_display(&env) {
            take(&[DISPLAY, WAYLAND, XAUTHORITY]);
            need_display = false;
        }
        // Only the one for the same display.
        if need_authority && get(&env, DISPLAY) == get(own, DISPLAY) && get(&env, XAUTHORITY).is_some() {
            take(&[XAUTHORITY]);
            need_authority = false;
        }
        if need_dbus && get(&env, DBUS).is_some() {
            take(&[DBUS]);
            need_dbus = false;
        }
        if need_config && config(&env).is_some() {
            take(&[CONFIG]);
            need_config = false;
        }
        if !(need_display || need_authority || need_dbus || need_config) {
            break;
        }
    }
    found
}

/// The environments of the programs above this one that run as the same user,
/// the nearest first.
fn ancestors() -> impl Iterator<Item = Env> {
    let user = rustix::process::geteuid().as_raw();
    let pids = std::iter::successors(parent("self"), |pid| parent(&pid.to_string()));
    pids.take(MAX_ANCESTORS).filter_map(move |pid| {
        let dir = format!("/proc/{pid}");
        if std::fs::metadata(&dir).ok()?.uid() != user {
            return None;
        }
        Some(parse_env(&std::fs::read(format!("{dir}/environ")).ok()?))
    })
}

/// The process that `pid` was started by.
fn parent(pid: &str) -> Option<u32> {
    let stat = std::fs::read(format!("/proc/{pid}/stat")).ok()?;
    parse_parent(&String::from_utf8_lossy(&stat)).filter(|pid| *pid > 0)
}

/// The fourth field of a stat file. The second, the program's name in brackets,
/// may hold anything.
fn parse_parent(stat: &str) -> Option<u32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

fn parse_env(b: &[u8]) -> Env {
    let var = |v: &[u8]| {
        let i = v.iter().position(|b| *b == b'=')?;
        Some((OsStr::from_bytes(&v[..i]).to_owned(), OsString::from_vec(v[i + 1..].into())))
    };
    b.split(|b| *b == 0).filter_map(var).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(s: &str) -> Env {
        parse_env(s.replace(' ', "\0").as_bytes())
    }

    fn found(own: &str, above: &[&str]) -> String {
        let all = missing(&env(own), above.iter().map(|s| env(s)));
        all.iter().map(|(n, v)| format!("{n}={}", v.to_string_lossy())).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn what_is_missing_comes_from_the_nearest_program() {
        for (own, above, want) in [
            // Whatever belongs together comes from one program.
            (
                "HOME=/h",
                &["A=1", "DISPLAY=:1 XAUTHORITY=/a", "DISPLAY=:2 WAYLAND_DISPLAY=w DBUS_SESSION_BUS_ADDRESS=d"][..],
                "DISPLAY=:1 XAUTHORITY=/a DBUS_SESSION_BUS_ADDRESS=d",
            ),
            ("DISPLAY=", &["WAYLAND_DISPLAY=w PATH=/p"], "WAYLAND_DISPLAY=w"),
            // What is here stays.
            ("DISPLAY=:1", &["DISPLAY=:2 XAUTHORITY=/b", "DISPLAY=:1 XAUTHORITY=/a"], "XAUTHORITY=/a"),
            ("DISPLAY=:1 XAUTHORITY=/x DBUS_SESSION_BUS_ADDRESS=d", &["DISPLAY=:2 XAUTHORITY=/b"], ""),
            ("WAYLAND_DISPLAY=w", &["DISPLAY=:2 XAUTHORITY=/b"], ""),
            ("", &[], ""),
            // Another folder for the configuration, by itself and only a full path.
            (
                "DISPLAY=:1 XAUTHORITY=/x DBUS_SESSION_BUS_ADDRESS=d",
                &["XDG_CONFIG_HOME=cfg", "XDG_CONFIG_HOME=/cfg DISPLAY=:2", "XDG_CONFIG_HOME=/other"],
                "XDG_CONFIG_HOME=/cfg",
            ),
            ("XDG_CONFIG_HOME=", &["DISPLAY=:1 DBUS_SESSION_BUS_ADDRESS=d", "XDG_CONFIG_HOME=/cfg"],
                "DISPLAY=:1 DBUS_SESSION_BUS_ADDRESS=d XDG_CONFIG_HOME=/cfg"),
            ("XDG_CONFIG_HOME=/own", &["XDG_CONFIG_HOME=/cfg DISPLAY=:1"], "DISPLAY=:1"),
        ] {
            assert_eq!(found(own, above), want, "{own:?} {above:?}");
        }
    }

    #[test]
    fn processes() {
        assert_eq!(parse_parent("12 (a) S 7 (b)) R 42 12 12"), Some(42));
        assert_eq!(parse_parent("12 (a"), None);
        assert_eq!(parent("self"), Some(std::os::unix::process::parent_id()));
        assert_eq!(parent("1"), None);
        assert!(ancestors().next().is_some_and(|e| get(&e, "PATH").is_some()));
        let e = parse_env(b"A=1=2\0junk\0B=\0");
        assert_eq!((e.len(), get(&e, "A"), get(&e, "B")), (2, Some(&"1=2".into()), None));
    }
}
