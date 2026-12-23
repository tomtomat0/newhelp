//! Makes NewHelp's release key and signs and checks update manifests.
//! scripts\release-key.ps1 and the GitHub workflow "Release" use it:
//!
//! ```text
//! nhsign keygen --out DIR
//! nhsign keygen --pub FILE    (the secret key goes to stdout: pipe it on)
//! nhsign sign   --key FILE|--key-env NAME --exe FILE --version V [--product P] [--url /v1/update/helper.exe] --out FILE
//! nhsign verify --pub BASE64 --manifest FILE [--product P] [--exe FILE]
//! ```
//!
//! P is helper (the default), supporter, helper-linux or supporter-linux.

mod key_file;
#[cfg(test)]
mod tests;

use anyhow::{anyhow, bail, ensure, Context};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::SigningKey;
use nh_core::flags::{FlagError, Flags};
use nh_update::{
    manifest::{self, Manifest, HELPER, HELPER_LINUX, MAX_SIZE, SUPPORTER, SUPPORTER_LINUX},
    UpdateError,
};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
};
use zeroize::Zeroizing;

fn main() -> ExitCode {
    let args: Vec<String> = env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
    run(&args, &mut io::stdout(), &mut io::stderr()).into()
}

/// The exit code.
fn run(args: &[String], stdout: &mut dyn Write, stderr: &mut dyn Write) -> u8 {
    // There is nothing to do about a stderr that can't be written.
    let mut complain = |s: String| drop(writeln!(stderr, "{s}"));
    let Some((command, args)) = args.split_first() else {
        complain("usage: nhsign keygen|sign|verify [flags]".into());
        return 2;
    };
    let flags = Flags::new(format!("nhsign {command}"));
    let (flags, command): (_, Command) = match command.as_str() {
        "keygen" => (
            flags.string("out", "", "folder to write release.key and release.pub into").string(
                "pub",
                "",
                "write only the public key, to this file, and the secret key to stdout",
            ),
            keygen,
        ),
        "sign" => (
            product_flag(flags)
                .string("key", "", "release.key file")
                .string("key-env", "", "environment variable with the content of release.key, instead of --key")
                .string("exe", "", "the program to publish")
                .string("version", "", "its version, major.minor.patch")
                .string("url", "", "where it is downloaded from (default: where the relay serves the helper)")
                .string("out", "", "manifest.json to write"),
            sign,
        ),
        "verify" => (
            product_flag(flags)
                .string("pub", "", "release public key (base64)")
                .string("manifest", "", "manifest.json to check")
                .string("exe", "", "also check this file's size and SHA-256"),
            verify,
        ),
        _ => {
            complain(format!("nhsign: unknown command {command:?} (want keygen, sign or verify)"));
            return 2;
        }
    };
    let r = match flags.parse(args.iter().cloned()) {
        Ok(f) => command(&Get { extra: !f.args.is_empty(), value: &|name| f.get(name).to_string() }, stdout),
        Err(e) => {
            complain(flags.usage().trim_end().into());
            if e == FlagError::Help {
                return 2;
            }
            Err(e.into())
        }
    };
    if let Err(e) = r {
        complain(format!("nhsign: {e:#}"));
        return 1;
    }
    0
}

type Command = fn(&Get, &mut dyn Write) -> anyhow::Result<()>;

/// The flags given.
struct Get<'a> {
    value: &'a dyn Fn(&'static str) -> String,
    /// There are arguments that belong to no flag.
    extra: bool,
}

impl Get<'_> {
    /// The value of a flag, `None` if it was not given (or is empty).
    fn get(&self, name: &'static str) -> Option<String> {
        Some((self.value)(name)).filter(|v| !v.is_empty())
    }
}

/// `key` as a key file has it: base64 of the seed.
fn encode_seed(key: &SigningKey) -> Zeroizing<String> {
    Zeroizing::new(STANDARD.encode(Zeroizing::new(key.to_bytes())))
}

fn keygen(f: &Get, stdout: &mut dyn Write) -> anyhow::Result<()> {
    let (out, pub_out) = match (f.get("out"), f.get("pub")) {
        (Some(out), None) if !f.extra => (Some(out), None),
        (None, Some(p)) if !f.extra => (None, Some(p)),
        _ => bail!("keygen: need --out DIR or --pub FILE"),
    };
    let key = SigningKey::from_bytes(&Zeroizing::new(rand::random()));
    let public = STANDARD.encode(key.verifying_key().as_bytes());
    let write_public = |p: &Path| fs::write(p, format!("{public}\n")).with_context(|| format!("write {}", p.display()));
    if let Some(p) = pub_out {
        write_public(Path::new(&p))?;
        writeln!(stdout, "{}", *encode_seed(&key))?;
        return Ok(());
    }
    let dir = Path::new(out.as_deref().unwrap_or_default());
    let (key_path, pub_path) = (dir.join("release.key"), dir.join("release.pub"));
    let exists = || anyhow!("{} already exists: not overwriting a release key", key_path.display());
    match fs::symlink_metadata(&key_path) {
        Ok(_) => return Err(exists()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).context(key_path.display().to_string()),
    }
    make_dir(dir).with_context(|| format!("make {}", dir.display()))?;
    // The private key is written first and exclusively.
    let content = Zeroizing::new(format!("{}\n", *encode_seed(&key)));
    key_file::write(&key_path, content.as_bytes()).map_err(|e| match e.kind() {
        io::ErrorKind::AlreadyExists => exists(),
        _ => anyhow::Error::from(e).context(format!("write {}", key_path.display())),
    })?;
    write_public(&pub_path)?;
    writeln!(
        stdout,
        "Wrote {} (secret: keep it offline) and {}.\nPublic key: {public}",
        key_path.display(),
        pub_path.display()
    )?;
    Ok(())
}

/// Makes `dir` and its parents, for the owner only.
fn make_dir(dir: &Path) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(dir)
}

/// Reads the content of a release.key file: base64 of the seed and a newline.
fn parse_key(content: String) -> Option<SigningKey> {
    manifest::parse_private_key(Zeroizing::new(content).trim()).ok()
}

/// The SHA-256 (lowercase hex) and size of the file at `path`.
fn hash_file(path: &str) -> anyhow::Result<(String, u64)> {
    let f = fs::File::open(path).with_context(|| format!("open {path}"))?;
    let mut h = Sha256::new();
    let n = io::copy(&mut f.take(MAX_SIZE + 1), &mut h).with_context(|| format!("read {path}"))?;
    ensure!(n <= MAX_SIZE, "{path} is larger than {MAX_SIZE} bytes");
    Ok((hex::encode(h.finalize()), n))
}

fn product_flag(f: Flags) -> Flags {
    f.string("product", "helper", "the program: helper, supporter, helper-linux or supporter-linux")
}

fn product(f: &Get) -> anyhow::Result<&'static str> {
    match f.get("product").unwrap_or_default().as_str() {
        "helper" => Ok(HELPER),
        "supporter" => Ok(SUPPORTER),
        "helper-linux" => Ok(HELPER_LINUX),
        "supporter-linux" => Ok(SUPPORTER_LINUX),
        name => bail!("--product must be helper, supporter, helper-linux or supporter-linux, not {name:?}"),
    }
}

/// Where the relay serves `product`, for a manifest without --url.
fn on_relay(product: &str) -> anyhow::Result<String> {
    match product {
        HELPER_LINUX => Ok("/v1/update/helper-linux-amd64".into()),
        SUPPORTER_LINUX => bail!("sign: supporter-linux needs --url: the relay does not serve it"),
        _ => Ok("/v1/update/helper.exe".into()),
    }
}

fn sign(f: &Get, stdout: &mut dyn Write) -> anyhow::Result<()> {
    let (key_file, key_env) = (f.get("key"), f.get("key-env"));
    let (Some(exe), Some(version), Some(out), true, false) =
        (f.get("exe"), f.get("version"), f.get("out"), key_file.is_some() != key_env.is_some(), f.extra)
    else {
        bail!("sign: need --key or --key-env, --exe, --version and --out");
    };
    let product = product(f)?;
    let url = f.get("url").map_or_else(|| on_relay(product), Ok)?;
    // Neither error echoes the content.
    let key = if let Some(name) = key_env {
        parse_key(env::var(&name).unwrap_or_default()).ok_or_else(|| anyhow!("{name} has no release key"))?
    } else {
        let path = key_file.unwrap_or_default();
        let content = fs::read(&path).with_context(|| format!("open {path}"))?;
        String::from_utf8(content).ok().and_then(parse_key).ok_or_else(|| anyhow!("{path}: not a release key file"))?
    };
    let (sha256, size) = hash_file(&exe)?;
    let m = Manifest { product: product.into(), version, sha256, size, url };
    let b = manifest::sign(&m, &key)?;
    // Check our own output the way the program will.
    manifest::verify(&b, &key.verifying_key(), product).map_err(plain)?;
    fs::write(&out, b).with_context(|| format!("write {out}"))?;
    let name = Path::new(&exe).file_name().unwrap_or_default().display();
    writeln!(stdout, "Signed {name} version {} ({size} bytes, sha256 {}) -> {out}", m.version, m.sha256)?;
    Ok(())
}

fn plain(e: UpdateError) -> anyhow::Error {
    match e {
        UpdateError::Other(e) => e,
        e => e.into(),
    }
}

fn verify(f: &Get, stdout: &mut dyn Write) -> anyhow::Result<()> {
    let (Some(key), Some(path), false) = (f.get("pub"), f.get("manifest"), f.extra) else {
        bail!("verify: need --pub and --manifest");
    };
    let product = product(f)?;
    let key = manifest::parse_public_key(&key)?;
    let b = fs::read(&path).with_context(|| format!("open {path}"))?;
    let m = manifest::verify(&b, &key, product).map_err(plain)?;
    if let Some(exe) = f.get("exe") {
        let (sum, size) = hash_file(&exe)?;
        ensure!(size == m.size, "{exe} is {size} bytes, the manifest says {}", m.size);
        ensure!(sum == m.sha256, "{exe} has sha256 {sum}, the manifest says {}", m.sha256);
    }
    writeln!(stdout, "OK: {} version {}, {} bytes, sha256 {}, url {}", m.product, m.version, m.size, m.sha256, m.url)?;
    Ok(())
}
