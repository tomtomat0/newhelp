//! Keeps the session part running in every interactive session.

use super::*;
use crate::deps::Proc;
use tokio::time::Instant;

/// Keeps the part running in one session.
pub(super) struct PartLauncher {
    session: u32,
    stop: CancellationToken,
    proc: Mutex<Started>,
}

#[derive(Default)]
struct Started {
    proc: Option<Arc<dyn Proc>>,
    killed: bool,
}

impl PartLauncher {
    /// Starts the part no more once it ends.
    pub fn stop(&self) {
        self.stop.cancel();
    }

    /// Kills the running part, and any started after.
    pub fn kill(&self) {
        let mut p = self.proc.lock().unwrap_or_else(|e| e.into_inner());
        p.killed = true;
        if let Some(proc) = &p.proc {
            proc.kill();
        }
    }

    fn set(&self, proc: Option<Arc<dyn Proc>>) {
        let mut p = self.proc.lock().unwrap_or_else(|e| e.into_inner());
        p.proc = proc;
        if let (Some(proc), true) = (&p.proc, p.killed) {
            proc.kill();
        }
    }
}

impl Service {
    pub(super) fn start_launcher(self: &Arc<Self>, session: u32) {
        let mut state = self.state();
        if state.running.is_none() || state.closed || state.off || state.launchers.contains_key(&session) {
            return;
        }
        let l = Arc::new(PartLauncher { session, stop: CancellationToken::new(), proc: Mutex::default() });
        let id = self.next_id();
        state.launchers.insert(session, l.clone());
        state.live.insert(id, l.clone());
        let s = self.clone();
        self.launchers.spawn(async move {
            s.run_launcher(&l).await;
            s.state().live.remove(&id);
        });
    }

    /// The user has logged off: their part exits as its pipe closes, and is
    /// killed if it does not within [`PART_GRACE`].
    pub(super) fn stop_launcher(&self, session: u32) {
        if let Some(l) = self.state().launchers.remove(&session) {
            l.stop();
            tokio::spawn(async move {
                tokio::time::sleep(PART_GRACE).await;
                l.kill();
            });
        }
    }

    /// Starts the part and restarts it when it exits: after [`RELAUNCH_MIN`],
    /// doubling to [`RELAUNCH_MAX`], from the start again once a part ran for
    /// [`RELAUNCH_OK`].
    async fn run_launcher(self: &Arc<Self>, l: &PartLauncher) {
        let mut backoff = RELAUNCH_MIN;
        while !l.stop.is_cancelled() {
            let session = l.session;
            if let Ok(proc) = self.blocking(move |s| s.d.launcher.launch(session)).await {
                let started = Instant::now();
                l.set(Some(proc.clone()));
                proc.wait().await;
                l.set(None);
                if started.elapsed() >= RELAUNCH_OK {
                    backoff = RELAUNCH_MIN;
                }
            }
            if !wait(&l.stop, backoff).await {
                return;
            }
            backoff = (backoff * 2).min(RELAUNCH_MAX);
        }
    }
}
