//! Receives what each helper sees in its session: the app on screen and how
//! long the user has been idle.

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::os::windows::io::FromRawHandle;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use pact_windows::{SAMPLE_PIPE, Sample, wide};
use windows::Win32::Foundation::{CloseHandle, ERROR_PIPE_CONNECTED};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientSessionId, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::core::PCWSTR;

use crate::log;

/// Who may use the pipe. SYSTEM and administrators fully; logged-in users may
/// only read its properties and write data (0x12008b). Plain "write" would
/// also let them create pipe instances and pose as the service.
const PIPE_SDDL: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x12008b;;;IU)";

/// Samples older than this are ignored, such as from a helper that stopped.
const FRESH: Duration = Duration::from_secs(5);
const MAX_LINE: usize = 1024;

pub struct Received {
    pub sample: Sample,
    pub at: Instant,
}

/// The latest sample from each session.
pub type Samples = Arc<Mutex<HashMap<u32, Received>>>;

/// Programs on screen in some session where someone has been active within
/// `idle_limit`.
pub fn foreground_programs(samples: &Samples, idle_limit: Duration) -> Vec<String> {
    let samples = samples
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    samples
        .values()
        .filter(|received| received.at.elapsed() < FRESH)
        .filter(|received| Duration::from_secs(received.sample.idle_seconds) < idle_limit)
        .map(|received| received.sample.foreground_exe.clone())
        .filter(|exe| !exe.is_empty())
        .collect()
}

/// Accepts helper connections on a background thread, one thread per helper.
pub fn serve(samples: Samples) {
    thread::spawn(move || {
        let attributes = match pipe_security() {
            Ok(attributes) => attributes,
            Err(error) => {
                log(&format!("could not secure the sample pipe: {error}"));
                return;
            }
        };
        let mut first = true;
        loop {
            match accept(&attributes, first) {
                Ok((file, session)) => {
                    first = false;
                    let samples = Arc::clone(&samples);
                    thread::spawn(move || read_samples(file, session, &samples));
                }
                Err(error) => {
                    log(&format!("sample pipe error: {error}"));
                    thread::sleep(Duration::from_secs(5));
                }
            }
        }
    });
}

/// Holds the security descriptor for the life of the process.
struct PipeSecurity {
    attributes: SECURITY_ATTRIBUTES,
}

// SAFETY: the descriptor is never freed or modified after creation, so sharing
// the pointer between threads is sound.
unsafe impl Send for PipeSecurity {}

fn pipe_security() -> windows::core::Result<PipeSecurity> {
    let sddl = wide(PIPE_SDDL);
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `sddl` is NUL-terminated and outlives the call, and `descriptor`
    // is a valid out pointer. The descriptor is deliberately never freed.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )?;
    }
    Ok(PipeSecurity {
        attributes: SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        },
    })
}

/// Waits for one helper to connect, returning the connection and its session.
fn accept(security: &PipeSecurity, first: bool) -> windows::core::Result<(File, u32)> {
    let name = wide(SAMPLE_PIPE);
    let mut open_mode = PIPE_ACCESS_INBOUND;
    if first {
        // Fails if someone else already created the pipe to impersonate us.
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    // SAFETY: `name` is NUL-terminated and outlives the call, and the
    // attributes point to a descriptor that lives for the whole process.
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            0,
            4096,
            0,
            Some(&security.attributes),
        )
    };
    if pipe.is_invalid() {
        return Err(windows::core::Error::from_thread());
    }

    // SAFETY: `pipe` is a valid pipe handle we own.
    let connected = unsafe { ConnectNamedPipe(pipe, None) };
    if let Err(error) = connected
        && error.code() != ERROR_PIPE_CONNECTED.to_hresult()
    {
        // SAFETY: we own the handle and don't use it again.
        let _ = unsafe { CloseHandle(pipe) };
        return Err(error);
    }

    let mut session = 0;
    // SAFETY: `pipe` is connected and `session` is a valid out pointer.
    if let Err(error) = unsafe { GetNamedPipeClientSessionId(pipe, &mut session) } {
        // SAFETY: as above.
        let _ = unsafe { CloseHandle(pipe) };
        return Err(error);
    }
    // SAFETY: the File takes ownership of the handle and closes it when dropped.
    let file = unsafe { File::from_raw_handle(pipe.0) };
    Ok((file, session))
}

/// The session comes from Windows, not from the message, so a process can only
/// report for its own session.
fn read_samples(file: File, session: u32, samples: &Samples) {
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match (&mut reader).take(MAX_LINE as u64).read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if let Some(sample) = Sample::decode(&line) {
            let mut samples = samples
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            samples.insert(
                session,
                Received {
                    sample,
                    at: Instant::now(),
                },
            );
        }
    }
}
