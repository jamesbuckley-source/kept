//! Bridge between the main Kept process and the single isolated `KeptSticky` process.
//!
//! All sticky clip windows live inside **one** separate `KeptSticky` child process,
//! independent of the main Kept process:
//! - Opening the 1st sticky window spawns a detached `KeptSticky` executable
//!   (a hard-linked / copied sibling of `kept.exe`, so Task Manager shows `KeptSticky`
//!   as its own unique process name) with `--sticky-host <manifest.json>`.
//! - Opening additional sticky windows sends `POST /open` to that same running host.
//! - If the main Kept app quits, `KeptSticky` stays running independently (detached via
//!   `CREATE_BREAKAWAY_FROM_JOB | DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP` on Windows).
//! - If Kept is later relaunched while `KeptSticky` is still running, Kept discovers the
//!   running host via `sticky-host.json`, reconnects to it (`POST /reconnect`), and
//!   reuses that same `KeptSticky` process for new sticky windows.
//! - Closing the last sticky window causes `KeptSticky` to exit cleanly.

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Deserialize;
use tauri::{AppHandle, Manager};

use crate::error::{AppError, Result};
use crate::settings::Settings;
use crate::sticky_app::{
    StickyDiscovery, StickyHostManifest, StickyOpenRequest, StickyReadyPayload,
    StickyReconnectRequest,
};
use crate::AppState;

struct MainServer {
    url: String,
    token: String,
}

static MAIN_SERVER: OnceLock<MainServer> = OnceLock::new();

#[derive(Default)]
struct HostSlot {
    child: Option<Child>,
    control_url: Option<String>,
    control_token: Option<String>,
    spawning: bool,
}

struct HostTracker {
    /// Serializes `open(...)` calls so rapid/concurrent clicks can never spawn two
    /// `KeptSticky` processes or open duplicate windows for the same clip.
    open_lock: Mutex<()>,
    slot: Mutex<HostSlot>,
    ready_cv: Condvar,
}

static TRACKER: OnceLock<HostTracker> = OnceLock::new();

fn tracker() -> &'static HostTracker {
    TRACKER.get_or_init(|| HostTracker {
        open_lock: Mutex::new(()),
        slot: Mutex::new(HostSlot::default()),
        ready_cv: Condvar::new(),
    })
}

fn ensure_main_server(app: &AppHandle) -> Result<(&'static str, &'static str)> {
    if let Some(existing) = MAIN_SERVER.get() {
        return Ok((&existing.url, &existing.token));
    }

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| AppError::msg(format!("could not start sticky bridge listener: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AppError::msg(format!("could not read sticky bridge port: {e}")))?
        .port();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let url = format!("http://127.0.0.1:{port}");

    let app_handle = app.clone();
    let expected_token = token.clone();
    std::thread::Builder::new()
        .name("sticky-bridge-server".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let app = app_handle.clone();
                let expected = expected_token.clone();
                let _ = std::thread::Builder::new()
                    .name("sticky-bridge-req".into())
                    .spawn(move || handle_main_request(stream, &app, &expected));
            }
        })
        .map_err(|e| AppError::msg(format!("could not start sticky bridge thread: {e}")))?;

    let _ = MAIN_SERVER.set(MainServer { url, token });
    let server = MAIN_SERVER
        .get()
        .ok_or_else(|| AppError::msg("sticky bridge server failed to initialize"))?;
    Ok((&server.url, &server.token))
}

/// Path where `KeptSticky` publishes its control endpoint so a restarted Kept can
/// reconnect to it instead of spawning a second `KeptSticky` process.
fn discovery_path(app: &AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("sticky-host.json")
}

/// Ensures a `KeptSticky.exe` (or `KeptSticky` on Unix) binary exists that matches the
/// current `kept` executable, so Task Manager / process lists show `KeptSticky`.
///
/// Tries beside `kept.exe` first (usually `%LOCALAPPDATA%\Kept\KeptSticky.exe` for
/// per-user installs), falling back to `%LOCALAPPDATA%\Kept\...` / `app_data_dir` if
/// the install folder is read-only. Prefers a hard link (zero extra disk space) and
/// falls back to copying when linking fails or across volumes.
fn ensure_sticky_exe(app: &AppHandle) -> Result<PathBuf> {
    let current = std::env::current_exe()
        .map_err(|e| AppError::msg(format!("could not locate Kept executable: {e}")))?;
    let exe_name = if cfg!(windows) {
        "KeptSticky.exe"
    } else {
        "KeptSticky"
    };

    let mut candidates = Vec::new();
    if let Some(dir) = current.parent() {
        candidates.push(dir.join(exe_name));
    }
    if let Ok(data_dir) = app.path().app_data_dir() {
        candidates.push(data_dir.join(exe_name));
    }

    for target in candidates {
        match sync_executable(&current, &target) {
            Ok(recreated) => {
                #[cfg(windows)]
                ensure_sticky_shortcut(&target, recreated);
                return Ok(target);
            }
            Err(e) => log::warn!("could not prepare {}: {e}", target.display()),
        }
    }

    // Last resort: run the current executable directly so opening a sticky note never fails.
    Ok(current)
}

/// Prepares the patched `KeptSticky` executable while Kept is idle, so the first
/// `Make Sticky` click after an update does not wait for the one-off copy and icon
/// patch before the host process can start.
pub fn warm_up(app: &AppHandle) {
    let app = app.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("sticky-warm-up".into())
        .spawn(move || {
            if let Err(e) = ensure_sticky_exe(&app) {
                log::warn!("could not prepare KeptSticky in advance: {e}");
            }
        })
    {
        log::warn!("could not start the sticky warm-up thread: {e}");
    }
}

/// Stamp recording which Kept build the patched `KeptSticky` was made from, so an
/// unchanged copy can be reused instead of writing 56 MB on every spawn.
fn stamp_path(target: &Path) -> PathBuf {
    let mut name = target.as_os_str().to_os_string();
    name.push(".icon-stamp");
    PathBuf::from(name)
}

/// Replaces `target` with a copy of `source` carrying the sticky-note icon.
///
/// Returns whether the copy was (re)written, so the Start-menu shortcut that
/// gives the taskbar its icon can be refreshed alongside it.
fn sync_executable(source: &Path, target: &Path) -> std::io::Result<bool> {
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let meta = std::fs::metadata(source)?;
    let signature = format!(
        "{}:{}",
        meta.len(),
        meta.modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| since.as_millis())
            .unwrap_or(0)
    );
    let stamp = stamp_path(target);
    // KeptSticky must be its own file: an earlier build hard-linked it to Kept, and
    // patching a hard link would rewrite Kept's own icon resources. The stamp only
    // counts once the copy has been made apart from Kept's file.
    let current = target.exists()
        && std::fs::read_to_string(&stamp).is_ok_and(|recorded| recorded.trim() == signature);
    if current {
        return Ok(false);
    }

    match std::fs::remove_file(target) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        // A running KeptSticky still holds its executable; reuse that one.
        Err(_) => return Ok(false),
    }
    std::fs::copy(source, target)?;
    #[cfg(windows)]
    if let Err(e) = apply_sticky_icon(target) {
        log::warn!("could not give KeptSticky its own icon: {e}");
    }
    let _ = std::fs::write(&stamp, signature);
    Ok(true)
}

/// Gives `KeptSticky` a Start-menu entry that carries the sticky-note icon.
///
/// Windows resolves a running window's taskbar button icon and label through the
/// app's Start-menu shortcut rather than through the window's `WM_SETICON` icon.
/// Without one, stickies borrow Kept's identity — its clipboard icon — or fall
/// back to a placeholder. The shortcut points at `KeptSticky` itself, which opens
/// Kept when started without a manifest.
#[cfg(windows)]
fn ensure_sticky_shortcut(exe: &Path, refresh: bool) {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{Interface, PCWSTR};

    let Some(programs) = std::env::var_os("APPDATA").map(|app_data| {
        Path::new(&app_data)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
    }) else {
        return;
    };
    let link_path = programs.join("Kept Sticky.lnk");
    if !refresh && link_path.exists() {
        return;
    }
    let wide = |path: &Path| -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    };

    unsafe {
        // The caller may already have initialised COM on this thread.
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(link) = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) else {
            return;
        };
        let link: IShellLinkW = link;
        let target = wide(exe);
        if link.SetPath(PCWSTR(target.as_ptr())).is_err() {
            return;
        }
        // The icon lives in the patched resources of KeptSticky itself.
        if link.SetIconLocation(PCWSTR(target.as_ptr()), 0).is_err() {
            return;
        }
        let Ok(file) = link.cast::<IPersistFile>() else {
            return;
        };
        let link_wide = wide(&link_path);
        if let Err(e) = file.Save(PCWSTR(link_wide.as_ptr()), true) {
            log::warn!("could not write the Kept Sticky shortcut: {e}");
        }
    }
}

/// Rewrites the icon resources of the copy of Kept that hosts sticky windows.
///
/// The taskbar, Alt+Tab and Task Manager draw the icon of the executable rather
/// than the window's `WM_SETICON` icon, so `KeptSticky.exe` has to carry the
/// sticky-note icon itself; otherwise it shows Kept's clipboard icon.
#[cfg(windows)]
fn apply_sticky_icon(exe: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::System::LibraryLoader::{
        BeginUpdateResourceW, EndUpdateResourceW, UpdateResourceW,
    };
    use windows::core::PCWSTR;

    const RT_ICON: usize = 3;
    const RT_GROUP_ICON: usize = 14;
    const SIZES: [u32; 6] = [16, 24, 32, 48, 64, 256];

    let source = image::load_from_memory(crate::sticky_app::STICKY_ICON_PNG)
        .map_err(|e| std::io::Error::other(format!("could not decode the sticky icon: {e}")))?
        .to_rgba8();
    let icons: Vec<Vec<u8>> = SIZES.iter().map(|&size| icon_entry(&source, size)).collect();

    let wide: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let name = |id: usize| PCWSTR(id as *const u16);
    unsafe {
        let update = BeginUpdateResourceW(PCWSTR(wide.as_ptr()), false).map_err(|e| {
            std::io::Error::other(format!("could not open {}: {e}", exe.display()))
        })?;
        let write = |kind: usize, id: usize, data: &[u8]| {
            UpdateResourceW(
                update,
                name(kind),
                name(id),
                0,
                Some(data.as_ptr() as *const core::ffi::c_void),
                data.len() as u32,
            )
        };
        // Ids from 100 up stay clear of the ones the Kept build already uses.
        for (index, data) in icons.iter().enumerate() {
            if let Err(e) = write(RT_ICON, 100 + index, data) {
                let _ = EndUpdateResourceW(update, true);
                return Err(std::io::Error::other(format!("could not set the sticky icon: {e}")));
            }
        }

        let mut group = Vec::with_capacity(6 + SIZES.len() * 14);
        group.extend_from_slice(&0u16.to_le_bytes());
        group.extend_from_slice(&1u16.to_le_bytes());
        group.extend_from_slice(&(SIZES.len() as u16).to_le_bytes());
        for (index, (&size, data)) in SIZES.iter().zip(&icons).enumerate() {
            let edge = if size >= 256 { 0 } else { size as u8 };
            group.extend_from_slice(&[edge, edge, 0, 0]);
            group.extend_from_slice(&1u16.to_le_bytes());
            group.extend_from_slice(&32u16.to_le_bytes());
            group.extend_from_slice(&(data.len() as u32).to_le_bytes());
            group.extend_from_slice(&((100 + index) as u16).to_le_bytes());
        }
        if let Err(e) = write(RT_GROUP_ICON, 1, &group) {
            let _ = EndUpdateResourceW(update, true);
            return Err(std::io::Error::other(format!(
                "could not set the sticky icon group: {e}"
            )));
        }
        EndUpdateResourceW(update, false)
            .map_err(|e| std::io::Error::other(format!("could not save the sticky icon: {e}")))?;
    }
    Ok(())
}

/// One icon image in the `RT_ICON` on-disk format: a 32-bit DIB with an empty
/// AND mask, since the alpha channel carries the shape.
#[cfg(windows)]
fn icon_entry(source: &image::RgbaImage, size: u32) -> Vec<u8> {
    let pixels = image::imageops::resize(source, size, size, image::imageops::FilterType::Lanczos3);
    let mask_stride = size.div_ceil(32) * 4;
    let mut out = Vec::with_capacity((40 + size * size * 4 + mask_stride * size) as usize);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(size * size * 4).to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    for y in (0..size).rev() {
        for x in 0..size {
            let pixel = pixels.get_pixel(x, y).0;
            out.extend_from_slice(&[pixel[2], pixel[1], pixel[0], pixel[3]]);
        }
    }
    out.resize(out.len() + (mask_stride * size) as usize, 0);
    out
}

/// Checks if a `KeptSticky` process survived an earlier Kept exit and reconnects to it.
fn try_reconnect_existing(
    disc_path: &Path,
    main_url: &str,
    main_token: &str,
) -> Option<(String, String)> {
    let raw = std::fs::read_to_string(disc_path).ok()?;
    let disc: StickyDiscovery = serde_json::from_str(&raw).ok()?;
    let reconnect_url = format!("{}/reconnect", disc.control_url);
    let req = StickyReconnectRequest {
        main_url: main_url.to_string(),
        main_token: main_token.to_string(),
    };
    let body = serde_json::to_vec(&req).ok()?;
    if crate::sticky_app::http_request("POST", &reconnect_url, &disc.token, Some(&body)).is_ok() {
        let t = tracker();
        let mut guard = t.slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.control_url = Some(disc.control_url.clone());
        guard.control_token = Some(disc.token.clone());
        guard.spawning = false;
        return Some((disc.control_url, disc.token));
    }
    // Stale discovery file from a dead host.
    let _ = std::fs::remove_file(disc_path);
    None
}

/// Opens (or focuses) a sticky clip window inside the single isolated `KeptSticky` process.
pub fn open(
    app: &AppHandle,
    state: &AppState,
    clip_id: i64,
    detail: &crate::models::ClipDetail,
    size: (f64, f64),
) -> Result<()> {
    let t = tracker();
    let _open_guard = t.open_lock.lock().unwrap_or_else(|e| e.into_inner());

    let (main_url, token) = ensure_main_server(app)?;
    let settings = state.store.settings();
    let background_hex = settings.theme.canvas().to_string();
    let disc_path = discovery_path(app);
    // Serialize `ClipDetail` to a JSON Value once so `KeptSticky` can pre-seed its
    // cache and render immediately without waiting on an HTTP round-trip.
    let clip_value: serde_json::Value = serde_json::to_vec(detail)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(serde_json::Value::Null);

    // Fast path: if a sticky host is already running, reuse it.
    let existing = {
        let mut guard = t.slot.lock().unwrap_or_else(|e| e.into_inner());

        // If we spawned a child ourselves, check whether it's still alive.
        if let Some(child) = guard.child.as_mut()
            && !matches!(child.try_wait(), Ok(None))
        {
            guard.child = None;
            guard.control_url = None;
            guard.control_token = None;
            guard.spawning = false;
        }

        match (&guard.control_url, &guard.control_token) {
            (Some(u), Some(tok)) => Some((u.clone(), tok.clone())),
            _ => None,
        }
    };

    // If not tracked in memory, check if a KeptSticky survived an earlier Kept exit.
    let existing = existing.or_else(|| try_reconnect_existing(&disc_path, main_url, token));

    if let Some((control_url, control_token)) = existing {
        let open_url = format!("{control_url}/open");
        let req = StickyOpenRequest {
            clip_id,
            clip: (!clip_value.is_null()).then_some(clip_value.clone()),
            width: size.0,
            height: size.1,
            background_hex: background_hex.clone(),
        };
        if let Ok(body) = serde_json::to_vec(&req)
            && crate::sticky_app::http_request("POST", &open_url, &control_token, Some(&body))
                .is_ok()
        {
            return Ok(());
        }
        // Host died or became unreachable; clear slot and fall through to spawn a fresh one.
        let mut guard = t.slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.child = None;
        guard.control_url = None;
        guard.control_token = None;
        guard.spawning = false;
        let _ = std::fs::remove_file(&disc_path);
    }

    // Spawn the single KeptSticky process with this clip as its initial window.
    let manifest = StickyHostManifest {
        main_url: main_url.to_string(),
        token: token.to_string(),
        media_dir: state.store.media_dir().to_path_buf(),
        discovery_path: disc_path,
        initial_clip_id: clip_id,
        initial_clip: clip_value,
        initial_width: size.0,
        initial_height: size.1,
        background_hex,
        settings,
    };

    let session_id = uuid::Uuid::new_v4().simple().to_string();
    let manifest_path = std::env::temp_dir().join(format!("kept-sticky-host-{session_id}.json"));
    let json = serde_json::to_string(&manifest)
        .map_err(|e| AppError::msg(format!("could not serialise sticky host manifest: {e}")))?;
    std::fs::write(&manifest_path, json)?;

    let exe = ensure_sticky_exe(app)?;

    {
        let mut guard = t.slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.spawning = true;
        guard.control_url = None;
        guard.control_token = Some(token.to_string());
    }

    let mut cmd = Command::new(&exe);
    cmd.arg("--sticky-host").arg(&manifest_path);
    // Detach KeptSticky so it survives the exit (or termination) of the main Kept app.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB);
    }

    let child = match cmd.spawn() {
        Ok(c) => c,
        Err(_e) => {
            // If CREATE_BREAKAWAY_FROM_JOB is rejected by a restrictive parent job object,
            // retry without it (still using DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP).
            #[cfg(windows)]
            let retry = {
                use std::os::windows::process::CommandExt;
                const DETACHED_PROCESS: u32 = 0x0000_0008;
                const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
                Command::new(&exe)
                    .arg("--sticky-host")
                    .arg(&manifest_path)
                    .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
                    .spawn()
            };
            #[cfg(not(windows))]
            let retry: std::io::Result<Child> = Err(_e);

            match retry {
                Ok(c) => c,
                Err(err) => {
                    let _ = std::fs::remove_file(&manifest_path);
                    let mut guard = t.slot.lock().unwrap_or_else(|e| e.into_inner());
                    guard.spawning = false;
                    guard.control_token = None;
                    t.ready_cv.notify_all();
                    return Err(AppError::msg(format!(
                        "could not start KeptSticky process: {err}"
                    )));
                }
            }
        }
    };

    {
        let mut guard = t.slot.lock().unwrap_or_else(|e| e.into_inner());
        guard.child = Some(child);

        // Wait until KeptSticky registers its control URL before releasing `open_lock`
        // so a second "Make Sticky" click reuses this process instead of spawning another.
        let deadline = Instant::now() + Duration::from_secs(6);
        while guard.spawning && guard.control_url.is_none() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let (g, _) = t
                .ready_cv
                .wait_timeout(guard, remaining)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
        }
    }

    log::info!("launched isolated KeptSticky process ({}) for clip {clip_id}", exe.display());
    Ok(())
}

/// Forwards a `history:changed` notification to the running `KeptSticky` host, if any.
pub fn notify_history_changed() {
    let target = {
        let guard = tracker().slot.lock().unwrap_or_else(|e| e.into_inner());
        match (&guard.control_url, &guard.control_token) {
            (Some(u), Some(tok)) => Some((u.clone(), tok.clone())),
            _ => None,
        }
    };
    let Some((control_url, control_token)) = target else {
        return;
    };
    let url = format!("{control_url}/history-changed");
    std::thread::spawn(move || {
        let _ = crate::sticky_app::http_request("POST", &url, &control_token, None);
    });
}

/// Forwards updated settings (theme, text scale, etc.) to the running `KeptSticky` host, if any.
pub fn notify_settings_changed(settings: Settings) {
    let target = {
        let guard = tracker().slot.lock().unwrap_or_else(|e| e.into_inner());
        match (&guard.control_url, &guard.control_token) {
            (Some(u), Some(tok)) => Some((u.clone(), tok.clone())),
            _ => None,
        }
    };
    let Some((control_url, control_token)) = target else {
        return;
    };
    let url = format!("{control_url}/settings-changed");
    std::thread::spawn(move || {
        if let Ok(body) = serde_json::to_vec(&settings) {
            let _ = crate::sticky_app::http_request("POST", &url, &control_token, Some(&body));
        }
    });
}

// ---- main-side HTTP callback server (sticky host -> main Kept) ----

#[derive(Deserialize)]
struct CopyTextPayload {
    text: String,
    source: Option<String>,
}

fn handle_main_request(stream: TcpStream, app: &AppHandle, expected_token: &str) {
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    let mut reader = std::io::BufReader::new(stream);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");

    let mut content_length: usize = 0;
    let mut token = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("x-kept-token") {
                token = v.trim().to_string();
            }
        }
    }

    if token != expected_token {
        write_http(&mut out, "403 Forbidden", "text/plain", b"forbidden");
        return;
    }
    if content_length > 2 * 1024 * 1024 {
        write_http(&mut out, "413 Payload Too Large", "text/plain", b"too large");
        return;
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        write_http(&mut out, "400 Bad Request", "text/plain", b"incomplete body");
        return;
    }

    match (method, target) {
        ("POST", "/sticky/ready") => {
            if let Ok(payload) = serde_json::from_slice::<StickyReadyPayload>(&body) {
                let t = tracker();
                let mut guard = t.slot.lock().unwrap_or_else(|e| e.into_inner());
                guard.control_url = Some(payload.control_url);
                guard.spawning = false;
                t.ready_cv.notify_all();
                write_http(&mut out, "200 OK", "text/plain", b"ok");
            } else {
                write_http(&mut out, "400 Bad Request", "text/plain", b"invalid json");
            }
        }
        ("GET", "/sticky/settings") => {
            let state = app.state::<AppState>();
            let settings = state.store.settings();
            match serde_json::to_vec(&settings) {
                Ok(json) => write_http(&mut out, "200 OK", "application/json", &json),
                Err(e) => write_http(
                    &mut out,
                    "500 Internal Server Error",
                    "text/plain",
                    e.to_string().as_bytes(),
                ),
            }
        }
        ("POST", "/sticky/copy-text") => {
            let Ok(req) = serde_json::from_slice::<CopyTextPayload>(&body) else {
                write_http(&mut out, "400 Bad Request", "text/plain", b"invalid json");
                return;
            };
            let state = app.state::<AppState>();
            match crate::commands::copy_text_from_bridge(app, &state, &req.text, req.source.as_deref())
            {
                Ok(()) => write_http(&mut out, "200 OK", "text/plain", b"ok"),
                Err(e) => write_http(
                    &mut out,
                    "500 Internal Server Error",
                    "text/plain",
                    e.to_string().as_bytes(),
                ),
            }
        }
        ("GET", path) if path.starts_with("/sticky/clip/") => {
            let id_str = &path["/sticky/clip/".len()..];
            let Ok(id) = id_str.parse::<i64>() else {
                write_http(&mut out, "400 Bad Request", "text/plain", b"invalid id");
                return;
            };
            let state = app.state::<AppState>();
            match state.store.detail(id) {
                Ok(detail) => match serde_json::to_vec(&detail) {
                    Ok(json) => write_http(&mut out, "200 OK", "application/json", &json),
                    Err(e) => write_http(
                        &mut out,
                        "500 Internal Server Error",
                        "text/plain",
                        e.to_string().as_bytes(),
                    ),
                },
                Err(e) => write_http(
                    &mut out,
                    "404 Not Found",
                    "text/plain",
                    e.to_string().as_bytes(),
                ),
            }
        }
        ("GET", path) if path.starts_with("/sticky/media/") => {
            let name = &path["/sticky/media/".len()..];
            let state = app.state::<AppState>();
            if crate::media::resolve(state.store.media_dir(), name).is_none() {
                write_http(&mut out, "404 Not Found", "text/plain", b"not found");
                return;
            }
            match state.media_cache.read(|| state.store.media_bytes(name)) {
                Ok(Some(bytes)) => {
                    let ct = crate::media_content_type(name);
                    write_http(&mut out, "200 OK", ct, &bytes);
                }
                _ => write_http(&mut out, "404 Not Found", "text/plain", b"not found"),
            }
        }
        _ => write_http(&mut out, "404 Not Found", "text/plain", b"not found"),
    }
}

fn write_http(out: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = out.write_all(header.as_bytes());
    let _ = out.write_all(body);
    let _ = out.flush();
}
