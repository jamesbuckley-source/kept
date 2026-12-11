//! Isolated child-process Tauri runtime that hosts ALL sticky clip windows.
//!
//! Launched via `kept --sticky-host <manifest.json>` from [`crate::main`], *before*
//! `tauri-plugin-single-instance`, the tray icon, the clipboard watcher, or SQLite are
//! initialised. One single `kept --sticky-host` process owns every open sticky window
//! (`sticky-<id>`). When the last sticky window is closed, this process exits cleanly.
//!
//! If the main Kept app exits while sticky windows are still open, open sticky windows
//! stay alive independently: they keep their already-loaded clip data, can still copy
//! text to the clipboard, open links/paths, and read non-sealed media directly from
//! `media_dir`.

use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State};

use crate::error::{AppError, Result};
use crate::models::ClipContent;
use crate::settings::Settings;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StickyHostManifest {
    /// Loopback HTTP base URL on the main Kept process (e.g. `http://127.0.0.1:<port>`).
    pub main_url: String,
    /// Shared bearer token authenticating both main->host and host->main loopback HTTP.
    pub token: String,
    /// Path to Kept's media directory so non-sealed media stays readable even if Kept exits.
    pub media_dir: PathBuf,
    /// Path to the persistent discovery file (`sticky-host.json`) so a restarted Kept
    /// can reconnect to this running `KeptSticky` process.
    pub discovery_path: PathBuf,
    /// Initial clip to open immediately when the host boots.
    pub initial_clip_id: i64,
    /// Pre-serialised clip detail for the initial clip so the window renders immediately
    /// without waiting for an HTTP round-trip back to Kept.
    pub initial_clip: serde_json::Value,
    pub initial_width: f64,
    pub initial_height: f64,
    /// Current theme canvas hex for crisp window backgrounds.
    pub background_hex: String,
    /// Initial settings snapshot (used as fallback if main Kept is no longer running).
    pub settings: Settings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StickyDiscovery {
    pub control_url: String,
    pub token: String,
    pub pid: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StickyReconnectRequest {
    pub main_url: String,
    pub main_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StickyOpenRequest {
    pub clip_id: i64,
    pub clip: Option<serde_json::Value>,
    pub width: f64,
    pub height: f64,
    pub background_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StickyReadyPayload {
    pub control_url: String,
    pub pid: u32,
}

struct MainEndpoint {
    url: String,
    token: String,
}

struct StickyHostState {
    /// Current main Kept loopback endpoint; updated if Kept restarts and reconnects.
    main: Mutex<MainEndpoint>,
    /// Token authenticating incoming control requests to this `KeptSticky` host.
    control_token: String,
    media_dir: PathBuf,
    discovery_path: PathBuf,
    /// Last-seen clip detail JSON per clip ID, so a sticky window stays readable if Kept exits.
    /// Stored as raw `serde_json::Value` because `ClipDetail` flattens `ClipSummary`,
    /// which shares the `filePaths` field name (valid to serialize to JS, but rejected
    /// by strict `serde_json` struct deserialization).
    clip_cache: Mutex<HashMap<i64, serde_json::Value>>,
    /// Last-seen settings snapshot, updated on `settings:changed`.
    settings_cache: Mutex<Settings>,
    /// Current theme background color for newly created sticky windows.
    background_hex: Mutex<String>,
}

impl StickyHostState {
    fn main_endpoint(&self) -> (String, String) {
        let guard = self.main.lock().unwrap_or_else(|e| e.into_inner());
        (guard.url.clone(), guard.token.clone())
    }
}

/// Dedicated orange sticky-note icon for `KeptSticky` windows in the taskbar / Alt+Tab.
const STICKY_ICON_PNG: &[u8] = include_bytes!("../icons/sticky-icon.png");

/// The ICO written for the sticky AppUserModelID, loaded once and kept for the
/// life of the process so every sticky window can share the same taskbar icon.
#[cfg(windows)]
static STICKY_TASKBAR_ICON: std::sync::OnceLock<isize> = std::sync::OnceLock::new();

fn sticky_window_icon() -> Option<tauri::image::Image<'static>> {
    let img = image::load_from_memory(STICKY_ICON_PNG).ok()?.to_rgba8();
    let (w, h) = img.dimensions();
    Some(tauri::image::Image::new_owned(img.into_raw(), w, h))
}

/// Loads the sticky-note ICO at the size the taskbar and Alt+Tab draw.
///
/// Tauri's window icon only fills `ICON_SMALL`, which is the title bar; the
/// taskbar button, Alt+Tab and the task view all ask for `ICON_BIG`, so without
/// this they fall back to the icon of the host executable — the Kept clipboard.
#[cfg(windows)]
fn load_taskbar_icon(icon_path: &Path) -> isize {
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, IMAGE_ICON, LR_LOADFROMFILE, LoadImageW, SM_CXICON, SM_CYICON,
    };
    use windows::core::PCWSTR;

    let wide: Vec<u16> = icon_path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        match LoadImageW(
            None,
            PCWSTR(wide.as_ptr()),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            LR_LOADFROMFILE,
        ) {
            Ok(icon) => icon.0 as isize,
            Err(e) => {
                log::warn!("could not load the sticky taskbar icon: {e}");
                0
            }
        }
    }
}

/// Gives a sticky window the sticky-note taskbar icon.
#[cfg(windows)]
fn apply_taskbar_icon<R: tauri::Runtime>(window: &tauri::WebviewWindow<R>) {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{ICON_BIG, SendMessageW, WM_SETICON};

    let Some(&icon) = STICKY_TASKBAR_ICON.get() else {
        return;
    };
    if icon == 0 {
        return;
    }
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    // SAFETY: the handle belongs to this window, and the icon is a process-wide
    // GDI object kept alive by the static above.
    unsafe {
        SendMessageW(
            HWND(hwnd.0),
            WM_SETICON,
            Some(WPARAM(ICON_BIG as usize)),
            Some(LPARAM(icon)),
        );
    }
}

/// Writes the sticky-note icon as an ICO file and registers the `KeptSticky`
/// AppUserModelID with it, so Windows shows the orange sticky-note icon on the
/// taskbar button instead of falling back to the host executable's icon.
#[cfg(windows)]
fn register_sticky_app_id(icon_dir: &Path) {
    use windows::Win32::System::Registry::HKEY_CURRENT_USER;
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::core::w;

    let _ = std::fs::create_dir_all(icon_dir);
    let icon_path = icon_dir.join("sticky-icon.ico");
    if let Ok(img) = image::load_from_memory(STICKY_ICON_PNG) {
        let _ = img.save_with_format(&icon_path, image::ImageFormat::Ico);
    }
    STICKY_TASKBAR_ICON.get_or_init(|| load_taskbar_icon(&icon_path));

    let subkey = w!("Software\\Classes\\AppUserModelId\\ikept.it.sticky");
    unsafe {
        set_reg_string(HKEY_CURRENT_USER, subkey, w!("DisplayName"), "Kept Sticky");
        let uri = format!("file:///{}", icon_path.display().to_string().replace('\\', "/"));
        set_reg_string(HKEY_CURRENT_USER, subkey, w!("IconUri"), &uri);
        let _ = SetCurrentProcessExplicitAppUserModelID(w!("ikept.it.sticky"));
    }
}

#[cfg(windows)]
fn set_reg_string(
    hkey: windows::Win32::System::Registry::HKEY,
    subkey: windows::core::PCWSTR,
    name: windows::core::PCWSTR,
    value: &str,
) {
    use windows::Win32::System::Registry::{REG_SZ, RegSetKeyValueW};
    let wide: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    unsafe {
        let _ = RegSetKeyValueW(
            hkey,
            subkey,
            name,
            REG_SZ.0,
            Some(bytes.as_ptr() as *const core::ffi::c_void),
            bytes.len() as u32,
        );
    }
}

/// Entry point for `KeptSticky --sticky-host <manifest.json>`.
pub fn run(manifest_path: &Path, context: tauri::Context<tauri::Wry>) {
    let raw = match std::fs::read_to_string(manifest_path) {
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("could not read sticky host manifest: {e}");
            std::process::exit(1);
        }
    };
    let manifest: StickyHostManifest = match serde_json::from_str(&raw) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("invalid sticky host manifest: {e}");
            std::process::exit(1);
        }
    };
    // Manifest contains the loopback token; delete it as soon as we've read it.
    let _ = std::fs::remove_file(manifest_path);

    #[cfg(windows)]
    if let Some(dir) = manifest.discovery_path.parent() {
        register_sticky_app_id(dir);
    }

    let initial_clip_id = manifest.initial_clip_id;
    let initial_size = (manifest.initial_width, manifest.initial_height);
    let initial_bg = manifest.background_hex.clone();
    let main_url_for_ready = manifest.main_url.clone();
    let token_for_control = manifest.token.clone();
    let discovery_path_for_exit = manifest.discovery_path.clone();

    let mut initial_cache = HashMap::new();
    if !manifest.initial_clip.is_null() {
        initial_cache.insert(initial_clip_id, manifest.initial_clip);
    }

    let state = Arc::new(StickyHostState {
        main: Mutex::new(MainEndpoint {
            url: manifest.main_url,
            token: manifest.token.clone(),
        }),
        control_token: manifest.token,
        media_dir: manifest.media_dir,
        discovery_path: manifest.discovery_path,
        clip_cache: Mutex::new(initial_cache),
        settings_cache: Mutex::new(manifest.settings),
        background_hex: Mutex::new(manifest.background_hex),
    });

    let state_for_media = Arc::clone(&state);
    let state_for_setup = Arc::clone(&state);

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(state)
        .register_asynchronous_uri_scheme_protocol("media", move |_ctx, request, responder| {
            let state = Arc::clone(&state_for_media);
            let path = request.uri().path().to_string();
            let range = request
                .headers()
                .get("range")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            std::thread::spawn(move || {
                responder.respond(serve_sticky_media(&state, &path, range.as_deref()))
            });
        })
        .setup(move |app| {
            let handle = app.handle().clone();

            // `tauri.conf.json` declares a hidden `"main"` window for the primary Kept app.
            // Destroy it here so KeptSticky only ever owns sticky clip windows and exits
            // cleanly when the last sticky window is closed.
            if let Some(main_win) = app.get_webview_window("main") {
                let _ = main_win.destroy();
            }

            // Start the host's loopback control listener so the main Kept process can
            // ask this single process to open additional sticky windows or broadcast
            // history/settings changes.
            let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| {
                std::io::Error::other(format!("could not bind sticky control listener: {e}"))
            })?;
            let port = listener.local_addr()?.port();
            let control_url = format!("http://127.0.0.1:{port}");

            let handle_for_server = handle.clone();
            let state_for_server = Arc::clone(&state_for_setup);
            let token_for_server = token_for_control.clone();
            std::thread::Builder::new()
                .name("sticky-host-control".into())
                .spawn(move || {
                    for stream in listener.incoming().flatten() {
                        let app = handle_for_server.clone();
                        let state = Arc::clone(&state_for_server);
                        let expected = token_for_server.clone();
                        let _ = std::thread::Builder::new()
                            .name("sticky-host-req".into())
                            .spawn(move || handle_control(stream, &app, &state, &expected));
                    }
                })?;

            // Write discovery file so a restarted Kept can reconnect to this single
            // KeptSticky process instead of spawning a second one.
            let discovery = StickyDiscovery {
                control_url: control_url.clone(),
                token: state_for_setup.control_token.clone(),
                pid: std::process::id(),
            };
            if let Ok(json) = serde_json::to_string(&discovery) {
                if let Some(parent) = state_for_setup.discovery_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&state_for_setup.discovery_path, json);
            }

            // Open the first sticky window right away.
            open_or_focus_window(&handle, initial_clip_id, initial_size, &initial_bg)?;

            // Announce our control URL back to the main Kept process so subsequent
            // "Make Sticky" clicks reuse this single process.
            let ready = StickyReadyPayload {
                control_url,
                pid: std::process::id(),
            };
            let ready_url = format!("{main_url_for_ready}/sticky/ready");
            let ready_token = token_for_control;
            std::thread::Builder::new()
                .name("sticky-host-ready".into())
                .spawn(move || {
                    let _ = post_json(&ready_url, &ready_token, &ready);
                })?;

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_clip,
            get_settings,
            copy_text,
            open_url,
            open_path,
        ])
        .build(context);

    match result {
        Ok(app) => {
            app.run(move |_handle, event| {
                // Default Tauri behavior exits when the last window closes; nothing to
                // prevent here so closing the last sticky window terminates this process.
                if let RunEvent::Exit = event {
                    let _ = std::fs::remove_file(&discovery_path_for_exit);
                    log::info!("KeptSticky host exiting");
                }
            });
        }
        Err(e) => {
            let _ = std::fs::remove_file(&discovery_path_for_exit);
            eprintln!("error while running KeptSticky: {e}");
            std::process::exit(1);
        }
    }
}

fn open_or_focus_window(
    app: &AppHandle,
    clip_id: i64,
    size: (f64, f64),
    background_hex: &str,
) -> tauri::Result<()> {
    let label = format!("{}{clip_id}", crate::window::STICKY_PREFIX);
    if let Some(existing) = app.get_webview_window(&label) {
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }
    let bg = parse_hex_color(background_hex).unwrap_or(tauri::window::Color(11, 14, 20, 255));
    let bg_param = background_hex.trim().trim_start_matches('#');
    let url = format!("index.html?window=sticky&id={clip_id}&bg={bg_param}");
    let mut builder = tauri::WebviewWindowBuilder::new(
        app,
        label.clone(),
        tauri::WebviewUrl::App(url.into()),
    )
    .title("Sticky clip")
    .inner_size(size.0, size.1)
    .min_inner_size(220.0, 160.0)
    .resizable(true)
    .decorations(false)
    .background_color(bg)
    // Start hidden until the webview applies the theme and renders its first frame
    // so Windows never flashes an unstyled white WebView2 surface.
    .visible(false)
    .always_on_top(true);

    if let Some(icon) = sticky_window_icon() {
        builder = builder.icon(icon)?;
    }

    let window = builder.build()?;
    #[cfg(windows)]
    apply_taskbar_icon(&window);

    // Safety fallback: if JS takes unusually long or fails before calling show(),
    // reveal the window anyway so it can never remain invisibly stuck.
    let handle = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1200));
        if let Some(win) = handle.get_webview_window(&label)
            && !win.is_visible().unwrap_or(true)
        {
            let _ = win.show();
            let _ = win.set_focus();
        }
    });

    Ok(())
}

// ---- IPC commands (same names as main app so StickyClipWindow works unchanged) ----

#[tauri::command(rename_all = "camelCase")]
fn get_clip(state: State<'_, Arc<StickyHostState>>, id: i64) -> Result<serde_json::Value> {
    // Serve pre-seeded clip detail immediately on initial load; `history:changed`
    // clears the cache so edits always pull fresh data from main Kept.
    if let Ok(cache) = state.clip_cache.lock()
        && let Some(cached) = cache.get(&id)
    {
        return Ok(cached.clone());
    }
    let (main_url, main_token) = state.main_endpoint();
    let url = format!("{main_url}/sticky/clip/{id}");
    match get_json::<serde_json::Value>(&url, &main_token) {
        Ok(detail) => {
            if let Ok(mut cache) = state.clip_cache.lock() {
                cache.insert(id, detail.clone());
            }
            Ok(detail)
        }
        Err(e) => Err(AppError::msg(format!("could not load clip: {e}"))),
    }
}

#[tauri::command]
fn get_settings(state: State<'_, Arc<StickyHostState>>) -> Result<Settings> {
    // KeptSticky is initialized with the current settings snapshot and receives
    // `settings:changed` pushes from main Kept, so returning the cached snapshot
    // avoids a blocking HTTP round-trip on every sticky window open.
    state
        .settings_cache
        .lock()
        .map(|s| s.clone())
        .map_err(|_| AppError::msg("could not read settings"))
}

#[derive(Serialize)]
struct CopyTextReq<'a> {
    text: &'a str,
    source: Option<&'a str>,
}

#[tauri::command]
fn copy_text(
    state: State<'_, Arc<StickyHostState>>,
    text: String,
    source: Option<String>,
) -> Result<()> {
    let (main_url, main_token) = state.main_endpoint();
    let url = format!("{main_url}/sticky/copy-text");
    let body = CopyTextReq {
        text: &text,
        source: source.as_deref(),
    };
    if post_json(&url, &main_token, &body).is_ok() {
        return Ok(());
    }
    // Main Kept process may have exited: fall back to writing directly to the OS clipboard.
    crate::clipboard::write(&ClipContent::Text(text))?;
    Ok(())
}

#[tauri::command]
fn open_url(url: String) -> Result<()> {
    crate::commands::open_url(url)
}

#[tauri::command]
fn open_path(path: String) -> Result<()> {
    crate::commands::open_path(path)
}

// ---- control server (main Kept -> sticky host) ----

fn handle_control(
    stream: TcpStream,
    app: &AppHandle,
    state: &Arc<StickyHostState>,
    expected_token: &str,
) {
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
        write_http(&mut out, "403 Forbidden", b"forbidden");
        return;
    }

    if content_length > 8 * 1024 * 1024 {
        write_http(&mut out, "413 Payload Too Large", b"payload too large");
        return;
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        write_http(&mut out, "400 Bad Request", b"incomplete body");
        return;
    }

    match (method, target) {
        ("GET", "/health") => {
            write_http(&mut out, "200 OK", b"ok");
        }
        ("POST", "/open") => {
            let Ok(req) = serde_json::from_slice::<StickyOpenRequest>(&body) else {
                write_http(&mut out, "400 Bad Request", b"invalid json");
                return;
            };
            if let Ok(mut bg) = state.background_hex.lock() {
                *bg = req.background_hex.clone();
            }
            if let Some(clip) = req.clip
                && let Ok(mut cache) = state.clip_cache.lock()
            {
                cache.insert(req.clip_id, clip);
            }
            let handle = app.clone();
            let (tx, rx) = std::sync::mpsc::sync_channel::<std::result::Result<(), String>>(1);
            let bg = req.background_hex;
            let clip_id = req.clip_id;
            let size = (req.width, req.height);
            let run = app.run_on_main_thread(move || {
                let res = open_or_focus_window(&handle, clip_id, size, &bg)
                    .map_err(|e| e.to_string());
                let _ = tx.send(res);
            });
            if let Err(e) = run {
                write_http(&mut out, "500 Internal Server Error", e.to_string().as_bytes());
                return;
            }
            match rx.recv_timeout(std::time::Duration::from_secs(5)) {
                Ok(Ok(())) => write_http(&mut out, "200 OK", b"ok"),
                Ok(Err(msg)) => write_http(&mut out, "500 Internal Server Error", msg.as_bytes()),
                Err(_) => write_http(&mut out, "504 Gateway Timeout", b"timeout"),
            }
        }
        ("POST", "/reconnect") => {
            let Ok(req) = serde_json::from_slice::<StickyReconnectRequest>(&body) else {
                write_http(&mut out, "400 Bad Request", b"invalid json");
                return;
            };
            if let Ok(mut main) = state.main.lock() {
                main.url = req.main_url;
                main.token = req.main_token;
            }
            write_http(&mut out, "200 OK", b"ok");
        }
        ("POST", "/history-changed") => {
            // Invalidate cached clips so sticky windows fetch updated text/vault state.
            if let Ok(mut cache) = state.clip_cache.lock() {
                cache.clear();
            }
            let _ = app.emit("history:changed", ());
            write_http(&mut out, "200 OK", b"ok");
        }
        ("POST", "/settings-changed") => {
            if let Ok(settings) = serde_json::from_slice::<Settings>(&body) {
                if let Ok(mut bg) = state.background_hex.lock() {
                    *bg = settings.theme.canvas().to_string();
                }
                if let Ok(mut cache) = state.settings_cache.lock() {
                    *cache = settings.clone();
                }
                let _ = app.emit("settings:changed", settings);
            }
            write_http(&mut out, "200 OK", b"ok");
        }
        _ => {
            write_http(&mut out, "404 Not Found", b"not found");
        }
    }
}

// ---- media:// protocol handler ----

fn serve_sticky_media(
    state: &StickyHostState,
    path: &str,
    range: Option<&str>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::Response;

    fn not_found() -> Response<Vec<u8>> {
        Response::builder()
            .status(404)
            .body(Vec::new())
            .expect("static 404 is valid")
    }

    let name = path.rsplit('/').next().unwrap_or_default();
    if name.is_empty() {
        return not_found();
    }

    // Prefer fetching from main Kept so sealed/vault media and cloud-cache reads work.
    let (main_url, main_token) = state.main_endpoint();
    let bytes = fetch_media_from_main(&main_url, &main_token, name).or_else(|| {
        // Fallback when main Kept is not running: read non-sealed files directly from media_dir.
        let resolved = crate::media::resolve(&state.media_dir, name)?;
        std::fs::read(resolved).ok()
    });

    let Some(bytes) = bytes else {
        return not_found();
    };

    let content_type = crate::media_content_type(name);
    let (status, body, content_range) = match range.and_then(|v| crate::parse_range(v, bytes.len()))
    {
        Some((start, end)) => (
            206,
            bytes[start..=end].to_vec(),
            Some(format!("bytes {start}-{end}/{}", bytes.len())),
        ),
        None => (200, bytes, None),
    };
    let mut response = Response::builder()
        .status(status)
        .header("Content-Type", content_type)
        .header("Accept-Ranges", "bytes")
        .header("Cache-Control", "public, max-age=31536000, immutable");
    if let Some(value) = content_range {
        response = response.header("Content-Range", value);
    }
    response.body(body).unwrap_or_else(|_| not_found())
}

// ---- minimal blocking loopback HTTP helpers ----

fn get_json<T: serde::de::DeserializeOwned>(url: &str, token: &str) -> std::result::Result<T, String> {
    let bytes = http_request("GET", url, token, None)?;
    serde_json::from_slice(&bytes).map_err(|e| format!("invalid json: {e}"))
}

fn fetch_media_from_main(main_url: &str, token: &str, name: &str) -> Option<Vec<u8>> {
    let url = format!("{main_url}/sticky/media/{name}");
    http_request("GET", &url, token, None).ok()
}

fn post_json<T: Serialize>(url: &str, token: &str, payload: &T) -> std::result::Result<(), String> {
    let body = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let _ = http_request("POST", url, token, Some(&body))?;
    Ok(())
}

pub(crate) fn http_request(
    method: &str,
    url: &str,
    token: &str,
    body: Option<&[u8]>,
) -> std::result::Result<Vec<u8>, String> {
    let stripped = url
        .strip_prefix("http://")
        .ok_or_else(|| "unsupported scheme".to_string())?;
    let (addr, path) = stripped
        .split_once('/')
        .map(|(a, p)| (a, format!("/{p}")))
        .unwrap_or((stripped, "/".to_string()));
    let mut stream = TcpStream::connect(addr).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));

    let body_bytes = body.unwrap_or(&[]);
    let header = format!(
        "{method} {path} HTTP/1.1\r\nHost: {addr}\r\nX-Kept-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    stream.write_all(header.as_bytes()).map_err(|e| e.to_string())?;
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).map_err(|e| e.to_string())?;
    }
    let _ = stream.flush();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed http response".to_string())?;
    let head = std::str::from_utf8(&raw[..sep]).unwrap_or("");
    let status_line = head.lines().next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(500);
    let resp_body = raw[sep + 4..].to_vec();
    if !(200..300).contains(&status_code) {
        return Err(String::from_utf8_lossy(&resp_body).into_owned());
    }
    Ok(resp_body)
}

fn write_http(out: &mut TcpStream, status: &str, body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = out.write_all(header.as_bytes());
    let _ = out.write_all(body);
    let _ = out.flush();
}

fn parse_hex_color(hex: &str) -> Option<tauri::window::Color> {
    let hex = hex.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(tauri::window::Color(r, g, b, 255))
}

#[cfg(test)]
mod tests {
    use crate::models::{ClipDetail, ClipKind, ClipSummary};

    #[test]
    fn clip_detail_json_with_duplicate_file_paths_parses_into_value() {
        let detail = ClipDetail {
            summary: ClipSummary {
                id: 1,
                kind: ClipKind::Text,
                content_kind: None,
                preview: "hello".into(),
                color: None,
                source_app: None,
                created_at: 0,
                updated_at: 0,
                pinned: false,
                copy_count: 1,
                byte_size: 5,
                char_count: 5,
                width: None,
                height: None,
                thumb_file: None,
                image_file: None,
                image_path: None,
                file_paths: vec![],
                animated: false,
                video: false,
                motion_pending: false,
                video_url: None,
                collection_ids: vec![],
                tags: vec![],
                secret_level: None,
                face_count: 0,
                url_cleaned: false,
                has_rich: false,
                has_ocr: false,
                has_note: false,
                split_item_count: 1,
                file_count: 0,
                media_locked: false,
                convert_targets: vec![],
            },
            text: Some("hello".into()),
            file_paths: vec!["C:\\a.txt".into()],
            ocr_text: None,
            note: None,
            uncleaned_url: None,
        };
        let bytes = serde_json::to_vec(&detail).expect("serialize ClipDetail");
        let parsed: serde_json::Value =
            serde_json::from_slice(&bytes).expect("parse into Value despite duplicate filePaths");
        assert_eq!(parsed["id"], 1);
        assert_eq!(parsed["text"], "hello");
        assert_eq!(parsed["filePaths"][0], "C:\\a.txt");
    }
}

