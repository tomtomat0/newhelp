//! Deciding whether a bash script only reads. Such a script runs without
//! anybody's approval, with root's rights, so this errs on the other side:
//! what is not known to only read, down to the single option of a single
//! command, may change something.
//!
//! [`parse`] understands a small part of bash's language. This module follows
//! what the variables of a script can hold, so that each argument of a command
//! is known, or known to be unknown. [`commands`] has the commands and options
//! that only read, [`paths`] the files that may be read.
//!
//! It relies on how `BashExecutor` runs scripts: in /, with a fixed PATH and an
//! environment without anything of the user's, without start-up files, and
//! with nothing on stdin.

#[cfg(test)]
mod cases;
mod commands;
mod parse;
mod paths;
mod programs;

use super::{Classifier, Verdict};
use anyhow::Context;
use async_trait::async_trait;
use nh_core::CancellationToken;
use parse::{is_name, Body, Command, List, Part, Pipeline, Redirection, Result, Word};
#[cfg(not(windows))]
pub(crate) use paths::{is_secret_file as is_secret, only_facts};
use std::collections::{HashMap, HashSet};

/// Reads bash scripts, without running anything, and accepts only an allowlist
/// of commands and constructs that read.
#[derive(Default)]
pub struct BashClassifier(());

impl BashClassifier {
    pub fn new() -> BashClassifier {
        BashClassifier::default()
    }
}

#[async_trait]
impl Classifier for BashClassifier {
    async fn read_only(&self, _: &CancellationToken, script: &str) -> anyhow::Result<Verdict> {
        let script = script.to_string();
        // It looks at files, which may take its time.
        let checked = tokio::task::spawn_blocking(move || check(&script)).await.context("classify")?;
        Ok(match checked {
            Ok(()) => Verdict::ReadOnly,
            Err(reason) => Verdict::Changes(reason),
        })
    }
}

/// Whether `script` only reads; the error says what may be more than that.
pub(crate) fn check(script: &str) -> Result<()> {
    let list = parse::parse(script)?;
    Checker::default().list(&list, &mut Vars::default())
}

/// The most commands that are looked at; a loop's count again for each value.
const MAX_STEPS: usize = 5000;
/// How many values of a loop are looked at one by one.
const MAX_VALUES: usize = 40;

/// A part of a string.
#[derive(Clone, Debug, PartialEq)]
enum Piece {
    Known(String),
    /// Something without a slash, such as a file's name; `spaces`: it may
    /// contain blanks, and characters that are special in patterns.
    Name {
        spaces: bool,
    },
    Any,
}

/// What a string can be.
#[derive(Clone, Debug, Default, PartialEq)]
struct Text(Vec<Piece>);

impl Text {
    fn known(s: &str) -> Text {
        let mut t = Text::default();
        t.push(Piece::Known(s.into()));
        t
    }

    fn any() -> Text {
        Text(vec![Piece::Any])
    }

    fn push(&mut self, piece: Piece) {
        match (self.0.last_mut(), piece) {
            (_, Piece::Known(s)) if s.is_empty() => {}
            (Some(Piece::Known(before)), Piece::Known(s)) => before.push_str(&s),
            (_, piece) => self.0.push(piece),
        }
    }

    /// The string, if it is known.
    fn get(&self) -> Option<&str> {
        match &self.0[..] {
            [] => Some(""),
            [Piece::Known(s)] => Some(s),
            _ => None,
        }
    }

    /// What is known of its start.
    fn start(&self) -> &str {
        match self.0.first() {
            Some(Piece::Known(s)) => s,
            _ => "",
        }
    }

    /// Whether nothing is known about its start.
    fn starts_unknown(&self) -> bool {
        !matches!(self.0.first(), None | Some(Piece::Known(_)))
    }

    /// As a path in which `*` stands for a part of a name; `None` if there may
    /// be a slash in what is not known.
    fn path(&self) -> Option<String> {
        let part = |p: &Piece| match p {
            Piece::Known(s) => Some(s.clone()),
            Piece::Name { .. } => Some("*".into()),
            Piece::Any => None,
        };
        self.0.iter().map(part).collect()
    }
}

/// An argument; `many`: there may be any number of such in its place.
#[derive(Clone, Debug, PartialEq)]
struct Arg {
    text: Text,
    many: bool,
}

/// What the variables a script has assigned can hold.
#[derive(Clone, Default)]
struct Vars(HashMap<String, Text>);

impl Vars {
    fn get(&self, name: &str) -> Option<Text> {
        /// Those bash or the executor sets.
        const SET: &[&str] = &[
            "?",
            "$",
            "#",
            "BASH_VERSION",
            "EUID",
            "HOSTNAME",
            "HOSTTYPE",
            "LANG",
            "LINENO",
            "LOGNAME",
            "MACHTYPE",
            "OSTYPE",
            "PATH",
            "RANDOM",
            "SECONDS",
            "SHELL",
            "UID",
            "USER",
        ];
        match name {
            "HOME" => Some(Text::known(HOME)),
            "PWD" => Some(Text::known("/")),
            _ if SET.contains(&name) => Some(Text::any()),
            _ => self.0.get(name).cloned(),
        }
    }

    /// Nothing is known any more about what these hold.
    fn forget(&mut self, names: impl IntoIterator<Item = String>) {
        self.0.extend(names.into_iter().map(|n| (n, Text::any())));
    }
}

/// The home folder of the account that scripts normally run as.
const HOME: &str = "/root";

/// Whether a script may assign to this variable: it only is a variable,
/// nothing that bash or another program reads.
fn assignable(name: &str) -> bool {
    // Those in the environment, which programs would see, and bash's own.
    const NOT: &[&str] = &[
        "HOME",
        "USER",
        "LOGNAME",
        "SHELL",
        "TERM",
        "PWD",
        "OLDPWD",
        "SHLVL",
        "PATH",
        "IFS",
        "ENV",
        "CDPATH",
        "TMOUT",
        "TMPDIR",
        "TIMEFORMAT",
        "POSIXLY_CORRECT",
        "IGNOREEOF",
        "GLOBIGNORE",
        "EXECIGNORE",
        "FIGNORE",
        "FCEDIT",
        "FUNCNEST",
        "FUNCNAME",
        "HOSTFILE",
        "HOSTNAME",
        "HOSTTYPE",
        "INPUTRC",
        "INSIDE_EMACS",
        "EMACS",
        "COLUMNS",
        "LINES",
        "LINENO",
        "RANDOM",
        "SRANDOM",
        "SECONDS",
        "DIRSTACK",
        "GROUPS",
        "UID",
        "EUID",
        "PPID",
        "PIPESTATUS",
        "MACHTYPE",
        "OSTYPE",
        "MAPFILE",
        "SHELLOPTS",
        "COPROC",
        "CHILD_MAX",
        "GCONV_PATH",
        "LOCPATH",
        "NLSPATH",
        "LANG",
        "LANGUAGE",
        "TZ",
        "TZDIR",
        "PAGER",
        "EDITOR",
        "VISUAL",
        "BROWSER",
    ];
    const NOT_STARTING: &[&str] = &[
        "BASH",
        "COMP_",
        "COMPREPLY",
        "EPOCH",
        "HIST",
        "LC_",
        "LD_",
        "MAIL",
        "OPT",
        "PROMPT",
        "PS",
        "READLINE",
        "MALLOC",
        "GLIBC",
        "SYSTEMD",
        "XDG_",
        "DBUS",
    ];
    is_name(name)
        && (name.contains(|c: char| c.is_ascii_lowercase())
            || !NOT.contains(&name) && !NOT_STARTING.iter().any(|s| name.starts_with(s)))
        && !["histchars", "auto_resume", "ignoreeof"].contains(&name)
        && !name.starts_with('_')
}

/// Whether `value` is a locale in which every byte below 0x80 is itself, so
/// that bash goes on reading the script as it is read here.
fn is_locale(value: &str) -> bool {
    let plain = value.chars().all(|c| c.is_ascii_alphanumeric() || "_.@-".contains(c));
    matches!(value, "C" | "POSIX") || plain && (value.ends_with(".UTF-8") || value.ends_with(".utf8"))
}

/// Folders whose names the kernel gives, without blanks in them.
const PLAIN_NAMES: &[&str] = &[
    "/proc/",
    "/sys/block/",
    "/sys/class/block/",
    "/sys/class/drm/",
    "/sys/class/hwmon/",
    "/sys/class/net/",
    "/sys/class/nvme/",
    "/sys/class/power_supply/",
    "/sys/class/thermal/",
    "/sys/devices/system/cpu/",
];

#[derive(Default)]
struct Checker {
    steps: usize,
    /// For a test: every command is fine, and they are noted here.
    #[cfg(test)]
    commands: Option<Vec<Vec<Arg>>>,
}

impl Checker {
    fn list(&mut self, list: &List, vars: &mut Vars) -> Result<()> {
        for joined in &list.0 {
            for (i, pipeline) in joined.iter().enumerate() {
                self.pipeline(pipeline, vars)?;
                if i > 0 {
                    // It may not have run.
                    vars.forget(assigned_in(pipeline));
                }
            }
        }
        Ok(())
    }

    fn pipeline(&mut self, pipeline: &Pipeline, vars: &mut Vars) -> Result<()> {
        match &pipeline[..] {
            [command] => self.command(command, vars, false),
            // Each runs in a copy of the shell.
            _ => pipeline.iter().enumerate().try_for_each(|(i, c)| self.command(c, &mut vars.clone(), i > 0)),
        }
    }

    /// `piped`: another command's output is its stdin.
    fn command(&mut self, command: &Command, vars: &mut Vars, piped: bool) -> Result<()> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return Err("the script is too long to be checked".into());
        }
        let mut piped = piped;
        for r in &command.redirections {
            if let Redirection::In(file) = r {
                commands::check_file(&self.one(file, vars)?)?;
                piped = true;
            }
        }
        self.body(command, vars, piped)?;
        if !command.redirections.is_empty() {
            // Where a file can't be opened, bash leaves the command out.
            vars.forget(assigned_by(command));
        }
        Ok(())
    }

    fn body(&mut self, command: &Command, vars: &mut Vars, piped: bool) -> Result<()> {
        match &command.body {
            Body::Simple { assignments, words } if words.is_empty() => {
                for (name, value) in assignments {
                    let value = self.one(value, vars)?;
                    match name.starts_with("LC_") || name.starts_with("LANG") {
                        true => commands::check_locale(name, &value)?,
                        false if assignable(name) => {
                            vars.0.insert(name.clone(), value);
                        }
                        false => return Err(format!("setting ${name} is not known to be read-only")),
                    }
                }
                Ok(())
            }
            Body::Simple { assignments, words } => {
                literal_name(words)?;
                let mut env = Vec::new();
                for (name, value) in assignments {
                    env.push((&**name, self.one(value, vars)?));
                }
                let test = words[0].parts == [Part::Text("[[".into())];
                let mut args = Vec::new();
                for w in words {
                    // Nothing in [[ ]] is split, nor replaced by files' names.
                    match test {
                        true => args.push(Arg { text: self.one(w, vars)?, many: false }),
                        false => args.extend(self.expand(w, vars)?),
                    }
                }
                #[cfg(test)]
                if let Some(commands) = &mut self.commands {
                    commands.push(args);
                    vars.forget(read_into(words));
                    return Ok(());
                }
                commands::check(&env, &args, piped)?;
                vars.forget(read_into(words));
                Ok(())
            }
            Body::Group(list) => self.list(list, vars),
            Body::Subshell(list) => self.list(list, &mut vars.clone()),
            Body::If(branches, other) => {
                for (condition, body) in branches {
                    self.list(condition, vars)?;
                    self.list(body, &mut vars.clone())?;
                    vars.forget(assigned(condition));
                }
                if let Some(other) = other {
                    self.list(other, &mut vars.clone())?;
                }
                vars.forget(assigned_by(command));
                Ok(())
            }
            Body::While(condition, body) => {
                vars.forget(assigned_by(command));
                self.list(condition, vars)?;
                self.list(body, vars)?;
                vars.forget(assigned_by(command));
                Ok(())
            }
            Body::For { name, words, body } => {
                if !assignable(name) {
                    return Err(format!("setting ${name} is not known to be read-only"));
                }
                let mut values = Vec::new();
                for w in words {
                    values.extend(self.expand(w, vars)?);
                }
                if values.len() > MAX_VALUES {
                    return Err("this for loop has too many values to be checked".into());
                }
                vars.forget(assigned(body));
                for value in values {
                    let mut vars = vars.clone();
                    vars.0.insert(name.clone(), value.text);
                    self.list(body, &mut vars)?;
                }
                vars.forget([name.clone()]);
                Ok(())
            }
        }
    }

    /// The value of a word where it stays one, as in an assignment.
    fn one(&mut self, word: &Word, vars: &Vars) -> Result<Text> {
        let mut args = self.parts(word, vars, false)?;
        Ok(args.pop().map(|a| a.text).unwrap_or_default())
    }

    /// The arguments a word stands for.
    fn expand(&mut self, word: &Word, vars: &Vars) -> Result<Vec<Arg>> {
        self.parts(word, vars, true)
    }

    /// `split`: what is not quoted is split at blanks, and patterns are
    /// replaced by the names of files.
    fn parts(&mut self, word: &Word, vars: &Vars, split: bool) -> Result<Vec<Arg>> {
        let (mut text, mut many) = (Text::default(), false);
        // Something unknown is split where it has blanks: then even the start
        // of an argument may be from the middle of the word.
        let mut unknown = false;
        for part in &word.parts {
            match part {
                Part::Text(t) => text.push(Piece::Known(t.clone())),
                Part::Home => text.push(Piece::Known(HOME.into())),
                Part::Number => text.push(Piece::Any),
                Part::Glob => {
                    let start = text.start();
                    let below = |p: &&str| if **p == *"/proc/" { start == *p } else { start.starts_with(p) };
                    // Where nothing is split it stays a pattern, and the
                    // value of a variable is not the name of a file.
                    let plain = split && PLAIN_NAMES.iter().any(below) && !start.contains("..");
                    text.push(Piece::Name { spaces: !plain });
                    many |= split;
                }
                Part::Output { list, quoted } => {
                    self.list(list, &mut vars.clone())?;
                    let names = split && !quoted && lists_names(list);
                    text.push(if names { Piece::Name { spaces: false } } else { Piece::Any });
                    many |= names;
                    unknown |= split && !quoted && (!names || word.parts.len() > 1);
                }
                Part::Var { name, quoted, changed } => {
                    let value = match vars.get(name) {
                        _ if *changed => Text::any(),
                        Some(v) => v,
                        None => return Err(format!("the script uses ${name}, which it has not set")),
                    };
                    if !split || *quoted {
                        value.0.into_iter().for_each(|p| text.push(p));
                        continue;
                    }
                    let quote = || format!("${name} may be split into several words; write \"${name}\"");
                    match value.get() {
                        Some(s) if word.parts.len() == 1 => {
                            let fields = s.split([' ', '\t', '\n']).filter(|f| !f.is_empty());
                            return fields
                                .map(|f| Ok(Arg { text: unquoted(f).ok_or_else(quote)?, many: false }))
                                .collect();
                        }
                        Some(s) => text.push(Piece::Known(unquoted(s).ok_or_else(quote)?.get().unwrap_or("").into())),
                        None if value.0.iter().all(is_plain) => {
                            // A pattern that found nothing is one again here.
                            many = true;
                            value.0.into_iter().for_each(|p| text.push(p));
                        }
                        None => unknown = true,
                    }
                }
            }
        }
        if unknown {
            return Ok(vec![Arg { text: Text::any(), many: true }]);
        }
        // Without anything in it, and without quotes, it is no word at all.
        if split && text.0.is_empty() && !word.quoted {
            return Ok(Vec::new());
        }
        Ok(vec![Arg { text, many }])
    }
}

/// A known value that stays as it is without quotes.
fn unquoted(s: &str) -> Option<Text> {
    s.chars().all(|c| c.is_alphanumeric() || "/._-:,+@%=".contains(c)).then(|| Text::known(s))
}

fn is_plain(p: &Piece) -> bool {
    match p {
        Piece::Known(s) => unquoted(s).is_some(),
        Piece::Name { spaces } => !spaces,
        Piece::Any => false,
    }
}

/// Whether `list` is `ls` of a folder in which the kernel gives the names.
fn lists_names(list: &List) -> bool {
    let [joined] = &list.0[..] else { return false };
    let [pipeline] = &joined[..] else { return false };
    let [Command { body: Body::Simple { assignments, words }, .. }] = &pipeline[..] else { return false };
    let text = |w: &Word| match &w.parts[..] {
        [Part::Text(t)] => Some(t.clone()),
        _ => None,
    };
    let words: Option<Vec<String>> = words.iter().map(text).collect();
    let words = words.unwrap_or_default();
    let words: Vec<&str> = words.iter().map(|w| &**w).filter(|w| *w != "-1").collect();
    let ["ls", folder] = words[..] else { return false };
    let folder = format!("{}/", folder.trim_end_matches('/'));
    assignments.is_empty() && folder != "/proc/" && PLAIN_NAMES.contains(&&*folder)
}

/// An error unless the name of the command is written out, also that of one
/// that sudo and the like run, and all that `read` is given. So whatever a
/// variable holds, it is no command, and what `read` sets is known.
fn literal_name(words: &[Word]) -> Result<()> {
    let literal = |w: &Word| match &w.parts[..] {
        [Part::Text(t)] => Some(t.clone()),
        _ => None,
    };
    for (i, word) in words.iter().enumerate() {
        let name = literal(word).ok_or("the name of a command it runs is not written out in the script")?;
        if i > 0 && commands::is_wrappers_own(&name) || commands::is_wrapper(&name) {
            continue;
        }
        if name == "read" && !words.iter().all(|w| literal(w).is_some()) {
            return Err("read: write out what it is given, without variables".into());
        }
        break;
    }
    Ok(())
}

/// The variables `read` sets, if that is the command.
fn read_into(words: &[Word]) -> Vec<String> {
    let mut words = words.iter().map(|w| match &w.parts[..] {
        [Part::Text(t)] => t,
        _ => "",
    });
    match words.next() {
        Some("read") => words.filter(|w| is_name(w)).chain(["REPLY"]).map(String::from).collect(),
        _ => Vec::new(),
    }
}

/// Every variable that something in `list` may assign to.
fn assigned(list: &List) -> HashSet<String> {
    list.0.iter().flatten().flat_map(assigned_in).collect()
}

fn assigned_in(pipeline: &Pipeline) -> HashSet<String> {
    pipeline.iter().flat_map(assigned_by).collect()
}

fn assigned_by(command: &Command) -> HashSet<String> {
    match &command.body {
        Body::Simple { assignments, words } => {
            assignments.iter().map(|(name, _)| name.clone()).chain(read_into(words)).collect()
        }
        Body::For { name, body, .. } => std::iter::once(name.clone()).chain(assigned(body)).collect(),
        Body::While(condition, body) => assigned(condition).into_iter().chain(assigned(body)).collect(),
        Body::If(branches, other) => {
            let all = branches.iter().flat_map(|(condition, body)| [condition, body]).chain(other);
            all.flat_map(assigned).collect()
        }
        Body::Group(list) | Body::Subshell(list) => assigned(list),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts() {
        commands::tables_are_sound();
        let mut wrong = Vec::new();
        for script in cases::READ_ONLY {
            if let Err(e) = check(script) {
                wrong.push(format!("is read-only: {script}\n    {e}"));
            }
        }
        for (script, reason) in cases::CHANGES {
            match check(script) {
                Ok(()) => wrong.push(format!("is not read-only: {script}")),
                Err(e) if !e.to_lowercase().contains(&reason.to_lowercase()) => {
                    wrong.push(format!("without {reason:?}: {script}\n    {e}"))
                }
                Err(_) => {}
            }
        }
        assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
    }

    /// Whatever is put before or around it, a script that changes something
    /// stays one.
    #[test]
    fn combinations() {
        for (script, _) in cases::CHANGES {
            for around in [
                "true; X",
                "echo a\nX",
                "{ X\n}",
                "(X\n)",
                "if true; then X\nfi",
                "for i in 1 2; do X\ndone",
                "echo \"$(X\n)\"",
            ] {
                if *script == "echo a)" && around.contains("(X") {
                    continue; // there it is well-formed
                }
                let script = around.replace('X', script);
                assert!(check(&script).is_err(), "{script}");
            }
        }
    }

    #[test]
    fn limits() {
        assert!(check(&format!("echo {}", "a".repeat(70_000))).unwrap_err().contains("too long"));
        assert!(check(&"echo a\n".repeat(6000)).unwrap_err().contains("too long"));
        assert!(check(&format!("echo {}", "a ".repeat(30_000))).is_ok());
        for deep in ["$(", "(", "{ ", "if ", "while ", "\"$(", "for i in $("] {
            let _ = check(&format!("echo {}", deep.repeat(5000)));
            assert!(check(&deep.repeat(5000)).is_err());
        }
        // A loop in a loop in a loop …
        let nested = "for i in 1 2 3 4 5 6 7 8 9; do ".repeat(9) + "true" + &"; done".repeat(9);
        assert!(check(&nested).unwrap_err().contains("too long"));
    }

    /// No text makes it panic or go on for ever.
    #[test]
    fn any_text() {
        let pieces = [
            "echo", " ", "$", "(", ")", "\"", "'", "\\", "\n", ";", "&", "|", "<", ">", "{", "}", "x", "=", "[", "]",
            "*", "~", "#", "!", "-", "for", "do", "done", "if", "then", "fi", "in", "ä", "/", "1", "sed", "awk", "%",
            "s/a/b/", "\0", "${",
        ];
        let mut random = 1u64;
        for _ in 0..60_000 {
            let mut script = String::new();
            for _ in 0..12 {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                script.push_str(pieces[(random >> 33) as usize % pieces.len()]);
            }
            let _ = check(&script);
        }
    }

    /// Runs random scripts with bash, with harmless commands: what they get
    /// must be what was understood here.
    #[cfg(not(windows))]
    #[test]
    fn bash_reads_it_alike() {
        use std::{io::Write, process};
        /// Tells its arguments, prints two words and succeeds now and then.
        /// (Without ends of lines, as bash writes up to one at a time, which
        /// mixes with what the rest of a pipeline writes.)
        const COMMAND: &str = r#"c() { local l; printf -v l '%s\2' "$@"; l=${l//$'\n'/$'\3'}; printf '%s\2%s\1' $# "$l" >&9; echo "o1 -o2"; return $((RANDOM % 2)); }"#;
        const PIECES: &[&str] = &[
            " ",
            " ",
            " ",
            " ",
            "c ",
            "c ",
            "c ",
            "\nc ",
            ";c ",
            "&&c ",
            "||c ",
            "|c ",
            " \\\n",
            "\\\n",
            "\"",
            "\"",
            "'",
            "\\",
            "x=",
            "x=",
            "y=",
            "z=",
            "$x",
            "$y",
            "\"$x\"",
            "${x}",
            "${y%a}",
            "${z:-b}",
            "$(c ",
            ")",
            "\"$(c ",
            ")\"",
            "(c ",
            "{ c ",
            "\n}",
            "a",
            "b",
            "a b",
            "-n",
            "/",
            "/et*/host?",
            "/*",
            "[a-c]",
            "~",
            "~/",
            "#",
            "#a",
            " #",
            "!",
            "! c ",
            "$",
            "$?",
            "$((1+2))",
            "$((7/2-(4%3)))",
            "$((1/0))",
            "$((08))",
            "\n",
            "\nx=b\n",
            " </nonexistent ",
            " </nonexistent\n",
            "{ x=a; }",
            "[[ ",
            " ]]",
            " && ",
            "{}",
            "=",
            ",",
            ".",
            "for x in ",
            ";do c ",
            "\ndone",
            "if c ",
            ";then c ",
            "\nfi",
            "\nelse c ",
            "while c ",
            " >/dev/null ",
            " 2>&1 ",
            ">&2",
            " </dev/null ",
            " 2>/dev/null",
            "ä",
            "%",
            "\"a  b\"",
            "'$x'",
            "\\$x",
            "\\\"",
            "read x\n",
            " x y=1",
            "do",
            "done",
            "in",
            "]",
            "0",
            "1",
            "2",
            "2 >/dev/null",
            "break",
            "\t",
            "$HOME",
            "\"~\"",
            "\\ ",
        ];
        let mut bash = process::Command::new("/bin/bash");
        bash.args(["--noprofile", "--norc", "-s"])
            .env_clear()
            .env("HOME", HOME)
            .env("LANG", "C.UTF-8")
            .env("PATH", "/nowhere");
        bash.current_dir("/")
            .stdout(process::Stdio::null())
            .stderr(process::Stdio::null())
            .stdin(process::Stdio::piped());

        // Another seed each time would find more, but not fail reliably.
        let (mut random, count) = match std::env::var("NEWHELP_FUZZ").ok().and_then(|s| s.parse().ok()) {
            Some(seed) => (seed, 200_000),
            None => (7u64, 8000),
        };
        let mut next = |n: usize| {
            random = random.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (random >> 33) as usize % n
        };
        let (mut ran, mut commands) = (0, 0);
        for i in 0..count {
            let mut script = String::from("x='-p q'; y=/r\nc ");
            for _ in 0..next(14) + 1 {
                script.push_str(PIECES[next(PIECES.len())]);
            }
            let Ok(list) = parse::parse(&script) else { continue };
            let mut checker = Checker { commands: Some(Vec::new()), ..Default::default() };
            if checker.list(&list, &mut Vars::default()).is_err() {
                continue;
            }
            let known = checker.commands.unwrap();

            let log = std::env::temp_dir().join(format!("nh-bash-{}-{i}", process::id()));
            // Loops may go on for ever.
            let limit = "n=0; trap 'n=$((n + 1)); [ $n -gt 60 ] && exit' DEBUG; set -T";
            let mut child = bash.spawn().unwrap();
            let run =
                format!("{COMMAND}\nexec 9>'{}'\n{limit}\neval '{}'\n", log.display(), script.replace('\'', "'\\''"));
            child.stdin.take().unwrap().write_all(run.as_bytes()).unwrap();
            child.wait().unwrap();
            let got = std::fs::read(&log).unwrap_or_default();
            let _ = std::fs::remove_file(&log);
            ran += 1;
            let got = String::from_utf8(got).unwrap().replace('\u{3}', "\n");
            for command in got.split_terminator('\u{1}') {
                let mut args = command.split('\u{2}');
                let count = args.next().unwrap().parse().unwrap();
                let args: Vec<&str> = args.take(count).collect();
                commands += 1;
                // The first is the command's name.
                let fits =
                    known.iter().any(|k| k.first().is_some_and(|c| c.text.get() == Some("c")) && fits(&k[1..], &args));
                assert!(fits, "{script:?}\n  ran with {args:?}\n  known: {known:?}");
            }
        }
        assert!(ran > count / 20 && commands > ran, "only {ran} scripts, {commands} commands");
    }

    /// Whether `args` can be what `known` says.
    #[cfg(not(windows))]
    fn fits(known: &[Arg], args: &[&str]) -> bool {
        fn text(known: &[Piece], s: &str) -> bool {
            match known.split_first() {
                None => s.is_empty(),
                Some((Piece::Known(k), rest)) => s.strip_prefix(&**k).is_some_and(|s| text(rest, s)),
                Some((piece, rest)) => {
                    let ends = s.char_indices().map(|(i, _)| i).chain([s.len()]);
                    ends.into_iter().any(|i| {
                        let ok = *piece == Piece::Any || i > 0 && !s[..i].contains('/');
                        ok && text(rest, &s[i..])
                    })
                }
            }
        }
        match (known.split_first(), args.split_first()) {
            (None, None) => true,
            (Some((k, rest)), _) if k.many => {
                let most = args.iter().take_while(|a| text(&k.text.0, a)).count();
                (0..=most).any(|n| fits(rest, &args[n..]))
            }
            (Some((k, known)), Some((a, args))) => text(&k.text.0, a) && fits(known, args),
            _ => false,
        }
    }
}
