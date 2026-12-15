//! Running programs, and closing them.

use pact_agent::Process;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};

/// Every running program's process id and file name, in all sessions.
pub fn running() -> Vec<Process> {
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

/// Ends every copy of a program of Pact's, so its file can be replaced.
pub fn end_all(exe: &str) {
    for process in running() {
        if process.exe.eq_ignore_ascii_case(exe) {
            terminate(process.pid);
        }
    }
}

/// Closes a program. Without administrator rights, only the user's own.
pub fn terminate(pid: u32) -> bool {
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
