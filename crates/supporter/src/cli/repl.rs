//! `supporter shell`: PowerShell or bash typed by hand, whichever the PC runs.

use nh_core::{
    proto::{self, RunResult},
    CancellationToken,
};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    sync::Arc,
    time::Duration,
};
use supporter::{Error, Session};
use tokio::sync::mpsc::{self, Receiver, UnboundedSender};

const TIMEOUT: Duration = Duration::from_secs(120);

/// What the shell needs of a [`Session`].
#[async_trait::async_trait]
pub trait Shell {
    /// What the PC's scripts are written in.
    fn language(&self) -> proto::Shell;
    async fn run(&self, cancel: &CancellationToken, script: &str) -> supporter::Result<RunResult>;
    async fn end(&self);
}

#[async_trait::async_trait]
impl Shell for Arc<Session> {
    fn language(&self) -> proto::Shell {
        self.hello().shell
    }
    async fn run(&self, cancel: &CancellationToken, script: &str) -> supporter::Result<RunResult> {
        Session::run(self, cancel, script, TIMEOUT, "").await
    }
    async fn end(&self) {
        let _ = Session::end(self).await;
    }
}

/// Lines that are read only when the shell asks for one: while a script runs,
/// what is typed on the terminal may be the answer to its approval.
pub struct Lines {
    wanted: UnboundedSender<()>,
    lines: Receiver<String>,
}

impl Lines {
    /// The next line; `None` at the end.
    async fn next(&mut self) -> Option<String> {
        // Fails once the input has ended; the last line may still be there.
        let _ = self.wanted.send(());
        self.lines.recv().await
    }
}

/// The lines of `input`, read on a thread of its own, since a read can't be
/// given up.
pub fn lines(input: impl Read + Send + 'static) -> Lines {
    let (tx, lines) = mpsc::channel(1);
    let (wanted, mut asked) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        let mut input = BufReader::new(input);
        let mut line = vec![];
        while asked.blocking_recv().is_some() && input.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            let s = String::from_utf8_lossy(&line);
            let s = s.strip_suffix('\n').unwrap_or(&s);
            if tx.blocking_send(s.strip_suffix('\r').unwrap_or(s).into()).is_err() {
                return;
            }
            line.clear();
        }
    });
    Lines { wanted, lines }
}

/// Runs the scripts that come in `lines` on `s`. A script ends with a line
/// holding only "." or, once it has content, an empty line; a script still
/// pending at the end is run. "exit" ends the session. An interrupt cancels
/// the run in progress; an interrupt at an idle prompt, or a second one while
/// a cancelled run is still stopping, ends the session. The session is always
/// ended on return.
pub async fn repl(
    mut lines: Lines,
    out: &mut dyn Write,
    s: &impl Shell,
    mut interrupts: Receiver<()>,
) -> io::Result<()> {
    let r = session(&mut lines, out, s, &mut interrupts).await;
    s.end().await;
    r
}

async fn session(
    lines: &mut Lines,
    out: &mut dyn Write,
    s: &impl Shell,
    interrupts: &mut Receiver<()>,
) -> io::Result<()> {
    let language = s.language();
    writeln!(
        out,
        r#"Type {}. End a script with a line containing only "." or an empty line. "exit" ends the session."#,
        language.name()
    )?;
    let prompt = if language == proto::Shell::Bash { "bash> " } else { "PS> " };
    let mut script: Vec<String> = vec![];
    loop {
        write!(out, "{}", if script.is_empty() { prompt } else { "... " })?;
        out.flush()?;
        let line = tokio::select! {
            l = lines.next() => l,
            Some(()) = interrupts.recv() => return writeln!(out),
        };
        let Some(line) = line else {
            if !script.is_empty() {
                run_script(out, s, &script, interrupts).await?;
            }
            return Ok(());
        };
        let trimmed = line.trim();
        if script.is_empty() && trimmed.eq_ignore_ascii_case("exit") {
            return Ok(());
        }
        if !matches!(trimmed, "" | ".") || (trimmed.is_empty() && script.is_empty()) {
            if !trimmed.is_empty() {
                script.push(line);
            }
        } else if !script.is_empty() {
            if run_script(out, s, &script, interrupts).await? {
                return Ok(());
            }
            script.clear();
        }
    }
}

/// Runs the script and prints the outcome. `true`: the session is over.
async fn run_script(
    out: &mut dyn Write,
    s: &impl Shell,
    script: &[String],
    interrupts: &mut Receiver<()>,
) -> io::Result<bool> {
    let cancel = CancellationToken::new();
    let script = script.join("\n");
    let run = s.run(&cancel, &script);
    tokio::pin!(run);
    let r = loop {
        tokio::select! {
            r = &mut run => break r,
            Some(()) = interrupts.recv() => {
                if cancel.is_cancelled() {
                    writeln!(out, "Interrupted; ending the session.")?;
                    return Ok(true);
                }
                cancel.cancel();
            }
        }
    };
    match r {
        Err(Error::ApprovalDeclined) => writeln!(out, "The supporter declined this change.")?,
        Err(Error::SessionEnded { .. }) => {
            writeln!(out, "Session ended.")?;
            return Ok(true);
        }
        Err(Error::Canceled) => writeln!(out, "Interrupted.")?,
        Err(e) => writeln!(out, "error: {e}")?,
        Ok(r) => {
            if !r.stdout.is_empty() {
                writeln!(out, "{}", r.stdout.trim_end_matches(['\r', '\n']))?;
            }
            if !r.stderr.is_empty() {
                for l in r.stderr.trim_end_matches(['\r', '\n']).split('\n') {
                    writeln!(out, "stderr: {}", l.trim_end_matches('\r'))?;
                }
            }
            if r.truncated {
                writeln!(out, "(output truncated)")?;
            }
            if r.timed_out {
                writeln!(out, "(timed out)")?;
            }
            writeln!(out, "exit code {}", r.exit_code)?;
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Answers with what `answer` makes of a script; one called "wait" runs
    /// until it is cancelled, "stuck" even longer.
    struct Fake {
        language: proto::Shell,
        ran: Mutex<Vec<String>>,
        answer: fn(&str) -> supporter::Result<RunResult>,
        started: mpsc::Sender<()>,
    }

    #[async_trait::async_trait]
    impl Shell for Fake {
        fn language(&self) -> proto::Shell {
            self.language
        }
        async fn run(&self, cancel: &CancellationToken, script: &str) -> supporter::Result<RunResult> {
            self.ran.lock().unwrap().push(script.into());
            if script == "wait" || script == "stuck" {
                self.started.send(()).await.unwrap();
                cancel.cancelled().await;
                if script == "stuck" {
                    self.started.send(()).await.unwrap();
                    std::future::pending::<()>().await;
                }
                return Err(Error::Canceled);
            }
            (self.answer)(script)
        }
        async fn end(&self) {
            self.ran.lock().unwrap().push("<end>".into());
        }
    }

    async fn play(input: &'static str, answer: fn(&str) -> supporter::Result<RunResult>) -> (Vec<String>, String) {
        play_in(proto::Shell::PowerShell, input, answer).await
    }

    async fn play_in(
        language: proto::Shell,
        input: &'static str,
        answer: fn(&str) -> supporter::Result<RunResult>,
    ) -> (Vec<String>, String) {
        let (started, _keep) = mpsc::channel(9);
        let f = Fake { language, ran: Mutex::default(), answer, started };
        let (_tx, rx) = mpsc::channel(1);
        let mut out = vec![];
        repl(lines(input.as_bytes()), &mut out, &f, rx).await.unwrap();
        (f.ran.into_inner().unwrap(), String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn scripts_and_outcomes() {
        let ok = |s: &str| {
            Ok(RunResult {
                stdout: format!("[{s}]\r\n\r\n"),
                stderr: "a\r\nb\n".into(),
                exit_code: 3,
                truncated: true,
                timed_out: true,
                ..Default::default()
            })
        };
        let (ran, out) = play("\n.\nGet-Date\r\n.\nif (1) {\n  2\n}\n\nEXIT\nnot run\n", ok).await;
        assert_eq!(ran, ["Get-Date", "if (1) {\n  2\n}", "<end>"]);
        assert!(out.contains("PS> PS> PS> ... [Get-Date]\nstderr: a\nstderr: b\n(output truncated)\n(timed out)\nexit code 3\nPS> ... ... ... "), "{out}");
        let (ran, _) = play("pending", ok).await;
        assert_eq!(ran, ["pending", "<end>"]);
        assert!(out.starts_with("Type PowerShell. End a script"), "{out}");
        let (ran, out) = play_in(proto::Shell::Bash, "ls\n\n", ok).await;
        assert_eq!(ran, ["ls", "<end>"]);
        assert!(out.starts_with("Type bash. End a script") && out.contains("\nbash> ... [ls]\n"), "{out}");
    }

    /// Nothing is read ahead: what is typed while a script runs is not the
    /// shell's.
    #[tokio::test]
    async fn lines_are_read_when_asked_for() {
        struct Input(std::sync::mpsc::Sender<()>);
        impl Read for Input {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let _ = self.0.send(());
                buf[..2].copy_from_slice(b"x\n");
                Ok(2)
            }
        }
        let (tx, reads) = std::sync::mpsc::channel();
        let mut l = lines(Input(tx));
        for n in [0, 1, 1] {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(reads.try_iter().count(), n);
            assert_eq!(l.next().await.as_deref(), Some("x"));
        }
    }

    #[tokio::test]
    async fn errors() {
        let (ran, out) = play("a\n\nb\n\nc\n\nd\n\n", |s| {
            Err(match s {
                "a" => Error::ApprovalDeclined,
                "b" => Error::Helper("busy".into()),
                _ => Error::SessionEnded { reason: "idle".into() },
            })
        })
        .await;
        assert_eq!(ran, ["a", "b", "c", "<end>"]);
        assert!(
            out.contains("The supporter declined this change.\nPS> ")
                && out.contains("error: helper: busy\n")
                && out.ends_with("Session ended.\n"),
            "{out}"
        );
    }

    #[tokio::test]
    async fn interrupts() {
        let (started, mut running) = mpsc::channel(9);
        let f = Fake {
            language: proto::Shell::PowerShell,
            ran: Mutex::default(),
            answer: |_| Ok(RunResult::default()),
            started,
        };
        let (lines_in, lines) = mpsc::channel(9);
        let lines = Lines { wanted: mpsc::unbounded_channel().0, lines };
        let (interrupt, rx) = mpsc::channel(1);
        let mut out = vec![];
        let drive = async {
            for l in ["wait", ".", "stuck", "."] {
                lines_in.send(l.to_string()).await.unwrap();
            }
            running.recv().await;
            interrupt.send(()).await.unwrap(); // cancels "wait"
            running.recv().await;
            interrupt.send(()).await.unwrap(); // cancels "stuck", which goes on
            running.recv().await;
            interrupt.send(()).await.unwrap(); // gives up
        };
        let (r, _) = tokio::join!(repl(lines, &mut out, &f, rx), drive);
        r.unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("Interrupted.\nPS> ") && out.ends_with("Interrupted; ending the session.\n"), "{out}");
        assert_eq!(f.ran.into_inner().unwrap(), ["wait", "stuck", "<end>"]);

        // At an idle prompt.
        let (started, _r) = mpsc::channel(1);
        let f = Fake {
            language: proto::Shell::PowerShell,
            ran: Mutex::default(),
            answer: |_| Ok(RunResult::default()),
            started,
        };
        let (_lines_in, lines) = mpsc::channel(1);
        let lines = Lines { wanted: mpsc::unbounded_channel().0, lines };
        let (interrupt, rx) = mpsc::channel(1);
        interrupt.send(()).await.unwrap();
        repl(lines, &mut vec![], &f, rx).await.unwrap();
        assert_eq!(f.ran.into_inner().unwrap(), ["<end>"]);
    }
}
