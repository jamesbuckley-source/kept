//! Screen colour sampling for the colour-picker utility.
//!
//! The pick waits for a real mouse click rather than running a visible overlay:
//! the window hides, the next left click anywhere on screen is sampled, and the
//! window comes back with the result. Escape cancels.

#[cfg(windows)]
use std::sync::Once;
#[cfg(windows)]
use std::sync::Mutex;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::time::Instant;
use std::time::Duration;

use tauri::AppHandle;

use crate::error::{AppError, Result};
use crate::window;

/// How long a pick waits for the user to click something.
const PICK_TIMEOUT: Duration = Duration::from_secs(20);
/// How often the picker polls the pointer while waiting for a click: short
/// enough that the magnifier keeps up with the cursor and a click is noticed
/// straight away.
#[cfg(windows)]
const PICK_POLL: Duration = Duration::from_millis(2);
/// How often the magnifier re-reads the screen while the pointer is still, so a
/// video or animation under the cursor still shows in the popup.
#[cfg(windows)]
const MAGNIFIER_REFRESH: Duration = Duration::from_millis(200);
/// Shortest gap between two screen reads while the pointer moves. A read is much
/// slower than a repaint, so the frame is simply carried to the cursor's new
/// position in between.
#[cfg(windows)]
const MAGNIFIER_FRAME: Duration = Duration::from_millis(6);
/// The magnifier samples an odd square so the cursor sits on its centre pixel.
const ZOOM_PIXELS: i32 = 15;
const ZOOM_FACTOR: i32 = 12;
const ZOOM_SIZE: i32 = ZOOM_PIXELS * ZOOM_FACTOR;
/// The footer prints the hex on one row and the RGB triple on the next; the row
/// origins are fixed so the readout cannot shift as the sample changes.
const FOOTER_HEIGHT: i32 = 40;
const READOUT_INSET: i32 = 5;
const READOUT_LINE_HEIGHT: i32 = 15;
const MAGNIFIER_OFFSET: i32 = 20;

/// Set by the low-level mouse hook when the pick should sample.
#[cfg(windows)]
static CLICKED: AtomicBool = AtomicBool::new(false);
/// Screen point of the press the hook swallowed, so a caller can act on the exact
/// spot the user clicked rather than wherever the cursor drifted to.
#[cfg(windows)]
static CLICK_AT: Mutex<Option<(i32, i32)>> = Mutex::new(None);
/// Set by the low-level keyboard hook when the user presses Escape.
///
/// A hook that swallows a key stops Windows from updating the async key state, so
/// `GetAsyncKeyState` never sees a press this hook ate; the hook's own record is
/// the only reliable one for a capture that blocks the keyboard.
#[cfg(windows)]
static ESCAPED: AtomicBool = AtomicBool::new(false);

/// Hides the window, waits for the next left click and returns its colour.
///
/// `Ok(None)` means the pick was cancelled or timed out, which is not an error.
#[cfg(windows)]
pub fn pick(app: &AppHandle) -> Result<Option<String>> {
    crate::capture::load_outline(app);
    window::hide(app);
    let _cursor = PickerCursor::install();
    // Give the window a moment to leave the screen before the sample is taken.
    std::thread::sleep(Duration::from_millis(180));
    let mut magnifier = Magnifier::show();
    // Swallow clicks while the pick is pending: sampling a colour must not also
    // press a button, open a dropdown or pause a video underneath.
    let blocker = MouseBlocker::install();
    // `Sleep` is only millisecond-accurate when the timer resolution is raised,
    // and a coarse timer would throttle the pointer poll.
    let _resolution = TimerResolution::raise();

    let deadline = Instant::now() + PICK_TIMEOUT;
    let outcome: Result<Option<String>> = loop {
        pump();
        if let Some(magnifier) = &mut magnifier {
            magnifier.follow();
        }
        if Instant::now() > deadline {
            break Ok(None);
        }
        if pressed(win32::VK_ESCAPE) {
            break Ok(None);
        }
        // The hook reports the press itself: returning 1 from a low-level hook
        // stops the system from updating the async key state, so polling
        // `GetAsyncKeyState` would never see a click the blocker swallowed.
        if MouseBlocker::clicked() || (blocker.is_none() && pressed(win32::VK_LBUTTON)) {
            break sample_under_cursor().map(Some);
        }
        std::thread::sleep(PICK_POLL);
    };

    drop(blocker);
    drop(magnifier);
    window::show(app);
    outcome
}

/// X11 cannot watch for a click from outside a window, so the screen is frozen
/// first and the click is taken with `xdotool`'s crosshair: the pixel under the
/// pointer when it returns is the one that was clicked, which is where the Windows
/// picker's click would have landed. Escape cancels.
#[cfg(target_os = "linux")]
pub fn pick(app: &AppHandle) -> Result<Option<String>> {
    use crate::models::ClipContent;

    window::hide(app);
    std::thread::sleep(Duration::from_millis(120));
    let frame = crate::capture::grab_desktop();
    let point = clicked_point();
    window::show(app);

    let frame = frame?;
    let Some((x, y)) = point? else {
        return Ok(None);
    };
    let ClipContent::Image {
        width,
        height,
        rgba,
    } = frame
    else {
        return Ok(None);
    };
    Ok(hex_at(&rgba, width, height, x, y))
}

/// macOS has a native screen sampler: the system shows its own magnifier, takes
/// the click itself and hands back the colour, so there is no overlay to draw and
/// no Screen Recording grant to ask for — only what the user points at is read.
#[cfg(target_os = "macos")]
pub fn pick(app: &AppHandle) -> Result<Option<String>> {
    use std::sync::mpsc;

    window::hide(app);
    // Give the window a moment to leave the screen before the sampler appears, so
    // the app cannot be picked out of its own picture.
    std::thread::sleep(Duration::from_millis(120));

    let (sender, receiver) = mpsc::channel::<Result<Option<String>>>();
    // `NSColorSampler` is AppKit, and AppKit only runs on the main thread; this
    // pick runs on a worker because it waits for a person.
    let started = app.run_on_main_thread(move || {
        if let Err(e) = show_sampler(sender) {
            log::warn!("could not show the colour sampler: {e}");
        }
    });
    let outcome = match started {
        Ok(()) => match receiver.recv_timeout(Duration::from_secs(120)) {
            Ok(result) => result,
            // The sampler was left open: nothing was picked, and the window comes
            // back rather than waiting on a magnifier the user has forgotten.
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                Err(AppError::msg("the colour sampler did not start"))
            }
        },
        Err(e) => Err(AppError::msg(format!(
            "could not open the colour sampler: {e}"
        ))),
    };
    window::show(app);
    outcome
}

/// Hands the sampler to AppKit and reports the picked colour through `sender`.
///
/// The block runs once, when the user clicks a pixel or presses Escape; a cancel
/// arrives as a null colour, which is not an error.
#[cfg(target_os = "macos")]
fn show_sampler(sender: std::sync::mpsc::Sender<Result<Option<String>>>) -> Result<()> {
    use block2::RcBlock;
    use objc2_app_kit::{NSColor, NSColorSampler};

    let sampler = NSColorSampler::new();
    let handler = RcBlock::new(move |colour: *mut NSColor| {
        // SAFETY: AppKit passes either a live NSColor or null for a cancel.
        let hex = unsafe { colour.as_ref() }.and_then(colour_hex);
        let _ = sender.send(Ok(hex));
    });
    // SAFETY: the sampler and the block are alive for the call, and the system
    // keeps the sampler reachable for as long as its magnifier is on screen.
    unsafe { sampler.showSamplerWithSelectionHandler(&handler) };
    // The pick returns as soon as the block fires, which may be after this
    // function has returned, so the sampler is deliberately not released here.
    std::mem::forget(sampler);
    Ok(())
}

/// `#rrggbb` for a sampled colour, converted to sRGB so a display-P3 sampler
/// answer and an sRGB one produce the same code for the same pixel.
#[cfg(target_os = "macos")]
fn colour_hex(colour: &objc2_app_kit::NSColor) -> Option<String> {
    use objc2_app_kit::NSColorSpace;

    let space = NSColorSpace::sRGBColorSpace();
    let converted = colour.colorUsingColorSpace(&space)?;
    // A colour in the sRGB space has all three components.
    let channel = |value: f64| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(format!(
        "#{:02x}{:02x}{:02x}",
        channel(converted.redComponent()),
        channel(converted.greenComponent()),
        channel(converted.blueComponent())
    ))
}

/// Where the pointer was when the user clicked to pick.
#[cfg(target_os = "linux")]
fn clicked_point() -> Result<Option<(i64, i64)>> {
    if crate::capture::selected_window()?.is_none() {
        return Ok(None);
    }
    let report = crate::paste::xdotool(&["getmouselocation", "--shell"])?;
    Ok(pointer_position(&report))
}

/// Reads `X=…` / `Y=…` out of `xdotool getmouselocation --shell`.
#[cfg(target_os = "linux")]
fn pointer_position(report: &str) -> Option<(i64, i64)> {
    let mut x = None;
    let mut y = None;
    for line in report.lines() {
        if let Some(value) = line.strip_prefix("X=") {
            x = value.trim().parse().ok();
        }
        if let Some(value) = line.strip_prefix("Y=") {
            y = value.trim().parse().ok();
        }
    }
    Some((x?, y?))
}

/// The `#rrggbb` of one pixel of a grabbed RGBA frame; `None` when the point is
/// off the picture.
#[cfg(not(windows))]
fn hex_at(rgba: &[u8], width: u32, height: u32, x: i64, y: i64) -> Option<String> {
    if x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height) {
        return None;
    }
    let offset = (y as usize * width as usize + x as usize) * 4;
    let pixel = rgba.get(offset..offset + 4)?;
    Some(format!("#{:02x}{:02x}{:02x}", pixel[0], pixel[1], pixel[2]))
}

#[cfg(windows)]
fn pressed(key: win32::VIRTUAL_KEY) -> bool {
    (unsafe { win32::GetAsyncKeyState(key.0 as i32) } & 0x8000u16 as i16) != 0
}

/// True while Escape is held; shared with the screenshot overlays, which are raw
/// windows of the same kind and poll the key rather than relying on focus.
///
/// Only usable while nothing swallows the key: a capture that installs a
/// [`KeyboardBlocker`] has to read that guard's record instead.
#[cfg(windows)]
pub(crate) fn escape_pressed() -> bool {
    pressed(win32::VK_ESCAPE)
}

/// True while the left button is held, for the case where the hook that normally
/// reports a click could not be installed.
#[cfg(windows)]
pub(crate) fn left_pressed() -> bool {
    pressed(win32::VK_LBUTTON)
}

/// Drains the thread's message queue, so low-level hooks and windows owned by the
/// calling thread get their callbacks while a capture loop is running.
#[cfg(windows)]
pub(crate) fn pump() {
    unsafe {
        let mut message = win32::MSG::default();
        while win32::PeekMessageW(&mut message, None, 0, 0, win32::PM_REMOVE).as_bool() {
            let _ = win32::TranslateMessage(&message);
            let _ = win32::DispatchMessageW(&message);
        }
    }
}

/// Swaps the system arrow for the picker crosshair until the guard is dropped,
/// so every window shows the sampling cursor while a pick is pending.
#[cfg(windows)]
pub(crate) struct PickerCursor(bool);

#[cfg(windows)]
impl PickerCursor {
    pub(crate) fn install() -> Self {
        Self::install_with(win32::IDC_CROSS)
    }

    /// The window picker points at a window rather than at a pixel, so it asks
    /// for a hand instead of a crosshair.
    pub(crate) fn install_hand() -> Self {
        Self::install_with(win32::IDC_HAND)
    }

    fn install_with(system: win32::PCWSTR) -> Self {
        unsafe {
            let installed = win32::LoadCursorW(None, system)
                .ok()
                // A cursor copy is what `SetSystemCursor` takes ownership of; the
                // handle types differ, so cast through the shared pointer.
                .and_then(|cursor| win32::CopyIcon(win32::HICON(cursor.0)).ok())
                .is_some_and(|copy| {
                    win32::SetSystemCursor(win32::HCURSOR(copy.0), win32::OCR_NORMAL).is_ok()
                });
            Self(installed)
        }
    }
}

#[cfg(windows)]
impl Drop for PickerCursor {
    fn drop(&mut self) {
        if self.0 {
            // Reloading from the registry restores the cursor size and scheme the
            // user actually has, which a saved handle would not survive.
            unsafe {
                _ = win32::SystemParametersInfoW(
                    win32::SPI_SETCURSORS,
                    0,
                    None,
                    win32::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                );
            }
        }
    }
}

/// Installs a low-level mouse hook that swallows clicks while a pick is pending.
///
/// The hook runs on its own thread with a message loop that never stalls. Windows
/// delivers every pointer event through the installing thread, so a hook sharing
/// the capture loop would make the whole system's mouse lag behind whenever that
/// loop is busy — reading the screen for the magnifier, for instance.
#[cfg(windows)]
pub(crate) struct MouseBlocker {
    hook: win32::HHOOK,
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl MouseBlocker {
    pub(crate) fn install() -> Option<Self> {
        CLICKED.store(false, Ordering::SeqCst);
        *CLICK_AT.lock().unwrap_or_else(|e| e.into_inner()) = None;

        let (sender, receiver) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("kept-pick-hook".into())
            .spawn(move || unsafe {
                let mut message = win32::MSG::default();
                // Create the queue before the id is handed out, so a stop message
                // posted right after `install` cannot be dropped.
                let _ = win32::PeekMessageW(&mut message, None, 0, 0, win32::PM_NOREMOVE);
                let hook =
                    match win32::SetWindowsHookExW(win32::WH_MOUSE_LL, Some(win32::block_mouse), None, 0)
                    {
                        Ok(hook) => hook,
                        Err(_) => {
                            let _ = sender.send(None);
                            return;
                        }
                    };
                if sender
                    .send(Some((win32::GetCurrentThreadId(), hook.0 as isize)))
                    .is_err()
                {
                    let _ = win32::UnhookWindowsHookEx(hook);
                    return;
                }
                while win32::GetMessageW(&mut message, None, 0, 0).as_bool() {
                    let _ = win32::TranslateMessage(&message);
                    let _ = win32::DispatchMessageW(&message);
                }
            })
            .ok()?;

        match receiver.recv() {
            Ok(Some((thread_id, hook))) => Some(Self {
                // The handle travels as an integer because it is only ever used on
                // this thread; the hook itself lives on its own.
                hook: win32::HHOOK(hook as *mut core::ffi::c_void),
                thread_id,
                thread: Some(thread),
            }),
            _ => {
                let _ = thread.join();
                None
            }
        }
    }

    /// True once the hook has seen a left-button press since `install`.
    pub(crate) fn clicked() -> bool {
        CLICKED.load(Ordering::SeqCst)
    }

    /// Screen point of that press, when the hook reported one.
    pub(crate) fn click_point() -> Option<(i32, i32)> {
        *CLICK_AT.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(windows)]
impl Drop for MouseBlocker {
    fn drop(&mut self) {
        unsafe {
            let _ = win32::UnhookWindowsHookEx(self.hook);
        }
        // The loop only returns on `WM_QUIT`; if that cannot be posted the thread
        // is left detached rather than joined forever.
        let stopped = unsafe {
            win32::PostThreadMessageW(self.thread_id, win32::WM_QUIT, win32::WPARAM(0), win32::LPARAM(0))
                .is_ok()
        };
        if stopped && let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Freezes the keyboard for as long as a scrolling capture runs.
///
/// Escape still ends the capture, but the press cannot be polled: this hook
/// swallows every physical key, and a key a hook swallows never reaches the async
/// key state. The hook records the press instead, and the capture loop reads it.
#[cfg(windows)]
pub(crate) struct KeyboardBlocker(win32::HHOOK);

#[cfg(windows)]
impl KeyboardBlocker {
    pub(crate) fn install() -> Option<Self> {
        // A press left over from an earlier capture must not stop this one.
        win32::clear_escape();
        unsafe {
            win32::SetWindowsHookExW(win32::WH_KEYBOARD_LL, Some(win32::block_keys), None, 0)
                .ok()
                .map(Self)
        }
    }

    /// True once the hook has seen a physical Escape press during this capture.
    ///
    /// Injected keys never count, so the Page Down the capture presses itself
    /// cannot be mistaken for the user asking to stop.
    pub(crate) fn escaped() -> bool {
        win32::escape_recorded()
    }
}

#[cfg(windows)]
impl Drop for KeyboardBlocker {
    fn drop(&mut self) {
        unsafe {
            let _ = win32::UnhookWindowsHookEx(self.0);
        }
        // The record dies with the guard, so a press cannot outlive its capture.
        win32::clear_escape();
    }
}

/// Holds the system timer at 1 ms for as long as a pick is pending.
///
/// The default timer resolution quantises `Sleep` to ~15 ms, which would make the
/// pointer poll and the magnifier visibly step rather than glide.
#[cfg(windows)]
struct TimerResolution;

#[cfg(windows)]
impl TimerResolution {
    fn raise() -> Self {
        unsafe {
            win32::timeBeginPeriod(1);
        }
        Self
    }
}

#[cfg(windows)]
impl Drop for TimerResolution {
    fn drop(&mut self) {
        unsafe {
            win32::timeEndPeriod(1);
        }
    }
}

/// GDI surfaces reused for every magnifier frame, so a popup following a
/// fast-moving pointer never creates a device context or bitmap per repaint.
#[cfg(windows)]
struct MagnifierBuffers {
    /// A `ZOOM_PIXELS` square screenshot around the cursor: the zoom is stretched
    /// from this in memory and the sampled pixel is read from it, so the screen
    /// itself is read exactly once per frame.
    sample_dc: win32::HDC,
    sample_bitmap: win32::HBITMAP,
    sample_old: win32::HGDIOBJ,
    /// The composed popup frame, blitted to the window in one go.
    frame_dc: win32::HDC,
    frame_bitmap: win32::HBITMAP,
    frame_old: win32::HGDIOBJ,
}

#[cfg(windows)]
impl MagnifierBuffers {
    fn new(source: win32::HDC) -> Option<Self> {
        unsafe {
            let sample_dc = win32::CreateCompatibleDC(Some(source));
            let sample_bitmap = win32::CreateCompatibleBitmap(source, ZOOM_PIXELS, ZOOM_PIXELS);
            let frame_dc = win32::CreateCompatibleDC(Some(source));
            let frame_bitmap =
                win32::CreateCompatibleBitmap(source, ZOOM_SIZE, ZOOM_SIZE + FOOTER_HEIGHT);
            if sample_dc.is_invalid()
                || sample_bitmap.is_invalid()
                || frame_dc.is_invalid()
                || frame_bitmap.is_invalid()
            {
                if !sample_dc.is_invalid() {
                    let _ = win32::DeleteDC(sample_dc);
                }
                if !sample_bitmap.is_invalid() {
                    let _ = win32::DeleteObject(sample_bitmap.into());
                }
                if !frame_dc.is_invalid() {
                    let _ = win32::DeleteDC(frame_dc);
                }
                if !frame_bitmap.is_invalid() {
                    let _ = win32::DeleteObject(frame_bitmap.into());
                }
                return None;
            }
            Some(Self {
                sample_dc,
                sample_bitmap,
                sample_old: win32::SelectObject(sample_dc, sample_bitmap.into()),
                frame_dc,
                frame_bitmap,
                frame_old: win32::SelectObject(frame_dc, frame_bitmap.into()),
            })
        }
    }
}

#[cfg(windows)]
impl Drop for MagnifierBuffers {
    fn drop(&mut self) {
        unsafe {
            win32::SelectObject(self.sample_dc, self.sample_old);
            let _ = win32::DeleteObject(self.sample_bitmap.into());
            let _ = win32::DeleteDC(self.sample_dc);
            win32::SelectObject(self.frame_dc, self.frame_old);
            let _ = win32::DeleteObject(self.frame_bitmap.into());
            let _ = win32::DeleteDC(self.frame_dc);
        }
    }
}

/// A small topmost popup that magnifies the pixels around the cursor and names
/// the colour under it, so a pick can be aimed instead of guessed.
#[cfg(windows)]
struct Magnifier {
    hwnd: win32::HWND,
    /// The crosshair pen; the outline colour cannot change during a pick.
    pen: Option<win32::HPEN>,
    buffers: Option<MagnifierBuffers>,
    /// Where the popup was last placed, so a still pointer does not move it.
    placed: Option<(i32, i32)>,
    /// The cursor position the framed sample was taken at.
    sampled: Option<(i32, i32)>,
    sampled_at: Option<Instant>,
    frame_ready: bool,
}

#[cfg(windows)]
impl Magnifier {
    fn show() -> Option<Self> {
        unsafe {
            let module = win32::GetModuleHandleW(None).ok()?;
            static REGISTER: Once = Once::new();
            REGISTER.call_once(|| {
                let class = win32::WNDCLASSW {
                    hInstance: win32::HINSTANCE(module.0),
                    lpfnWndProc: Some(win32::window_proc),
                    lpszClassName: windows::core::w!("KeptMagnifier"),
                    ..Default::default()
                };
                // A zero return is fine: the class may already be registered.
                win32::RegisterClassW(&class);
            });

            let height = ZOOM_SIZE + FOOTER_HEIGHT;
            let hwnd = win32::CreateWindowExW(
                win32::WS_EX_TOPMOST
                    | win32::WS_EX_TOOLWINDOW
                    | win32::WS_EX_NOACTIVATE
                    | win32::WS_EX_TRANSPARENT,
                windows::core::w!("KeptMagnifier"),
                windows::core::w!("KeptMagnifier"),
                win32::WS_POPUP,
                0,
                0,
                ZOOM_SIZE,
                height,
                None,
                None,
                Some(win32::HINSTANCE(module.0)),
                None,
            )
            .ok()?;
            let _ = win32::ShowWindow(hwnd, win32::SW_SHOWNOACTIVATE);
            let pen = win32::CreatePen(
                win32::PS_SOLID,
                1,
                win32::COLORREF(crate::capture::outline_color()),
            );
            Some(Self {
                hwnd,
                pen: (!pen.is_invalid()).then_some(pen),
                buffers: None,
                placed: None,
                sampled: None,
                sampled_at: None,
                frame_ready: false,
            })
        }
    }

    /// Moves the popup next to the cursor and refreshes the zoomed sample.
    ///
    /// Moving the popup is cheap and happens on every poll, so it tracks the
    /// pointer; taking a fresh sample reads the screen and is far slower, so it
    /// runs at most once per frame interval and the finished frame is simply
    /// blitted into the new position in between.
    fn follow(&mut self) {
        unsafe {
            let mut point = win32::POINT::default();
            if win32::GetCursorPos(&mut point).is_err() {
                return;
            }
            let moved = self.sampled != Some((point.x, point.y));
            let since_sample = self
                .sampled_at
                .map(|at| at.elapsed())
                .unwrap_or(Duration::MAX);
            let refresh = if moved {
                since_sample >= MAGNIFIER_FRAME
            } else {
                since_sample >= MAGNIFIER_REFRESH
            };

            let virtual_left = win32::GetSystemMetrics(win32::SM_XVIRTUALSCREEN);
            let virtual_top = win32::GetSystemMetrics(win32::SM_YVIRTUALSCREEN);
            let virtual_width = win32::GetSystemMetrics(win32::SM_CXVIRTUALSCREEN);
            let virtual_height = win32::GetSystemMetrics(win32::SM_CYVIRTUALSCREEN);
            let height = ZOOM_SIZE + FOOTER_HEIGHT;

            // Prefer below-right of the crosshair; flip at the desktop edges so
            // the popup never runs off any monitor.
            let mut left = point.x + MAGNIFIER_OFFSET;
            let mut top = point.y + MAGNIFIER_OFFSET;
            if left + ZOOM_SIZE > virtual_left + virtual_width {
                left = point.x - MAGNIFIER_OFFSET - ZOOM_SIZE;
            }
            if top + height > virtual_top + virtual_height {
                top = point.y - MAGNIFIER_OFFSET - height;
            }
            left = left.max(virtual_left);
            top = top.max(virtual_top);

            let placed = self.placed != Some((left, top));
            if placed {
                let _ = win32::SetWindowPos(
                    self.hwnd,
                    Some(win32::HWND_TOPMOST),
                    left,
                    top,
                    ZOOM_SIZE,
                    height,
                    win32::SWP_NOACTIVATE | win32::SWP_NOREDRAW,
                );
                self.placed = Some((left, top));
            }

            if refresh {
                self.paint(
                    point,
                    (virtual_left, virtual_top),
                    (virtual_width, virtual_height),
                );
                self.sampled = Some((point.x, point.y));
                self.sampled_at = Some(Instant::now());
                self.frame_ready = true;
            } else if placed && self.frame_ready {
                // The popup moved but the sample is still current: carry the
                // finished frame over instead of reading the screen again.
                self.blit();
            }
        }
    }

    /// Copies the finished frame to the window.
    unsafe fn blit(&self) {
        let Some(buffers) = &self.buffers else {
            return;
        };
        let window_dc = unsafe { win32::GetDC(Some(self.hwnd)) };
        if window_dc.is_invalid() {
            return;
        }
        unsafe {
            let _ = win32::BitBlt(
                window_dc,
                0,
                0,
                ZOOM_SIZE,
                ZOOM_SIZE + FOOTER_HEIGHT,
                Some(buffers.frame_dc),
                0,
                0,
                win32::SRCCOPY,
            );
            win32::ReleaseDC(Some(self.hwnd), window_dc);
        }
    }

    unsafe fn paint(
        &mut self,
        cursor: win32::POINT,
        virtual_origin: (i32, i32),
        virtual_size: (i32, i32),
    ) {
        use windows::Win32::Foundation::RECT;

        let desktop = unsafe { win32::GetDesktopWindow() };
        // The desktop DC starts at the virtual-screen origin, so negative
        // coordinates from a monitor left of the primary become valid locals.
        let screen = unsafe { win32::GetDC(Some(desktop)) };
        if screen.is_invalid() {
            return;
        }

        if self.buffers.is_none() {
            self.buffers = MagnifierBuffers::new(screen);
        }
        let Some(buffers) = &self.buffers else {
            unsafe { win32::ReleaseDC(Some(desktop), screen) };
            return;
        };

        let (virtual_left, virtual_top) = virtual_origin;
        let (virtual_width, virtual_height) = virtual_size;
        let local_x = cursor.x - virtual_left;
        let local_y = cursor.y - virtual_top;

        // Clamping the source rectangle keeps every GDI call valid at the edges.
        let half = ZOOM_PIXELS / 2;
        let source_x = (local_x - half).clamp(0, (virtual_width - ZOOM_PIXELS).max(0));
        let source_y = (local_y - half).clamp(0, (virtual_height - ZOOM_PIXELS).max(0));

        // One small copy of the screen is all this frame reads.
        unsafe {
            let _ = win32::BitBlt(
                buffers.sample_dc,
                0,
                0,
                ZOOM_PIXELS,
                ZOOM_PIXELS,
                Some(screen),
                source_x,
                source_y,
                win32::SRCCOPY,
            );
        }

        let sample_x = (local_x - source_x).clamp(0, ZOOM_PIXELS - 1);
        let sample_y = (local_y - source_y).clamp(0, ZOOM_PIXELS - 1);
        let pixel = unsafe { win32::GetPixel(buffers.sample_dc, sample_x, sample_y) };
        let color = if pixel.0 == u32::MAX {
            win32::COLORREF(0)
        } else {
            pixel
        };
        let (red, green, blue) = rgb_of(color.0);
        let (hex, rgb) = readout([red, green, blue]);
        let ink = if 0.299 * f32::from(red) + 0.587 * f32::from(green) + 0.114 * f32::from(blue)
            > 150.0
        {
            win32::COLORREF(0x0000_0000)
        } else {
            win32::COLORREF(0x00ff_ffff)
        };

        unsafe {
            // Zoom the sample up with nearest-neighbour: crisp pixels, and the
            // crosshair lands exactly on the cell the click will read.
            win32::SetStretchBltMode(buffers.frame_dc, win32::COLORONCOLOR);
            let _ = win32::StretchBlt(
                buffers.frame_dc,
                0,
                0,
                ZOOM_SIZE,
                ZOOM_SIZE,
                Some(buffers.sample_dc),
                0,
                0,
                ZOOM_PIXELS,
                ZOOM_PIXELS,
                win32::SRCCOPY,
            );
        }

        // Mark the pixel the click will read.
        if let Some(pen) = self.pen {
            let cell_x = sample_x * ZOOM_FACTOR;
            let cell_y = sample_y * ZOOM_FACTOR;
            unsafe {
                let old_pen = win32::SelectObject(buffers.frame_dc, pen.into());
                let null_brush = win32::GetStockObject(win32::NULL_BRUSH);
                let old_brush = win32::SelectObject(buffers.frame_dc, null_brush);
                let _ = win32::Rectangle(
                    buffers.frame_dc,
                    cell_x,
                    cell_y,
                    cell_x + ZOOM_FACTOR,
                    cell_y + ZOOM_FACTOR,
                );
                win32::SelectObject(buffers.frame_dc, old_brush);
                win32::SelectObject(buffers.frame_dc, old_pen);
            }
        }

        let chip = unsafe { win32::CreateSolidBrush(color) };
        let footer = RECT {
            left: 0,
            top: ZOOM_SIZE,
            right: ZOOM_SIZE,
            bottom: ZOOM_SIZE + FOOTER_HEIGHT,
        };
        unsafe {
            win32::FillRect(buffers.frame_dc, &footer, chip);
            let _ = win32::DeleteObject(chip.into());
            win32::SetBkMode(buffers.frame_dc, win32::TRANSPARENT);
            win32::SetTextColor(buffers.frame_dc, ink);
            let font = win32::GetStockObject(win32::DEFAULT_GUI_FONT);
            let old_font = win32::SelectObject(buffers.frame_dc, font);
            for (row, text) in [hex, rgb].iter().enumerate() {
                let line: Vec<u16> = text.encode_utf16().collect();
                let x = READOUT_INSET;
                let y = ZOOM_SIZE + READOUT_INSET + row as i32 * READOUT_LINE_HEIGHT;
                let _ = win32::TextOutW(buffers.frame_dc, x, y, &line);
            }
            win32::SelectObject(buffers.frame_dc, old_font);
        }
        unsafe { win32::ReleaseDC(Some(desktop), screen) };

        // Blit the finished frame in one go, so the popup never shows a
        // half-drawn image while it follows the cursor.
        unsafe { self.blit() };
    }
}

#[cfg(windows)]
impl Drop for Magnifier {
    fn drop(&mut self) {
        // Release the cached surfaces before the pen, so nothing is deleted while
        // it is still selected into a device context.
        self.buffers = None;
        unsafe {
            if let Some(pen) = self.pen {
                let _ = win32::DeleteObject(pen.into());
            }
            let _ = win32::DestroyWindow(self.hwnd);
        }
    }
}

/// `COLORREF` stores blue in the high byte.
fn rgb_of(pixel: u32) -> (u8, u8, u8) {
    (
        (pixel & 0xFF) as u8,
        ((pixel >> 8) & 0xFF) as u8,
        ((pixel >> 16) & 0xFF) as u8,
    )
}

/// The two values the magnifier prints: the hex code the pick will copy, shown in
/// the upper case the rest of the UI displays, and the RGB triple.
///
/// The hex row is always seven characters, and the footer draws both rows from
/// fixed origins, so the readout never changes shape as the sample changes.
fn readout(rgb: [u8; 3]) -> (String, String) {
    let [red, green, blue] = rgb;
    (
        format!("#{red:02X}{green:02X}{blue:02X}"),
        format!("rgb({red}, {green}, {blue})"),
    )
}

#[cfg(windows)]
fn sample_under_cursor() -> Result<String> {
    let mut point = win32::POINT { x: 0, y: 0 };
    if unsafe { win32::GetCursorPos(&mut point) }.is_err() {
        return Err(AppError::msg("could not read the cursor position"));
    }
    unsafe {
        let dc = win32::GetDC(None);
        if dc.is_invalid() {
            return Err(AppError::msg("could not read the screen"));
        }
        let pixel = win32::GetPixel(dc, point.x, point.y).0;
        win32::ReleaseDC(None, dc);
        hex_of(pixel)
    }
}

/// `COLORREF` stores blue in the high byte; the picker reports `#rrggbb`.
fn hex_of(pixel: u32) -> Result<String> {
    // CLR_INVALID signals a failed sample (a protected window, for example).
    if pixel == u32::MAX {
        return Err(AppError::msg("that spot could not be read"));
    }
    let red = (pixel & 0xFF) as u8;
    let green = ((pixel >> 8) & 0xFF) as u8;
    let blue = ((pixel >> 16) & 0xFF) as u8;
    Ok(format!("#{red:02x}{green:02x}{blue:02x}"))
}

#[cfg(windows)]
mod win32 {
    use std::sync::atomic::Ordering;

    use super::{CLICKED, CLICK_AT, ESCAPED};
    pub use windows::core::PCWSTR;
    pub use windows::Win32::Foundation::{
        COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
    };
    pub use windows::Win32::Graphics::Gdi::{
        BitBlt, COLORONCOLOR, CreateCompatibleBitmap, CreateCompatibleDC, CreatePen,
        CreateSolidBrush, DEFAULT_GUI_FONT, DeleteDC, DeleteObject, FillRect, GetDC, GetPixel,
        GetStockObject, HBITMAP, HDC, HGDIOBJ, HPEN, NULL_BRUSH, PS_SOLID, Rectangle, ReleaseDC,
        SRCCOPY, SelectObject, SetBkMode, SetStretchBltMode, SetTextColor, StretchBlt, TRANSPARENT,
        TextOutW,
    };
    pub use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
    pub use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    pub use windows::Win32::System::Threading::GetCurrentThreadId;
    pub use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VIRTUAL_KEY, VK_ESCAPE, VK_LBUTTON,
    };
    pub use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, CopyIcon, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        GetCursorPos, GetDesktopWindow, GetMessageW, GetSystemMetrics, HCURSOR, HHOOK, HICON,
        HWND_TOPMOST, IDC_CROSS, IDC_HAND, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LoadCursorW, MSG,
        MSLLHOOKSTRUCT, OCR_NORMAL, PM_NOREMOVE, PM_REMOVE, PeekMessageW, PostThreadMessageW,
        RegisterClassW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN, SPI_SETCURSORS, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOREDRAW,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetSystemCursor, SetWindowPos, SetWindowsHookExW,
        ShowWindow, SystemParametersInfoW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
        WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
        WM_MBUTTONUP, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
        WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_POPUP,
    };

    /// `WNDCLASSW` requires an `extern "system"` function pointer, which a plain
    /// re-export of `DefWindowProcW` is not.
    pub unsafe extern "system" fn window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    /// True for the hook event a capture treats as "stop": a real Escape key press.
    ///
    /// Injected events are the capture's own Page Down, and a key-up is the end of
    /// a press already recorded.
    pub fn is_physical_escape(message: u32, key: u32, flags: u32) -> bool {
        (message == WM_KEYDOWN || message == WM_SYSKEYDOWN)
            && key == VK_ESCAPE.0 as u32
            && flags & LLKHF_INJECTED.0 == 0
    }

    /// Remembers an Escape press, since nothing else can see one while this hook
    /// is swallowing the keyboard.
    pub fn escape_recorded() -> bool {
        ESCAPED.load(Ordering::SeqCst)
    }

    pub fn clear_escape() {
        ESCAPED.store(false, Ordering::SeqCst);
    }

    /// Swallows button presses so sampling a colour cannot activate anything
    /// underneath. Everything else is passed straight through.
    /// Swallows every physical keystroke while a scrolling capture is running, so the
    /// desktop cannot be driven out from under it.
    ///
    /// Injected events are passed through: the capture types its own Page Down when a
    /// window ignores the wheel, and a hook that ate those would starve it.
    pub unsafe extern "system" fn block_keys(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        const SWALLOWED: [u32; 4] = [WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP];

        if code >= 0 && SWALLOWED.contains(&(wparam.0 as u32)) {
            let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            if is_physical_escape(wparam.0 as u32, info.vkCode, info.flags.0) {
                ESCAPED.store(true, Ordering::SeqCst);
            }
            if info.flags.0 & LLKHF_INJECTED.0 == 0 {
                return LRESULT(1);
            }
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    pub unsafe extern "system" fn block_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        const SWALLOWED: [u32; 8] = [
            WM_LBUTTONDOWN,
            WM_LBUTTONUP,
            WM_RBUTTONDOWN,
            WM_RBUTTONUP,
            WM_MBUTTONDOWN,
            WM_MBUTTONUP,
            WM_XBUTTONDOWN,
            WM_XBUTTONUP,
        ];
        if code >= 0 && SWALLOWED.contains(&(wparam.0 as u32)) {
            if (wparam.0 as u32) == WM_LBUTTONDOWN {
                // The hook sees the press before the system updates the async key
                // state, so the pointer is the only record of where it landed. The
                // point is stored before the flag so a caller that sees the flag
                // always finds it.
                let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
                *CLICK_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some((info.pt.x, info.pt.y));
                CLICKED.store(true, Ordering::SeqCst);
            }
            return LRESULT(1);
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_ref_is_reported_as_hex() {
        // COLORREF 0x00BBGGRR: orange (255, 136, 0) is 0x000088ff.
        assert_eq!(hex_of(0x0000_88ff).unwrap(), "#ff8800");
        assert_eq!(hex_of(0).unwrap(), "#000000");
        assert_eq!(hex_of(0x00ff_ffff).unwrap(), "#ffffff");
    }

    #[test]
    fn a_colour_ref_splits_into_rgb_channels() {
        assert_eq!(rgb_of(0x0000_88ff), (255, 136, 0));
        assert_eq!(rgb_of(0), (0, 0, 0));
    }

    #[test]
    fn the_readout_names_both_the_hex_and_the_rgb_triple() {
        assert_eq!(
            readout([255, 136, 0]),
            ("#FF8800".to_string(), "rgb(255, 136, 0)".to_string())
        );
    }

    #[test]
    fn black_white_and_a_mid_grey_read_out_in_upper_case() {
        assert_eq!(
            readout([0, 0, 0]),
            ("#000000".to_string(), "rgb(0, 0, 0)".to_string())
        );
        assert_eq!(
            readout([255, 255, 255]),
            ("#FFFFFF".to_string(), "rgb(255, 255, 255)".to_string())
        );
        assert_eq!(
            readout([128, 128, 128]),
            ("#808080".to_string(), "rgb(128, 128, 128)".to_string())
        );
    }

    #[test]
    fn no_sample_can_outgrow_the_readout_space() {
        // The footer reserves room for `#FFFFFF` and `rgb(255, 255, 255)`, so no
        // colour may produce a wider row than those.
        let widest_hex = "#FFFFFF".len();
        let widest_rgb = "rgb(255, 255, 255)".len();
        for red in [0u8, 9, 10, 99, 100, 254, 255] {
            for green in [0u8, 15, 16, 255] {
                for blue in [0u8, 128, 255] {
                    let (hex, rgb) = readout([red, green, blue]);
                    assert_eq!(hex.len(), widest_hex);
                    assert!(
                        rgb.len() <= widest_rgb,
                        "{rgb} is wider than the reserved space"
                    );
                    assert!(
                        !hex.chars().any(|c| c.is_ascii_lowercase()),
                        "{hex} is displayed in lower case"
                    );
                }
            }
        }
    }

    #[test]
    fn an_unreadable_spot_is_an_error() {
        assert!(hex_of(u32::MAX).is_err());
    }

    /// The sampler's colour reaches history as the same `#rrggbb` the other
    /// platforms store, whatever colour space AppKit answered in.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_sampled_colour_is_reported_in_srgb_hex() {
        use objc2_app_kit::NSColor;

        let orange = NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 0.5, 0.0, 1.0);
        assert_eq!(colour_hex(&orange).unwrap(), "#ff8000");

        let black = NSColor::colorWithSRGBRed_green_blue_alpha(0.0, 0.0, 0.0, 1.0);
        assert_eq!(colour_hex(&black).unwrap(), "#000000");
    }

    #[cfg(windows)]
    fn escape_key_down(message: u32, flags: u32) -> bool {
        win32::is_physical_escape(message, win32::VK_ESCAPE.0 as u32, flags)
    }

    #[cfg(windows)]
    #[test]
    fn only_a_real_escape_press_stops_a_capture() {
        assert!(escape_key_down(win32::WM_KEYDOWN, 0));
        // Alt+Escape arrives as a system key, and is still the user asking to stop.
        assert!(escape_key_down(win32::WM_SYSKEYDOWN, 0));
        // The key coming back up is not a second press.
        assert!(!escape_key_down(win32::WM_KEYUP, 0));
        assert!(!escape_key_down(win32::WM_SYSKEYUP, 0));
        // The Page Down the capture presses itself is injected, so it can never be
        // mistaken for the user.
        assert!(!win32::is_physical_escape(
            win32::WM_KEYDOWN,
            windows::Win32::UI::Input::KeyboardAndMouse::VK_NEXT.0 as u32,
            win32::LLKHF_INJECTED.0
        ));
        // Nor is an injected Escape, which would be another program talking.
        assert!(!escape_key_down(win32::WM_KEYDOWN, win32::LLKHF_INJECTED.0));
    }

    #[cfg(windows)]
    #[test]
    fn an_escape_press_is_remembered_for_the_capture_and_cleared_afterwards() {
        win32::clear_escape();
        assert!(
            !KeyboardBlocker::escaped(),
            "a fresh capture starts un-cancelled"
        );

        ESCAPED.store(true, Ordering::SeqCst);
        assert!(
            KeyboardBlocker::escaped(),
            "the hook's record is what the capture loop reads"
        );
        assert!(
            KeyboardBlocker::escaped(),
            "every check in the step has to see the press, so reading does not clear it"
        );

        win32::clear_escape();
        assert!(
            !KeyboardBlocker::escaped(),
            "a press must not leak into the next capture"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_pointer_is_read_from_the_shell_report() {
        let report = "WINDOW=1234\nSCREEN=0\nX=640\nY=360\n";
        assert_eq!(pointer_position(report), Some((640, 360)));
        assert_eq!(pointer_position("X=0\nY=0\n"), Some((0, 0)));
        assert_eq!(pointer_position("WINDOW=1\nSCREEN=0\n"), None);
        assert_eq!(pointer_position("X=none\nY=5\n"), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn a_frame_pixel_is_read_by_row_and_column() {
        // A 2×1 frame: red pixel, then green.
        let rgba = [255, 0, 0, 255, 0, 255, 0, 128];
        assert_eq!(hex_at(&rgba, 2, 1, 0, 0).unwrap(), "#ff0000");
        assert_eq!(hex_at(&rgba, 2, 1, 1, 0).unwrap(), "#00ff00");
        assert_eq!(hex_at(&rgba, 2, 1, 1, 1), None, "y is off the bottom");
        assert_eq!(hex_at(&rgba, 2, 1, 2, 0), None, "x is off the right");
        assert_eq!(hex_at(&rgba, 2, 1, -1, 0), None, "negative x is outside");
        assert_eq!(hex_at(&[], 0, 0, 0, 0), None, "an empty frame has no pixels");
    }
}
