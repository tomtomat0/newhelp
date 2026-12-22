//! The service under the service control manager.

use super::{
    own_session,
    pipe::{pipe_sddl, serve_pipes, ClientCheck, PipeOpts},
};
use crate::{
    deps::Deps,
    pipe_names::{PipeTable, SessionPipe},
    service::Service,
    shell::{Change, Control, Phase, Shell, RECONCILE_EVERY},
};
use anyhow::{Context, Result};
use futures_util::FutureExt;
use nh_platform::{
    install::{self, SERVICE_NAME},
    winutil::{check, wide},
};
use std::{
    ffi::c_void,
    io, mem,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{runtime::Runtime, sync::mpsc};
use windows_sys::{
    core::PWSTR,
    Win32::{
        Foundation::{ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_SPECIFIC_ERROR, INVALID_HANDLE_VALUE, NO_ERROR},
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
            },
            RemoteDesktop::WTSSESSION_NOTIFICATION,
            Services::{
                RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
                SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
                SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE, SERVICE_CONTROL_SHUTDOWN,
                SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
                SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOPPED, SERVICE_STOP_PENDING,
                SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
            },
            Threading::GetCurrentProcessId,
        },
        UI::WindowsAndMessaging::{
            WTS_CONSOLE_CONNECT, WTS_CONSOLE_DISCONNECT, WTS_REMOTE_CONNECT, WTS_REMOTE_DISCONNECT, WTS_SESSION_LOCK,
            WTS_SESSION_LOGOFF, WTS_SESSION_LOGON, WTS_SESSION_UNLOCK,
        },
    },
};

/// The wait hint while the service stops: a running session is told that it
/// ends, and parts get some seconds to exit.
const STOP_HINT: Duration = Duration::from_secs(20);

/// What the service's main function runs: Windows starts it without a way to
/// hand it anything.
static MAIN: Mutex<Option<Main>> = Mutex::new(None);

struct Main {
    runtime: Runtime,
    service: Arc<Service>,
    shell: Shell,
    closing: Option<Box<dyn FnOnce() + Send>>,
}

/// Runs the service under the service control manager and returns once it has
/// stopped: [`Service::run`] with a pipe per interactive session, served for
/// the parts of the installed helper.exe under the names in `names` (also given
/// to the parts by [`UserLauncher`](super::UserLauncher)). If there is no
/// pairing, the service removes itself ([`Deps::remove`]); after a turn-off
/// that has happened already. `closing` is called once everything has ended,
/// before the service reports that it has stopped (to let the activity log
/// write its last lines). Call it outside a tokio runtime.
pub fn run_service(d: Deps, names: Arc<PipeTable>, closing: Option<Box<dyn FnOnce() + Send>>) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let image = install::exe_path(&*install::windows()).to_string_lossy().into_owned();
    let (diag, remove, sessions) = (d.diag.clone(), d.remove.clone(), d.sessions.clone());
    let s = Service::new(d);
    let (service, events, table, pipe_diag) = (s.clone(), s.clone(), names.clone(), diag.clone());
    let shell = Shell {
        event: Box::new(move |event, session| {
            let s = events.clone();
            async move { s.session_event(event, session).await }.boxed()
        }),
        pipes: Box::new(move |cancel, session, sid| {
            let (s, table, diag, image) = (s.clone(), table.clone(), pipe_diag.clone(), image.clone());
            async move {
                let serve = |conn| {
                    let (s, cancel) = (s.clone(), cancel.clone());
                    tokio::spawn(async move { s.serve_part(&cancel, session, conn).await });
                };
                let (name, who, opts) =
                    (SessionPipe { table, session }, ClientCheck { session, image }, PipeOpts::new(diag.clone()));
                if let (Err(e), Some(diag)) =
                    (serve_pipes(&cancel, &name, &pipe_sddl(&sid), &who, &opts, serve).await, &diag)
                {
                    diag(&format!("pipe of session {session}: {e}"));
                }
            }
            .boxed()
        }),
        remove,
        sessions,
        names,
        diag,
        every: RECONCILE_EVERY,
    };
    *MAIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Main { runtime, service, shell, closing });

    let mut name = wide(SERVICE_NAME)?;
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
        Default::default(),
    ];
    // SAFETY: the table ends with an empty entry and outlives the call.
    check(unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }).context("connect to the service manager")
}

/// The service's status at the service control manager.
struct ServiceStatus(SERVICE_STATUS_HANDLE);

impl ServiceStatus {
    fn set(&self, state: SERVICE_STATUS_CURRENT_STATE, code: u32) {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: match state {
                SERVICE_RUNNING => SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE,
                _ => 0,
            },
            // Not 0 is an error exit: the recovery actions restart the service.
            dwWin32ExitCode: if code == 0 { NO_ERROR } else { ERROR_SERVICE_SPECIFIC_ERROR },
            dwServiceSpecificExitCode: code,
            dwCheckPoint: 0,
            dwWaitHint: if state == SERVICE_STOP_PENDING { STOP_HINT.as_millis() as u32 } else { 0 },
        };
        // SAFETY: the handle comes from RegisterServiceCtrlHandlerExW and needs
        // no closing.
        unsafe { SetServiceStatus(self.0, &status) };
    }
}

unsafe extern "system" fn service_main(_: u32, _: *mut PWSTR) {
    let Some(Main { runtime, service, shell, closing }) = MAIN.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    let Ok(name) = wide(SERVICE_NAME) else { return };
    let (tx, controls) = mpsc::unbounded_channel::<Control>();
    // The handler may be called until the process ends, so it keeps the sender.
    let tx: *const mpsc::UnboundedSender<Control> = Box::leak(Box::new(tx));
    // SAFETY: name is NUL-terminated; handler uses tx as what it is.
    let handle = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(handler), tx.cast()) };
    if handle.is_null() {
        return;
    }
    let status = ServiceStatus(handle);
    status.set(SERVICE_START_PENDING, 0);
    let run = |cancel| async move { service.run(&cancel).await };
    let code = runtime.block_on(shell.execute(run, controls, |phase| match phase {
        Phase::Running => status.set(SERVICE_RUNNING, 0),
        Phase::StopPending => status.set(SERVICE_STOP_PENDING, 0),
    }));
    if let Some(closing) = closing {
        closing();
    }
    runtime.shutdown_background();
    status.set(SERVICE_STOPPED, code);
}

/// Hands on what the service control manager asks.
unsafe extern "system" fn handler(control: u32, event: u32, data: *mut c_void, context: *mut c_void) -> u32 {
    // SAFETY: context is the leaked sender from service_main.
    let tx = unsafe { &*context.cast::<mpsc::UnboundedSender<Control>>() };
    match control {
        SERVICE_CONTROL_INTERROGATE => {} // the status set last is right
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => drop(tx.send(Control::Stop)),
        SERVICE_CONTROL_SESSIONCHANGE => {
            let change = match event {
                WTS_SESSION_LOGON => Change::Logon,
                WTS_SESSION_LOGOFF => Change::Logoff,
                WTS_SESSION_LOCK => Change::Lock,
                WTS_SESSION_UNLOCK => Change::Unlock,
                WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => Change::Connect,
                WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => Change::Disconnect,
                _ => return NO_ERROR,
            };
            if !data.is_null() {
                // SAFETY: for a session change Windows passes this structure,
                // valid during the call.
                let session = unsafe { (*data.cast::<WTSSESSION_NOTIFICATION>()).dwSessionId };
                let _ = tx.send(Control::SessionChange { change, session });
            }
        }
        _ => return ERROR_CALL_NOT_IMPLEMENTED,
    }
    NO_ERROR
}

/// Whether this process was started by the service control manager.
pub fn is_windows_service() -> bool {
    own_session().is_ok_and(|id| id == 0) && parent_program().is_ok_and(|p| p.eq_ignore_ascii_case("services.exe"))
}

/// The file name of the program that started this process.
pub(super) fn parent_program() -> io::Result<String> {
    let all = processes()?;
    // SAFETY: it only returns a number.
    let own = unsafe { GetCurrentProcessId() };
    let find = |pid: u32| all.iter().find(|p| p.th32ProcessID == pid);
    let parent = find(own).and_then(|p| find(p.th32ParentProcessID)).ok_or(io::ErrorKind::NotFound)?;
    let end = parent.szExeFile.iter().position(|c| *c == 0).unwrap_or(parent.szExeFile.len());
    Ok(String::from_utf16_lossy(&parent.szExeFile[..end]))
}

/// The running processes.
fn processes() -> io::Result<Vec<PROCESSENTRY32W>> {
    // SAFETY: no pointers are passed.
    let h = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: h is a new handle that nobody else closes.
    let h = unsafe { OwnedHandle::from_raw_handle(h) };
    let mut entry = PROCESSENTRY32W { dwSize: mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut all = Vec::new();
    // SAFETY: h is open, entry has the size it says.
    let mut more = unsafe { Process32FirstW(h.as_raw_handle(), &mut entry) };
    while more != 0 {
        all.push(entry);
        // SAFETY: as above.
        more = unsafe { Process32NextW(h.as_raw_handle(), &mut entry) };
    }
    Ok(all)
}
