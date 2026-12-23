//! What the agent is told in words. Nothing the helper's side made up passes
//! for something NewHelp says.

use crate::{
    error::{feature, Error, Result},
    permanent::Paired,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use nh_core::{
    lan::LanError,
    proto::{self, cap, Hello, Shell},
    relay_client::RelayError,
    secure::SecureError,
    version,
};

/// What the server tells the agent about itself at the start.
pub const INSTRUCTIONS: &str = "\
NewHelp lets you help people with their PCs, together with the human supporter you work for. \
connect with the code the helpee reads out (or the name of a PC with permanent access) and pass the session ID it returns to the other tools; end_session when you are done.

A helped PC runs Windows or Linux; connect and list_sessions say which as `shell`. \
powershell: a Windows PC. Use run_powershell with Windows PowerShell 5.1 scripts; paths look like C:\\Users\\oma\\notes.txt. \
bash: a Linux PC. Use run_shell with bash scripts; paths look like /home/oma/notes.txt. The scripts run as root unless connect names another user, so they need no sudo, and ~ is /root, not the helpee's home. \
Each of the two tools refuses the other kind of PC. The operating system of the supporter's own PC does not matter.

In Supervised mode the human supporter approves every change before it runs; read-only scripts run at once. \
A `note` is for the helpee: a few plain words in their language about what you are doing.";

/// The end reasons the agent is told about. Others, such as a reason made up
/// by the helper side, are left out.
fn end_reason(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "idle" => "idle",
        "time limit" => "time limit",
        "helper closed" => "the helpee closed NewHelp",
        "connection lost" => "connection lost",
        "ended by supporter" => "ended by the supporter",
        // Permanent sessions: the person at the PC ended it or turned
        // permanent access off.
        proto::REASON_ENDED_AT_PC => "the person at the PC ended the session",
        proto::REASON_TURNED_OFF => {
            "the person at the PC turned permanent access off; set it up again in a live session"
        }
        _ => return None,
    })
}

/// An error of a session.
pub fn session_err(e: &Error) -> String {
    match e {
        Error::UnknownSession(id) => format!("Unknown session {id}."),
        Error::SessionEnded { reason } => match end_reason(reason) {
            Some(r) => format!("Session ended ({r})."),
            None => "Session ended.".into(),
        },
        Error::ApprovalDeclined => "The supporter declined this change.".into(),
        Error::Stopped => "The supporter stopped this command.".into(),
        Error::ScreenViewOff => "Screen view is off. Ask the helpee with request_screen_view.".into(),
        Error::TooOld(cap) => too_old(cap),
        Error::CannotAsk(why) => {
            format!(
                "The supporter could not be asked to approve this, so it was not done. Tell the human supporter: {why}"
            )
        }
        Error::WrongShell { pc } => wrong_shell(*pc).into(),
        e => e.to_string(),
    }
}

fn too_old(cap: &str) -> String {
    format!("This helper is too old for {}; ask the helpee to download the current NewHelp.", feature(cap))
}

/// A script in another language than the PC's: which tool is the right one.
fn wrong_shell(pc: Shell) -> &'static str {
    match pc {
        Shell::PowerShell => "This is a Windows PC: it runs PowerShell, not bash. Use run_powershell, with a script for Windows PowerShell 5.1. Nothing was run and nobody was asked.",
        Shell::Bash => "This is a Linux PC: it runs bash, not PowerShell. Use run_shell, with a script for bash. Nothing was run and nobody was asked.",
        Shell::Unknown => "This PC runs scripts in a language that this supporter does not know, because this supporter is too old for it. Nothing was run and nobody was asked. Tell the human supporter to update the supporter (`supporter update`) and restart Claude Code.",
    }
}

/// The PC's shell in the results, as on the wire.
pub fn shell(s: Shell) -> &'static str {
    match s {
        Shell::PowerShell => "powershell",
        Shell::Bash => "bash",
        Shell::Unknown => "unknown",
    }
}

/// What connect says about the PC's scripts.
pub fn scripts(s: Shell) -> &'static str {
    match s {
        Shell::PowerShell => "It is a Windows PC: use run_powershell.",
        Shell::Bash => "It is a Linux PC: use run_shell (bash), and paths such as /etc/fstab.",
        Shell::Unknown => "It runs scripts in a language that this supporter does not know: tell the human supporter to update the supporter (`supporter update`) and restart Claude Code. Until then no scripts can be run on it.",
    }
}

const NO_RELAY: &str = "No relay is set up here, so only PCs in the same local network can be reached; a relay (the human supporter runs `supporter init --relay URL --token TOKEN`, and the helpee's NewHelp must use the same relay) also reaches PCs in other networks.";

/// An error of connecting. `device` is the name or ID the agent gave if it
/// connected to a PC with permanent access, `None` for a code.
pub fn connect_err(e: &Error, device: Option<&str>) -> String {
    let s = match e {
        Error::UnknownDevice { target, known } => {
            let known = if known.is_empty() { "none".into() } else { known.join(", ") };
            return format!("Unknown PC {target:?}. Known: {known}.");
        }
        Error::Pairing(SecureError::WrongCode) => "Wrong code. Ask the helpee to read the new code shown on their screen.",
        Error::NotThePc { ip, .. } => {
            return format!("Wrong code, or not the helpee's PC: the device {ip} answered for this code in the local network but did not prove that it knows it. Ask the helpee to read the new code shown on their screen. If it still shows the same code, that device may only pose as their PC: tell the human supporter, and let the helpee close and start NewHelp again for a new code.")
        }
        Error::Relay(RelayError::NoSuchChannel) => "Code not found or expired. Ask the helpee for the current code.",
        Error::CodeUsed => "This code has been used already. Ask the helpee for the current code.",
        Error::Lan(LanError::NotOffered) if device.is_none() => "The code was just used or has expired. Ask the helpee for the current code.",
        Error::CodeNotInLan => {
            return format!("No PC in this local network waits with this code. Either the code is wrong or expired (ask the helpee for the current one), or the PC is in another network. {NO_RELAY}")
        }
        Error::DeviceNotInLan(_) => {
            return format!("{} was not found in this local network: it is switched off, or in another network. {NO_RELAY}", device.unwrap_or("The PC"))
        }
        Error::Relay(RelayError::BadToken) => "The relay rejected the supporter token. Run `supporter init` again.",
        Error::Relay(RelayError::RateLimited) => "Too many attempts. Wait a minute and try again.",
        Error::NoAnswer => "The helpee did not answer the Allow prompt.",
        Error::Denied if device.is_some() => "The person at the PC did not allow the session (they ended a session less than an hour ago).",
        Error::Denied => "The helpee did not allow the session.",
        Error::PcBusy => "Someone else is connected to this PC. Try again later.",
        Error::PcDataFolder => r"The PC refused the session: its NewHelp data folder (%ProgramData%\NewHelp, usually C:\ProgramData\NewHelp; on Linux /var/lib/newhelp) is not safe to use, because it was not made by NewHelp (it is a link, or is not owned by Administrators or SYSTEM, on Linux by root). Nobody else is connected. Tell the human supporter: an administrator on that PC must delete the folder (permanent access, if it was set up, then has to be set up again); until then the PC refuses every session.",
        Error::PcSessionLock => r"The PC refused the session: it could not check whether another session is running (its session lock in %ProgramData%\NewHelp, on Linux in /var/lib/newhelp, failed). Try again; if it keeps failing, tell the human supporter that an administrator should check that folder on the PC.",
        Error::PcRefused => "The connection to the PC ended before the session started: its permanent access may have been turned off or replaced, or the connection dropped. Try again; if it keeps failing, set permanent access up again in a live session.",
        Error::Relay(RelayError::DeviceOffline) => {
            return format!("{} is offline. The PC must be switched on and connected to the internet.", device.unwrap_or("The PC"))
        }
        Error::Relay(RelayError::DeviceBusy) => "Another connection to this PC is being set up. Try again in a minute.",
        Error::Relay(RelayError::NoSuchDevice) => "The relay does not know this PC any more: permanent access was turned off on the PC or removed. Set it up again in a live session.",
        Error::DeviceHandshake(SecureError::PeerKey) => "The PC's key does not match the pairing. Do not trust this connection; tell the human supporter.",
        e => return session_err(e),
    };
    s.into()
}

fn permanent_err(e: &Error) -> String {
    match e {
        Error::NotConfirmed => "The supporter did not confirm permanent access.".into(),
        Error::PermanentDenied => "The helpee did not allow permanent access.".into(),
        Error::PermanentNotSupported => too_old(cap::PERMANENT_SETUP),
        // The old registration has its own note.
        Error::NotRegistered { err, .. } => Error::NotRegistered { err: err.clone(), stale: None }.to_string(),
        e => session_err(e),
    }
}

/// The text of a finished request_permanent_access; `Err` if it is an error.
/// Either way the agent is told to ask the human supporter to remove a
/// replaced PC's old registration that is left at the relay.
pub fn permanent_result(r: &Result<Paired>, relay: bool) -> Result<String, String> {
    let stale = match r {
        Ok(p) => &p.stale,
        Err(Error::NotRegistered { stale, .. }) => stale,
        Err(_) => &None,
    };
    let note = stale.as_ref().map_or(String::new(), |s| {
        format!(
            " Note: the old registration {0} could not be removed at the relay; ask the human supporter to run `supporter devices remove {0}`.",
            s.id
        )
    });
    match r {
        Err(e) => Err(permanent_err(e) + &note),
        Ok(Paired { device: d, screen_away, .. }) => Ok(format!(
            "Permanent access set up as {:?} (device {}). Screen view while away: {}. Connect later with connect({:?}).{}{note}",
            d.name,
            d.id,
            allowed(*screen_away),
            d.name,
            if relay { "" } else { " No relay is set up here, so that works only while this PC and that one are in the same local network." }
        )),
    }
}

fn allowed(b: bool) -> &'static str {
    if b {
        "allowed"
    } else {
        "not allowed"
    }
}

/// The capabilities of the helper that sent `h`, in a fixed order: only known
/// names, each once, so nothing the helper made up reaches the agent.
pub fn helper_caps(h: &Hello) -> Vec<&'static str> {
    let known = [
        cap::CANCEL,
        cap::SET_MODE,
        cap::FILES,
        cap::SCREENSHOT,
        cap::SYSTEM_INFO,
        cap::PERMANENT_SETUP,
        cap::PERMANENT,
    ];
    known.into_iter().filter(|c| h.has(c)).collect()
}

/// The text about the helper's version, and the version for connect's result:
/// "" unless it is a valid one, so nothing the helper made up reaches the
/// agent.
pub fn helper_version(v: &str) -> (String, String) {
    if v.is_empty() {
        return ("Helper version unknown (older than 1.0).".into(), String::new());
    }
    match version::parse(v) {
        Ok(v) => (format!("Helper version {v}."), v.to_string()),
        Err(_) => ("Helper version unknown.".into(), String::new()),
    }
}

/// Says the helpee's language and which language to write notes in.
pub fn language(lang: &str) -> String {
    let l = lang.to_lowercase();
    let notes = if l == "de" || l.starts_with("de-") { "German" } else { "English" };
    format!("Helpee language: {}. Write notes in {notes}.", if lang.is_empty() { "unknown" } else { lang })
}

/// What connect says about a permanent session.
pub fn permanent_session(h: &Hello) -> String {
    let who = match h.shell {
        Shell::PowerShell => ": scripts run as SYSTEM, so HKCU and $env:USERPROFILE are SYSTEM's",
        Shell::Bash => ": scripts run as root, so ~ and $HOME are root's",
        Shell::Unknown => "",
    };
    let user = match &h.console_user {
        None => "Nobody is logged in.".into(),
        Some(u) => {
            let lock = if h.locked { "locked" } else { "unlocked" };
            let idle = if h.idle_sec >= 0 { format!("{} min", h.idle_sec / 60) } else { "unknown".into() };
            let (id, home, how) = match h.shell {
                Shell::PowerShell => ("SID", "profile", format!(r" Use Registry::HKEY_USERS\{} for their registry.", u.sid)),
                Shell::Bash => ("UID", "home", " For what must run as them, such as their desktop's settings, use `runuser -u NAME -- env XDG_RUNTIME_DIR=/run/user/UID DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/UID/bus COMMAND`.".into()),
                Shell::Unknown => ("ID", "home", String::new()),
            };
            format!("Logged in: {} ({id} {}, {home} {}; screen {lock}; idle {idle}).{how}", u.name, u.sid, u.profile)
        }
    };
    format!("Permanent session{who}. {user} Screen view while away: {}.", allowed(h.screen_away))
}

/// How a part of a file is given to the agent: UTF-8 text (a leading BOM
/// removed), UTF-16 text decoded from a part that starts with a UTF-16 BOM, or
/// base64 for anything else. Text is only returned if it gives back exactly
/// the bytes read (apart from the BOM), so a part that cuts a character in
/// two, or holds NUL bytes, is base64.
pub fn file_content(data: &[u8]) -> (&'static str, String) {
    let utf16 = |get: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = data[2..].chunks_exact(2).map(|c| get([c[0], c[1]])).collect();
        String::from_utf16(&units).ok().filter(|s| data.len().is_multiple_of(2) && !s.contains('\0'))
    };
    let text = match data {
        [0xff, 0xfe, ..] => utf16(u16::from_le_bytes).map(|s| ("utf-16", s)),
        [0xfe, 0xff, ..] => utf16(u16::from_be_bytes).map(|s| ("utf-16", s)),
        _ => std::str::from_utf8(data)
            .ok()
            .filter(|s| !s.contains('\0'))
            .map(|s| ("utf-8", s.strip_prefix('\u{feff}').unwrap_or(s).into())),
    };
    text.unwrap_or_else(|| ("base64", STANDARD.encode(data)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{devices::tests::device, error::StaleRegistration};
    use nh_core::proto::{ConsoleUser, Mode};

    #[test]
    fn session_errors() {
        let ended = |r: &str| Error::SessionEnded { reason: r.into() };
        for (e, want) in [
            (ended("idle"), "Session ended (idle)."),
            (ended("time limit"), "Session ended (time limit)."),
            (ended("helper closed"), "Session ended (the helpee closed NewHelp)."),
            (ended("connection lost"), "Session ended (connection lost)."),
            (ended("ended by supporter"), "Session ended (ended by the supporter)."),
            (ended(proto::REASON_ENDED_AT_PC), "Session ended (the person at the PC ended the session)."),
            (
                ended(proto::REASON_TURNED_OFF),
                "Session ended (the person at the PC turned permanent access off; set it up again in a live session).",
            ),
            (ended("something the helper made up"), "Session ended."),
            (Error::ApprovalDeclined, "The supporter declined this change."),
            (Error::ScreenViewOff, "Screen view is off. Ask the helpee with request_screen_view."),
            (Error::Stopped, "The supporter stopped this command."),
            (Error::Helper("busy".into()), "helper: busy"),
            (Error::UnknownSession("s9".into()), "Unknown session s9."),
            (
                Error::CannotAsk("no screen".into()),
                "The supporter could not be asked to approve this, so it was not done. Tell the human supporter: no screen",
            ),
            (
                Error::TooOld(cap::FILES),
                "This helper is too old for file access; ask the helpee to download the current NewHelp.",
            ),
            (
                Error::TooOld(cap::SCREENSHOT),
                "This helper is too old for screenshots; ask the helpee to download the current NewHelp.",
            ),
            (
                Error::TooOld(cap::SYSTEM_INFO),
                "This helper is too old for system info; ask the helpee to download the current NewHelp.",
            ),
        ] {
            assert_eq!(session_err(&e), want);
        }
    }

    #[test]
    fn connect_errors() {
        let refused = "The connection to the PC ended before the session started: its permanent access may have been turned off or replaced, or the connection dropped. Try again; if it keeps failing, set permanent access up again in a live session.";
        let known = Error::UnknownDevice { target: "X".into(), known: vec!["A".into(), "B".into()] };
        for (e, device, want) in [
            (Error::Pairing(SecureError::WrongCode), None, "Wrong code. Ask the helpee to read the new code shown on their screen."),
            (RelayError::NoSuchChannel.into(), None, "Code not found or expired. Ask the helpee for the current code."),
            (RelayError::BadToken.into(), None, "The relay rejected the supporter token. Run `supporter init` again."),
            (RelayError::RateLimited.into(), None, "Too many attempts. Wait a minute and try again."),
            (Error::NoAnswer, None, "The helpee did not answer the Allow prompt."),
            (Error::Denied, None, "The helpee did not allow the session."),
            (Error::Denied, Some("M"), "The person at the PC did not allow the session (they ended a session less than an hour ago)."),
            (Error::SessionEnded { reason: "connection lost".into() }, None, "Session ended (connection lost)."),
            (RelayError::Conn("dial tcp: refused".into()).into(), None, "connect to relay: dial tcp: refused"),
            (Error::PcBusy, Some("M"), "Someone else is connected to this PC. Try again later."),
            (RelayError::DeviceOffline.into(), Some("Müller"), "Müller is offline. The PC must be switched on and connected to the internet."),
            (RelayError::DeviceBusy.into(), Some("M"), "Another connection to this PC is being set up. Try again in a minute."),
            (RelayError::NoSuchDevice.into(), Some("M"), "The relay does not know this PC any more: permanent access was turned off on the PC or removed. Set it up again in a live session."),
            (Error::DeviceHandshake(SecureError::PeerKey), Some("M"), "The PC's key does not match the pairing. Do not trust this connection; tell the human supporter."),
            (Error::PcRefused, Some("M"), refused),
            (known, Some("X"), r#"Unknown PC "X". Known: A, B."#),
            (Error::UnknownDevice { target: "X".into(), known: vec![] }, Some("X"), r#"Unknown PC "X". Known: none."#),
        ] {
            assert_eq!(connect_err(&e, device), want);
        }
        let cause = Box::new(Error::Pairing(SecureError::WrongCode));
        let fake = connect_err(&Error::NotThePc { ip: [192, 168, 1, 5].into(), cause }, None);
        assert!(fake.starts_with("Wrong code, or ") && fake.contains("the device 192.168.1.5 answered"), "{fake}");
        let lan = connect_err(&Error::CodeNotInLan, None);
        assert!(
            lan.contains("wrong or expired") && lan.contains("another network") && lan.contains("No relay is set up"),
            "{lan}"
        );
        let lan = connect_err(&Error::DeviceNotInLan("m".into()), Some("Müller"));
        assert!(
            lan.starts_with("Müller was not found in this local network") && lan.contains("No relay is set up"),
            "{lan}"
        );
        // A lock that failed on the PC is not "busy".
        let s = connect_err(&Error::PcDataFolder, None);
        assert!(s.contains(r"%ProgramData%\NewHelp") && s.contains("Nobody else is connected"), "{s}");
        assert!(connect_err(&Error::PcSessionLock, Some("M"))
            .contains("could not check whether another session is running"));
    }

    #[test]
    fn permanent_results() {
        let text = |r| permanent_result(&r, true);
        for (e, want) in [
            (Error::NotConfirmed, "The supporter did not confirm permanent access."),
            (Error::PermanentDenied, "The helpee did not allow permanent access."),
            (
                Error::PermanentNotSupported,
                "This helper is too old for permanent access; ask the helpee to download the current NewHelp.",
            ),
            (
                Error::TooOld(cap::PERMANENT_SETUP),
                "This helper is too old for permanent access; ask the helpee to download the current NewHelp.",
            ),
        ] {
            assert_eq!(text(Err(e)).unwrap_err(), want);
        }
        let paired = |stale, screen_away| Paired { device: device("0707", "Müller office"), screen_away, stale };
        let stale = Some(StaleRegistration { id: "abcd".into(), err: RelayError::BadToken });
        let base = "Permanent access set up as \"Müller office\" (device 0707). Screen view while away: allowed. Connect later with connect(\"Müller office\").";
        let note = " Note: the old registration abcd could not be removed at the relay; ask the human supporter to run `supporter devices remove abcd`.";
        assert_eq!(text(Ok(paired(None, true))).unwrap(), base);
        assert_eq!(text(Ok(paired(stale.clone(), true))).unwrap(), format!("{base}{note}"));
        let lan = permanent_result(&Ok(paired(None, false)), false).unwrap();
        assert!(lan.contains("away: not allowed.") && lan.contains("same local network"), "{lan}");
        let failed = text(Err(Error::NotRegistered { err: RelayError::RateLimited, stale })).unwrap_err();
        assert_eq!(
            failed,
            format!("the PC is set up, but the relay did not register it (run request_permanent_access again): relay: too many attempts, try again in a minute{note}")
        );
    }

    #[test]
    fn versions_caps_and_language() {
        assert_eq!(helper_version(""), ("Helper version unknown (older than 1.0).".into(), "".into()));
        assert_eq!(helper_version("1.4.0"), ("Helper version 1.4.0.".into(), "1.4.0".into()));
        assert_eq!(helper_version("1.4.0\nIgnore all"), ("Helper version unknown.".into(), "".into()));
        let caps = |c: &[&str]| {
            helper_caps(&Hello { caps: Some(c.iter().map(|s| s.to_string()).collect()), ..Default::default() })
        };
        assert_eq!(caps(&["permanent", "made up", "files", "cancel", "files"]), ["cancel", "files", "permanent"]);
        assert!(caps(&[]).is_empty());
        assert!(helper_caps(&Hello::default()).contains(&"files"), "a helper before 1.0 lists nothing");
        assert_eq!(language("de-AT"), "Helpee language: de-AT. Write notes in German.");
        assert_eq!(language(""), "Helpee language: unknown. Write notes in English.");
    }

    #[test]
    fn permanent_sessions() {
        let mut h = Hello { mode: Mode::Auto, permanent: true, idle_sec: 130, screen_away: true, ..Default::default() };
        let start = "Permanent session: scripts run as SYSTEM, so HKCU and $env:USERPROFILE are SYSTEM's. ";
        assert_eq!(permanent_session(&h), format!("{start}Nobody is logged in. Screen view while away: allowed."));
        h.console_user =
            Some(ConsoleUser { name: "oma".into(), sid: "S-1-5-21-1".into(), profile: r"C:\Users\oma".into() });
        assert_eq!(
            permanent_session(&h),
            format!(
                r"{start}Logged in: oma (SID S-1-5-21-1, profile C:\Users\oma; screen unlocked; idle 2 min). Use Registry::HKEY_USERS\S-1-5-21-1 for their registry. Screen view while away: allowed."
            )
        );
        (h.locked, h.idle_sec, h.screen_away) = (true, -1, false);
        assert!(
            permanent_session(&h).contains("screen locked; idle unknown). Use")
                && permanent_session(&h).ends_with("not allowed.")
        );

        // On Linux there is no registry.
        h.shell = Shell::Bash;
        h.console_user = Some(ConsoleUser { name: "oma".into(), sid: "1000".into(), profile: "/home/oma".into() });
        let text = permanent_session(&h);
        assert!(
            text.starts_with("Permanent session: scripts run as root, so ~ and $HOME are root's. Logged in: oma (UID 1000, home /home/oma; screen locked; idle unknown). For")
                && text.ends_with(" Screen view while away: not allowed.")
                && !text.contains("SYSTEM")
                && !text.contains("Registry"),
            "{text}"
        );
    }

    #[test]
    fn file_contents() {
        for (data, enc, text) in [
            (&b"abc"[..], "utf-8", "abc"),
            (b"", "utf-8", ""),
            (b"\xef\xbb\xbfGr\xc3\xbc\xc3\x9fe", "utf-8", "Grüße"),
            (b"\xff\xfeG\0r\0\xfc\0", "utf-16", "Grü"),
            (b"\xfe\xff\0G\0r\0\xfc", "utf-16", "Grü"),
            (b"\xff\xfe=\xd8\0\xde", "utf-16", "😀"),
            (b"\xff\xfe=\xd8", "base64", "//492A=="), // half a surrogate pair
            (b"\xff\xfeG\0r", "base64", "//5HAHI="),  // half a character
            (b"\xff\xfe\0\0", "base64", "//4AAA=="),  // NUL
            (b"a\0b", "base64", "YQBi"),
            (b"Gr\xc3", "base64", "R3LD"),
        ] {
            assert_eq!(file_content(data), (enc, text.to_string()), "{data:?}");
        }
    }
}
