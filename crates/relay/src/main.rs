//! Runs the NewHelp relay and manages its supporter accounts:
//!
//! ```text
//! relay adduser --db accounts.json --name Tom
//! relay serve --db accounts.json [--devices devices.json] [--updates DIR] --listen :8080 [--tls-cert f --tls-key f]
//! ```

use anyhow::{bail, ensure, Context};
use nh_core::flags::{FlagError, Flags};
use nh_relay::{listen, tls_config, Accounts, Devices, Options, Server};
use std::{path::Path, process::ExitCode, sync::Arc};

const USAGE: &str = "NewHelp relay

Usage:
  relay adduser --db accounts.json --name Tom
      Create a supporter account and print its token (shown only once).
  relay serve --db accounts.json --listen :8080 [--tls-cert cert.pem --tls-key key.pem]
      Run the relay. Accounts are read at start; restart after adduser.
      Permanent-access devices are kept in --devices (default: devices.json next to --db).
      --updates DIR serves DIR\\manifest.json and DIR\\helper.exe as the helper's signed update,
      and DIR\\manifest-linux.json and DIR\\helper-linux-amd64 as the one for Linux.
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    let Some((command, args)) = args.split_first() else {
        eprint!("{USAGE}");
        return 2.into();
    };
    let flags = match command.as_str() {
        "adduser" => Flags::new("adduser").string("db", "accounts.json", "accounts file").string(
            "name",
            "",
            "supporter account name",
        ),
        "serve" => Flags::new("serve")
            .string("db", "accounts.json", "accounts file")
            .string("listen", ":8080", "listen address")
            .string("devices", "", "devices file (default devices.json beside --db)")
            .string("updates", "", "folder with manifest.json and helper.exe (for Linux manifest-linux.json and helper-linux-amd64) to serve as the helper update")
            .string("tls-cert", "", "TLS certificate file (enables HTTPS with --tls-key)")
            .string("tls-key", "", "TLS key file"),
        "-h" | "--help" | "help" => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprint!("{USAGE}");
            return 2.into();
        }
    };
    let f = match flags.parse(args.iter().cloned()) {
        Ok(f) => f,
        Err(e) => {
            eprint!("{}", flags.usage());
            if e == FlagError::Help {
                return 2.into();
            }
            eprintln!("relay: {e}");
            return 1.into();
        }
    };
    let r = if command == "adduser" { add_user(f.get("db"), f.get("name")) } else { serve(|n| f.get(n)) };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("relay: {e:#}");
            1.into()
        }
    }
}

fn add_user(db: &str, name: &str) -> anyhow::Result<()> {
    ensure!(!name.is_empty(), "adduser: --name is required");
    println!("{}", Accounts::load(Path::new(db))?.add(name)?);
    Ok(())
}

fn serve<'a>(flag: impl Fn(&str) -> &'a str) -> anyhow::Result<()> {
    let db = Path::new(flag("db"));
    let tls = match (flag("tls-cert"), flag("tls-key")) {
        ("", "") => None,
        ("", _) | (_, "") => bail!("serve: --tls-cert and --tls-key must be given together"),
        (cert, key) => Some((Path::new(cert), Path::new(key))),
    };
    let updates = Some(flag("updates")).filter(|u| !u.is_empty());
    if let Some(u) = updates {
        ensure!(Path::new(u).is_dir(), "serve: --updates {u:?} is not an existing folder");
    }
    let accounts = Accounts::load(db)?;
    let devices = match flag("devices") {
        "" => Devices::load(&db.with_file_name("devices.json"))?,
        p => Devices::load(Path::new(p))?,
    };
    let tls = tls.map(|(cert, key)| tls_config(cert, key)).transpose()?;
    let opts = Options { devices: Some(Arc::new(devices)), updates_dir: updates.map(Into::into), ..Default::default() };
    let log = opts.log.clone();
    let server = Server::new(accounts, opts);
    let addr = flag("listen");
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(async {
        let l = listen(addr).with_context(|| format!("listen {addr}"))?;
        log(&format!("relay listening on {addr}{}", if tls.is_some() { " (TLS)" } else { "" }));
        server.serve(l, tls).await;
        Ok(())
    })
}
