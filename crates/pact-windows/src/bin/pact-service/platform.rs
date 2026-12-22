//! What the shared agent needs from Windows: what's on screen (from the
//! helpers), what's running, closing programs and showing messages. Locking is
//! the helpers' job, since only a process in a session can lock it.

use std::ffi::c_void;

use pact_agent::browser::{self, Closer};
use pact_agent::{Link, Platform, Process, Sample};
use pact_windows::{data_dir, post_notice, processes, wide};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSActive, WTSEnumerateSessionsW, WTSFreeMemory,
    WTSSendMessageW,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MESSAGEBOX_RESULT};
use windows::core::PCWSTR;

use crate::log;
use crate::samples::{Samples, fresh};

pub struct Windows {
    samples: Samples,
    closer: Closer,
}

impl Windows {
    pub fn new(samples: Samples) -> Self {
        Windows {
            samples,
            closer: Closer::new(&data_dir()),
        }
    }
}

impl Platform for Windows {
    fn samples(&mut self) -> Vec<Sample> {
        fresh(&self.samples)
    }

    fn processes(&mut self) -> Vec<Process> {
        let mut all = processes::running();
        all.extend(browser::open_sites(&fresh(&self.samples)));
        all
    }

    fn close(&mut self, process: &Process, page: Option<&str>) -> bool {
        self.closer
            .close(process, page)
            .unwrap_or_else(|| self.terminate(process))
    }

    fn terminate(&mut self, process: &Process) -> bool {
        processes::terminate(process.pid)
    }

    /// Through the helpers' banner, which stays above full-screen windows;
    /// straight from the service when no helper is running.
    fn notify(&mut self, text: &str) {
        self.show(text, None);
    }

    fn notify_with_link(&mut self, text: &str, link: &Link) {
        self.show(text, Some((link.label.clone(), link.url.clone())));
    }

    /// The helper in each session locks it.
    fn lock(&mut self) {}
}

impl Windows {
    /// The helpers' banner, or the service's own message box.
    fn show(&mut self, text: &str, link: Option<(String, String)>) {
        if !fresh(&self.samples).is_empty() {
            match post_notice(text, link) {
                Ok(()) => return,
                Err(error) => log(&format!(
                    "could not leave a message for the helpers: {error}"
                )),
            }
        }
        // Without a helper there's nowhere for a button.
        show(&active_sessions(), text);
    }
}

/// The sessions someone is logged in to and using.
pub fn active_sessions() -> Vec<u32> {
    let mut info: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: both out pointers are valid. On success `info` points to
    // `count` entries, which are copied out before being freed.
    unsafe {
        if let Err(error) =
            WTSEnumerateSessionsW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut info, &mut count)
        {
            log(&format!("could not list sessions: {error}"));
            return Vec::new();
        }
        let sessions = std::slice::from_raw_parts(info, count as usize)
            .iter()
            .filter(|session| session.State == WTSActive)
            .map(|session| session.SessionId)
            .collect();
        WTSFreeMemory(info.cast::<c_void>());
        sessions
    }
}

/// Shows a message box in every logged-in session without waiting for an
/// answer. Only used when no helper is running: it can open behind a
/// full-screen window.
fn show(sessions: &[u32], text: &str) {
    let title = wide("Pact");
    let message = wide(text);
    // Lengths are in bytes, without the terminating NUL.
    let title_bytes = ((title.len() - 1) * 2) as u32;
    let message_bytes = ((message.len() - 1) * 2) as u32;
    for &session in sessions {
        let mut response = MESSAGEBOX_RESULT::default();
        // SAFETY: both strings outlive the call, which doesn't wait.
        let _ = unsafe {
            WTSSendMessageW(
                Some(WTS_CURRENT_SERVER_HANDLE),
                session,
                PCWSTR(title.as_ptr()),
                title_bytes,
                PCWSTR(message.as_ptr()),
                message_bytes,
                // Not brought to the front: the service can't tell whether a
                // game is in full screen, and that would switch it out.
                MB_OK | MB_ICONWARNING,
                0,
                &mut response,
                false,
            )
        };
    }
}
