//! The Application event log, for the problems of the parts that have no
//! window. The source is not registered, so Event Viewer shows each message
//! after a note that its description is missing.

use nh_platform::winutil::wide;
use nh_session::LogFn;
use std::{ptr::null_mut, sync::Arc};
use windows_sys::Win32::{
    Foundation::HANDLE,
    System::EventLog::{DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_WARNING_TYPE},
};

/// The ID of every event.
const EVENT_ID: u32 = 1;

pub struct EventLog(HANDLE);

// SAFETY: Windows lets any thread use the handle, also several at once.
unsafe impl Send for EventLog {}
// SAFETY: as above.
unsafe impl Sync for EventLog {}

impl EventLog {
    /// Opens the log for `source`. If that fails, nothing is logged.
    pub fn open(source: &str) -> EventLog {
        let Ok(source) = wide(source) else { return EventLog(null_mut()) };
        // SAFETY: `source` ends with a zero.
        EventLog(unsafe { RegisterEventSourceW(std::ptr::null(), source.as_ptr()) })
    }

    pub fn warning(&self, text: &str) {
        let (false, Ok(text)) = (self.0.is_null(), wide(text.replace('\0', " "))) else { return };
        // SAFETY: the handle is open, and `text`, the only string, ends with a
        // zero.
        unsafe {
            ReportEventW(self.0, EVENTLOG_WARNING_TYPE, 0, EVENT_ID, null_mut(), 1, 0, &text.as_ptr(), std::ptr::null())
        };
    }

    pub fn log_fn(self) -> LogFn {
        let log = Arc::new(self);
        Arc::new(move |text| log.warning(text))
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
