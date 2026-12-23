//! The service under systemd.

use super::{
    logind::{Logind, FIRST_WAIT},
    socket::{serve_pipes, ClientCheck, PipeOpts, Program},
};
use crate::{
    deps::Deps,
    pipe_names::{PipeTable, SessionPipe},
    service::Service,
    shell::{Control, Shell, RECONCILE_EVERY},
};
use anyhow::{bail, Context, Result};
use futures_util::FutureExt;
use std::sync::Arc;
use tokio::{
    signal::unix::{signal, SignalKind},
    sync::mpsc,
};

/// Runs the service under systemd and returns once it has stopped:
/// [`Service::run`] with a socket per graphical session, served for the parts
/// of the installed program (the one this process runs) under the names in
/// `names` (also given to the parts by [`UserLauncher`](super::UserLauncher)).
/// If there is no pairing, the service removes itself ([`Deps::remove`]); after
/// a turn-off that has happened already. `closing` is called once everything
/// has ended (to let the activity log write its last lines). It fails if the
/// service did: the process must then not exit with 0, so that systemd starts
/// it again. Call it outside a tokio runtime.
pub fn run_service(d: Deps, names: Arc<PipeTable>, closing: Option<Box<dyn FnOnce() + Send>>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let program = Arc::new(Program::installed().context("the program's file")?);
    let (diag, remove, sessions) = (d.diag.clone(), d.remove.clone(), d.sessions.clone());
    let service = Service::new(d);
    let (s, events, table, pipe_diag) = (service.clone(), service.clone(), names.clone(), diag.clone());
    let shell = Shell {
        event: Box::new(move |event, session| {
            let s = events.clone();
            async move { s.session_event(event, session).await }.boxed()
        }),
        pipes: Box::new(move |cancel, session, sid| {
            let (s, table, diag, program) = (s.clone(), table.clone(), pipe_diag.clone(), program.clone());
            async move {
                let Ok(uid) = sid.parse() else { return };
                let serve = |conn| {
                    let (s, cancel) = (s.clone(), cancel.clone());
                    tokio::spawn(async move { s.serve_part(&cancel, session, conn).await });
                };
                let (name, who) = (SessionPipe { table, session }, ClientCheck { uid, program });
                serve_pipes(&cancel, &name, &who, &PipeOpts::new(diag), serve).await;
            }
            .boxed()
        }),
        remove,
        sessions,
        names,
        diag: diag.clone(),
        every: RECONCILE_EVERY,
    };

    let (tx, controls) = mpsc::unbounded_channel();
    {
        let _in = runtime.enter();
        for kind in [SignalKind::terminate(), SignalKind::interrupt()] {
            let (mut stops, tx) = (signal(kind).context("listen for signals")?, tx.clone());
            runtime.spawn(async move {
                while stops.recv().await.is_some() {
                    let _ = tx.send(Control::Stop);
                }
            });
        }
    }
    let logind = Logind::get();
    logind.listen(tx);
    if let (None, Some(diag)) = (logind.with(|_| ()), &diag) {
        diag(&format!(
            "systemd-logind did not answer in {} s: who is logged on is not known yet",
            FIRST_WAIT.as_secs()
        ));
    }

    let run = |cancel| async move { service.run(&cancel).await };
    let code = runtime.block_on(shell.execute(run, controls, |_| {}));
    if let Some(closing) = closing {
        closing();
    }
    runtime.shutdown_background();
    match code {
        0 => Ok(()),
        code => bail!("it stopped with code {code}"),
    }
}
