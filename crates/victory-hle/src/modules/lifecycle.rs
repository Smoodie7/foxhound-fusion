//! The title's life cycle. A console title is never told it is closing:
//! quitting it or launching a new game first constrains it (its
//! constrained-change routines run), then suspends it (its suspend routines
//! run, and it has a second to save) and then ends the process. Closing the
//! title's window does the same here; a new launch then starts `victory`
//! again, which waits for this process to be gone.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, HMENU};
use windows_sys::core::{PCSTR, PCWSTR, w};

use crate::{HleModule, hle_export};

/// A suspend routine (`quiesced`) or a constrained-change routine
/// (`constrained`): both take a flag and the title's context.
type Routine = extern "system" fn(flag: u8, context: *mut c_void);

/// Registration id, routine and context.
type Registration = (usize, Routine, usize);

/// Each suspend routine.
static ROUTINES: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

/// Each constrained-change routine.
static CONSTRAINED: Mutex<Vec<Registration>> = Mutex::new(Vec::new());

fn routines() -> MutexGuard<'static, Vec<Registration>> {
    ROUTINES.lock().unwrap_or_else(|e| e.into_inner())
}

fn constrained() -> MutexGuard<'static, Vec<Registration>> {
    CONSTRAINED.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long the console lets suspend routines run before it ends the title.
const SUSPEND_DEADLINE: Duration = Duration::from_secs(1);

const ERROR_INVALID_PARAMETER: u32 = 87;

/// Adds `routine` to `list` and writes its registration id.
fn register(
    mut list: MutexGuard<'static, Vec<Registration>>,
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    let Some(routine) = routine else {
        return ERROR_INVALID_PARAMETER;
    };
    if registration.is_null() {
        return ERROR_INVALID_PARAMETER;
    }
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    list.push((id, routine, context as usize));
    // SAFETY: checked non-null; the title passes room for its registration.
    unsafe { registration.write(id) };
    0
}

pub extern "system" fn RegisterAppStateChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(routines(), routine, context, registration)
}

pub extern "system" fn UnregisterAppStateChangeNotification(registration: usize) {
    routines().retain(|&(id, ..)| id != registration);
}

/// The host's own version never calls the routine (a desktop app is never
/// constrained), so a title waiting for it would never suspend.
pub extern "system" fn RegisterAppConstrainedChangeNotification(
    routine: Option<Routine>,
    context: *mut c_void,
    registration: *mut usize,
) -> u32 {
    register(constrained(), routine, context, registration)
}

pub extern "system" fn UnregisterAppConstrainedChangeNotification(registration: usize) {
    constrained().retain(|&(id, ..)| id != registration);
}

/// The window procedure a title window had before ours.
const TITLE_PROC: PCWSTR = w!("victory.wndproc");

pub extern "system" fn CreateWindowExW(
    ex_style: u32,
    class: PCWSTR,
    name: PCWSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExW(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    hwnd
}

/// See [`CreateWindowExW`].
pub extern "system" fn CreateWindowExA(
    ex_style: u32,
    class: PCSTR,
    name: PCSTR,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let (x, y, width, height) = fit(parent, x, y, width, height);
    // SAFETY: the title's own arguments, forwarded (the size fitted).
    let hwnd = unsafe {
        wm::CreateWindowExA(
            ex_style, class, name, style, x, y, width, height, parent, menu, instance, param,
        )
    };
    hook(hwnd);
    hwnd
}

/// A console title sizes its window to its render target (
/// the title: 3840x2160 on a Series X), which can exceed the host's screen.
/// A top-level window larger than the work area is shrunk to fit, keeping
/// its proportions, and centred; what it shows is scaled to it (the swap
/// chain stretches). `VICTORY_WINDOW_MAX=WIDTHxHEIGHT` applies a smaller
/// limit without changing the title's render targets.
fn fit(parent: HWND, x: i32, y: i32, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let mut area = RECT::default();
    // SAFETY: `area` receives the primary monitor's work area.
    let known =
        unsafe { wm::SystemParametersInfoW(wm::SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
    let limit = window_limit();
    let fitted = fit_with_limit(&area, width, height, limit);
    if !parent.is_null() || known == 0 || fitted == (width, height) {
        return (x, y, width, height);
    }
    tracing::info!(width, height, to = ?fitted, ?limit, "title window fitted to the screen");
    let (w, h) = fitted;
    let left = area.left + (area.right - area.left - w) / 2;
    let top = area.top + (area.bottom - area.top - h) / 2;
    (left, top, w, h)
}

fn parse_window_limit(value: &str) -> Option<(i32, i32)> {
    let (width, height) = value.trim().split_once(['x', 'X'])?;
    let (width, height) = (width.trim().parse().ok()?, height.trim().parse().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

fn window_limit() -> Option<(i32, i32)> {
    static LIMIT: std::sync::OnceLock<Option<(i32, i32)>> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let value = std::env::var_os("VICTORY_WINDOW_MAX")?;
        let parsed = value.to_str().and_then(parse_window_limit);
        if parsed.is_none() {
            tracing::warn!(
                ?value,
                "ignoring invalid VICTORY_WINDOW_MAX; expected positive WIDTHxHEIGHT"
            );
        }
        parsed
    })
}

fn fit_with_limit(
    area: &RECT,
    width: i32,
    height: i32,
    limit: Option<(i32, i32)>,
) -> (i32, i32) {
    let Some((max_width, max_height)) = limit else {
        return fit_into(area, width, height);
    };
    let bounded = RECT {
        left: 0,
        top: 0,
        right: (area.right - area.left).min(max_width),
        bottom: (area.bottom - area.top).min(max_height),
    };
    fit_into(&bounded, width, height)
}

/// `width` x `height` scaled down to fit `area`, or unchanged if it fits
/// (or is `CW_USEDEFAULT`).
fn fit_into(area: &RECT, width: i32, height: i32) -> (i32, i32) {
    let (aw, ah) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 || aw <= 0 || ah <= 0 || (width <= aw && height <= ah) {
        return (width, height);
    }
    let scale = f64::min(
        f64::from(aw) / f64::from(width),
        f64::from(ah) / f64::from(height),
    );
    (
        (f64::from(width) * scale) as i32,
        (f64::from(height) * scale) as i32,
    )
}

/// Puts our procedure in front of the title's.
fn hook(hwnd: HWND) {
    if hwnd.is_null() {
        return;
    }
    keep_awake();
    // SAFETY: a window this thread just created. The title's procedure is
    // stored before ours can run.
    unsafe {
        let title = wm::GetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC);
        wm::SetPropW(hwnd, TITLE_PROC, title as *mut c_void);
        wm::SetWindowLongPtrW(hwnd, wm::GWLP_WNDPROC, window_proc as *const () as isize);
    }
}

/// The console does not sleep while a title runs; Windows does, and a
/// gamepad alone does not reset its idle timer (the keyboard and mouse do),
/// so a pad-only session slept mid-game. Keep the system and the display
/// awake on the title's own thread, which lives as long as the title does;
/// the process's end clears it (`VICTORY_KEEP_AWAKE=0`: as before).
fn keep_awake() {
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
    };
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_KEEP_AWAKE").is_none_or(|v| v != "0")) {
        return;
    }
    // SAFETY: a plain power request on the calling thread.
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED | ES_DISPLAY_REQUIRED) };
}

/// `VICTORY_DISPLAY` (the launcher's "Display"), read once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Display {
    /// Anything else: the window as the title made it.
    Title,
    /// `fullscreen`: a window without a frame that fills its monitor.
    Fill,
    /// `borderless`: without a frame at the picture's size (smaller where the
    /// monitor is), centred.
    Borderless,
}

fn display() -> Display {
    static MODE: std::sync::OnceLock<Display> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_DISPLAY").as_deref() {
        Ok("fullscreen") => Display::Fill,
        Ok("borderless") => Display::Borderless,
        _ => Display::Title,
    })
}

/// The title window [`display_later`] took (0: none yet).
static SHOWN: AtomicUsize = AtomicUsize::new(0);

/// Set by the first placement of [`SHOWN`]: from then on it keeps its place
/// and its missing frame ([`window_proc`]), whatever the title asks.
static PLACED: AtomicBool = AtomicBool::new(false);

/// Whether `hwnd` is the placed window that keeps its place.
fn kept(hwnd: HWND) -> bool {
    PLACED.load(Ordering::Acquire) && SHOWN.load(Ordering::Acquire) == hwnd as usize
}

/// Fullscreen presentation fits the picture inside the monitor when their
/// aspect ratios differ. Applied to the title's first top-level window it
/// brings to the front (the first it makes is not that one: run soak1 kept its
/// title bar), 3 s after that and again at 10 s: the title gives it its size in
/// its first seconds. A window taken before that is gone or hidden by then (a
/// splash screen) gives way to the next one brought to the front. After the
/// first placement the window holds it: a size or a frame the title (or
/// Windows, on a change of display mode or scaling) gives it later is put back
/// at once, so a late resize no longer leaves it smaller than the monitor.
/// (The launcher did this from its own process before, changing another
/// program's window: one of the things antivirus programs count against an
/// unsigned program.)
fn display_later(hwnd: HWND) {
    if display() == Display::Title || !top_level(hwnd) {
        return;
    }
    let at = hwnd as usize;
    let before = SHOWN.load(Ordering::Acquire);
    // SAFETY: a plain query; a handle that is gone reads as not visible.
    if before == at || (before != 0 && unsafe { wm::IsWindowVisible(before as HWND) } != 0) {
        return;
    }
    if SHOWN.compare_exchange(before, at, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    PLACED.store(false, Ordering::Release);
    let _ = std::thread::Builder::new().name("victory-display".into()).spawn(move || {
        for (wait, front) in [(3, true), (7, false)] {
            std::thread::sleep(Duration::from_secs(wait));
            if SHOWN.load(Ordering::Acquire) != at {
                return;
            }
            // SAFETY: plain calls on the title's window; one that is gone
            // is left alone.
            unsafe { apply_display(at as HWND, front) };
        }
    });
}

/// A window of the title's own (not a child, not a tool window).
fn top_level(hwnd: HWND) -> bool {
    // SAFETY: plain queries on a window handle.
    unsafe {
        let style = wm::GetWindowLongPtrW(hwnd, wm::GWL_STYLE) as u32;
        let ex = wm::GetWindowLongPtrW(hwnd, wm::GWL_EXSTYLE) as u32;
        style & wm::WS_CHILD == 0 && ex & wm::WS_EX_TOOLWINDOW == 0
    }
}

/// The styles a placed window keeps of what it had: its state and clipping,
/// nothing that draws a frame (title bar, sizing border, edges).
fn frameless(style: u32) -> u32 {
    let kept = wm::WS_MINIMIZE | wm::WS_VISIBLE | wm::WS_DISABLED | wm::WS_CLIPCHILDREN;
    style & kept | wm::WS_POPUP | wm::WS_CLIPSIBLINGS
}

/// Extended styles without the edges Windows draws around a window.
fn edgeless(ex: u32) -> u32 {
    ex & !(wm::WS_EX_DLGMODALFRAME | wm::WS_EX_WINDOWEDGE | wm::WS_EX_CLIENTEDGE | wm::WS_EX_STATICEDGE)
}

/// Where a placed window goes on `monitor`: all of it ([`Display::Fill`]), or
/// a picture of `client` pixels (at least 320x180), smaller where the monitor
/// is, centred.
fn placement(monitor: &RECT, client: Option<(i32, i32)>) -> RECT {
    let (aw, ah) = (monitor.right - monitor.left, monitor.bottom - monitor.top);
    let (w, h) = match client {
        None => (aw, ah),
        Some((cw, ch)) => {
            let (cw, ch) = (f64::from(cw.max(320)), f64::from(ch.max(180)));
            let fit = (f64::from(aw) / cw).min(f64::from(ah) / ch).min(1.0);
            ((cw * fit) as i32, (ch * fit) as i32)
        }
    };
    let (left, top) = (monitor.left + (aw - w) / 2, monitor.top + (ah - h) / 2);
    RECT { left, top, right: left + w, bottom: top + h }
}

/// The whole of the monitor that holds most of `area` (the nearest one if
/// none does).
fn monitor_of(area: &RECT) -> Option<RECT> {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
    // SAFETY: an out structure of the size it says.
    unsafe {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = size_of::<MONITORINFO>() as u32;
        (GetMonitorInfoW(MonitorFromRect(area, MONITOR_DEFAULTTONEAREST), &mut info) != 0).then_some(info.rcMonitor)
    }
}

/// Places `hwnd` as [`display`] says and from then on keeps it there. A
/// maximized window is restored first (else Windows puts it back over the
/// work area, under the taskbar, and restores it to its old size later); a
/// minimized one only loses its frame and takes its place when it comes back.
unsafe fn apply_display(hwnd: HWND, front: bool) {
    // SAFETY: (the caller's) a window handle, checked first; out
    // structures of the sizes the calls take.
    unsafe {
        if wm::IsWindow(hwnd) == 0 {
            return;
        }
        if wm::IsZoomed(hwnd) != 0 {
            wm::ShowWindow(hwnd, wm::SW_RESTORE);
        }
        let style = wm::GetWindowLongPtrW(hwnd, wm::GWL_STYLE) as u32;
        let ex = wm::GetWindowLongPtrW(hwnd, wm::GWL_EXSTYLE) as u32;
        // Before the styles change: from here on `window_proc` holds them.
        PLACED.store(true, Ordering::Release);
        wm::SetWindowLongPtrW(hwnd, wm::GWL_STYLE, frameless(style) as isize);
        wm::SetWindowLongPtrW(hwnd, wm::GWL_EXSTYLE, edgeless(ex) as isize);
        if wm::IsIconic(hwnd) != 0 {
            wm::SetWindowPos(hwnd, std::ptr::null_mut(), 0, 0, 0, 0, wm::SWP_FRAMECHANGED | wm::SWP_NOMOVE | wm::SWP_NOSIZE | wm::SWP_NOZORDER);
            return;
        }
        let mut now: RECT = std::mem::zeroed();
        wm::GetWindowRect(hwnd, &mut now);
        let Some(monitor) = monitor_of(&now) else { return };
        let client = (display() == Display::Borderless).then(|| {
            let mut c: RECT = std::mem::zeroed();
            wm::GetClientRect(hwnd, &mut c);
            (c.right, c.bottom)
        });
        let to = placement(&monitor, client);
        let placed = wm::SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            to.left,
            to.top,
            to.right - to.left,
            to.bottom - to.top,
            wm::SWP_FRAMECHANGED | wm::SWP_SHOWWINDOW,
        );
        if front {
            wm::SetForegroundWindow(hwnd);
        }
        // The window's size as it ends up (the swap chain's buffers keep the picture's size;
        // the system scales them to it).
        let mut c: RECT = std::mem::zeroed();
        wm::GetClientRect(hwnd, &mut c);
        tracing::info!(
            display = if client.is_none() { "fullscreen" } else { "borderless" },
            placed = placed != 0,
            window = ?(c.right - c.left, c.bottom - c.top),
            monitor = ?(monitor.right - monitor.left, monitor.bottom - monitor.top),
            "the title's window was styled for the display choice"
        );
    }
}

/// [`Display::Fill`]: a move or a resize of the placed window (the title's, or
/// Windows' on a change of display mode or scaling) is made the whole monitor
/// it lands on. Not while it is minimized, nor the move that minimizes it.
///
/// # Safety
/// `pos` is the `WINDOWPOS` of a `WM_WINDOWPOSCHANGING` for `hwnd`.
unsafe fn hold_fill(hwnd: HWND, pos: *mut wm::WINDOWPOS) {
    let both = wm::SWP_NOMOVE | wm::SWP_NOSIZE;
    // SAFETY: (the caller's) the message's own structure; plain queries.
    unsafe {
        let pos = &mut *pos;
        if pos.flags & both == both || wm::IsIconic(hwnd) != 0 || pos.x <= -32000 {
            return;
        }
        let mut now: RECT = std::mem::zeroed();
        wm::GetWindowRect(hwnd, &mut now);
        let (x, y) = if pos.flags & wm::SWP_NOMOVE != 0 { (now.left, now.top) } else { (pos.x, pos.y) };
        let (w, h) = if pos.flags & wm::SWP_NOSIZE != 0 { (now.right - now.left, now.bottom - now.top) } else { (pos.cx, pos.cy) };
        let Some(m) = monitor_of(&RECT { left: x, top: y, right: x + w, bottom: y + h }) else { return };
        (pos.x, pos.y, pos.cx, pos.cy) = (m.left, m.top, m.right - m.left, m.bottom - m.top);
        pos.flags &= !both;
    }
}

/// A frame the title gives the placed window back is taken away again.
///
/// # Safety
/// `change` is the `STYLESTRUCT` of a `WM_STYLECHANGING` whose `which` it is.
unsafe fn hold_frameless(which: WPARAM, change: *mut wm::STYLESTRUCT) {
    // SAFETY: (the caller's) the message's own structure.
    let change = unsafe { &mut *change };
    match which as i32 {
        wm::GWL_STYLE => change.styleNew = frameless(change.styleNew),
        wm::GWL_EXSTYLE => change.styleNew = edgeless(change.styleNew),
        _ => {}
    }
}

/// `VICTORY_LAUNCHER_KEYS=1` (set by the launcher): F1 and F2 pressed in the
/// title's window are told on standard output (`victory-key F1`), where the
/// launcher reads them, and the launcher may come to the front (its menu).
/// The launcher used to read the keyboard itself, from outside the game: a
/// keylogger's pattern to antivirus programs.
fn tell_launcher(wparam: WPARAM, lparam: LPARAM) -> bool {
    use std::io::Write;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let key = match wparam {
        0x70 => "F1",
        0x71 => "F2",
        _ => return false,
    };
    // Held keys repeat: only the first press.
    if lparam & (1 << 30) != 0 || !*ON.get_or_init(|| std::env::var_os("VICTORY_LAUNCHER_KEYS").is_some_and(|v| v == "1")) {
        return false;
    }
    // SAFETY: plain calls: any process may take the front until the next
    // input (the launcher's menu), the cursor is let go.
    unsafe {
        wm::AllowSetForegroundWindow(wm::ASFW_ANY);
        wm::ClipCursor(std::ptr::null());
    }
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "victory-key {key}");
    let _ = out.flush();
    true
}

/// The mouse's movement comes to the title's window that is in front as raw
/// input, for the stand-in pad's right stick (`gameinput::controls`); asked
/// again at every activation, so it follows the window that is shown.
fn mouse_input(hwnd: HWND) {
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
    let device = RAWINPUTDEVICE { usUsagePage: 1, usUsage: 2, dwFlags: 0, hwndTarget: hwnd };
    // SAFETY: one device description of the size given.
    if unsafe { RegisterRawInputDevices(&device, 1, size_of::<RAWINPUTDEVICE>() as u32) } == 0 {
        tracing::warn!("raw mouse input could not be registered: no mouse look");
    }
}

/// Movement of the mouse from a `WM_INPUT` message.
fn raw_mouse(lparam: LPARAM) {
    use windows_sys::Win32::UI::Input::{GetRawInputData, HRAWINPUT, RAWINPUT, RAWINPUTHEADER, RID_INPUT, RIM_TYPEMOUSE};
    // SAFETY: room for one input of the size given; the system fills it.
    unsafe {
        let mut input: RAWINPUT = std::mem::zeroed();
        let mut size = size_of::<RAWINPUT>() as u32;
        let got = GetRawInputData(lparam as HRAWINPUT, RID_INPUT, (&raw mut input).cast(), &mut size, size_of::<RAWINPUTHEADER>() as u32);
        // (0x1: MOUSE_MOVE_ABSOLUTE, a tablet or a remote desktop: left alone.)
        if got != u32::MAX && input.header.dwType == RIM_TYPEMOUSE && input.data.mouse.usFlags & 0x1 == 0 {
            crate::modules::gameinput::mouse_moved(input.data.mouse.lLastX, input.data.mouse.lLastY);
        }
    }
}

/// While the title is in front and the mouse turns the camera: the cursor
/// is kept inside the window's picture (else it leaves the window and a
/// click lands on another program); let go when it is not.
fn keep_cursor(hwnd: HWND, active: bool) {
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::Foundation::POINT;
    // SAFETY: plain calls on our window; out structures of their sizes.
    unsafe {
        if !active || !crate::modules::gameinput::controls().mouse {
            wm::ClipCursor(std::ptr::null());
            return;
        }
        let mut c: RECT = std::mem::zeroed();
        wm::GetClientRect(hwnd, &mut c);
        let (mut from, mut to) = (POINT { x: c.left, y: c.top }, POINT { x: c.right, y: c.bottom });
        ClientToScreen(hwnd, &mut from);
        ClientToScreen(hwnd, &mut to);
        let r = RECT { left: from.x, top: from.y, right: to.x, bottom: to.y };
        wm::ClipCursor(&r);
    }
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if (message == wm::WM_KEYDOWN || message == wm::WM_SYSKEYDOWN) && tell_launcher(wparam, lparam) {
        return 0;
    }
    match message {
        wm::WM_INPUT => raw_mouse(lparam),
        // (The low word: WA_INACTIVE is 0.)
        wm::WM_ACTIVATE => {
            let active = wparam & 0xFFFF != 0;
            if active {
                mouse_input(hwnd);
                display_later(hwnd);
            }
            keep_cursor(hwnd, active);
        }
        wm::WM_SIZE | wm::WM_MOVE => {
            // SAFETY: a plain query.
            let front = unsafe { wm::GetForegroundWindow() } == hwnd;
            keep_cursor(hwnd, front);
        }
        // No cursor over the picture while the mouse turns the camera.
        wm::WM_SETCURSOR if lparam & 0xFFFF == wm::HTCLIENT as isize && crate::modules::gameinput::controls().mouse => {
            // SAFETY: a plain call.
            unsafe { wm::SetCursor(std::ptr::null_mut()) };
            return 1;
        }
        _ => {}
    }
    // A user close (close button, Alt+F4, window or taskbar menu); a
    // console title never sees one, nor a WM_CLOSE from it.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_CLOSE as usize {
        end_title("window closed", Box::new(|| {}));
        return 0;
    }
    // A close asked from outside: the launcher's "Quit the game" and "Restart
    // the game" (`Process.CloseMainWindow`) post WM_CLOSE, not SC_CLOSE. The
    // title's own procedure did nothing with it, and the launcher ended the
    // process 2.5 s later: no suspend, and the host pipelines made since the
    // last timed save were lost.
    if message == wm::WM_CLOSE {
        end_title("asked to close", Box::new(|| {}));
        return 0;
    }
    // Alt or F10 puts a window into menu mode: the system runs a modal menu
    // loop on the thread that owns the window, which is the title's. The
    // title then stops (no frames, no input) until a key ends the loop, and
    // nothing shows it, since the window has no menu bar;
    // the title aborts itself about half a minute later. A console has no window
    // menu. The mouse still opens it from the title bar.
    if message == wm::WM_SYSCOMMAND && wparam & 0xFFF0 == wm::SC_KEYMENU as usize {
        return 0;
    }
    // SAFETY: the procedure `hook` stored, called the way the system would.
    let result = unsafe {
        let title = wm::GetPropW(hwnd, TITLE_PROC);
        if message == wm::WM_NCDESTROY {
            wm::RemovePropW(hwnd, TITLE_PROC);
        }
        let title = std::mem::transmute::<*mut c_void, wm::WNDPROC>(title);
        wm::CallWindowProcW(title, hwnd, message, wparam, lparam)
    };
    // The placed window keeps its place and its missing frame ([`display_later`]):
    // after the title's procedure, so its say (or `DefWindowProc`'s limits)
    // comes first and ours last.
    if matches!(message, wm::WM_WINDOWPOSCHANGING | wm::WM_STYLECHANGING | wm::WM_DISPLAYCHANGE) && kept(hwnd) {
        // SAFETY: each message's own structure, as the system sends it.
        unsafe {
            match message {
                wm::WM_WINDOWPOSCHANGING if display() == Display::Fill => hold_fill(hwnd, lparam as *mut wm::WINDOWPOS),
                wm::WM_STYLECHANGING => hold_frameless(wparam, lparam as *mut wm::STYLESTRUCT),
                // A new display mode: placed again on the monitor as it is now.
                wm::WM_DISPLAYCHANGE => apply_display(hwnd, false),
                _ => {}
            }
        }
    }
    if message == wm::WM_NCDESTROY {
        let _ = SHOWN.compare_exchange(hwnd as usize, 0, Ordering::AcqRel, Ordering::Acquire);
    }
    result
}

/// Suspends the title as the console does when it ends it, runs `then`
/// (once), then ends the process. Returns at once; later calls do nothing.
pub(crate) fn end_title(why: &'static str, then: Box<dyn FnOnce() + Send>) {
    static ENDING: AtomicBool = AtomicBool::new(false);
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let constrain = constrained().clone();
    let suspend = routines().clone();
    tracing::info!(
        constrained = constrain.len(),
        routines = suspend.len(),
        "{why}: suspending the title"
    );
    // Whoever comes first (the routines or the deadline) runs `then`; the
    // other waits for it, so the process never ends halfway through.
    let then = std::sync::Arc::new(Mutex::new(Some(then)));
    let finish = move |how: &str| {
        let mut then = then.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!("{how}; ending the title");
        if let Some(then) = then.take() {
            then();
        }
        end();
    };
    let late = finish.clone();
    // Not on the calling thread: titles hand the suspend to their window
    // thread and wait for it inside the routine.
    std::thread::spawn(move || {
        constrain_then_suspend(&constrain, &suspend);
        finish("title suspended");
    });
    std::thread::spawn(move || {
        std::thread::sleep(SUSPEND_DEADLINE);
        late("title did not finish suspending in time");
    });
}

/// Runs the constrained-change routines (constrained), then the suspend
/// routines (quiesced), as the console does when it suspends a title.
/// The game's suspend routine waits for a state that only its
/// constrained routine brings about; called alone it never returns.
fn constrain_then_suspend(constrain: &[Registration], suspend: &[Registration]) {
    for &(_, routine, context) in constrain.iter().chain(suspend) {
        routine(1, context as *mut c_void);
    }
}

/// Set in the environment of a relaunched `victory`: an inherited handle
/// of the process it replaces.
const RELAUNCHED_FROM: &str = "VICTORY_RELAUNCHED_FROM";

/// Starts `victory` again with `args` (after the title has suspended); the
/// new process waits until this one has ended.
pub(crate) fn relaunch(args: Vec<std::ffi::OsString>) {
    use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE};
    let mut me: HANDLE = std::ptr::null_mut();
    // SAFETY: an inheritable duplicate of our own process handle.
    let duplicated = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            GetCurrentProcess(),
            GetCurrentProcess(),
            &mut me,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } != 0;
    let spawned = std::env::current_exe().and_then(|exe| {
        let mut command = std::process::Command::new(exe);
        command.args(&args);
        if duplicated {
            command.env(RELAUNCHED_FROM, (me as usize).to_string());
        }
        command.spawn()
    });
    match spawned {
        Ok(child) => tracing::info!(pid = child.id(), ?args, "relaunched"),
        Err(e) => tracing::warn!(%e, "relaunch failed; the title just ends"),
    }
}

/// With `VICTORY_DPI_AWARE=1`, and by default with the fullscreen display
/// (`VICTORY_DISPLAY=fullscreen`, the launcher's default; `VICTORY_DPI_AWARE=0`:
/// never): this process is made per-monitor DPI aware (v2) before it makes any
/// window or asks about a monitor. Not by default for the windowed displays,
/// whose windows would look smaller on a scaled desktop than before.
///
/// Without it Windows scales the whole process on a desktop scaled above 100 %:
/// the title's window, its swap chain and every size the process is told are
/// in scaled ("logical") pixels, and Windows stretches the finished picture to
/// the screen, so it is soft (a 3440x1440 screen at 125 % is 2752x1152 to the
/// process). With it, sizes are the screen's own pixels:
///
/// - the fullscreen window fills the monitor in its real pixels, and the
///   swap chain is made at that size, so the picture is shown 1:1 (sharp)
///   and black bars are worked out from the real shape;
/// - a borderless window "at the picture's size" and a window with a title
///   bar are that many real pixels, so they look smaller on a scaled
///   desktop than before (a 2560x1440 window at 150 % no longer covers a
///   3840x2160 screen);
/// - the title is told nothing of this; the sizes it asks for are kept, only
///   Windows no longer scales them;
/// - the mouse's raw counts are not changed (cursor positions are then real
///   pixels, which only the menus' cursor use).
///
/// Asked through `GetProcAddress`: Windows 10 before 1703 has no such call,
/// and then nothing changes.
pub fn dpi_aware() {
    let asked = std::env::var("VICTORY_DPI_AWARE").ok();
    let on = match asked.as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => std::env::var("VICTORY_DISPLAY").is_ok_and(|v| v.trim() == "fullscreen"),
    };
    if !on {
        return;
    }
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    /// `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
    const PER_MONITOR_V2: isize = -4;
    // SAFETY: user32 is linked into this process (the window calls), so it is
    // the loaded one, not one looked for by name; the function, if it is
    // there, takes one handle-sized value and returns a BOOL.
    let done = unsafe {
        let user32 = GetModuleHandleW(w!("user32.dll"));
        if user32.is_null() {
            false
        } else {
            match GetProcAddress(user32, c"SetProcessDpiAwarenessContext".as_ptr().cast()) {
                Some(f) => {
                    let set: unsafe extern "system" fn(isize) -> i32 = std::mem::transmute(f);
                    set(PER_MONITOR_V2) != 0
                }
                None => false,
            }
        }
    };
    if done {
        tracing::info!(asked = ?asked, "the process is per-monitor DPI aware: sizes are the screen's own pixels (VICTORY_DPI_AWARE=0: scaled, as before)");
    } else {
        tracing::warn!(asked = ?asked, "Windows did not make the process DPI aware (too old, or already set); sizes stay scaled");
    }
}

/// In a relaunched `victory`: waits (30 s at most) for the process it
/// replaces to be gone, so the two never share the title's files.
pub fn wait_for_previous() {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{GetProcessId, WaitForSingleObject};
    let Some(handle) = std::env::var(RELAUNCHED_FROM)
        .ok()
        .and_then(|h| h.parse::<usize>().ok())
    else {
        return;
    };
    // SAFETY: removing our own variable before any other thread reads it.
    unsafe { std::env::remove_var(RELAUNCHED_FROM) };
    let handle = handle as HANDLE;
    // SAFETY: the inherited process handle the previous process gave us; a
    // value that is not a process handle of ours (the variable set by someone
    // else) is neither waited for nor closed, since closing it could close a
    // handle this process uses.
    unsafe {
        if GetProcessId(handle) == 0 {
            tracing::warn!("{RELAUNCHED_FROM} is not a process handle: not waited for");
            return;
        }
        WaitForSingleObject(handle, 30_000);
        CloseHandle(handle);
    }
}

fn end() {
    // Compiled host pipelines kept for the next run.
    #[cfg(windows)]
    victory_gpu::pipeline::save_pipeline_cache();
    // SAFETY: ends this process, as the console ends a suspended title.
    unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "lifecycle",
        dlls: &[
            "api-ms-win-core-psm-appnotify-*",
            "ext-ms-win-rtcore-ntuser-window-*",
        ],
        exports: vec![
            hle_export!(RegisterAppStateChangeNotification),
            hle_export!(UnregisterAppStateChangeNotification),
            hle_export!(RegisterAppConstrainedChangeNotification),
            hle_export!(UnregisterAppConstrainedChangeNotification),
            hle_export!(CreateWindowExW),
            hle_export!(CreateWindowExA),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "system" fn noop(_: u8, _: *mut c_void) {}

    #[test]
    fn registrations_come_and_go() {
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppStateChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        UnregisterAppStateChangeNotification(a);
        let left: Vec<_> = routines().iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
    }

    #[test]
    fn constrained_registrations_come_and_go() {
        let (mut a, mut b) = (0, 0);
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut a),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(Some(noop), std::ptr::null_mut(), &mut b),
            0
        );
        assert_eq!(
            RegisterAppConstrainedChangeNotification(None, std::ptr::null_mut(), &mut a),
            ERROR_INVALID_PARAMETER
        );
        UnregisterAppConstrainedChangeNotification(a);
        let left: Vec<_> = constrained().iter().map(|r| r.0).collect();
        assert_eq!(left, [b]);
    }

    /// What `recording_routine` saw: (context, flag) per call, in order.
    static CALLS: Mutex<Vec<(usize, u8)>> = Mutex::new(Vec::new());

    extern "system" fn recording_routine(flag: u8, context: *mut c_void) {
        CALLS.lock().unwrap().push((context as usize, flag));
    }

    #[test]
    fn constrained_routines_run_before_suspend_routines() {
        let r: Routine = recording_routine;
        constrain_then_suspend(&[(1, r, 10), (2, r, 11)], &[(3, r, 20), (4, r, 21)]);
        assert_eq!(*CALLS.lock().unwrap(), [(10, 1), (11, 1), (20, 1), (21, 1)]);
    }

    #[test]
    fn a_placed_window_has_no_frame_and_keeps_its_state() {
        let titled = wm::WS_OVERLAPPEDWINDOW | wm::WS_VISIBLE | wm::WS_MAXIMIZE;
        assert_eq!(frameless(titled), wm::WS_POPUP | wm::WS_VISIBLE | wm::WS_CLIPSIBLINGS);
        let minimized = wm::WS_CAPTION | wm::WS_MINIMIZE | wm::WS_CLIPCHILDREN;
        assert_eq!(frameless(minimized), wm::WS_POPUP | wm::WS_MINIMIZE | wm::WS_CLIPCHILDREN | wm::WS_CLIPSIBLINGS);
        assert_eq!(frameless(frameless(titled)), frameless(titled));
        let ex = wm::WS_EX_WINDOWEDGE | wm::WS_EX_CLIENTEDGE | wm::WS_EX_APPWINDOW;
        assert_eq!(edgeless(ex), wm::WS_EX_APPWINDOW);
    }

    #[test]
    fn placements_fill_or_centre_on_their_monitor() {
        // A second monitor to the left of the primary.
        let m = RECT { left: -2560, top: 0, right: 0, bottom: 1440 };
        let fill = placement(&m, None);
        assert_eq!((fill.left, fill.top, fill.right, fill.bottom), (-2560, 0, 0, 1440));
        let small = placement(&m, Some((1920, 1080)));
        assert_eq!((small.left, small.top, small.right, small.bottom), (-2240, 180, -320, 1260));
        // Larger than the monitor: shrunk to it, its shape kept.
        let big = placement(&m, Some((3840, 2160)));
        assert_eq!((big.left, big.top, big.right, big.bottom), (-2560, 0, 0, 1440));
    }

    /// The placed window's size and frame are put back when they are changed:
    /// a resize to 640x360 still covers the whole monitor, a title bar given
    /// back is taken away again.
    #[test]
    fn a_placed_window_keeps_the_whole_monitor() {
        let class = w!("STATIC");
        let hwnd = CreateWindowExW(0, class, w!("victory-place-test"), wm::WS_OVERLAPPEDWINDOW, 100, 100, 640, 360, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null());
        assert!(!hwnd.is_null());
        SHOWN.store(hwnd as usize, Ordering::Release);
        PLACED.store(true, Ordering::Release);
        // SAFETY: our own window on this thread; the structure is a
        // `WM_WINDOWPOSCHANGING`'s as Windows would send it.
        unsafe {
            wm::SetWindowLongPtrW(hwnd, wm::GWL_STYLE, wm::WS_OVERLAPPEDWINDOW as isize);
            let style = wm::GetWindowLongPtrW(hwnd, wm::GWL_STYLE) as u32;
            assert_eq!(style & wm::WS_CAPTION, 0, "the title bar came back: {style:#x}");
            assert_ne!(style & wm::WS_POPUP, 0);
            let mut pos = wm::WINDOWPOS { hwnd, hwndInsertAfter: std::ptr::null_mut(), x: 100, y: 100, cx: 640, cy: 360, flags: wm::SWP_NOZORDER };
            hold_fill(hwnd, &mut pos);
            let m = monitor_of(&RECT { left: 100, top: 100, right: 740, bottom: 460 }).expect("a monitor");
            assert_eq!((pos.x, pos.y, pos.cx, pos.cy), (m.left, m.top, m.right - m.left, m.bottom - m.top));
            // The move that minimizes it is left alone.
            let mut away = wm::WINDOWPOS { x: -32000, y: -32000, cx: 160, cy: 28, ..pos };
            hold_fill(hwnd, &mut away);
            assert_eq!((away.x, away.cx), (-32000, 160));
            wm::DestroyWindow(hwnd);
        }
        assert_eq!(SHOWN.load(Ordering::Acquire), 0, "a destroyed window is let go");
        PLACED.store(false, Ordering::Release);
    }

    #[test]
    fn oversized_windows_shrink_to_the_screen() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(fit_into(&area, 3840, 2160), (1848, 1040));
        assert_eq!(fit_into(&area, 1280, 720), (1280, 720));
        assert_eq!(
            fit_into(&area, wm::CW_USEDEFAULT, 0),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_fits_4k_into_1080p() {
        let area = RECT {
            left: 100,
            top: 50,
            right: 2660,
            bottom: 1490,
        };
        assert_eq!(fit_with_limit(&area, 3840, 2160, Some((1920, 1080))), (1920, 1080));
        assert_eq!(fit_with_limit(&area, 640, 480, Some((1920, 1080))), (640, 480));
        assert_eq!(fit_with_limit(&area, 3840, 2160, None), (2560, 1440));
    }

    #[test]
    fn configured_window_limit_still_respects_the_work_area() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        assert_eq!(fit_with_limit(&area, 3840, 2160, Some((2560, 1440))), (1848, 1040));
        assert_eq!(
            fit_with_limit(&area, wm::CW_USEDEFAULT, 0, Some((1920, 1080))),
            (wm::CW_USEDEFAULT, 0)
        );
    }

    #[test]
    fn configured_window_limit_preserves_non_widescreen_proportions() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1440,
        };
        assert_eq!(fit_with_limit(&area, 1600, 1200, Some((1920, 1080))), (1440, 1080));
    }

    #[test]
    fn window_limit_requires_two_positive_dimensions() {
        assert_eq!(parse_window_limit("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_window_limit(" 1920 X 1080 "), Some((1920, 1080)));
        for bad in [
            "",
            "1920",
            "0x1080",
            "1920x0",
            "-1x1080",
            "1920x-1",
            "1920x1080x2",
            "2147483648x1080",
        ] {
            assert_eq!(parse_window_limit(bad), None, "{bad}");
        }
    }

    #[test]
    fn hooked_windows_still_reach_the_title_procedure() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("before"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        let mut text = [0u16; 16];
        // SAFETY: our window; the buffer holds 16 characters.
        unsafe {
            wm::SetWindowTextW(hwnd, w!("after"));
            let n = wm::GetWindowTextW(hwnd, text.as_mut_ptr(), 16);
            assert_eq!(String::from_utf16_lossy(&text[..n as usize]), "after");
            assert!(!wm::GetPropW(hwnd, TITLE_PROC).is_null());
            wm::DestroyWindow(hwnd);
        }
    }

    thread_local! {
        /// The system commands `recording` received, low four bits cleared.
        static COMMANDS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// Stands in for a title's procedure: notes system commands and acts
    /// on none of them (no menu loop, no minimising).
    extern "system" fn recording(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == wm::WM_SYSCOMMAND {
            COMMANDS.with(|c| c.borrow_mut().push(wparam & 0xFFF0));
            return 0;
        }
        // SAFETY: the system's default procedure, called as the system would.
        unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) }
    }

    #[test]
    fn the_keyboard_menu_never_reaches_the_title() {
        let null = std::ptr::null_mut();
        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!("menu"),
            0,
            0,
            0,
            10,
            10,
            null,
            null,
            null,
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        // SAFETY: our window, owned by this thread, so each message is
        // handled before SendMessageW returns. `recording` stands in for the
        // title's procedure and the original is put back before the window
        // is destroyed.
        unsafe {
            let title = wm::GetPropW(hwnd, TITLE_PROC);
            wm::SetPropW(hwnd, TITLE_PROC, recording as *const () as *mut c_void);
            let command = |c: u32, key: u8| {
                wm::SendMessageW(hwnd, wm::WM_SYSCOMMAND, c as usize, LPARAM::from(key))
            };
            command(wm::SC_KEYMENU, 0); // Alt or F10
            command(wm::SC_KEYMENU, b' '); // Alt+Space
            command(wm::SC_KEYMENU | 1, 0); // the low bits are the system's
            command(wm::SC_MINIMIZE, 0);
            wm::SetPropW(hwnd, TITLE_PROC, title);
            wm::DestroyWindow(hwnd);
        }
        let seen = COMMANDS.with(|c| c.borrow().clone());
        assert_eq!(seen, [wm::SC_MINIMIZE as usize]);
    }
}
