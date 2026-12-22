//! A bright banner at the top of the screen the user is looking at. It stays
//! above every window, full-screen videos included, without taking the
//! keyboard away from what's in front, until clicked or for a while.
//!
//! Windows' own notifications are held back while something is full screen,
//! and a message box from a program in the background can open behind it.
//!
//! The exception is a game in exclusive full screen: a window above it makes
//! Windows switch the game out. The banner waits until the game leaves full
//! screen; the phone has the notifications meanwhile.

use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CreateFontIndirectW, CreateSolidBrush, DT_CALCRECT, DT_CENTER,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, DeleteObject, DrawTextW, EndPaint,
    FW_BOLD, FW_NORMAL, FW_SEMIBOLD, FillRect, GetDC, GetMonitorInfoW, HDC, HFONT, InvalidateRect,
    LOGFONTW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow, PAINTSTRUCT, ReleaseDC,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetForegroundWindow,
    GetMessageW, HWND_TOPMOST, IDC_HAND, IsWindowVisible, LoadCursorW, MB_ICONWARNING, MB_OK, MSG,
    MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE,
    SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetTimer, SetWindowPos,
    ShowWindow, WM_APP, WM_DESTROY, WM_ERASEBKGND, WM_LBUTTONUP, WM_PAINT, WM_TIMER, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::wide;

/// Messages shown at once, newest first.
const MAX_SHOWN: usize = 3;
/// Closes by itself this long after the last message.
const SHOWN_FOR: Duration = Duration::from_secs(10 * 60);
/// How often it climbs back above windows that came up over it.
const RAISE_EVERY_MS: u32 = 500;
/// A new message arrived.
const WM_REFRESH: u32 = WM_APP + 1;

/// Sizes in pixels at 100 % scaling.
const WIDTH: i32 = 560;
const PADDING: i32 = 18;
const GAP: i32 = 8;
const BORDER: i32 = 3;
const TOP_MARGIN: i32 = 24;
const BUTTON_PADDING_X: i32 = 14;
const BUTTON_PADDING_Y: i32 = 7;

// Colours are 0x00BBGGRR.
const AMBER: COLORREF = COLORREF(0x0024_BFFB);
const DARK_AMBER: COLORREF = COLORREF(0x0006_77D9);
const INK: COLORREF = COLORREF(0x0027_1811);
const MUTED_INK: COLORREF = COLORREF(0x0012_3F78);

struct Shared {
    /// The banner's window while it's up, as a number: window handles can't
    /// cross threads.
    window: Option<isize>,
    /// A thread is creating it.
    starting: bool,
    messages: Vec<String>,
    last: Option<Instant>,
    /// The button's label and the page it opens, from the latest message
    /// that had one.
    link: Option<(String, String)>,
    /// Where the button was last drawn, in the window.
    button: Option<RECT>,
}

static SHARED: Mutex<Shared> = Mutex::new(Shared {
    window: None,
    starting: false,
    messages: Vec::new(),
    last: None,
    link: None,
    button: None,
});

fn shared() -> std::sync::MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Shows `text` on the banner, opening it if needed, with a button for
/// `link` (label, address) if given. Returns at once.
pub fn show(text: &str, link: Option<(String, String)>) {
    let mut state = shared();
    if link.is_some() {
        state.link = link;
    }
    state.messages.insert(0, text.to_owned());
    state.messages.truncate(MAX_SHOWN);
    state.last = Some(Instant::now());
    match state.window {
        Some(window) => {
            // SAFETY: posting to a window that has just closed fails harmlessly.
            let _ = unsafe { PostMessageW(Some(hwnd(window)), WM_REFRESH, WPARAM(0), LPARAM(0)) };
        }
        None if !state.starting => {
            state.starting = true;
            thread::spawn(run);
        }
        // The starting thread reads the messages once its window is up.
        None => {}
    }
}

/// Whether a game runs in exclusive full screen, which a window above it
/// would switch out.
fn game_full_screen() -> bool {
    // SAFETY: no arguments; it only reports a state.
    unsafe { SHQueryUserNotificationState() }
        .is_ok_and(|state| state == QUNS_RUNNING_D3D_FULL_SCREEN)
}

/// How often to look whether the game has left full screen.
const WAIT_FOR_GAME: Duration = Duration::from_secs(2);

fn hwnd(number: isize) -> HWND {
    HWND(number as *mut _)
}

/// Creates the banner and runs its messages until it closes.
fn run() {
    while game_full_screen() {
        thread::sleep(WAIT_FOR_GAME);
    }
    // SAFETY: the class and window use static strings and a valid window
    // procedure; the window is used only on this thread, which pumps its
    // messages.
    unsafe {
        // Sharp text on scaled screens; sizes are scaled by hand below.
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // Opening a page from the button goes through the shell, which
        // wants COM on the thread.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let module = GetModuleHandleW(None).ok();
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: module.map(Into::into).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_HAND).unwrap_or_default(),
            lpszClassName: w!("PactBanner"),
            ..Default::default()
        };
        // Fails harmlessly when an earlier banner registered it.
        RegisterClassW(&class);
        let created = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            w!("PactBanner"),
            w!("Pact"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            module.map(Into::into),
            None,
        );
        let Ok(window) = created else {
            return fall_back();
        };
        {
            let mut state = shared();
            state.window = Some(window.0 as isize);
            state.starting = false;
        }
        place(window);
        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
        SetTimer(Some(window), 1, RAISE_EVERY_MS, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            DispatchMessageW(&message);
        }
    }
}

/// Without a banner, the plain message box: better than nothing.
fn fall_back() {
    while game_full_screen() {
        thread::sleep(WAIT_FOR_GAME);
    }
    let text = {
        let mut state = shared();
        state.starting = false;
        state.link = None;
        std::mem::take(&mut state.messages).join("\n\n")
    };
    let text = wide(&text);
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            w!("Pact"),
            // Not brought to the front: that would take the keyboard from
            // whatever is in use.
            MB_OK | MB_ICONWARNING,
        );
    }
}

/// Opens a page of the dashboard in the browser. Only web addresses.
fn open(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    let url = wide(url);
    // SAFETY: the address is NUL-terminated and outlives the call.
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(url.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Closes the banner and forgets its messages; the next one opens a new one.
fn close(window: HWND) {
    {
        let mut state = shared();
        state.window = None;
        state.messages.clear();
        state.link = None;
        state.button = None;
    }
    // SAFETY: called on the window's own thread.
    let _ = unsafe { DestroyWindow(window) };
}

/// Fonts for one scale.
struct Fonts {
    title: HFONT,
    body: HFONT,
    hint: HFONT,
    button: HFONT,
}

impl Fonts {
    fn new(scale: impl Fn(i32) -> i32) -> Fonts {
        let font = |size: i32, weight: u32| {
            let mut face = [0u16; 32];
            for (slot, unit) in face.iter_mut().zip("Segoe UI".encode_utf16()) {
                *slot = unit;
            }
            let description = LOGFONTW {
                lfHeight: -scale(size),
                lfWeight: weight as i32,
                lfQuality: CLEARTYPE_QUALITY,
                lfFaceName: face,
                ..Default::default()
            };
            // SAFETY: the description is fully initialised.
            unsafe { CreateFontIndirectW(&description) }
        };
        Fonts {
            title: font(15, FW_BOLD.0),
            body: font(20, FW_NORMAL.0),
            hint: font(13, FW_NORMAL.0),
            button: font(15, FW_SEMIBOLD.0),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for font in [self.title, self.body, self.hint, self.button] {
            // SAFETY: each font was created by `Fonts::new` and is no longer
            // selected into a device context.
            let _ = unsafe { DeleteObject(font.into()) };
        }
    }
}

/// Lays out the messages at `width`, drawing them unless `measure`. Returns
/// the height they need.
///
/// SAFETY: `dc` must be a valid device context.
unsafe fn draw(dc: HDC, width: i32, scale: &impl Fn(i32) -> i32, measure: bool) -> i32 {
    let messages = shared().messages.clone();
    let fonts = Fonts::new(scale);
    let padding = scale(PADDING);
    let mut y = padding;
    let block = |font: HFONT, colour: COLORREF, text: &str, y: &mut i32| {
        let mut text: Vec<u16> = text.encode_utf16().collect();
        let mut rect = RECT {
            left: padding,
            top: *y,
            right: width - padding,
            bottom: *y,
        };
        // SAFETY: the caller's device context; the font is selected back out
        // before `fonts` is dropped.
        unsafe {
            let previous = SelectObject(dc, font.into());
            SetTextColor(dc, colour);
            DrawTextW(
                dc,
                &mut text,
                &mut rect,
                DT_WORDBREAK | DT_NOPREFIX | DT_CALCRECT,
            );
            if !measure {
                DrawTextW(dc, &mut text, &mut rect, DT_WORDBREAK | DT_NOPREFIX);
            }
            SelectObject(dc, previous);
        }
        *y = rect.bottom + scale(GAP);
    };
    block(fonts.title, INK, "Pact", &mut y);
    for (index, message) in messages.iter().enumerate() {
        let colour = if index == 0 { INK } else { MUTED_INK };
        block(fonts.body, colour, message, &mut y);
    }
    let link = shared().link.clone();
    let Some((label, _)) = link else {
        if !measure {
            shared().button = None;
        }
        block(fonts.hint, MUTED_INK, "Click to close", &mut y);
        return y - scale(GAP) + padding;
    };
    // The button, then the hint beside it.
    let mut label: Vec<u16> = label.encode_utf16().collect();
    let mut size = RECT::default();
    let single = DT_SINGLELINE | DT_NOPREFIX;
    // SAFETY: the caller's device context; fonts and brushes are released
    // before returning.
    unsafe {
        let previous = SelectObject(dc, fonts.button.into());
        DrawTextW(dc, &mut label, &mut size, single | DT_CALCRECT);
        let button = RECT {
            left: padding,
            top: y + scale(4),
            right: padding + size.right + scale(BUTTON_PADDING_X) * 2,
            bottom: y + scale(4) + size.bottom + scale(BUTTON_PADDING_Y) * 2,
        };
        if !measure {
            let brush = CreateSolidBrush(INK);
            FillRect(dc, &button, brush);
            let _ = DeleteObject(brush.into());
            SetTextColor(dc, AMBER);
            let mut inside = button;
            DrawTextW(dc, &mut label, &mut inside, single | DT_CENTER | DT_VCENTER);
            SelectObject(dc, fonts.hint.into());
            SetTextColor(dc, MUTED_INK);
            let mut hint: Vec<u16> = "Click elsewhere to close".encode_utf16().collect();
            let mut beside = RECT {
                left: button.right + scale(BUTTON_PADDING_X),
                right: width - padding,
                ..button
            };
            DrawTextW(dc, &mut hint, &mut beside, single | DT_VCENTER);
            shared().button = Some(button);
        }
        SelectObject(dc, previous);
        button.bottom + padding
    }
}

/// Sizes the banner for its messages and puts it at the top of the screen
/// the user is looking at.
///
/// SAFETY: `window` must be the banner, on its own thread.
unsafe fn place(window: HWND) {
    // SAFETY: as the caller promises; the out structure is correctly sized.
    unsafe {
        let monitor = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return;
        }
        let screen = info.rcMonitor;
        // Moved onto that screen first, so its scaling is the one used.
        let _ = SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            screen.left,
            screen.top,
            1,
            1,
            SWP_NOACTIVATE,
        );
        let dpi = GetDpiForWindow(window).max(96) as i32;
        let scale = move |pixels: i32| pixels * dpi / 96;
        let width = scale(WIDTH).min(screen.right - screen.left);
        let dc = GetDC(Some(window));
        let height = draw(dc, width, &scale, true);
        ReleaseDC(Some(window), dc);
        let left = screen.left + (screen.right - screen.left - width) / 2;
        let _ = SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            left,
            screen.top + scale(TOP_MARGIN),
            width,
            height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
        let _ = InvalidateRect(Some(window), None, true);
    }
}

/// SAFETY: `window` must be the banner, on its own thread.
unsafe fn paint(window: HWND) {
    // SAFETY: as the caller promises; brushes are deleted after use.
    unsafe {
        let mut paint = PAINTSTRUCT::default();
        let dc = BeginPaint(window, &mut paint);
        let dpi = GetDpiForWindow(window).max(96) as i32;
        let scale = move |pixels: i32| pixels * dpi / 96;
        let mut area = RECT::default();
        let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(window, &mut area);
        let border = CreateSolidBrush(DARK_AMBER);
        FillRect(dc, &area, border);
        let _ = DeleteObject(border.into());
        let edge = scale(BORDER);
        let inside = RECT {
            left: area.left + edge,
            top: area.top + edge,
            right: area.right - edge,
            bottom: area.bottom - edge,
        };
        let fill = CreateSolidBrush(AMBER);
        FillRect(dc, &inside, fill);
        let _ = DeleteObject(fill.into());
        SetBkMode(dc, TRANSPARENT);
        draw(dc, area.right - area.left, &scale, false);
        let _ = EndPaint(window, &paint);
    }
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: Windows calls this on the banner's own thread.
    unsafe {
        match message {
            WM_PAINT => {
                paint(window);
                LRESULT(0)
            }
            // Painted whole in WM_PAINT; erasing first would flicker.
            WM_ERASEBKGND => LRESULT(1),
            WM_REFRESH => {
                place(window);
                LRESULT(0)
            }
            WM_TIMER => {
                let expired = shared().last.is_none_or(|at| at.elapsed() >= SHOWN_FOR);
                if expired {
                    close(window);
                } else if game_full_screen() {
                    // Out of the game's way until it leaves full screen.
                    if IsWindowVisible(window).as_bool() {
                        let _ = ShowWindow(window, SW_HIDE);
                    }
                } else {
                    // Back above anything that came up over it, such as a
                    // video switching to full screen.
                    let _ = SetWindowPos(
                        window,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                    );
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                // Client coordinates, as two signed 16-bit halves.
                let x = i32::from(lparam.0 as u16 as i16);
                let y = i32::from((lparam.0 >> 16) as u16 as i16);
                let (button, link) = {
                    let state = shared();
                    (state.button, state.link.clone())
                };
                if let (Some(button), Some((_, url))) = (button, link)
                    && (button.left..button.right).contains(&x)
                    && (button.top..button.bottom).contains(&y)
                {
                    open(&url);
                }
                close(window);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(window, message, wparam, lparam),
        }
    }
}
