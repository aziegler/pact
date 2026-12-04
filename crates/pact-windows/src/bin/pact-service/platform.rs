//! What the shared agent needs from Windows: what's on screen (from the
//! helpers), what's running, closing programs and showing messages. Locking is
//! the helpers' job, since only a process in a session can lock it.

use std::ffi::c_void;

use pact_agent::{Platform, Process, Sample};
use pact_windows::wide;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::RemoteDesktop::{
    WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTSActive, WTSEnumerateSessionsW, WTSFreeMemory,
    WTSSendMessageW,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MESSAGEBOX_RESULT,
};
use windows::core::PCWSTR;

use crate::log;
use crate::samples::{Samples, fresh};

pub struct Windows {
    samples: Samples,
}

impl Windows {
    pub fn new(samples: Samples) -> Self {
        Windows { samples }
    }
}

impl Platform for Windows {
    fn samples(&mut self) -> Vec<Sample> {
        fresh(&self.samples)
    }

    fn processes(&mut self) -> Vec<Process> {
        running_processes()
    }

    fn terminate(&mut self, process: &Process) -> bool {
        terminate(process.pid)
    }

    fn notify(&mut self, text: &str) {
        show(&active_sessions(), text);
    }

    /// The helper in each session locks it.
    fn lock(&mut self) {}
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

/// Every running program's process id and file name, in all sessions.
fn running_processes() -> Vec<Process> {
    let mut found = Vec::new();
    // SAFETY: the snapshot handle is closed below, and `entry` has its size
    // set as the API requires.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let length = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            found.push(Process {
                pid: entry.th32ProcessID,
                exe: String::from_utf16_lossy(&entry.szExeFile[..length]),
            });
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    found
}

fn terminate(pid: u32) -> bool {
    // SAFETY: the handle is checked, used once and closed.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let closed = TerminateProcess(process, 1).is_ok();
        let _ = CloseHandle(process);
        closed
    }
}

/// Shows a message in every logged-in session without waiting for an answer.
/// It comes from the service, so it appears even if the helper isn't running.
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
                MB_OK | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND,
                0,
                &mut response,
                false,
            )
        };
    }
}
