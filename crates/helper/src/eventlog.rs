//! Where the problems of the parts that have no window go: the Application
//! event log of Windows, and on Linux stderr, which systemd puts in its
//! journal (`journalctl -t newhelp`, or `-u` with the unit).

#[cfg(windows)]
pub use windows::log_fn;

/// Writes warnings, a line each.
#[cfg(not(windows))]
pub fn log_fn() -> nh_session::LogFn {
    use std::io::Write;
    std::sync::Arc::new(|text| {
        // The number tells the journal that it is a warning. Nobody is left to
        // tell if it fails.
        let _ = writeln!(std::io::stderr(), "<4>{}", text.replace(['\0', '\r', '\n'], " "));
    })
}

#[cfg(windows)]
mod windows {
    use nh_platform::{install::SERVICE_NAME, winutil::wide};
    use nh_session::LogFn;
    use std::{ptr::null_mut, sync::Arc};
    use windows_sys::Win32::{
        Foundation::HANDLE,
        System::EventLog::{DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_WARNING_TYPE},
    };

    /// The ID of every event.
    const EVENT_ID: u32 = 1;

    /// Writes warnings to the event log. The source is not registered, so Event
    /// Viewer shows each message after a note that its description is missing.
    pub fn log_fn() -> LogFn {
        let log = Arc::new(EventLog::open(SERVICE_NAME));
        Arc::new(move |text| log.warning(text))
    }

    struct EventLog(HANDLE);

    // SAFETY: Windows lets any thread use the handle, also several at once.
    unsafe impl Send for EventLog {}
    // SAFETY: as above.
    unsafe impl Sync for EventLog {}

    impl EventLog {
        /// Opens the log for `source`. If that fails, nothing is logged.
        fn open(source: &str) -> EventLog {
            let Ok(source) = wide(source) else { return EventLog(null_mut()) };
            // SAFETY: `source` ends with a zero.
            EventLog(unsafe { RegisterEventSourceW(std::ptr::null(), source.as_ptr()) })
        }

        fn warning(&self, text: &str) {
            let (false, Ok(text)) = (self.0.is_null(), wide(text.replace('\0', " "))) else { return };
            let (strings, sid, data) = (&text.as_ptr(), null_mut(), std::ptr::null());
            // SAFETY: the handle is open, and `text`, the only string, ends with
            // a zero.
            unsafe { ReportEventW(self.0, EVENTLOG_WARNING_TYPE, 0, EVENT_ID, sid, 1, 0, strings, data) };
        }
    }

    impl Drop for EventLog {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: opened by `open`, closed once.
                unsafe { DeregisterEventSource(self.0) };
            }
        }
    }
}
