//! How the human supporter is asked and shown what happens: in windows on
//! Windows, on the terminal elsewhere.

use crate::{
    approval::{Approval, Approver, PermanentRequest},
    manager::Manager,
};
use nh_core::{proto::Mode, CancellationToken};
use std::sync::Arc;

/// Asks the human supporter at this PC.
pub struct DialogApprover;

#[cfg(windows)]
#[async_trait::async_trait]
impl Approver for DialogApprover {
    async fn choose_mode(&self) -> anyhow::Result<Mode> {
        crate::windows_ui::choose_mode().await
    }
    async fn approve(&self, a: &Approval) -> anyhow::Result<bool> {
        crate::windows_ui::approve(a).await
    }
    async fn confirm_permanent(&self, r: &PermanentRequest) -> anyhow::Result<bool> {
        crate::windows_ui::confirm_permanent(r).await
    }
}

/// On the terminal itself (/dev/tty), so it works even when stdin and stdout
/// carry the MCP protocol.
#[cfg(not(windows))]
#[async_trait::async_trait]
impl Approver for DialogApprover {
    async fn choose_mode(&self) -> anyhow::Result<Mode> {
        let q = "NewHelp: Start this session in Supervised mode? Yes = Supervised (recommended), No = Auto [Y/n] ";
        Ok(if terminal::ask(q.into(), true).await? { Mode::Supervised } else { Mode::Auto })
    }
    async fn approve(&self, a: &Approval) -> anyhow::Result<bool> {
        terminal::ask(format!("NewHelp: {} [y/N] ", crate::approval::approval_text(a)), false).await
    }
    async fn confirm_permanent(&self, r: &PermanentRequest) -> anyhow::Result<bool> {
        terminal::ask(format!("NewHelp: {} [y/N] ", crate::approval::permanent_text(r)), false).await
    }
}

/// Shows the live feed window until `stop` is cancelled; without windows it
/// returns at once.
pub async fn run_feed_window(m: Arc<Manager>, stop: CancellationToken) -> anyhow::Result<()> {
    #[cfg(windows)]
    return crate::windows_ui::run_feed_window(m, stop).await;
    #[cfg(not(windows))]
    {
        let _ = (m, stop);
        Ok(())
    }
}

#[cfg(not(windows))]
mod terminal {
    use std::{
        fs::OpenOptions,
        io::{self, BufRead, BufReader, Write},
        sync::Mutex,
    };
    use tokio::sync::oneshot;

    /// One question at a time.
    static TERMINAL: Mutex<()> = Mutex::new(());

    /// Asks on the terminal. A question can't be taken back once it is shown:
    /// if the future is dropped, the answer counts for nothing, and the next
    /// question waits for it.
    pub async fn ask(question: String, default: bool) -> anyhow::Result<bool> {
        let (tx, rx) = oneshot::channel();
        std::thread::spawn(move || {
            let _one = TERMINAL.lock();
            if !tx.is_closed() {
                let _ = tx.send(ask_now(&question, default));
            }
        });
        Ok(rx.await??)
    }

    fn ask_now(question: &str, default: bool) -> io::Result<bool> {
        let mut tty = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
        write!(tty, "\n{question}")?;
        let mut line = vec![];
        BufReader::new(tty).read_until(b'\n', &mut line)?;
        if line.is_empty() {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok(answer(&String::from_utf8_lossy(&line), default))
    }

    /// Anything that is neither yes nor no counts as the safe default.
    fn answer(line: &str, default: bool) -> bool {
        match line.trim().to_lowercase().as_str() {
            "y" | "yes" => true,
            "n" | "no" => false,
            _ => default,
        }
    }

    #[test]
    fn answers() {
        for (line, default, want) in [
            ("y\n", false, true),
            (" YES ", false, true),
            ("n", true, false),
            ("No\r\n", true, false),
            ("", true, true),
            ("sure", false, false),
        ] {
            assert_eq!(answer(line, default), want, "{line:?}");
        }
    }
}
