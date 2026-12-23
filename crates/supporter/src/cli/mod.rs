//! The commands.

mod devices;
mod key;
mod repl;
mod update;

use anyhow::{bail, Context, Result};
use nh_core::{
    flags::{FlagError, Flags, Parsed},
    lan,
    proto::Shell,
    version, CancellationToken,
};
use std::{
    io::{BufRead, Write},
    process::ExitCode,
    sync::Arc,
    time::Duration,
};
use supporter::{
    config::{Config, Files},
    keys, mcp,
    ui::{self, DialogApprover},
    Client, Error, Manager, Options, Relay,
};

const USAGE: &str = "\
NewHelp supporter

PCs in the same local network are reached without any setup. For PCs in other
networks, set up a relay with `supporter init`.

Usage:
  supporter mcp [--no-window] [--no-update] [--no-lan]
      Run the MCP server on stdin/stdout (for Claude Code:
      claude mcp add newhelp -- supporter mcp). When a session connects,
      a window shows what the AI agent does, live, with buttons to stop the
      current command, require approval (Supervised) or end the session;
      --no-window leaves it out. It also looks for a new version of this
      program and installs it for the next start, unless --no-update is
      given. --no-lan connects through the relay only.
  supporter shell CODE|NAME [--no-lan]
      Connect with the helpee's code, or by the name or ID of a PC with
      permanent access, and run PowerShell (Windows) or bash (Linux)
      interactively.
  supporter nearby
      List the PCs in the local network that wait with a code.
  supporter init [--relay URL --token TOKEN] [--name NAME]
      Save the relay address and your account token, and the name PCs in
      the local network show for you (your user name if not set); what is not
      given stays as it is. Create your supporter key if you have none, and
      show its fingerprint.
  supporter devices [--no-lan]
      List the PCs with permanent access: name, online or offline, ID.
  supporter devices remove NAME|ID
      Remove permanent access to a PC (asks first). The PC keeps NewHelp
      installed, but you can no longer connect. Only you can do this; the
      AI agent has no tool for it.
  supporter key export FILE
      Write your supporter key and paired PCs to FILE, encrypted with a
      passphrase (at least 10 characters), to move to another PC. Does not
      overwrite FILE.
  supporter key import FILE [--force]
      Read such a file. A different key already here is replaced only with
      --force.
  supporter update
      Look for a new version of this program now and install it.
  supporter version
      Print the version.
";

/// Where a command reads what the user types and writes what it says.
struct Io<'a> {
    input: &'a mut dyn BufRead,
    out: &'a mut dyn Write,
    /// `input` is the program's own stdin, which may be a console.
    stdin: bool,
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let rt = match tokio::runtime::Runtime::new() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("supporter: {e}");
            return ExitCode::FAILURE;
        }
    };
    let code = rt.block_on(run(&args));
    // A thread may still wait for input.
    rt.shutdown_background();
    code
}

async fn run(args: &[String]) -> ExitCode {
    let Some((cmd, args)) = args.split_first() else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    let files = Files::default();
    let out = &mut std::io::stdout();
    let r = match cmd.as_str() {
        // These two read stdin on a thread of their own.
        "mcp" => run_mcp(&files, args).await,
        "shell" => shell(&files, args).await,
        "devices" => {
            devices::run(&files, args, &mut Io { input: &mut std::io::stdin().lock(), out, stdin: true }).await
        }
        "key" => key::run(&files, args, &mut Io { input: &mut std::io::stdin().lock(), out, stdin: true }),
        "init" => init(&files, args, out),
        "nearby" => nearby(args, out).await,
        "update" => update::run(args, out).await,
        "version" => writeln!(out, "{}", version::VERSION).map_err(Into::into),
        "-h" | "--help" | "help" => write!(out, "{USAGE}").map_err(Into::into),
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if matches!(e.downcast_ref(), Some(FlagError::Help)) => {
            eprint!("{USAGE}");
            ExitCode::from(2)
        }
        Err(e) => {
            eprintln!("supporter: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Reads flags of a command that takes nothing else.
fn only_flags(flags: Flags, args: &[String], usage: &str) -> Result<Parsed> {
    let p = flags.parse(args)?;
    if !p.args.is_empty() {
        bail!("usage: {usage}");
    }
    Ok(p)
}

fn init(files: &Files, args: &[String], out: &mut dyn Write) -> Result<()> {
    let flags = Flags::new("init").string("relay", "", "relay URL").string("token", "", "account token").string(
        "name",
        "",
        "your name",
    );
    let p = only_flags(flags, args, "supporter init [--relay URL --token TOKEN] [--name NAME]")?;
    let (relay, token, name) = (p.get("relay"), p.get("token"), p.get("name"));
    if relay.is_empty() != token.is_empty() {
        bail!("init: --relay and --token are only of use together");
    }
    let mut c = match Config::load(files) {
        Ok(c) => c,
        // Unreadable, but everything in it is given again.
        Err(_) if !relay.is_empty() => Config::default(),
        Err(e) => return Err(e.into()),
    };
    if !relay.is_empty() {
        (c.relay_url, c.token) = (relay.into(), token.into());
    }
    if !name.is_empty() {
        c.name = name.into();
    }
    c.save(files)?;
    writeln!(out, "Saved {}", files.config().display())?;
    if c.relay_url.is_empty() {
        writeln!(out, "No relay is set up: PCs in the same local network can be reached.")?;
    }
    let key = keys::load_or_create(files).context("supporter key")?;
    writeln!(out, "Supporter key fingerprint: {}", keys::fingerprint(&key.verifying_key()))?;
    Ok(())
}

/// Reads the config, opens the audit log and checks that the key and the
/// device list can be used. The key is made if there is none.
fn manager(files: &Files, lan: bool) -> Result<Arc<Manager>> {
    let c = Config::load(files)?;
    let audit = files.open_audit().with_context(|| format!("open {}", files.audit().display()))?;
    keys::load_or_create(files).context("supporter key")?;
    supporter::devices::DeviceList::new(files).list()?;
    let name = c.display_name();
    Ok(Manager::new(Client::new(Options {
        relay: Some(Relay { url: c.relay_url, token: c.token }),
        lan_port: lan.then(lan::port),
        name,
        approver: Some(Arc::new(DialogApprover)),
        audit: Some(Box::new(audit)),
        files: files.clone(),
    })))
}

/// Takes `--no-lan` out of `args`, wherever it is.
fn take_no_lan(args: &[String]) -> (Vec<&str>, bool) {
    let is = |a: &str| a == "--no-lan" || a == "-no-lan";
    (args.iter().map(String::as_str).filter(|a| !is(a)).collect(), args.iter().any(|a| is(a)))
}

/// Ctrl-C cancels it.
fn interrupted() -> CancellationToken {
    let t = CancellationToken::new();
    let stop = t.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            stop.cancel();
        }
    });
    t
}

async fn run_mcp(files: &Files, args: &[String]) -> Result<()> {
    let flags = Flags::new("mcp")
        .boolean("no-window", "do not show the live feed window")
        .boolean("no-update", "do not look for a new version of this program")
        .boolean("no-lan", "do not look for PCs in the local network");
    let p = only_flags(flags, args, "supporter mcp [--no-window] [--no-update] [--no-lan]")?;
    let m = manager(files, !p.is_set("no-lan"))?;
    let stop = interrupted();
    let close = stop.child_token();
    if !p.is_set("no-update") {
        update::in_background(close.clone());
    }
    // The window is the human's: the agent has no tool for what its buttons
    // do. It goes when the MCP server stops.
    let window = (!p.is_set("no-window")).then(|| {
        let (m, close) = (m.clone(), close.clone());
        tokio::spawn(async move {
            if let Err(e) = ui::run_feed_window(m, close).await {
                eprintln!("supporter: feed window: {e:#}");
            }
        })
    });
    let r = mcp::run_stdio(m.clone(), stop).await;
    close.cancel();
    if let Some(w) = window {
        let _ = w.await;
    }
    end_all(&m).await;
    Ok(r?)
}

async fn end_all(m: &Manager) {
    let _ = tokio::time::timeout(Duration::from_secs(10), m.end_all()).await;
}

async fn shell(files: &Files, args: &[String]) -> Result<()> {
    let (args, no_lan) = take_no_lan(args);
    let [target] = args[..] else { bail!("usage: supporter shell CODE|NAME [--no-lan]") };
    let m = manager(files, !no_lan)?;
    println!("Connecting (the helpee must allow it in the helper window)...");
    // Ctrl-C while connecting abandons the attempt, later the script.
    let (interrupts, mut interrupted) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() {
            let _ = interrupts.try_send(());
        }
    });
    let cancel = CancellationToken::new();
    let connect = m.connect(&cancel, target);
    tokio::pin!(connect);
    let r = tokio::select! {
        r = &mut connect => r,
        _ = interrupted.recv() => {
            cancel.cancel();
            connect.await
        }
    };
    let (id, h) = r?;
    let s = m.get(&id)?;
    println!("Connected to {} (user {}) in {} mode.", h.computer, h.user, h.mode);
    if let Some(w) = s.warning() {
        println!("{w}");
    }
    if h.shell == Shell::Unknown {
        end_all(&m).await;
        return Err(Error::WrongShell { pc: h.shell }.into());
    }
    let r = repl::repl(repl::lines(std::io::stdin()), &mut std::io::stdout(), &s, interrupted).await;
    end_all(&m).await;
    Ok(r?)
}

async fn nearby(args: &[String], out: &mut dyn Write) -> Result<()> {
    if !args.is_empty() {
        bail!("usage: supporter nearby");
    }
    let m = Manager::new(Client::new(Options { lan_port: Some(lan::port()), ..Default::default() }));
    let found = m.nearby(&CancellationToken::new()).await?;
    if found.is_empty() {
        writeln!(out, "No PC in this local network waits with a code.")?;
        return Ok(());
    }
    for n in found {
        writeln!(out, "{}  code starts with {}", supporter::approval::one_line(&n.computer), n.channel)?;
    }
    writeln!(out, "Connect with the whole code, which the helpee reads out: supporter shell CODE")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn init_saves_the_config_and_creates_the_key() {
        let t = tempfile::tempdir().unwrap();
        let files = Files::in_dir(t.path());
        let run = |a: &str| {
            let mut out = vec![];
            init(&files, &args(a), &mut out).map(|_| String::from_utf8(out).unwrap())
        };
        // Nothing needs to be set up.
        let out = run("").unwrap();
        assert!(out.contains("No relay is set up") && out.contains("Supporter key fingerprint: "), "{out}");
        let out = run("--relay https://r.example -token=t").unwrap();
        assert!(out.contains(&format!("Saved {}\n", files.config().display())) && !out.contains("No relay"), "{out}");
        let key = std::fs::read(files.key()).unwrap();
        run("--name Tom").unwrap();
        let c = Config::load(&files).unwrap();
        assert_eq!((c.relay_url.as_str(), c.token.as_str(), c.name.as_str()), ("https://r.example", "t", "Tom"));
        assert_eq!(std::fs::read(files.key()).unwrap(), key);
        assert!(run("--relay https://x").unwrap_err().to_string().contains("together"));
        assert!(run("--token x").is_err() && run("rest").is_err() && run("--nope").is_err());
        std::fs::write(files.config(), "{nope").unwrap();
        assert!(run("").is_err() && manager(&files, false).is_err());
        run("--relay https://r.example --token t").unwrap();
        assert!(manager(&files, false).unwrap().has_relay());
    }

    #[test]
    fn no_lan_goes_anywhere() {
        assert_eq!(take_no_lan(&args("remove --no-lan x")), (vec!["remove", "x"], true));
        assert_eq!(take_no_lan(&args("remove x")), (vec!["remove", "x"], false));
    }
}
