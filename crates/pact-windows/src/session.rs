//! What a program in the user's session can see and do there: the program in
//! front, idle time, locking, and messages.

use std::path::Path;
use std::thread;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND,
    MB_TOPMOST, MessageBoxW,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::{Sample, wide};

/// What's in front in this session, and how long since the last input.
pub fn sample() -> Sample {
    Sample {
        foreground_exe: foreground_exe().unwrap_or_default(),
        idle_seconds: idle_seconds(),
    }
}

/// The file name of the program whose window is in front.
pub fn foreground_exe() -> Option<String> {
    // SAFETY: the window handle is only used to look up its process id, the
    // process handle is checked and closed, and the buffer and its length
    // match.
    unsafe {
        let window = GetForegroundWindow();
        if window.is_invalid() {
            return None;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(window, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let named = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(process);
        named.ok()?;
        let path = String::from_utf16_lossy(&buffer[..length as usize]);
        Path::new(&path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
    }
}

/// Seconds since the last keyboard or mouse input in this session.
pub fn idle_seconds() -> u64 {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a valid, correctly sized out structure.
    unsafe {
        if !GetLastInputInfo(&mut info).as_bool() {
            return 0;
        }
        // Both are milliseconds since boot and wrap every 49.7 days.
        u64::from(GetTickCount().wrapping_sub(info.dwTime)) / 1000
    }
}

/// Locks this session. Returns the error, if any.
pub fn lock() -> Result<(), String> {
    // SAFETY: LockWorkStation takes no arguments.
    unsafe { LockWorkStation() }.map_err(|e| e.to_string())
}

/// Beeps and shows a message on its own thread: the dialog blocks until
/// dismissed, and an ignored one must not hold anything up.
pub fn show(text: &str) {
    let text = wide(text);
    thread::spawn(move || {
        // SAFETY: `text` and the title outlive the call, and both are
        // NUL-terminated.
        unsafe {
            // Dialogs can stay hidden behind full-screen games; sound can't.
            let _ = MessageBeep(MB_ICONWARNING);
            MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                w!("Pact"),
                MB_OK | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND,
            );
        }
    });
}
