//! Which programs are playing sound, so a video playing behind another
//! window, or on a second screen, still counts.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::Interface;

/// Asking every second would be wasteful; sound rarely starts and stops
/// faster than this matters.
const REFRESH: Duration = Duration::from_secs(5);
/// Below this, a session is open but silent (a paused video, for instance).
const SILENT: f32 = 0.001;

static CACHE: Mutex<Option<(Instant, Vec<String>)>> = Mutex::new(None);

/// The file names of the programs playing sound now, on any output.
pub fn playing() -> Vec<String> {
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, names)) = cache.as_ref()
        && at.elapsed() < REFRESH
    {
        return names.clone();
    }
    let names = sounding().unwrap_or_default();
    *cache = Some((Instant::now(), names.clone()));
    names
}

fn sounding() -> windows::core::Result<Vec<String>> {
    let mut names = Vec::new();
    // SAFETY: COM is set up for this thread before use (already set up in
    // another mode is fine), and every interface comes from a successful
    // call and is released when dropped.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        for d in 0..devices.GetCount()? {
            let Ok(device) = devices.Item(d) else {
                continue;
            };
            let Ok(manager) = device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                continue;
            };
            let Ok(sessions) = manager.GetSessionEnumerator() else {
                continue;
            };
            for s in 0..sessions.GetCount()? {
                let Ok(session) = sessions.GetSession(s) else {
                    continue;
                };
                if session.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                let loud = session
                    .cast::<IAudioMeterInformation>()
                    .and_then(|meter| meter.GetPeakValue())
                    .is_ok_and(|peak| peak > SILENT);
                if !loud {
                    continue;
                }
                let Ok(control) = session.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                // System sounds have no process of their own.
                if let Some(name) = control.GetProcessId().ok().and_then(crate::session::exe_of)
                    && !names.contains(&name)
                {
                    names.push(name);
                }
            }
        }
    }
    Ok(names)
}
