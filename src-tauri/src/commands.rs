//! The IPC surface exposed to the webview.
//!
//! Commands are intentionally coarse (one call per user action) so that the
//! frontend never has to orchestrate multi-step state, and so that every write
//! path goes through the same store locking.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use base64::Engine as _;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_autostart::ManagerExt;

use crate::AppState;
use crate::animated;
use crate::capture;
use crate::clipboard::{self, EVENT_HISTORY_CHANGED};
use crate::convert;
use crate::error::{AppError, Result};
use crate::giphy::{self, GifResult};
use crate::hashing;
use crate::markdown::MarkdownExport;
use crate::media;
use crate::models::{
    ClipContent, ClipDetail, ClipFilter, ClipKind, ClipPage, Collection, NewClip, QuickItem,
    RichText, SplitOutcome, StackCopyOutcome, StackDropOutcome, StackEntry, Stats, Tag,
    TypedClipOutcome,
};
use crate::ocr;
use crate::paste;
use crate::picker;
use crate::preview;
use crate::recorder;
use crate::search;
use crate::settings::{GifFavorite, Settings};
use crate::sound;
use crate::storage::StorageInfo;
use crate::store::{SaveFormat, SaveReport, Store};
use crate::window;

use crate::clipboard::PauseState;

/// Emitted when the stored settings change, so a second window can follow.
pub const EVENT_SETTINGS_CHANGED: &str = "settings:changed";

/// Emitted whenever the recording starts, pauses, resumes or ends, so the toolbar
/// and the floating controls agree about what is happening.
pub const EVENT_RECORD_STATE: &str = "record:state";

/// Emitted once a stopped recording has been saved: `{"id": 12}`, or an `error`.
pub const EVENT_RECORD_FINISHED: &str = "record:finished";

/// Page size used when the frontend does not ask for a specific window.
const DEFAULT_PAGE: usize = 200;

/// Emitted when a screen sample finishes. `error` is set when the pick was
/// cancelled or failed, so the UI can explain what happened.
pub const EVENT_COLOR_PICKED: &str = "ui:color-picked";

/// Emitted when a screenshot finishes. `error` is set when the capture failed,
/// and `id` is the stored clip, or null when the user cancelled.
pub const EVENT_SCREENSHOT_CAPTURED: &str = "ui:screenshot-captured";

/// Emitted whenever the paste stack changes, so the badge, the sidebar row and the
/// panel agree about what is queued.
pub const EVENT_STACK_CHANGED: &str = "stack:changed";

/// Emitted when a paste was scheduled but never landed, with the reason. A failed
/// paste is otherwise invisible: the clipboard write succeeded, so nothing else
/// in the interface can tell.
pub const EVENT_PASTE_FAILED: &str = "paste:failed";

#[tauri::command]
pub fn list_clips(
    state: State<'_, AppState>,
    filter: Option<ClipFilter>,
    query: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
) -> ClipPage {
    state.store.list(
        &filter.unwrap_or_default(),
        &query.unwrap_or_default(),
        limit.unwrap_or(DEFAULT_PAGE).clamp(1, 100_000),
        offset.unwrap_or(0),
    )
}

#[tauri::command]
pub fn get_clip(state: State<'_, AppState>, id: i64) -> Result<ClipDetail> {
    state.store.detail(id)
}

#[tauri::command]
pub fn get_stats(state: State<'_, AppState>) -> Result<Stats> {
    state.store.stats()
}

/// Minimises the window, samples the next clicked pixel and copies its hex value.
#[tauri::command]
pub fn pick_screen_color(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    let store = Arc::clone(&state.store);
    let watcher = Arc::clone(&state.watcher);
    let handle = app;
    // The pick waits for a click, so it cannot run on the IPC thread.
    std::thread::spawn(move || {
        let result = match picker::pick(&handle) {
            Ok(Some(hex)) => {
                let content = ClipContent::Text(hex.clone());
                match clipboard::write(&content) {
                    Ok(hash) => {
                        // Our own write must not be captured a second time; the clip
                        // is inserted explicitly below so it is available immediately.
                        watcher.suppress_hash(hash);
                        let new = NewClip {
                            content,
                            content_hash: crate::hashing::of_str(&hex),
                            source_app: Some("Color picker".into()),
                            search_text: search::normalize(&hex),
                            preview: hex.clone(),
                            html: None,
                            rtf: None,
                        };
                        let id = match store.insert_clip(new) {
                            Ok(crate::store::InsertOutcome::Inserted(id))
                            | Ok(crate::store::InsertOutcome::Duplicate(id)) => Some(id),
                            Err(e) => {
                                log::warn!("could not record the sampled colour: {e}");
                                None
                            }
                        };
                        notify_history_changed(&handle);
                        serde_json::json!({ "hex": hex, "id": id })
                    }
                    Err(e) => {
                        log::warn!("could not copy the sampled colour: {e}");
                        serde_json::json!({ "hex": hex, "id": null, "error": e.to_string() })
                    }
                }
            }
            Ok(None) => {
                // Cancelled or timed out: the UI stays quiet instead of showing an
                // error for something the user chose to abandon.
                serde_json::json!({ "hex": null, "id": null })
            }
            Err(e) => serde_json::json!({ "hex": null, "id": null, "error": e.to_string() }),
        };
        let _ = handle.emit(EVENT_COLOR_PICKED, result);
    });
    Ok(())
}

/// Opens the onscreen ruler, or unlocks/closes the one already showing.
///
/// Like a capture, the overlay waits for the user and cannot live on the IPC
/// thread, so the command only starts it.
#[tauri::command]
pub fn open_ruler(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    crate::ruler::open(app, state.store.settings())
}

/// What the Linux ruler overlay needs to draw its first frame.
#[tauri::command]
pub fn ruler_context(state: State<'_, AppState>) -> crate::ruler::RulerContext {
    crate::ruler::context(&state.store.settings())
}

/// Re-takes the desktop snapshot under the overlay (F5 in the ruler).
#[tauri::command]
pub fn ruler_refresh(app: AppHandle, state: State<'_, AppState>) -> crate::ruler::RulerContext {
    crate::ruler::refresh(&app, &state.store.settings())
}

/// Saves the ruler's own options (toolbar position, units, snap, guides).
#[tauri::command]
pub fn ruler_patch(state: State<'_, AppState>, patch: serde_json::Value) -> Result<()> {
    state.store.update_settings(&patch)?;
    Ok(())
}

/// Puts a measured value on the clipboard and into history.
#[tauri::command]
pub fn ruler_copy(app: AppHandle, text: String) -> Result<()> {
    record_text_clip(&app, &text, "Screen ruler")?;
    Ok(())
}

/// Makes the overlay click-through (locked) or interactive again.
#[tauri::command]
pub fn ruler_lock(app: AppHandle, locked: bool) -> Result<()> {
    crate::ruler::set_locked(&app, locked)
}

/// Closes the overlay and releases the shortcuts it holds.
#[tauri::command]
pub fn ruler_overlay_close(app: AppHandle) {
    crate::ruler::close(&app);
}

/// Puts one piece of text on the clipboard and into history, under a source app
/// name of its own.
///
/// Shared by tools that produce a value rather than a clipboard event, such as the
/// ruler's Copy button: the write is suppressed so the watcher does not record it
/// twice, and the inserted clip is available immediately.
pub(crate) fn record_text_clip(app: &AppHandle, text: &str, source: &str) -> Result<Option<i64>> {
    let state = app.state::<AppState>();
    let content = ClipContent::Text(text.to_string());
    let hash = clipboard::write(&content)?;
    state.watcher.suppress_hash(hash);
    let new = NewClip {
        content,
        content_hash: hashing::of_str(text),
        source_app: Some(source.to_string()),
        search_text: search::normalize(text),
        preview: text.to_string(),
        html: None,
        rtf: None,
    };
    let id = match state.store.insert_clip(new)? {
        crate::store::InsertOutcome::Inserted(id) | crate::store::InsertOutcome::Duplicate(id) => {
            Some(id)
        }
    };
    notify_history_changed(app);
    sound::play(&state.store.settings(), sound::Outcome::Copied);
    Ok(id)
}

/// Minimises the window, lets the user drag a rectangle and stores it as an image
/// clip, exactly as if that area had been copied.
#[tauri::command]
pub fn capture_screen_region(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    start_capture(app, state, capture::capture_region)
}

/// Minimises the window, highlights the window under the cursor and stores the
/// clicked one as an image clip.
#[tauri::command]
pub fn capture_screen_window(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    start_capture(app, state, capture::capture_window)
}

/// Hides the window and stores every monitor as one image clip.
#[tauri::command]
pub fn capture_whole_screen(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    start_capture(app, state, capture::capture_screen)
}

/// Hides the window and captures the area the last screenshot covered.
#[tauri::command]
pub fn capture_previous_area(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    start_capture(app, state, capture::capture_previous)
}

/// Picks a window, scrolls it a page at a time and stores the stitched result.
#[tauri::command]
pub fn capture_scrolling_window(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    start_capture(app, state, capture::capture_scrolling)
}

/// Hides the window, lets the user frame a rectangle and stores the text found
/// inside it rather than the picture.
///
/// The region selector is the one every capture already uses, so the rectangle
/// behaves identically on all three platforms; only the recognition engine
/// differs, and that difference lives in [`ocr`].
#[tauri::command]
pub fn capture_text_region(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    let delay = state.store.settings().capture_delay_secs;
    let handle = app;
    std::thread::spawn(move || {
        let result = match capture::capture_region(&handle, delay) {
            Ok(Some(content)) => text_capture_payload(&handle, content),
            // Cancelling is a choice, so the UI stays quiet.
            Ok(None) => serde_json::json!({ "id": null }),
            Err(e) => serde_json::json!({ "id": null, "error": e.to_string() }),
        };
        let _ = handle.emit(EVENT_SCREENSHOT_CAPTURED, result);
    });
    Ok(())
}

/// Reads the letters out of a captured image and stores them as a text clip,
/// reporting the outcome the history window shows.
fn text_capture_payload(handle: &AppHandle, content: ClipContent) -> serde_json::Value {
    // Every region selector returns an image on every platform, so this is a
    // shape the capture module does not produce.
    let ClipContent::Image {
        width,
        height,
        rgba,
    } = content
    else {
        return serde_json::json!({
            "id": null,
            "error": "the capture did not produce an image to read",
        });
    };
    let recognised = match ocr::extract_text(&rgba, width, height) {
        Ok(text) => text,
        Err(e) => {
            log::warn!("could not read the text in the capture: {e}");
            return serde_json::json!({ "id": null, "error": e.to_string() });
        }
    };
    let Some(text) = text_clip_body(&recognised) else {
        return serde_json::json!({ "id": null, "error": "No text was found in that area." });
    };
    match record_text_clip(handle, &text, "Capture Text") {
        Ok(id) => serde_json::json!({ "id": id, "kind": "text" }),
        Err(e) => {
            log::warn!("could not store the captured text: {e}");
            serde_json::json!({ "id": null, "error": e.to_string() })
        }
    }
}

/// What a text capture stores: the recognised text with the ragged edges the
/// engine reports trimmed off.
///
/// `None` for a picture with no words in it, so an empty clip never lands in
/// history — recognition easily returns a newline or a stray space for a blank
/// area.
fn text_clip_body(recognised: &str) -> Option<String> {
    let trimmed = recognised.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Hides the window, lets the user frame a rectangle and reads the QR code in
/// it.
///
/// The code's payload becomes a text clip, which also puts it on the clipboard;
/// when it holds a link the payload is reported back so the window can open it.
#[tauri::command]
pub fn capture_qr_region(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    let delay = state.store.settings().capture_delay_secs;
    let handle = app;
    std::thread::spawn(move || {
        let result = match capture::capture_region(&handle, delay) {
            Ok(Some(content)) => qr_capture_payload(&handle, content),
            // Cancelling is a choice, so the UI stays quiet.
            Ok(None) => serde_json::json!({ "id": null }),
            Err(e) => serde_json::json!({ "id": null, "error": e.to_string() }),
        };
        let _ = handle.emit(EVENT_SCREENSHOT_CAPTURED, result);
    });
    Ok(())
}

/// Reads the code out of a captured region and stores its payload as a text clip.
fn qr_capture_payload(handle: &AppHandle, content: ClipContent) -> serde_json::Value {
    // Every region selector returns an image on every platform, so this is a
    // shape the capture module does not produce.
    let ClipContent::Image {
        width,
        height,
        rgba,
    } = content
    else {
        return serde_json::json!({
            "id": null,
            "error": "the capture did not produce an image to read",
        });
    };
    let Some(text) = crate::qr::decode_rgba(&rgba, width as usize, height as usize)
        .into_iter()
        .next()
    else {
        return serde_json::json!({ "id": null, "error": "No QR code was found in that area." });
    };
    let url = crate::qr::web_target(&text);
    match record_text_clip(handle, &text, "Capture QR Code") {
        Ok(id) => serde_json::json!({ "id": id, "kind": "text", "qr": true, "qrUrl": url }),
        Err(e) => {
            log::warn!("could not store the scanned code: {e}");
            serde_json::json!({ "id": null, "error": e.to_string() })
        }
    }
}

/// A QR code read out of a picture.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScannedCode {
    /// Exactly what the code holds.
    pub text: String,
    /// The address a browser can load, when the payload is one.
    pub url: Option<String>,
}

/// The QR codes in a stored picture, for the preview pane.
///
/// Nothing is cached: the pane shows one clip at a time, and falling back to
/// reading the picture keeps the schema — and therefore every stored clip — as it
/// was.
#[tauri::command]
pub fn clip_qr(state: State<'_, AppState>, id: i64) -> Result<Vec<ScannedCode>> {
    let Some(name) = state.store.image_file(id)? else {
        return Ok(Vec::new());
    };
    let Some(bytes) = state.store.media_bytes(&name)? else {
        return Ok(Vec::new());
    };
    Ok(crate::qr::decode_encoded(&bytes)
        .into_iter()
        .map(|text| ScannedCode {
            url: crate::qr::web_target(&text),
            text,
        })
        .collect())
}

/// Generates a QR code image from a text/link clip and files it as a new image clip.
///
/// Returns the created (or deduplicated existing) clip's ID so the frontend can
/// select it immediately in the list and properties pane.
#[tauri::command]
pub fn create_qr_code(app: AppHandle, state: State<'_, AppState>, id: i64) -> Result<i64> {
    let text = state
        .store
        .text_content(id)?
        .ok_or_else(|| AppError::msg("that clip has no text to encode as a QR code"))?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(AppError::msg("cannot create a QR code from empty text"));
    }
    let (width, height, rgba) =
        crate::qr::encode_rgba(trimmed).map_err(AppError::msg)?;
    let new_clip = build_new_clip(
        ClipContent::Image {
            width: width as u32,
            height: height as u32,
            rgba,
        },
        Some("QR Code".into()),
    );
    let clip_id = match state.store.insert_clip(new_clip)? {
        crate::store::InsertOutcome::Inserted(new_id)
        | crate::store::InsertOutcome::Duplicate(new_id) => new_id,
    };
    notify_history_changed(&app);
    Ok(clip_id)
}

/// The KeptCraft build the installer offer would download, so the UI can name
/// the version and its size before anything is fetched.
#[tauri::command]
pub async fn keptcraft_release() -> Result<crate::keptcraft::Release> {
    crate::keptcraft::latest().await
}

/// Downloads the newest KeptCraft, checks it against its published digest and
/// starts the installer.
#[tauri::command]
pub async fn install_keptcraft() -> Result<String> {
    crate::keptcraft::install().await
}

/// Where imported themes live.
///
/// Under the app data folder rather than the data folder, which is the one the
/// user can move: a theme is part of the app's appearance, not of the clips, and
/// moving the clips must not take the colours with it.
fn themes_dir(app: &AppHandle) -> Result<std::path::PathBuf> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::msg(format!("could not resolve the themes folder: {e}")))?;
    Ok(base.join("themes"))
}

/// Every palette the Appearance page offers: bundled first, then imported.
#[tauri::command]
pub fn themes_list(app: AppHandle) -> Result<Vec<crate::themes::ThemePreset>> {
    Ok(crate::themes::list(&themes_dir(&app)?))
}

/// Imports a theme from a `.zip` holding a `theme.json`, or from a bare `.json`.
#[tauri::command]
pub fn theme_import(
    app: AppHandle,
    path: String,
) -> Result<crate::themes::ThemeImport> {
    let (theme, replaced) = crate::themes::import(&themes_dir(&app)?, std::path::Path::new(&path))?;
    Ok(crate::themes::ThemeImport { theme, replaced })
}

/// Saves the palette built in the settings window as a theme of its own, under the
/// name the user typed.
///
/// A picture that is somebody's own — the working slot or another theme's copy — is
/// duplicated under this theme's name, because the slot is overwritten by the next
/// Choose image… and one theme's removal must not empty another's picture. A
/// bundled backdrop already has a stable name, so it is referenced as it stands.
#[tauri::command]
pub fn theme_save(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    colors: crate::settings::ThemeColors,
    capture_outline: Option<String>,
    background_image: Option<String>,
) -> Result<crate::themes::ThemePreset> {
    let dir = themes_dir(&app)?;
    let id = crate::themes::free_id(&dir, &name)?;
    let media = state.store.media_dir();
    let background = match background_image.filter(|name| crate::media::is_safe_name(name)) {
        Some(current) if !crate::backdrops::is_bundled(&current) => {
            let copy = format!("theme-backdrop-{id}.jpg");
            match std::fs::copy(media.join(&current), media.join(&copy)) {
                Ok(_) => Some(copy),
                Err(e) => {
                    // The theme is still worth saving; it just has no picture.
                    log::warn!("saving a theme without its picture: {e}");
                    None
                }
            }
        }
        other => other,
    };
    crate::themes::save_new(&dir, &id, &name, colors, capture_outline, background)
}

/// Deletes an imported or saved theme; bundled presets are refused.
#[tauri::command]
pub fn theme_remove(app: AppHandle, state: State<'_, AppState>, id: String) -> Result<()> {
    crate::themes::remove(&themes_dir(&app)?, &id)?;
    // A theme saved from the settings window owns the copy of the picture filed
    // under its id; the theme going means the picture goes. `id` has been checked
    // by `remove` above, so it cannot point anywhere else.
    let _ = std::fs::remove_file(
        state
            .store
            .media_dir()
            .join(format!("theme-backdrop-{id}.jpg")),
    );
    Ok(())
}

/// Fixed name of the picture painted behind the title bar and toolbar.
const THEME_BACKDROP: &str = "theme-background.jpg";
/// Longest edge of that picture, in pixels. Both rows together are a strip a few
/// dozen pixels tall, so anything larger is only ever downscaled by the webview.
const THEME_BACKDROP_MAX_EDGE: u32 = 2560;

/// Stores a picture for the two top rows, or clears it when `path` is empty.
///
/// The file is re-encoded into the media folder rather than linked where it sits,
/// so the backdrop survives the original being moved and is served over the
/// scheme the webview already trusts. Returns the stored name, empty once cleared.
#[tauri::command]
pub fn theme_background(state: State<'_, AppState>, path: String) -> Result<String> {
    let dir = state.store.media_dir().to_path_buf();
    let target = dir.join(THEME_BACKDROP);
    // Clearing and replacing share one path, so a replaced picture leaves nothing
    // behind under the old contents.
    let _ = std::fs::remove_file(&target);
    if path.trim().is_empty() {
        return Ok(String::new());
    }

    let bytes = std::fs::read(&path)
        .map_err(|e| AppError::msg(format!("could not read {path}: {e}")))?;
    let picture = image::load_from_memory(&bytes)
        .map_err(|e| AppError::msg(format!("that picture could not be read: {e}")))?;
    let picture = if picture.width().max(picture.height()) > THEME_BACKDROP_MAX_EDGE {
        picture.thumbnail(THEME_BACKDROP_MAX_EDGE, THEME_BACKDROP_MAX_EDGE)
    } else {
        picture
    };

    std::fs::create_dir_all(&dir)?;
    let file = std::fs::File::create(&target)?;
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(file, 82);
    encoder
        .encode_image(&picture)
        .map_err(|e| AppError::msg(format!("that picture could not be stored: {e}")))?;
    Ok(THEME_BACKDROP.to_string())
}

/// The privacy grants the capture and paste features need on macOS.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Permissions {
    /// True when the app is running on macOS, where the grants exist at all.
    pub macos: bool,
    /// Screen Recording: the screenshot tools and the colour picker.
    pub screen_recording: bool,
    /// Accessibility: auto-paste and the `::` popup's keystrokes.
    pub accessibility: bool,
}

impl Permissions {
    fn read() -> Self {
        #[cfg(target_os = "macos")]
        let (screen_recording, accessibility) = (
            crate::macos_permissions::screen_recording_granted(),
            crate::macos_permissions::accessibility_granted(),
        );
        // No other platform asks for one, so everything reads as granted and the
        // interface's permission block stays hidden.
        #[cfg(not(target_os = "macos"))]
        let (screen_recording, accessibility) = (true, true);
        Self {
            macos: cfg!(target_os = "macos"),
            screen_recording,
            accessibility,
        }
    }
}

/// Reports whether macOS has given Kept the screen and the keyboard.
#[tauri::command]
pub fn permissions() -> Permissions {
    Permissions::read()
}

/// Asks macOS for one grant and answers with the state afterwards.
///
/// Screen Recording raises the system prompt the first time; if it is still not
/// held (the prompt was already answered, or dismissed) the settings pane is
/// opened, because the switch is the only thing left. Accessibility has no
/// prompt at all, so opening its pane *is* the request.
#[tauri::command]
pub fn request_permission(grant: String) -> Result<Permissions> {
    #[cfg(target_os = "macos")]
    {
        use crate::macos_permissions::Pane;
        match grant.as_str() {
            "accessibility" => {
                if !crate::macos_permissions::request_accessibility() {
                    // The dialog only appears once: after a no, the switch is the
                    // only way in, so the pane comes up as well.
                    crate::macos_permissions::open_settings(Pane::Accessibility)?;
                }
            }
            "screenRecording" => {
                if !crate::macos_permissions::request_screen_recording() {
                    crate::macos_permissions::open_settings(Pane::ScreenRecording)?;
                }
            }
            other => {
                return Err(AppError::msg(format!(
                    "there is no permission called {other}"
                )));
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = grant;
    }
    Ok(Permissions::read())
}

/// The address videos are served from, where the `media:` scheme cannot play them.
///
/// WebKitGTK's media player has no source for a custom scheme, so on Linux the
/// backend publishes recordings over a loopback port and the interface swaps the
/// address it hands a `<video>` for this one. Windows plays them from the scheme
/// itself, so there is nothing to swap and the answer is `None`.
#[tauri::command]
pub fn video_base() -> Option<String> {
    #[cfg(not(windows))]
    let base = crate::media_server::base().map(str::to_string);
    #[cfg(windows)]
    let base = None;
    base
}

/// Starts the capture a global shortcut fired.
///
/// It calls the same commands the toolbar buttons do, so the keyboard path and
/// the button path cannot drift apart.
pub fn run_capture_shortcut(app: &AppHandle, action: crate::hotkey::CaptureAction) {
    let state = app.state::<AppState>();
    let started = match action {
        crate::hotkey::CaptureAction::Region => capture_screen_region(app.clone(), state),
        crate::hotkey::CaptureAction::Window => capture_screen_window(app.clone(), state),
        crate::hotkey::CaptureAction::Screen => capture_whole_screen(app.clone(), state),
        crate::hotkey::CaptureAction::Scrolling => capture_scrolling_window(app.clone(), state),
        crate::hotkey::CaptureAction::Color => pick_screen_color(app.clone(), state),
        crate::hotkey::CaptureAction::Ruler => {
            crate::ruler::open(app.clone(), state.store.settings())
        }
        crate::hotkey::CaptureAction::PreviousArea => {
            capture_previous_area(app.clone(), state)
        }
        crate::hotkey::CaptureAction::Text => capture_text_region(app.clone(), state),
    };
    if let Err(e) = started {
        log::warn!("could not start {} from its shortcut: {e}", action.label());
    }
}

/// Starts the recording a global shortcut fired.
///
/// Which mode a keyboard start uses is the one the toolbar last ran, so the key
/// and the button cannot disagree; a `fixed:WxH` mode places a frame of that size.
pub fn run_record_shortcut(app: &AppHandle, action: crate::hotkey::RecordAction) {
    let state = app.state::<AppState>();
    let started = match action {
        crate::hotkey::RecordAction::Start => {
            let mode = state.store.settings().record_mode;
            if let Some((width, height)) = fixed_mode(&mode) {
                record_fixed(app.clone(), state, width, height)
            } else {
                match mode.as_str() {
                    "window" => record_window(app.clone(), state),
                    "screen" => record_screen(app.clone(), state),
                    _ => record_region(app.clone(), state),
                }
            }
        }
        crate::hotkey::RecordAction::Stop => record_stop(app.clone()).map(|_| ()),
        crate::hotkey::RecordAction::Pause => {
            if state.recorder.status().phase == "paused" {
                record_resume(app.clone(), state)
            } else {
                record_pause(app.clone(), state)
            }
        }
    };
    if let Err(e) = started {
        log::warn!("could not run {}: {e}", action.label());
        let _ = app.emit(
            EVENT_RECORD_STATE,
            serde_json::json!({ "phase": "idle", "elapsedMs": 0, "error": e.to_string() }),
        );
    }
}

/// The size a stored `fixed:WxH` mode asks for, if that is what it is.
fn fixed_mode(mode: &str) -> Option<(i32, i32)> {
    let rest = mode.strip_prefix("fixed:")?;
    let (width, height) = rest.split_once('x')?;
    let width: i32 = width.trim().parse().ok()?;
    let height: i32 = height.trim().parse().ok()?;
    (width > 0 && height > 0).then_some((width, height))
}

/// Runs a capture off the IPC thread and reports the result through one event.
///
/// The overlay waits for the user, so the command cannot do the work itself; like
/// the colour picker it answers immediately and reports through the event.
fn start_capture(
    app: AppHandle,
    state: State<'_, AppState>,
    capture: fn(&AppHandle, u32) -> Result<Option<ClipContent>>,
) -> Result<()> {
    let store = Arc::clone(&state.store);
    // The delay is read here rather than inside the capture, so a change made while
    // one is being aimed cannot move the finish line.
    let delay = state.store.settings().capture_delay_secs;
    let handle = app;
    std::thread::spawn(move || {
        let result = match capture(&handle, delay) {
            Ok(Some(content)) => match store_image_clip(&handle, &store, content) {
                Ok((id, copied)) => serde_json::json!({ "id": id, "copied": copied }),
                Err(e) => {
                    log::warn!("could not store the screenshot: {e}");
                    serde_json::json!({ "id": null, "error": e.to_string() })
                }
            },
            // Cancelling is a choice, so the UI stays quiet.
            Ok(None) => serde_json::json!({ "id": null }),
            Err(e) => serde_json::json!({ "id": null, "error": e.to_string() }),
        };
        let _ = handle.emit(EVENT_SCREENSHOT_CAPTURED, result);
    });
    Ok(())
}

/// Stops a countdown that is already running; the screenshot it was counting down
/// to is dropped. Does nothing when no countdown is showing.
#[tauri::command]
pub fn cancel_capture_delay() {
    crate::countdown::cancel();
}

/// Inserts a captured image with the same preview, hash, media files, OCR and
/// history event a clipboard image gets.
fn store_image_clip(
    app: &AppHandle,
    store: &Arc<Store>,
    content: ClipContent,
) -> Result<(i64, bool)> {
    let new = build_new_clip(content, Some("Screenshot".into()));
    // A capture is expected to be pasteable straight away, the way the Snipping
    // Tool leaves its own on the clipboard. Without this the next paste puts back
    // whatever was copied before the screenshot. The hash is armed so the watcher
    // does not record the capture a second time.
    let copied = match clipboard::write(&new.content) {
        Ok(hash) => {
            app.state::<AppState>().watcher.suppress_hash(hash);
            true
        }
        Err(e) => {
            log::warn!("could not put the capture on the clipboard: {e}");
            false
        }
    };
    let (id, inserted) = match store.insert_clip(new)? {
        crate::store::InsertOutcome::Inserted(id) => (id, true),
        crate::store::InsertOutcome::Duplicate(id) => (id, false),
    };
    if inserted {
        clipboard::schedule_ocr(app, Arc::clone(store), id);
        clipboard::schedule_faces(app, Arc::clone(store), id);
    }
    // The same tick a copy makes, on every successful capture: a repeat of pixels
    // already in the history still counts as a capture, it just stored nothing new.
    sound::play(&store.settings(), sound::Outcome::Copied);
    let settings = store.settings();
    if settings.max_items > 0 && store.total() > settings.max_items as usize {
        let _ = store.prune();
    }
    notify_history_changed(app);
    Ok((id, copied))
}

/// Replaces the body of a text clip after the user edits it.
#[tauri::command]
pub fn set_clip_text(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    text: String,
) -> Result<()> {
    state.store.set_text(id, &text)?;
    notify_history_changed(&app);
    Ok(())
}

/// Marks or unmarks a clip as a secret from the properties pane.
#[tauri::command]
pub fn set_clip_secret(app: AppHandle, state: State<'_, AppState>, id: i64, secret: bool) -> Result<()> {
    state.store.set_secret(id, secret)?;
    notify_history_changed(&app);
    Ok(())
}

/// The vault's state: "none", "locked" or "unlocked".
///
/// The frontend asks on every load, because a restart always comes back locked and
/// the interface has to say so rather than showing empty secrets with no reason.
#[tauri::command]
pub fn vault_status(state: State<'_, AppState>) -> &'static str {
    state.store.vault_status()
}

/// Creates the vault and leaves it open.
///
/// Answers with how many clips were sealed on the way: anything marked secret
/// before the vault existed was plaintext, and is encrypted now.
#[tauri::command]
pub fn create_vault(
    app: AppHandle,
    state: State<'_, AppState>,
    passphrase: String,
) -> Result<usize> {
    let sealed = state.store.create_vault(&passphrase)?;
    if sealed > 0 {
        notify_history_changed(&app);
    }
    crate::tray::refresh(&app);
    Ok(sealed)
}

/// Opens the vault for this run, answering with how many clips it sealed.
#[tauri::command]
pub fn unlock_vault(
    app: AppHandle,
    state: State<'_, AppState>,
    passphrase: String,
) -> Result<usize> {
    let sealed = state.store.unlock_vault(&passphrase)?;
    if sealed > 0 {
        notify_history_changed(&app);
    }
    crate::tray::refresh(&app);
    Ok(sealed)
}

/// Drops the key from memory; sealed clips stay sealed until it is opened again.
///
/// Shared by the command and the tray menu, which offers "Lock vault" only while
/// the vault is open.
pub fn lock_vault_now(app: &AppHandle) -> Result<()> {
    app.state::<AppState>().store.lock_vault()?;
    // Every sealed clip now reads as empty, so the list has to be rebuilt.
    notify_history_changed(app);
    crate::tray::refresh(app);
    Ok(())
}

#[tauri::command]
pub fn lock_vault(app: AppHandle) -> Result<()> {
    lock_vault_now(&app)
}

/// Rewraps the data key under a new passphrase. The clips are not re-encrypted.
#[tauri::command]
pub fn change_vault_passphrase(
    app: AppHandle,
    state: State<'_, AppState>,
    current: String,
    next: String,
) -> Result<usize> {
    let sealed = state.store.change_vault_passphrase(&current, &next)?;
    if sealed > 0 {
        notify_history_changed(&app);
    }
    Ok(sealed)
}

/// Attaches or clears the user's note on a clip.
#[tauri::command]
pub fn set_clip_note(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    note: Option<String>,
) -> Result<Option<String>> {
    let applied = state.store.set_note(id, note.as_deref())?;
    notify_history_changed(&app);
    Ok(applied)
}

/// Stores text the user typed in the add-clip window.
///
/// The clipboard is deliberately untouched: this seeds the history from the
/// keyboard rather than copying, so the capture thread has nothing to suppress
/// and no second row appears.
///
/// `created` tells auto-save whether the text became a new row or matched one
/// that was already in the history. A match must not be edited afterwards, so
/// the add-clip window stops auto-saving into it.
/// Creates a clip from typed text, filing it in the permanent notes archive so
/// retention and bulk deletes leave it alone.
///
/// A clip whose text already exists is not moved into the notes archive: that row
/// belongs wherever it was captured.
#[tauri::command]
pub fn create_text_clip(
    app: AppHandle,
    state: State<'_, AppState>,
    text: String,
) -> Result<TypedClipOutcome> {
    let new = typed_text_clip(text)?;
    let (id, created) = match state.store.insert_clip(new)? {
        crate::store::InsertOutcome::Inserted(id) => (id, true),
        crate::store::InsertOutcome::Duplicate(id) => (id, false),
    };
    if created {
        if let Err(e) = state.store.add_clip_note(id) {
            log::warn!("could not file the new note in the notes archive: {e}");
        }
        notify_history_changed(&app);
    }
    Ok(TypedClipOutcome { id, created })
}

/// The permanent archive the Add Clip Note button writes into.
#[tauri::command]
pub fn clip_notes(state: State<'_, AppState>) -> Result<crate::models::Collection> {
    state.store.clip_notes()
}

/// Builds the `NewClip` for typed text, applying the capture path's preview and
/// search rules so a typed clip behaves like a copied one.
fn typed_text_clip(text: String) -> Result<NewClip> {
    if text.trim().is_empty() {
        return Err(AppError::msg("a new clip needs some text"));
    }
    Ok(build_new_clip(
        ClipContent::Text(text),
        Some("New clip".into()),
    ))
}

/// Searches GIPHY for the GIF utility; an empty query returns trending GIFs.
#[tauri::command]
pub async fn search_giphy(
    state: State<'_, AppState>,
    query: Option<String>,
    limit: Option<usize>,
) -> Result<Vec<GifResult>> {
    let key = state.store.settings().giphy_api_key;
    giphy::search(&key, &query.unwrap_or_default(), limit.unwrap_or(24)).await
}

/// Plays the feedback sound that matches a copy outcome.
fn copy_outcome<T>(state: &AppState, result: &Result<T>) {
    let outcome = if result.is_ok() {
        sound::Outcome::Copied
    } else {
        sound::Outcome::Failed
    };
    sound::play(&state.store.settings(), outcome);
}

/// Downloads a GIPHY GIF and puts the file (plus its URL) on the clipboard.
#[tauri::command]
pub async fn copy_gif(
    app: AppHandle,
    state: State<'_, AppState>,
    url: String,
    hide_window: Option<bool>,
) -> Result<()> {
    let result = copy_gif_inner(&app, &state, &url, hide_window).await;
    copy_outcome(&state, &result);
    result
}

async fn copy_gif_inner(
    app: &AppHandle,
    state: &AppState,
    url: &str,
    hide_window: Option<bool>,
) -> Result<()> {
    let bytes = giphy::download(url).await?;
    let path = giphy::cache_file(state.store.media_dir(), url, &bytes)?;
    let hash = clipboard::write_file_and_text(&path, url)?;
    let sequence = clipboard::sequence_number();
    // The watcher would otherwise record the file we just published as a clip.
    state.watcher.suppress_hash(hash);

    let should_hide = hide_window.unwrap_or(false);
    if should_hide {
        window::hide(app);
    }
    schedule_auto_clear(app, sequence, &state.store.settings(), should_hide);
    Ok(())
}

/// Imports a GIF or video chosen from disk into the utility's shelf.
///
/// The file is copied into the media folder under a content-addressed name so
/// the shelf entry survives the original being moved or deleted.
#[tauri::command]
pub fn import_custom_gif(state: State<'_, AppState>, path: String) -> Result<GifFavorite> {
    let source = Path::new(&path);
    let metadata = std::fs::metadata(source)
        .map_err(|e| AppError::msg(format!("could not read that file: {e}")))?;
    if metadata.len() > animated::MAX_VIDEO_BYTES as u64 {
        return Err(AppError::msg("that file is too large"));
    }
    let bytes = std::fs::read(source)
        .map_err(|e| AppError::msg(format!("could not read that file: {e}")))?;
    // The bytes decide the kind, not the extension: a file renamed to `.gif` is
    // stored under the name that matches its contents.
    let kind = if animated::is_gif(&bytes) {
        animated::MotionKind::Gif
    } else if animated::is_mp4(&bytes) {
        animated::MotionKind::Video
    } else {
        return Err(AppError::msg("that file is neither a GIF nor an MP4 video"));
    };

    let file = format!(
        "custom-{}.{}",
        hashing::of_motion(&bytes, kind),
        kind.extension()
    );
    let target = state.store.media_dir().join(&file);
    if !target.is_file() {
        std::fs::write(&target, &bytes)?;
    }
    let title = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if kind.is_video() {
                "Custom video".to_string()
            } else {
                "Custom GIF".to_string()
            }
        });
    Ok(GifFavorite {
        id: format!("local:{file}"),
        title,
        url: String::new(),
        preview_url: file,
        still_url: String::new(),
        clip_id: None,
    })
}

/// Puts an imported GIF or video file on the clipboard, preserving every frame.
#[tauri::command]
pub fn copy_custom_gif(
    app: AppHandle,
    state: State<'_, AppState>,
    file: String,
    hide_window: Option<bool>,
) -> Result<()> {
    let result = copy_custom_gif_inner(&app, &state, &file, hide_window);
    copy_outcome(&state, &result);
    result
}

fn copy_custom_gif_inner(
    app: &AppHandle,
    state: &AppState,
    file: &str,
    hide_window: Option<bool>,
) -> Result<()> {
    // `media::resolve` is the allowlist, so a manipulated shelf entry cannot
    // point at an arbitrary path.
    let path = media::resolve(state.store.media_dir(), file)
        .ok_or_else(|| AppError::NotFound(format!("media file `{file}`")))?;
    let hash = clipboard::write_files(&[path.to_string_lossy().into_owned()])?;
    let sequence = clipboard::sequence_number();
    state.watcher.suppress_hash(hash);
    let should_hide = hide_window.unwrap_or(true);
    if should_hide {
        window::hide(app);
    }
    schedule_auto_clear(app, sequence, &state.store.settings(), should_hide);
    Ok(())
}

/// Puts a stored clip back on the clipboard, then optionally pastes it.
#[tauri::command]
pub fn copy_clip(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    auto_paste: Option<bool>,
    hide_window: Option<bool>,
) -> Result<()> {
    let result = copy_clip_inner(&app, &state, id, auto_paste, hide_window);
    copy_outcome(&state, &result);
    result
}

fn copy_clip_inner(
    app: &AppHandle,
    state: &AppState,
    id: i64,
    auto_paste: Option<bool>,
    hide_window: Option<bool>,
) -> Result<()> {
    let sequence = publish_clip(app, state, id)?;
    finish_copy(app, state, sequence, auto_paste, hide_window);
    Ok(())
}

/// Hides the window, arms the auto-clear timer and optionally pastes.
///
/// This is the tail every copy shares, whatever the address came from: the clip
/// itself, one of its links, or a link with its tracking parameters removed.
fn finish_copy(
    app: &AppHandle,
    state: &AppState,
    sequence: u32,
    auto_paste: Option<bool>,
    hide_window: Option<bool>,
) {
    let settings = state.store.settings();
    // Copying from a hover button leaves the window up so the user can keep
    // browsing; only an activation (Enter, double click) dismisses it.
    let should_hide = hide_window.unwrap_or(true);
    let should_paste = should_hide && auto_paste.unwrap_or(settings.auto_paste);
    if should_hide {
        window::hide(app);
    }
    schedule_auto_clear(app, sequence, &settings, should_hide);

    if should_paste {
        match paste::target() {
            Some(target) => {
                let delay = u64::from(settings.paste_delay_ms);
                let reporter = app.clone();
                // Pasted from a worker thread: `SetForegroundWindow` needs our own
                // window to have finished hiding, and blocking the IPC thread here
                // would freeze the UI while it happens.
                std::thread::spawn(move || {
                    if let Err(e) = paste::restore_and_paste(target, delay) {
                        log::warn!("auto-paste failed: {e}");
                        report_paste_failure(&reporter, &e);
                    }
                });
            }
            None => log::debug!("no paste target recorded; leaving the clip on the clipboard"),
        }
    }
}

/// Copies one clip's text and records the reuse against that same row.
///
/// Deliberately not routed through `copy_text`: a derived form of an existing clip
/// is still that clip being used, so publishing it must not append a second entry
/// to the history.
fn publish_text_of_clip(
    app: &AppHandle,
    state: &AppState,
    id: i64,
    text: String,
    auto_paste: Option<bool>,
    hide_window: Option<bool>,
) -> Result<()> {
    let hash = clipboard::write(&ClipContent::Text(text))?;
    // The watcher polls on a timer; latch the write before the row is touched so
    // it cannot be captured as a fresh clip.
    state.watcher.suppress_hash(hash);
    let sequence = clipboard::sequence_number();
    state.watcher.skip_sequence(sequence);
    state.store.record_copy(id)?;
    let _ = app.emit(EVENT_HISTORY_CHANGED, ());
    finish_copy(app, state, sequence, auto_paste, hide_window);
    Ok(())
}

/// Puts a clip's link on the clipboard with its tracking parameters removed.
///
/// Answers the names it dropped so the interface can say what happened; an empty
/// list means the link was already clean.
#[tauri::command]
pub fn copy_clean_url(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    auto_paste: Option<bool>,
    hide_window: Option<bool>,
) -> Result<Vec<String>> {
    let result = (|| {
        let text = state
            .store
            .text_content(id)?
            .ok_or_else(|| AppError::msg("that clip is not text"))?;
        let (value, removed) = match crate::url_clean::clean(&text) {
            Some(cleaned) => (cleaned.url, cleaned.removed),
            None => (text, Vec::new()),
        };
        publish_text_of_clip(&app, &state, id, value, auto_paste, hide_window)?;
        Ok(removed)
    })();
    copy_outcome(&state, &result);
    result
}

/// Puts the link back on the clipboard exactly as it was copied, before its
/// tracking parameters were stripped.
#[tauri::command]
pub fn copy_uncleaned_url(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    auto_paste: Option<bool>,
    hide_window: Option<bool>,
) -> Result<()> {
    let result = (|| {
        let original = state
            .store
            .original_url(id)?
            .ok_or_else(|| AppError::msg("this link was not cleaned, so it has no original"))?;
        publish_text_of_clip(&app, &state, id, original, auto_paste, hide_window)
    })();
    copy_outcome(&state, &result);
    result
}

/// Writes a stored clip to the clipboard and records the reuse.
///
/// Every path that puts a clip on the clipboard goes through here, so the rich
/// text, GIF and video shapes stay the same whichever window asked: the history
/// overlay, the `::` popup and the paste stack.
///
/// Answers with the clipboard sequence number, which the auto-clear timer uses to
/// tell whether the payload is still ours.
fn publish_clip(app: &AppHandle, state: &AppState, id: i64) -> Result<u32> {
    let store = Arc::clone(&state.store);
    let settings = store.settings();
    let content = content_for(&store, id)?;
    // Styled copies are pasted back as they were copied; the plain text is always
    // on the clipboard too, so a rich-unaware target still gets something.
    let rich = if settings.paste_rich_text && content.kind() == ClipKind::Text {
        store.rich_text(id).unwrap_or_default()
    } else {
        Default::default()
    };

    // A clip with a recovered GIF or video is published as a file so media-aware
    // targets keep every frame; everything else keeps the normal clipboard shape.
    // This covers a pasted movie address too, which is now a movie clip.
    let motion_path = store.motion_path(id);
    // A picture keeps the same retrying clipboard session as everything else.
    let hash = match motion_path {
        // A movie that came from a link publishes that link as well: a file drop is
        // refused by plenty of targets, and without the text they pasted nothing.
        Some(path) if store.is_video_clip(id) => match &content {
            ClipContent::Text(link) if !link.trim().is_empty() => {
                clipboard::write_file_and_text(&path, link.trim())?
            }
            _ => clipboard::write_files(&[path.to_string_lossy().into_owned()])?,
        },
        Some(path) => clipboard::write_files(&[path.to_string_lossy().into_owned()])?,
        // A picture goes out as a bitmap *and* as PNG and HTML: browser-based
        // editors take the latter, everything native takes the former. The PNG is
        // the one already on disk, so copying a 4K screenshot does not re-encode it.
        None => match &content {
            ClipContent::Image { .. } => {
                let png = store
                    .image_file(id)
                    .ok()
                    .flatten()
                    .and_then(|name| store.media_bytes(&name).ok().flatten());
                // The file flavour pastes a real file into a folder, so it is
                // named the way "Save as…" would name it.
                let file_name = store.suggest_save_name(id, SaveFormat::Image).ok();
                clipboard::write_picture_content(&content, png.as_deref(), file_name.as_deref())?
            }
            _ => clipboard::write_flavoured(&content, rich.html.as_deref(), rich.rtf.as_deref())?,
        },
    };
    let sequence = clipboard::sequence_number();
    // Arm the latch *before* recording the copy: the watcher polls on a timer and
    // could otherwise observe our own write and reshuffle the list.
    state.watcher.suppress_hash(hash);
    state.watcher.skip_sequence(sequence);
    store.record_copy(id)?;
    let _ = app.emit(EVENT_HISTORY_CHANGED, ());
    Ok(sequence)
}

/// The rows the `::` popup shows for whatever has been typed into it.
///
/// One query serves both halves of the popup: with nothing typed it answers the
/// most recently used clips, which is what it opens on, and from two characters up
/// it answers a search. Emoji are added by the interface, where the emoji names
/// live; nothing here knows about them.
#[tauri::command]
pub fn quick_items(
    state: State<'_, AppState>,
    query: Option<String>,
    limit: Option<usize>,
) -> Vec<QuickItem> {
    let settings = state.store.settings();
    let limit = limit.unwrap_or(10).clamp(1, 20);
    let query = query.unwrap_or_default();
    let query = query.trim();
    // A single character matches too much to be a useful answer, so the recents
    // stay on screen until there are two.
    let searching = query.chars().count() >= 2;

    let filter = ClipFilter {
        recency_first: true,
        ..Default::default()
    };
    // More rows than asked for: the kinds switched off in Settings are dropped
    // after the fact, so asking for exactly `limit` could come back short.
    let page = state
        .store
        .list(&filter, if searching { query } else { "" }, limit * 4, 0);

    let mut items = Vec::new();
    for clip in page.items {
        // Text only, for now: the popup sits in the middle of a sentence, and a
        // picture has nowhere to go there.
        if clip.kind != ClipKind::Text || !settings.quick_paste_text {
            continue;
        }
        let secret = clip.secret_level.is_some();
        items.push(QuickItem {
            id: clip.id,
            kind: clip.kind,
            // A sealed clip's text is not readable while the vault is locked, and
            // showing its preview would leak the part the list stores in plain
            // text.
            label: if secret {
                "Secret clip".to_string()
            } else {
                clip.preview.clone()
            },
            detail: clip.source_app.clone(),
            secret,
        });
        if items.len() >= limit {
            break;
        }
    }
    items
}

/// Pastes the chosen clip into the window the popup was opened from.
///
/// The popup is closed *first*, and the work happens on its own thread: waiting on a
/// clipboard another process is holding takes a while, and none of that may leave
/// the menu sitting over the application it was pasting into. A failure is reported
/// by the failure sound and the log, because the window that could have shown it is
/// already gone.
#[tauri::command]
pub fn quick_commit_clip(app: AppHandle, id: i64) -> Result<()> {
    window::close_quick(&app);
    let handle = app.clone();
    std::thread::Builder::new()
        .name("quick-commit".into())
        .spawn(move || {
            let state = handle.state::<AppState>();
            let settings = state.store.settings();
            match publish_clip(&handle, &state, id) {
                Ok(sequence) => {
                    sound::play(&settings, sound::Outcome::Copied);
                    schedule_auto_clear(&handle, sequence, &settings, true);
                    quick_paste(&handle, &settings);
                }
                Err(e) => {
                    log::warn!("could not paste clip {id} from the quick popup: {e}");
                    sound::play(&settings, sound::Outcome::Failed);
                    let message = quick_paste_failure(&state, id, e);
                    report_paste_failure(&handle, &message);
                }
            }
        })
        .map_err(|e| AppError::msg(format!("could not start the paste: {e}")))?;
    Ok(())
}

/// Turns a failed quick paste into the message the popup shows.
///
/// A sealed clip under a locked vault fails with "no stored body", which says
/// nothing about the vault, so that one case is translated. Everything else keeps
/// the message the clipboard or the media folder produced — replacing them all
/// with "unlock the vault" only hid the real reason a picture would not paste.
fn quick_paste_failure(state: &AppState, id: i64, error: AppError) -> AppError {
    if state.store.vault_status() != "locked" {
        return error;
    }
    let sealed = state
        .store
        .detail(id)
        .map(|detail| detail.summary.secret_level.is_some() || detail.summary.media_locked)
        .unwrap_or(false);
    if sealed {
        AppError::msg("unlock the vault to paste a secret clip")
    } else {
        error
    }
}

/// Pastes literal text: what an emoji row commits.
///
/// It is not recorded as a clip — nothing was copied, the character was typed —
/// so the payload is written and the watcher told to ignore it.
#[tauri::command]
pub fn quick_commit_text(app: AppHandle, state: State<'_, AppState>, text: String) -> Result<()> {
    let settings = state.store.settings();
    let hash = clipboard::write(&ClipContent::Text(text))?;
    let sequence = clipboard::sequence_number();
    state.watcher.suppress_hash(hash);
    window::close_quick(&app);
    schedule_auto_clear(&app, sequence, &settings, true);
    sound::play(&settings, sound::Outcome::Copied);
    quick_paste(&app, &settings);
    Ok(())
}

#[tauri::command]
pub fn quick_close(app: AppHandle) {
    window::close_quick(&app);
}

/// Hands the clipboard to the window the popup was opened from.
///
/// The popup has the focus when this runs, so the handover waits for it to be gone.
/// Closing a webview is asynchronous, and activating the target while our window is
/// still on screen leaves a popup that is visible but no longer has the keyboard —
/// the menu that looked frozen and could not be dismissed.
fn quick_paste(app: &AppHandle, settings: &Settings) {
    let Some(target) = paste::target() else {
        // Nothing to paste into: the clip is on the clipboard, which is still
        // useful, so this is not an error.
        log::debug!("no paste target recorded for the quick popup");
        return;
    };
    let delay = u64::from(settings.paste_delay_ms).max(120);
    let reporter = app.clone();
    let sounds = settings.clone();
    std::thread::spawn(move || {
        if !wait_for_popup_to_close(&reporter) {
            // Taking the foreground now would leave the popup in front of the
            // paste, so the paste is abandoned and the failure is audible instead.
            log::warn!("the quick popup would not go away, so nothing was pasted");
            sound::play(&sounds, sound::Outcome::Failed);
            return;
        }
        if let Err(e) = paste::restore_and_paste(target, delay) {
            log::warn!("quick paste failed: {e}");
            sound::play(&sounds, sound::Outcome::Failed);
            report_paste_failure(&reporter, &e);
        }
    });
}

/// Waits for the `::` popup to leave the screen, asking a second time if the first
/// request was swallowed while its webview was still starting up.
fn wait_for_popup_to_close(app: &AppHandle) -> bool {
    for attempt in 0..2 {
        if attempt > 0 {
            window::close_quick(app);
        }
        for _ in 0..20 {
            if !window::quick_is_open(app) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    false
}

/// Empties the clipboard some time after a copy, when the user asked for it.
///
/// The sequence number captured at write time guards the timer: if anything else
/// has touched the clipboard since, the payload on it is no longer ours and
/// clearing it would destroy something the user copied.
fn schedule_auto_clear(app: &AppHandle, sequence: u32, settings: &Settings, hiding: bool) {
    if !settings.auto_clear_clipboard {
        return;
    }
    // A delay of zero means "as soon as the overlay goes away". Auto-paste still
    // has to land first, so the floor keeps the shortcut from racing the paste.
    let delay = if settings.auto_clear_delay_secs == 0 {
        if hiding {
            std::time::Duration::from_millis(1_500)
        } else {
            std::time::Duration::from_millis(300)
        }
    } else {
        std::time::Duration::from_secs(u64::from(settings.auto_clear_delay_secs))
    };

    let _ = app.emit(
        crate::clipboard::EVENT_CLIPBOARD_CLEAR_SCHEDULED,
        delay.as_millis() as u64,
    );
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        if clipboard::sequence_number() != sequence {
            log::debug!("clipboard changed since the copy; leaving it alone");
            return;
        }
        match clipboard::clear() {
            Ok(()) => log::info!("cleared the clipboard after {}ms", delay.as_millis()),
            Err(e) => log::warn!("could not clear the clipboard: {e}"),
        }
    });
}

// ---------------------------------------------------------------------------
// Paste stack
// ---------------------------------------------------------------------------

fn notify_stack_changed(app: &AppHandle) {
    if let Err(e) = app.emit(EVENT_STACK_CHANGED, ()) {
        log::warn!("could not emit the stack change event: {e}");
    }
}

#[tauri::command]
pub fn stack_list(state: State<'_, AppState>) -> Result<Vec<StackEntry>> {
    state.store.stack()
}

/// Queues clips; answers how many were added, which is fewer when the cap bites.
#[tauri::command]
pub fn stack_push(app: AppHandle, state: State<'_, AppState>, ids: Vec<i64>) -> Result<usize> {
    let added = state.store.stack_push(&ids)?;
    if added > 0 {
        notify_stack_changed(&app);
    }
    Ok(added)
}

/// Splits a text clip into one queue item per line.
#[tauri::command]
pub fn stack_split(app: AppHandle, state: State<'_, AppState>, id: i64) -> Result<SplitOutcome> {
    let detail = state.store.detail(id)?;
    if detail.summary.kind != ClipKind::Text {
        return Err(AppError::msg("only a text clip can be split into stack items"));
    }
    // The lines would be stored as plain text, which is the opposite of what
    // marking the clip secret asked for.
    if detail.summary.secret_level.is_some() {
        return Err(AppError::msg(
            "this clip is marked secret; splitting it would copy its lines in the open",
        ));
    }
    let text = detail
        .text
        .ok_or_else(|| AppError::msg("unlock the vault to split this clip"))?;
    let lines = crate::store::split_lines(&text);
    if lines.is_empty() {
        return Err(AppError::msg("no list items in that clip"));
    }
    let queued = state.store.stack_push_lines(&lines)?;
    if queued > 0 {
        notify_stack_changed(&app);
    }
    Ok(SplitOutcome {
        total: lines.len(),
        queued,
    })
}

#[tauri::command]
pub fn stack_remove(app: AppHandle, state: State<'_, AppState>, id: i64) -> Result<()> {
    state.store.stack_remove(id)?;
    notify_stack_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn stack_clear(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    state.store.stack_clear()?;
    notify_stack_changed(&app);
    Ok(())
}

/// Replaces the queue with a collection's clips, in the order the view lists them.
#[tauri::command]
pub fn stack_from_collection(
    app: AppHandle,
    state: State<'_, AppState>,
    collection_id: i64,
) -> Result<usize> {
    let queued = state.store.stack_replace_from_collection(collection_id)?;
    notify_stack_changed(&app);
    Ok(queued)
}

/// Images bigger than this only contribute their path: screenshots are often a
/// few megabytes each, and a full stack must not turn "copy all" into a stall.
const STACK_IMAGE_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Ceiling for the images embedded in one record, for the same reason. The bytes
/// are carried twice (base64 in HTML, hex in RTF), so this stays well below what
/// a clipboard session can hold.
const STACK_RICH_MAX_BYTES: usize = 16 * 1024 * 1024;

/// The one clipboard record "Copy all" publishes.
struct StackDocument {
    plain: String,
    html: String,
    rtf: String,
    outcome: StackCopyOutcome,
}

/// Copies every queued item into one clipboard record, keeping the queue.
///
/// Text arrives as plain text, HTML and RTF; images are embedded in the two rich
/// flavours so a target that understands either keeps them. X11 has no rich
/// clipboard in this app, so Linux pastes the text and the images' paths.
#[tauri::command]
pub fn stack_copy_all(app: AppHandle, state: State<'_, AppState>) -> Result<StackCopyOutcome> {
    let result = stack_copy_all_inner(&app, &state);
    copy_outcome(&state, &result);
    result
}

fn stack_copy_all_inner(app: &AppHandle, state: &AppState) -> Result<StackCopyOutcome> {
    let document = build_stack_document(&state.store)?;
    let rtf = (!document.rtf.is_empty()).then_some(document.rtf.as_str());
    let hash = clipboard::write_flavoured(
        &ClipContent::Text(document.plain.clone()),
        Some(&document.html),
        rtf,
    )?;
    // One line per press: if a paste ever arrives as text somewhere, this says
    // whether the rich flavours were published at all, and how big they were.
    log::info!(
        "copy all: {} item(s), {} image(s), {} skipped; published {} bytes of HTML and {} bytes of RTF{}",
        document.outcome.items,
        document.outcome.images,
        document.outcome.skipped,
        document.html.len(),
        document.rtf.len(),
        if rtf.is_none() {
            " (RTF dropped: it did not validate)"
        } else {
            ""
        }
    );
    // The record below is the history entry this write is meant to make.
    state.watcher.suppress_hash(hash);

    let mut new = build_new_clip(ClipContent::Text(document.plain), Some("Stacks".into()));
    new.html = Some(document.html);
    new.rtf = (!document.rtf.is_empty()).then_some(document.rtf);
    match state.store.insert_clip(new) {
        Ok(_) => notify_history_changed(app),
        Err(e) => log::warn!("could not record the copied stack: {e}"),
    }
    Ok(document.outcome)
}

/// How long the target is given to process one paste before the next one is
/// published. Any shorter and a slow editor receives the second item's clipboard
/// while still handling the first.
const STACK_PASTE_GAP_MS: u64 = 400;

/// Pastes every queued item, in order, and leaves the queue intact.
///
/// Each item goes on the clipboard in its own native shape — a picture as a
/// picture, text as text — so nothing depends on a target negotiating flavours
/// inside one combined payload. That is what makes it the dependable sibling of
/// "Copy all": Word loads one picture per paste instead of parsing images out of
/// someone else's document format.
#[tauri::command]
pub fn stack_paste_all(app: AppHandle, state: State<'_, AppState>) -> Result<StackCopyOutcome> {
    let result = stack_paste_all_inner(&app, &state);
    copy_outcome(&state, &result);
    result
}

fn stack_paste_all_inner(app: &AppHandle, state: &AppState) -> Result<StackCopyOutcome> {
    paste::capture_foreground_excluding(&own_windows(app));
    let Some(target) = paste::target() else {
        return Err(AppError::msg(
            "there is no window to paste into yet — click the window you want first",
        ));
    };
    let entries = state.store.stack()?;
    if entries.is_empty() {
        return Err(AppError::msg("there is nothing queued to paste"));
    }
    let settings = state.store.settings();
    let delay = u64::from(settings.paste_delay_ms);
    window::hide(app);

    let mut outcome = StackCopyOutcome::default();
    for entry in &entries {
        let is_image = entry
            .clip
            .as_ref()
            .is_some_and(|clip| clip.kind == ClipKind::Image);
        let published = match (entry.clip.as_ref(), entry.text.as_deref()) {
            (Some(clip), _) => match publish_clip(app, state, clip.id) {
                Ok(_) => true,
                Err(e) => {
                    log::warn!("a stack item could not be published: {e}");
                    false
                }
            },
            (None, Some(text)) => paste_literal_line_only(state, text),
            (None, None) => false,
        };
        if !published {
            outcome.skipped += 1;
            continue;
        }
        // The first paste waits the user's configured delay, since the window it
        // goes into may still be behind ours; the rest follow the target's own
        // pace.
        let pause = if outcome.items == 0 {
            delay
        } else {
            STACK_PASTE_GAP_MS
        };
        match paste::restore_and_paste(target, pause) {
            Ok(()) => {
                outcome.items += 1;
                if is_image {
                    outcome.images += 1;
                }
            }
            Err(e) => {
                // An item that never reached the target is not counted as pasted:
                // the panel's report has to describe what happened.
                log::warn!("paste all stopped after {} item(s): {e}", outcome.items);
                report_paste_failure(app, &e);
                break;
            }
        }
    }
    Ok(outcome)
}

/// Puts one queue line on the clipboard without pasting it, for "Paste all".
fn paste_literal_line_only(state: &AppState, text: &str) -> bool {
    match clipboard::write(&ClipContent::Text(text.to_string())) {
        Ok(hash) => {
            state.watcher.suppress_hash(hash);
            state.watcher.skip_sequence(clipboard::sequence_number());
            true
        }
        Err(e) => {
            log::warn!("a queue line could not be published: {e}");
            false
        }
    }
}

fn build_stack_document(store: &Store) -> Result<StackDocument> {
    let entries = store.stack()?;
    if entries.is_empty() {
        return Err(AppError::msg("there is nothing queued to copy"));
    }

    let mut plain: Vec<String> = Vec::new();
    let mut html = String::from("<meta charset=\"utf-8\">");
    let mut rtf = String::from(
        "{\\rtf1\\ansi\\ansicpg1252\\deff0{\\fonttbl{\\f0\\fnil\\fcharset0 Segoe UI;}}\\f0\\fs20\\uc1 ",
    );
    let mut outcome = StackCopyOutcome::default();
    let mut embedded = 0usize;

    for entry in &entries {
        let before = plain.len();
        if let Some(text) = entry.text.as_deref() {
            push_stack_text(&mut plain, &mut html, &mut rtf, text);
        } else if let Some(clip) = entry.clip.as_ref() {
            match clip.kind {
                ClipKind::Text => {
                    let detail = store.detail(clip.id)?;
                    let Some(text) = detail.text else {
                        return Err(AppError::msg(
                            "unlock the vault to copy this stack — one of its clips is sealed",
                        ));
                    };
                    push_stack_text(&mut plain, &mut html, &mut rtf, &text);
                }
                ClipKind::Image => {
                    if clip.media_locked {
                        return Err(AppError::msg(
                            "unlock the vault to copy this stack — one of its images is locked",
                        ));
                    }
                    let name = clip.image_file.as_deref();
                    let path = name.and_then(|name| media::resolve(store.media_dir(), name));
                    // A sealed image is ciphertext on disk, so the bytes come from
                    // the store: it decrypts when the vault is open and serves
                    // nothing when it is not.
                    let bytes = name
                        .and_then(|name| store.media_bytes(name).ok().flatten())
                        .filter(|bytes| {
                            !bytes.is_empty()
                                && bytes.len() as u64 <= STACK_IMAGE_MAX_BYTES
                                && embedded.saturating_add(bytes.len()) <= STACK_RICH_MAX_BYTES
                        });
                    match (path, bytes) {
                        (Some(path), Some(bytes)) => {
                            embedded += bytes.len();
                            let encoded =
                                base64::engine::general_purpose::STANDARD.encode(&bytes);
                            html.push_str(&format!(
                                "<p><img src=\"data:image/png;base64,{encoded}\" alt=\"Image\"></p>"
                            ));
                            push_rtf_image(&mut rtf, &bytes, clip.width, clip.height);
                            plain.push(path.to_string_lossy().into_owned());
                            outcome.images += 1;
                        }
                        (path, _) => {
                            // Too large or unreadable to carry inside the record.
                            // The path is still what the user queued, so it goes in
                            // as text rather than disappearing — and the HTML flavour
                            // points at the file itself, which a reader on this
                            // machine can still fetch to show the picture.
                            if let Some(path) = path {
                                if let Some(url) = file_url(&path) {
                                    html.push_str(&format!(
                                        "<p><img src=\"{url}\" alt=\"Image\"></p>"
                                    ));
                                }
                                plain.push(path.to_string_lossy().into_owned());
                            }
                            outcome.skipped += 1;
                        }
                    }
                }
                ClipKind::Files => {
                    let detail = store.detail(clip.id)?;
                    for path in &detail.file_paths {
                        push_stack_text(&mut plain, &mut html, &mut rtf, path);
                    }
                }
            }
        }
        if plain.len() > before {
            outcome.items += 1;
        }
    }

    if outcome.items == 0 {
        return Err(AppError::msg("there is nothing queued to copy"));
    }
    rtf.push('}');
    // A reader that cannot parse the RTF drops the flavour and pastes the next
    // one down, so an unreadable stream is worse than none: it hides the pictures
    // behind the plain text. Anything this build cannot vouch for is left out and
    // the HTML flavour carries the record instead.
    if !rtf_looks_well_formed(&rtf) {
        log::warn!("the stack's RTF did not validate, so it is published without it");
        rtf.clear();
    }
    Ok(StackDocument {
        plain: plain.join("\n"),
        html,
        rtf,
        outcome,
    })
}

/// A `file://` URL for a path on this machine, so HTML can point at the picture
/// instead of carrying a copy of it.
fn file_url(path: &std::path::Path) -> Option<String> {
    let text = path.to_string_lossy().replace('\\', "/");
    let mut url = String::from("file:///");
    for ch in text.chars() {
        match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' | '/' | ':' => url.push(ch),
            // Everything else has to survive being read as a URL — a space in a
            // custom data folder being the usual case.
            ch => {
                let mut buf = [0u8; 4];
                for byte in ch.encode_utf8(&mut buf).as_bytes() {
                    url.push_str(&format!("%{byte:02X}"));
                }
            }
        }
    }
    Some(url)
}

/// Whether a reader should be able to make sense of the RTF this app just built.
///
/// Three things break a whole document rather than one character: unbalanced
/// braces, and a control word whose value is outside the signed 16-bit range RTF
/// specifies — `\u` escapes and `\picwgoal` sizes are both written by hand here.
/// The writer is the only source of all three, so this is a check on our own
/// output rather than on anything a reader sent us.
fn rtf_looks_well_formed(rtf: &str) -> bool {
    let bytes = rtf.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            b'\\' => {
                i += 1;
                let Some(&next) = bytes.get(i) else {
                    return false;
                };
                if !next.is_ascii_alphabetic() {
                    // \\ \{ \} \' and the like: one escaped byte.
                    i += 1;
                    continue;
                }
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let word = &rtf[start..i];
                let mut negative = false;
                let mut value: i64 = 0;
                let mut digits = 0;
                while i < bytes.len() {
                    match bytes[i] {
                        b'-' if digits == 0 && !negative => negative = true,
                        b'0'..=b'9' => value = value * 10 + i64::from(bytes[i] - b'0'),
                        _ => break,
                    }
                    digits += 1;
                    i += 1;
                }
                // Every control word takes a signed 16-bit value, `\bin` aside:
                // its argument is a byte count rather than a parameter this app
                // ever writes.
                if digits > 0 && word != "bin" {
                    let signed = if negative { -value } else { value };
                    if !(-32768..=32767).contains(&signed) {
                        return false;
                    }
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    depth == 0
}

fn push_stack_text(plain: &mut Vec<String>, html: &mut String, rtf: &mut String, text: &str) {
    if text.is_empty() {
        return;
    }
    plain.push(text.to_string());
    html.push_str("<p>");
    html.push_str(&escape_html(text).replace('\n', "<br>"));
    html.push_str("</p>");
    rtf.push_str(&escape_rtf(text));
    rtf.push_str("\\par ");
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// RTF is a byte stream with a couple of metacharacters and an ASCII-safe way of
/// spelling everything else, so unicode never depends on the reader's code page.
fn escape_rtf(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\n' => out.push_str("\\par "),
            '\r' => {}
            '\t' => out.push_str("\\tab "),
            ch if ch.is_ascii_control() => {}
            ch if ch.is_ascii() => out.push(ch),
            ch => {
                let mut units = [0u16; 2];
                for unit in ch.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{}?", rtf_code_unit(*unit)));
                }
            }
        }
    }
    out
}

/// The number `\uN?` carries: a *signed* 16-bit value.
///
/// Spelling a UTF-16 unit above `0x7fff` as itself hands the reader a number it
/// cannot use, and Word answers an unusable escape by discarding the whole RTF
/// stream — which is how "Copy all" reached the document as the images' file
/// paths, the plain-text flavour, instead of the pictures.
fn rtf_code_unit(unit: u16) -> i32 {
    if unit > 0x7fff {
        i32::from(unit) - 0x1_0000
    } else {
        i32::from(unit)
    }
}

fn push_rtf_image(rtf: &mut String, bytes: &[u8], width: Option<i64>, height: Option<i64>) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    rtf.push_str("{\\pict\\pngblip");
    if let (Some(width), Some(height)) = (width, height)
        && width > 0
        && height > 0
    {
        // Every RTF control word carries a signed 16-bit value, so a goal above
        // 32767 twips — a screenshot wider than about 2184 px — has to be scaled
        // down. Written as-is, the reader rejects the picture, and Word rejects the
        // document with it.
        let native_w = width as f64 * 15.0;
        let native_h = height as f64 * 15.0;
        let scale = (RTF_MAX_CONTROL as f64 / native_w)
            .min(RTF_MAX_CONTROL as f64 / native_h)
            .min(1.0);
        let wgoal = ((native_w * scale).round() as i64).clamp(1, RTF_MAX_CONTROL);
        let hgoal = ((native_h * scale).round() as i64).clamp(1, RTF_MAX_CONTROL);
        rtf.push_str(&format!(
            "\\picw{}\\pich{}\\picwgoal{wgoal}\\pichgoal{hgoal}",
            width.min(RTF_MAX_CONTROL),
            height.min(RTF_MAX_CONTROL)
        ));
    }
    rtf.push(' ');
    for byte in bytes {
        rtf.push(HEX[(byte >> 4) as usize] as char);
        rtf.push(HEX[(byte & 0x0f) as usize] as char);
    }
    rtf.push_str("}\\par ");
}

/// Largest value an RTF control word can carry.
const RTF_MAX_CONTROL: i64 = 32767;

/// Pops the paste stack out into its own always-on-top window, so the queue can
/// sit beside the application it is pasting into.
#[tauri::command]
pub fn open_stack_window(app: AppHandle) -> Result<()> {
    window::show_stack_window(&app);
    Ok(())
}

/// Closes that window and hands the panel back to the main window.
#[tauri::command]
pub fn close_stack_window(app: AppHandle) -> Result<()> {
    window::close_stack_window(&app)
        .map_err(|e| AppError::msg(format!("could not close the stack window: {e}")))
}

/// Pastes the next queued item into whichever window had focus. Answers whether
/// there was anything to paste.
#[tauri::command]
pub fn stack_paste_next(app: AppHandle, state: State<'_, AppState>) -> Result<bool> {
    stack_paste_next_inner(&app, &state)
}

/// The global shortcut's entry point: an empty queue does nothing at all.
pub fn stack_paste_next_from_shortcut(app: &AppHandle) {
    let state = app.state::<AppState>();
    if let Err(e) = stack_paste_next_inner(app, &state) {
        log::warn!("could not paste the next stack item: {e}");
    }
}

fn stack_paste_next_inner(app: &AppHandle, state: &AppState) -> Result<bool> {
    // The shortcut fires while another application has the focus, so the window to
    // paste into is whatever is in front at that instant. Without this the paste
    // either went nowhere or landed in whichever window last summoned Kept —
    // while the item was still consumed.
    paste::capture_foreground_excluding(&own_windows(app));
    if paste::target().is_none() {
        return Err(AppError::msg(
            "there is no window to paste into yet — click the window you want first",
        ));
    }
    let Some((row, clip_id, text)) = state.store.stack_first()? else {
        return Ok(false);
    };
    match (clip_id, text) {
        // A queued clip pastes exactly as activating it does, which is what makes
        // a stack of screenshots and links behave the way the history does.
        (Some(clip_id), _) => copy_clip_inner(app, state, clip_id, Some(true), Some(true))?,
        (_, Some(text)) => paste_literal_line(app, state, &text)?,
        _ => return Ok(false),
    }
    // Only a paste that worked consumes the item: a refusal leaves the queue
    // exactly where it was, so the next press tries the same thing again.
    state.store.stack_remove(row)?;
    notify_stack_changed(app);
    Ok(true)
}

/// Puts a line split out of a text clip on the clipboard and pastes it.
///
/// It is deliberately not added to the history: it came out of a clip that is
/// already there, and a queue of twenty lines would otherwise bury everything.
fn paste_literal_line(app: &AppHandle, state: &AppState, text: &str) -> Result<()> {
    let hash = clipboard::write(&ClipContent::Text(text.to_string()))?;
    let sequence = clipboard::sequence_number();
    state.watcher.suppress_hash(hash);
    state.watcher.skip_sequence(sequence);
    let settings = state.store.settings();
    window::hide(app);
    schedule_auto_clear(app, sequence, &settings, true);
    if let Some(target) = paste::target() {
        let delay = u64::from(settings.paste_delay_ms);
        let reporter = app.clone();
        std::thread::spawn(move || {
            if let Err(e) = paste::restore_and_paste(target, delay) {
                log::warn!("auto-paste failed: {e}");
                report_paste_failure(&reporter, &e);
            }
        });
    }
    Ok(())
}

/// Handles of every window this app has open, so a paste never targets one.
#[cfg(windows)]
fn own_windows(app: &AppHandle) -> Vec<isize> {
    app.webview_windows()
        .values()
        .filter_map(|window| window.hwnd().ok())
        .map(|handle| handle.0 as isize)
        .collect()
}

/// X11 paste resolves its target by focus rather than by window handle, so there
/// are no handles to exclude here.
#[cfg(not(windows))]
fn own_windows(_app: &AppHandle) -> Vec<isize> {
    Vec::new()
}

/// Tells the window that a scheduled paste did not land.
fn report_paste_failure(app: &AppHandle, error: &AppError) {
    if let Err(e) = app.emit(EVENT_PASTE_FAILED, error.to_string()) {
        log::warn!("could not report the failed paste: {e}");
    }
}

/// Longest edge the colour extractor decodes. It samples a 160 px grid, so
/// anything above this would be decoded only to be skipped.
const PALETTE_IMAGE_EDGE: u32 = 320;

/// Longest edge the preview's eyedropper decodes. The preview draws an image at
/// most about this wide, so a pick matches what the user aimed at, and a 4K
/// screenshot is not held in memory to read one pixel from it.
const SAMPLE_IMAGE_EDGE: u32 = 1024;

/// An image clip's colour scheme, extracting and remembering it the first time it
/// is asked for.
///
/// Both the properties pane and the preview's colour row go through this, so the
/// stored copy means a clip is decoded once however often it is shown again.
async fn palette_of(state: &AppState, id: i64) -> Result<Vec<String>> {
    if let Some(stored) = state.store.palette(id)? {
        return Ok(stored);
    }
    let detail = state.store.detail(id)?;
    if detail.summary.kind != ClipKind::Image {
        return Err(AppError::msg(
            "color schemes are only available for image clips",
        ));
    }
    let name = detail
        .summary
        .image_file
        .ok_or_else(|| AppError::msg("this image has no stored file"))?;
    let dir = state.store.media_dir().to_path_buf();
    // Decoding is the expensive half; keep it off the webview's thread. The grid
    // the extractor samples is small, so a downscaled decode loses nothing.
    let decoded = tauri::async_runtime::spawn_blocking(move || {
        media::load_rgba_thumbnail(&dir, &name, PALETTE_IMAGE_EDGE)
    })
    .await
    .map_err(|e| AppError::msg(format!("color extraction failed: {e}")))??;
    let (width, height, rgba) = decoded;
    let colors = crate::palette::extract(&rgba, width, height);
    if !colors.is_empty() {
        state.store.set_palette(id, &colors)?;
    }
    Ok(colors)
}

/// The picture a page offers for itself, fetched on request.
///
/// This is the only place a copied link leaves the machine, so it runs when the
/// user asks for it (or when the setting that does it automatically is on).
#[tauri::command]
pub async fn load_link_preview(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
) -> Result<String> {
    let url = link_url(&state, id)?;
    let stored = preview::store_for(&state.store, id, &url).await?;
    notify_history_changed(&app);
    Ok(stored)
}

/// The address of a clip that is nothing but a link.
fn link_url(state: &AppState, id: i64) -> Result<String> {
    let text = state
        .store
        .text_content(id)?
        .ok_or_else(|| AppError::msg("that clip has no text to preview"))?;
    let trimmed = text.trim();
    if crate::color::classify(trimmed) != Some(crate::color::ContentKind::Url)
        || !crate::preview::is_fetchable(trimmed)
    {
        return Err(AppError::msg("only an https link can be previewed"));
    }
    Ok(trimmed.to_string())
}

/// Returns an image clip's colour scheme, reading it from the image the first
/// time the clip is opened.
#[tauri::command]
pub async fn ensure_color_scheme(
    state: State<'_, AppState>,
    id: i64,
) -> Result<Vec<String>> {
    palette_of(&state, id).await
}

/// A colour the preview's eyedropper picked, and the scheme it now belongs to.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PickedColor {
    pub hex: String,
    /// False when the scheme already held the colour and was left alone.
    pub added: bool,
    pub colors: Vec<String>,
}

/// Adds the colour under one point of an image to that clip's scheme.
///
/// The preview samples the image rather than the screen: the user is already
/// pointing at the picture, and the screen picker has to hide the window to show
/// the desktop. `x` and `y` run 0..=1 across the image, so the size the zoomed
/// preview happens to be drawn at never reaches the backend.
#[tauri::command]
pub async fn add_scheme_color(
    state: State<'_, AppState>,
    id: i64,
    x: f64,
    y: f64,
) -> Result<PickedColor> {
    // The extracted scheme is completed first: a stored scheme is never
    // recomputed, so a clip holding nothing but a hand-picked colour would never
    // gain the colours its image already has.
    palette_of(&state, id).await?;
    let name = state
        .store
        .detail(id)?
        .summary
        .image_file
        .ok_or_else(|| AppError::msg("this image has no stored file"))?;
    let dir = state.store.media_dir().to_path_buf();
    let decoded = tauri::async_runtime::spawn_blocking(move || {
        media::load_rgba_thumbnail(&dir, &name, SAMPLE_IMAGE_EDGE)
    })
    .await
    .map_err(|e| AppError::msg(format!("color sampling failed: {e}")))??;
    let (width, height, rgba) = decoded;
    let hex = crate::palette::sample(&rgba, width, height, x, y)
        .ok_or_else(|| AppError::msg("that spot has no color to pick"))?;
    let (colors, added) = state.store.add_palette_color(id, &hex)?;
    Ok(PickedColor { hex, added, colors })
}

/// Creates history entries from files dropped onto the window.
///
/// A single image becomes an image clip, a single small text file becomes a text
/// clip, and anything else becomes one file-list clip of every dropped path — the
/// same shape Explorer's copy produces.
#[tauri::command]
pub fn import_dropped_files(
    app: AppHandle,
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<usize> {
    let imported = import_paths(&state.store, &paths)?;
    notify_history_changed(&app);
    Ok(imported.iter().filter(|(_, created)| *created).count())
}

/// Drops straight onto the queue: the same import, then every resulting clip is
/// pushed — so a file dragged out of Explorer can be pasted without a detour
/// through the history list first.
#[tauri::command]
pub fn stack_drop_files(
    app: AppHandle,
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<StackDropOutcome> {
    let ids: Vec<i64> = import_paths(&state.store, &paths)?
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    state.store.stack_push(&ids)?;
    notify_history_changed(&app);
    notify_stack_changed(&app);
    Ok(StackDropOutcome {
        queued: ids.len(),
        total: state.store.stack()?.len(),
    })
}

/// Turns dropped paths into a clip, answering its id and whether it is new.
///
/// A file that is already in the history maps to the clip that is already there:
/// dragging the same screenshot twice queues it twice rather than doing nothing.
fn import_paths(store: &Store, paths: &[String]) -> Result<Vec<(i64, bool)>> {
    let paths: Vec<String> = paths
        .iter()
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty() && Path::new(path).exists())
        .collect();
    if paths.is_empty() {
        return Err(AppError::msg("nothing usable was dropped"));
    }

    let single_image = (paths.len() == 1)
        .then(|| read_image_file(Path::new(&paths[0])))
        .flatten();
    let single_text = (paths.len() == 1)
        .then(|| read_text_file(Path::new(&paths[0])))
        .flatten();

    let new = if let Some(content) = single_image {
        build_new_clip(content, Some("Dropped file".into()))
    } else if let Some(text) = single_text {
        build_new_clip(ClipContent::Text(text), Some("Dropped file".into()))
    } else {
        build_new_clip(ClipContent::Files(paths), Some("Dropped files".into()))
    };

    let settings = store.settings();
    if settings.max_items > 0 && store.total() >= settings.max_items as usize {
        let _ = store.prune();
    }
    let outcome = store.insert_clip(new)?;
    Ok(vec![match outcome {
        crate::store::InsertOutcome::Inserted(id) => (id, true),
        crate::store::InsertOutcome::Duplicate(id) => (id, false),
    }])
}

/// Builds a `NewClip` with the same preview, search mirror and hash rules capture
/// uses, so a dropped file behaves like a copied one.
fn build_new_clip(content: ClipContent, source_app: Option<String>) -> NewClip {
    let hash = crate::hashing::of_content(&content);
    let (preview, search_text) = match &content {
        ClipContent::Text(text) => {
            let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
            (
                collapsed.chars().take(320).collect::<String>(),
                search::normalize(text),
            )
        }
        ClipContent::Files(paths) => {
            let names: Vec<String> = paths
                .iter()
                .map(|path| {
                    path.rsplit(['\\', '/'])
                        .next()
                        .unwrap_or(path)
                        .to_string()
                })
                .collect();
            let preview = if names.len() == 1 {
                names[0].clone()
            } else {
                let shown: Vec<&str> = names.iter().take(4).map(String::as_str).collect();
                format!("{} files · {}", names.len(), shown.join(", "))
            };
            (preview, search::normalize(&paths.join(" ")))
        }
        ClipContent::Image { width, height, .. } => {
            (format!("Image {width} × {height}"), String::new())
        }
    };
    NewClip {
        content,
        content_hash: hash,
        source_app,
        search_text,
        preview,
        html: None,
        rtf: None,
    }
}

/// Decodes a dropped image file, or `None` when it is not an image.
fn read_image_file(path: &Path) -> Option<ClipContent> {
    const MAX_IMAGE_BYTES: u64 = 512 * 1024 * 1024;
    let metadata = std::fs::metadata(path).ok()?;
    if metadata.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let decoded = image::open(path).ok()?.to_rgba8();
    let (width, height) = decoded.dimensions();
    Some(ClipContent::Image {
        width,
        height,
        rgba: decoded.into_raw(),
    })
}

/// Reads a small UTF-8 text file, or `None` when it is binary or too large.
///
/// A vector picture is deliberately not text here even though it parses as UTF-8:
/// a dropped `.svg` used to become a text clip, so pasting it produced its markup
/// instead of the drawing. It lands as a file clip instead, which pastes the file
/// itself.
fn read_text_file(path: &Path) -> Option<String> {
    const MAX_TEXT_BYTES: u64 = 1024 * 1024;
    const NOT_TEXT: [&str; 2] = ["svg", "svgz"];
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if NOT_TEXT.contains(&extension.as_str()) {
        return None;
    }
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_TEXT_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.iter().any(|byte| *byte == 0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    (!text.trim().is_empty()).then_some(text)
}

/// Opens the settings page in its own decorated window.
#[tauri::command]
pub fn open_settings_window(app: AppHandle) {
    log::info!("opening the settings window");
    window::show_settings(&app);
}

/// Opens settings on one section, by its slug ("screen-recording").
#[tauri::command]
pub fn open_settings_section(app: AppHandle, section: String) {
    log::info!("opening the settings window on `{section}`");
    window::show_settings_at(&app, Some(&section));
}

/// Opens the small window used to type a new clip.
#[tauri::command]
pub fn open_add_clip_window(app: AppHandle, id: Option<i64>) {
    log::info!("opening the add-clip window (id={id:?})");
    window::show_add_clip(&app, id);
}

/// Opens the setup wizard in its own decorated window.
#[tauri::command]
pub fn open_wizard_window(app: AppHandle) {
    log::info!("opening the setup wizard window");
    window::show_wizard(&app);
}

/// Opens a clip in its own compact, always-on-top window.
///
/// Runs off the main thread: the first sticky of a session spawns the host
/// process and waits for it to register, and the main window must stay responsive.
#[tauri::command(async)]
pub fn open_sticky_clip_window(app: AppHandle, state: State<'_, AppState>, id: i64) -> Result<()> {
    if id <= 0 {
        return Err(AppError::msg("Clip id must be positive."));
    }
    let detail = state.store.detail(id)?;
    let size = window::sticky_clip_size(&detail);
    crate::sticky_bridge::open(&app, &state, id, &detail, size)
}

/// Copies the text recognised in an image instead of the image itself.
///
/// The recognised text also becomes a text clip of its own: copying it is a copy
/// like any other, so the text has to be in the history afterwards rather than
/// only on the clipboard.
#[tauri::command]
pub fn copy_ocr_text(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    hide_window: Option<bool>,
) -> Result<()> {
    let store = Arc::clone(&state.store);
    let text = store
        .ocr_text(id)?
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| AppError::msg("no text has been recognised in this image"))?;

    let content = ClipContent::Text(text);
    let hash = clipboard::write(&content)?;
    let sequence = clipboard::sequence_number();
    // Same latch as `copy_clip`: our own write must not be captured again.
    state.watcher.suppress_hash(hash);
    store.record_copy(id)?;
    let new = build_new_clip(content, Some("Text in image".into()));
    // The clipboard write already succeeded; a history that refuses the entry must
    // not turn a good copy into a reported failure.
    if let Err(e) = store.insert_clip(new) {
        log::warn!("could not record the text recognised in an image: {e}");
    }
    notify_history_changed(&app);
    let should_hide = hide_window.unwrap_or(true);
    if should_hide {
        window::hide(&app);
    }
    schedule_auto_clear(&app, sequence, &store.settings(), should_hide);
    Ok(())
}

/// Puts only a clip's video file on the clipboard, without the address it came
/// from. `copy_clip` publishes both at once; this is for targets that want just
/// the file.
#[tauri::command]
pub fn copy_video_file(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    hide_window: Option<bool>,
) -> Result<()> {
    let store = Arc::clone(&state.store);
    let path = store
        .video_path(id)
        .ok_or_else(|| AppError::msg("this clip has no stored video file"))?;
    let name = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default();
    if store.media_is_sealed(name) {
        return Err(AppError::msg(
            "this video is sealed in the vault, so it cannot be copied as a file",
        ));
    }
    let hash = clipboard::write_files(&[path.to_string_lossy().into_owned()])?;
    finish_media_copy(&app, &state, &store, id, hash, hide_window)
}

/// Puts the address a video was served from on the clipboard as plain text.
#[tauri::command]
pub fn copy_video_url(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    hide_window: Option<bool>,
) -> Result<()> {
    let store = Arc::clone(&state.store);
    let url = store
        .video_url(id)
        .ok_or_else(|| AppError::msg("the address this video came from was not recorded"))?;
    let hash = clipboard::write(&ClipContent::Text(url))?;
    finish_media_copy(&app, &state, &store, id, hash, hide_window)
}

/// Puts the file path a video is stored at on the clipboard as plain text.
#[tauri::command]
pub fn copy_video_path(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    hide_window: Option<bool>,
) -> Result<()> {
    let store = Arc::clone(&state.store);
    let path = store
        .video_path(id)
        .ok_or_else(|| AppError::msg("this clip has no stored video file"))?;
    let hash = clipboard::write(&ClipContent::Text(
        path.to_string_lossy().into_owned(),
    ))?;
    finish_media_copy(&app, &state, &store, id, hash, hide_window)
}

/// Puts a file clip's original paths on the clipboard as plain text.
///
/// One path is copied as it is; a list is copied one path per line, which is what
/// a terminal or a script can read back.
#[tauri::command]
pub fn copy_file_paths(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    hide_window: Option<bool>,
) -> Result<()> {
    let store = Arc::clone(&state.store);
    let paths = store.file_paths(id)?;
    if paths.is_empty() {
        return Err(AppError::msg("this clip has no stored paths"));
    }
    let hash = clipboard::write(&ClipContent::Text(paths.join("\n")))?;
    finish_media_copy(&app, &state, &store, id, hash, hide_window)
}

/// Puts an image clip's stored file path on the clipboard as plain text.
///
/// A dedicated command rather than a plain text copy, so asking for the path of a
/// clip does not file a second, duplicate clip in the history.
#[tauri::command]
pub fn copy_image_path(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    hide_window: Option<bool>,
) -> Result<()> {
    let store = Arc::clone(&state.store);
    let name = store
        .image_file(id)?
        .ok_or_else(|| AppError::msg("this clip has no stored image file"))?;
    let path = store.media_dir().join(&name);
    let hash = clipboard::write(&ClipContent::Text(
        path.to_string_lossy().into_owned(),
    ))?;
    finish_media_copy(&app, &state, &store, id, hash, hide_window)
}

/// Copies the still frame a video card shows rather than the video file.
///
/// The menu offers this because the frame is what the list already shows, and a
/// still is often all a chat target wants.
#[tauri::command]
pub fn copy_clip_thumbnail(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    hide_window: Option<bool>,
) -> Result<()> {
    let store = Arc::clone(&state.store);
    let detail = store.detail(id)?;
    let name = detail
        .summary
        .image_file
        .ok_or_else(|| AppError::msg("this clip has no still image to copy"))?;
    let (width, height, rgba) = media::load_rgba(store.media_dir(), &name)?;
    let hash = clipboard::write(&ClipContent::Image {
        width,
        height,
        rgba,
    })?;
    finish_media_copy(&app, &state, &store, id, hash, hide_window)
}

/// Opens the clip's own file in its folder with the file selected.
///
/// A video reveals the video rather than the still frame stored beside it, and a
/// file list reveals its first path (or the folder when that path is gone).
#[tauri::command]
pub fn reveal_save_location(state: State<'_, AppState>, id: i64) -> Result<()> {
    let path = match state.store.video_path(id) {
        Some(video) => video,
        None => state.store.reveal_path(id)?,
    };
    tauri_plugin_opener::reveal_item_in_dir(&path)
        .map_err(|e| AppError::msg(format!("could not show {}: {e}", path.display())))
}

/// The tail every "copy one part of this clip" command shares: latch the watcher
/// so our own write is not captured again, count the copy, tell the list, and
/// honour the auto-clear setting.
fn finish_media_copy(
    app: &AppHandle,
    state: &AppState,
    store: &Arc<Store>,
    id: i64,
    hash: String,
    hide_window: Option<bool>,
) -> Result<()> {
    let sequence = clipboard::sequence_number();
    state.watcher.suppress_hash(hash);
    state.watcher.skip_sequence(sequence);
    store.record_copy(id)?;
    notify_history_changed(app);
    let should_hide = hide_window.unwrap_or(true);
    if should_hide {
        window::hide(app);
    }
    schedule_auto_clear(app, sequence, &store.settings(), should_hide);
    Ok(())
}

/// Playing time of a clip's video, measured from the file the first time it is
/// asked for and remembered afterwards.
#[tauri::command]
pub fn clip_length(state: State<'_, AppState>, id: i64) -> Result<Option<i64>> {
    state.store.video_duration_ms(id)
}

/// Opens the recording toolbar: the modes, the audio source and the pointer switch.
#[tauri::command]
pub fn open_record_bar(app: AppHandle) -> Result<()> {
    window::show_record_bar(&app);
    Ok(())
}

/// What the toolbar needs to know before it can offer to record.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordToolchain {
    /// False when no encoder was found, which is what shows the install button.
    pub ready: bool,
    /// Where the encoder was found, for the settings page to show.
    pub path: Option<String>,
    /// DirectShow audio devices; a loopback one ("Stereo Mix") records the machine.
    pub devices: Vec<String>,
}

/// Finds the encoder and lists the audio devices it can capture.
#[tauri::command]
pub async fn record_toolchain(state: State<'_, AppState>) -> Result<RecordToolchain> {
    let settings = state.store.settings();
    tauri::async_runtime::spawn_blocking(move || match recorder::ffmpeg_path(&settings) {
        Some(path) => {
            let devices = recorder::audio_devices(&path);
            // Logged because "no devices in the dropdown" is otherwise a silent
            // disagreement between the machine and the recorder.
            log::info!(
                "screen recording will encode with {}; {} audio device(s) found",
                path.display(),
                devices.len()
            );
            RecordToolchain {
                ready: true,
                devices,
                path: Some(path.display().to_string()),
            }
        }
        None => {
            log::warn!("screen recording has no FFmpeg to encode with");
            RecordToolchain {
                ready: false,
                path: None,
                devices: Vec::new(),
            }
        }
    })
    .await
    .map_err(|e| AppError::msg(format!("could not inspect the encoder: {e}")))
}

/// Installs FFmpeg with winget, for a machine that has none.
#[tauri::command]
pub async fn install_ffmpeg() -> Result<String> {
    tauri::async_runtime::spawn_blocking(recorder::install_ffmpeg)
        .await
        .map_err(|e| AppError::msg(format!("the installer did not finish: {e}")))?
}

/// What the recording is doing right now; polled by the floating controls.
#[tauri::command]
pub fn record_status(state: State<'_, AppState>) -> recorder::RecordStatus {
    state.recorder.status()
}

/// Starts a recording of a region the user drags.
#[tauri::command]
pub fn record_region(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    start_recording(app, state, RecordMode::Region)
}

/// Starts a recording of the window the user clicks.
#[tauri::command]
pub fn record_window(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    start_recording(app, state, RecordMode::Window)
}

/// Starts a recording of every monitor at once.
#[tauri::command]
pub fn record_screen(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    start_recording(app, state, RecordMode::Screen)
}

/// Opens the placement frame for a recording of a fixed size.
#[tauri::command]
pub fn record_fixed(
    app: AppHandle,
    state: State<'_, AppState>,
    width: i32,
    height: i32,
) -> Result<()> {
    recording_ready(&state)?;
    if width < 64 || height < 64 {
        return Err(AppError::msg("that recording size is too small"));
    }
    // The recorder draws its blinking outline from a cached colour, normally
    // loaded by the picker this mode no longer opens.
    #[cfg(windows)]
    capture::load_outline(&app);
    window::show_record_area(&app, width, height);
    Ok(())
}

/// Starts the fixed-size recording once the frame has been placed.
///
/// The frontend sends the frame's rectangle in CSS pixels; the placement window's
/// physical origin and scale turn that into the screen rectangle the encoder reads.
#[tauri::command]
pub fn record_fixed_area(
    app: AppHandle,
    state: State<'_, AppState>,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> Result<()> {
    recording_ready(&state)?;
    if !(x.is_finite() && y.is_finite() && width.is_finite() && height.is_finite())
        || width < 16.0
        || height < 16.0
    {
        return Err(AppError::msg("the recording frame has no size"));
    }
    let window = app
        .get_webview_window(window::RECORD_AREA_LABEL)
        .ok_or_else(|| AppError::msg("the recording frame is no longer open"))?;
    let origin = window
        .outer_position()
        .map_err(|e| AppError::msg(format!("could not place the recording frame: {e}")))?;
    let scale = window.scale_factor().unwrap_or(1.0);
    let rect = frame_to_screen(origin.x, origin.y, scale, x, y, width, height);
    #[cfg(windows)]
    let rect = clamp_to_desktop(rect);
    let _ = window.close();
    start_recording(app, state, RecordMode::Rect(rect))
}

/// Turns the placement overlay's frame into a screen rectangle.
///
/// The overlay works in CSS pixels relative to its own window; the encoder wants
/// physical pixels of the desktop the window sits on.
fn frame_to_screen(
    origin_x: i32,
    origin_y: i32,
    scale: f64,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
) -> capture::Rect {
    let physical = |value: f64| (value * scale).round() as i32;
    capture::Rect::new(
        origin_x + physical(x),
        origin_y + physical(y),
        origin_x + physical(x + width),
        origin_y + physical(y + height),
    )
}

/// Pulls a recording rectangle back onto the desktop.
///
/// The frame can be dragged to the window's edge, and a frame wider than the
/// screen has nowhere to go, so the encoder is handed a rectangle it can read
/// rather than one whose far corner is off the desktop.
#[cfg(windows)]
fn clamp_to_desktop(mut rect: capture::Rect) -> capture::Rect {
    let bounds = capture::virtual_bounds();
    let width = (rect.right - rect.left).min(bounds.width()).max(1);
    let height = (rect.bottom - rect.top).min(bounds.height()).max(1);
    rect.left = rect.left.clamp(bounds.left, bounds.right - width);
    rect.top = rect.top.clamp(bounds.top, bounds.bottom - height);
    rect.right = rect.left + width;
    rect.bottom = rect.top + height;
    rect
}

/// Pauses the recording in progress; the encoder is closed at a segment boundary.
#[tauri::command]
pub fn record_pause(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    state.recorder.pause()?;
    emit_record_state(&app, &state);
    Ok(())
}

#[tauri::command]
pub fn record_resume(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    state.recorder.resume()?;
    emit_record_state(&app, &state);
    Ok(())
}

/// Ends the recording. The encoder takes a moment to close its file and the
/// finished MP4 has to be filed into the media folder, so the work happens on a
/// worker thread and the result arrives as [`EVENT_RECORD_FINISHED`].
#[tauri::command]
pub fn record_stop(app: AppHandle) -> Result<()> {
    if app.state::<AppState>().recorder.status().phase == "idle" {
        return Ok(());
    }
    std::thread::spawn(move || {
        let outcome = finish_recording(&app);
        let payload = match &outcome {
            Ok(Some(id)) => serde_json::json!({ "id": id }),
            Ok(None) => serde_json::json!({}),
            Err(e) => {
                log::warn!("could not finish the recording: {e}");
                serde_json::json!({ "error": e.to_string() })
            }
        };
        let _ = app.emit(EVENT_RECORD_FINISHED, payload);
    });
    Ok(())
}

/// Closes the session, turns its MP4 into a video clip and puts it on the
/// clipboard. Answers with the new clip's id, or `None` when nothing was recorded.
fn finish_recording(app: &AppHandle) -> Result<Option<i64>> {
    let state = app.state::<AppState>();
    let store = Arc::clone(&state.store);
    let settings = store.settings();
    let finished = state.recorder.stop()?;
    emit_record_state(app, &state);
    let Some(finished) = finished else {
        window::close_record_bar(app);
        return Ok(None);
    };
    let ffmpeg = recorder::ffmpeg_path(&settings)
        .ok_or_else(|| AppError::msg("FFmpeg vanished before the recording was saved"))?;

    let folder = finished.video.parent().unwrap_or(Path::new(".")).to_path_buf();
    let poster = folder.join("poster.png");
    recorder::poster(&ffmpeg, &finished.video, &poster)?;
    let (width, height, rgba) = media::load_rgba(&folder, "poster.png")?;
    let content = ClipContent::Image {
        width,
        height,
        rgba,
    };
    let new = build_new_clip(content, Some("Screen recording".into()));
    let id = match store.insert_clip(new)? {
        crate::store::InsertOutcome::Inserted(id) => id,
        crate::store::InsertOutcome::Duplicate(id) => id,
    };
    // The moving asset lives beside the still frame under the clip's id, which is
    // what makes this an ordinary video clip: player, badge, filters and the
    // right-click copy entries all follow from that.
    let target = store.media_dir().join(format!("{id}.mp4"));
    if let Err(e) = recorder::file_into_place(&finished.video, &target) {
        log::warn!("could not file the recording beside its clip: {e}");
        store.delete_many(&[id])?;
        return Err(AppError::msg(format!(
            "the recording could not be filed into the history: {e}"
        )));
    }
    store.refresh(id)?;
    finished.cleanup();

    // Filed first, then published: a failed clipboard write must not cost the user
    // the recording, which is sitting safely in the history by this point.
    if let Err(e) = copy_clip_inner(app, &state, id, Some(false), Some(false)) {
        log::warn!("could not put the recording on the clipboard: {e}");
    }
    sound::play(&settings, sound::Outcome::Copied);
    if settings.max_items > 0 && store.total() > settings.max_items as usize {
        let _ = store.prune();
    }
    notify_history_changed(app);
    window::close_record_bar(app);
    window::toggle(app);
    Ok(Some(id))
}

/// Runs the matching picker for `mode`, then hands the rectangle to the encoder.
fn start_recording(app: AppHandle, state: State<'_, AppState>, mode: RecordMode) -> Result<()> {
    recording_ready(&state)?;
    std::thread::spawn(move || {
        let chosen = match mode {
            RecordMode::Region => capture::choose_region(&app, None),
            RecordMode::Rect(rect) => Ok(Some(rect)),
            RecordMode::Window => capture::choose_window(&app),
            RecordMode::Screen => {
                // Nothing to choose: the whole desktop, with the app out of the way.
                window::hide(&app);
                Ok(Some(capture::desktop_bounds()))
            }
        };
        let rect = match chosen {
            Ok(Some(rect)) => rect,
            Ok(None) => {
                window::show(&app);
                return;
            }
            Err(e) => {
                window::show(&app);
                log::warn!("could not pick a recording area: {e}");
                let _ = app.emit(EVENT_RECORD_STATE, serde_json::json!({
                    "phase": "idle",
                    "elapsedMs": 0,
                    "error": e.to_string(),
                }));
                return;
            }
        };
        let state = app.state::<AppState>();
        match begin_recording(&app, &state, rect) {
            Ok(()) => {
                // The window stays down for the recording: the user asked for the
                // screen, and a clipboard history in the corner of it is noise.
                window::hide(&app);
                window::show_record_bar(&app);
            }
            Err(e) => {
                window::show(&app);
                log::warn!("could not start recording: {e}");
                let _ = app.emit(EVENT_RECORD_STATE, serde_json::json!({
                    "phase": "idle",
                    "elapsedMs": 0,
                    "error": e.to_string(),
                }));
            }
        }
    });
    Ok(())
}

fn begin_recording(app: &AppHandle, state: &AppState, rect: capture::Rect) -> Result<()> {
    let settings = state.store.settings();
    let ffmpeg = recorder::ffmpeg_path(&settings)
        .ok_or_else(|| AppError::msg("screen recording needs FFmpeg, which is not installed"))?;
    state.recorder.start(
        &ffmpeg,
        recorder::RecordRequest {
            rect,
            mouse: settings.record_mouse,
            audio: settings.record_audio_device.clone(),
            fps: settings.record_fps,
        },
    )?;
    // The click the summary asks for, played from the same switch as a copy.
    sound::play(&settings, sound::Outcome::Copied);
    emit_record_state(app, state);
    Ok(())
}

fn emit_record_state(app: &AppHandle, state: &AppState) {
    let _ = app.emit(EVENT_RECORD_STATE, state.recorder.status());
}

/// Confirms a recording can start: FFmpeg is present and nothing is recording yet.
///
/// Checked before any overlay opens: a missing encoder is a message, not a drag
/// the user completes only to be told it could not be recorded.
fn recording_ready(state: &AppState) -> Result<()> {
    let settings = state.store.settings();
    if recorder::ffmpeg_path(&settings).is_none() {
        return Err(AppError::msg(
            "screen recording needs FFmpeg, which was not found. Install it from Settings → Screen Recording.",
        ));
    }
    if state.recorder.status().phase != "idle" {
        return Err(AppError::msg("a recording is already running"));
    }
    Ok(())
}

/// Which picker a recording starts with.
#[derive(Debug, Clone, Copy)]
enum RecordMode {
    Region,
    Window,
    Screen,
    /// A rectangle already chosen by the placement overlay.
    Rect(capture::Rect),
}

/// Reconstructs the payload of a clip for writing back to the system clipboard.
fn content_for(store: &crate::store::Store, id: i64) -> Result<ClipContent> {
    let detail = store.detail(id)?;
    match detail.summary.kind {
        ClipKind::Text => {
            let text = detail
                .text
                .ok_or_else(|| AppError::msg("this text clip has no stored body"))?;
            Ok(ClipContent::Text(text))
        }
        ClipKind::Files => {
            if detail.file_paths.is_empty() {
                return Err(AppError::msg("this file clip has no stored paths"));
            }
            Ok(ClipContent::Files(detail.file_paths))
        }
        ClipKind::Image => {
            let name = detail
                .summary
                .image_file
                .ok_or_else(|| AppError::msg("this image clip has no stored file"))?;
            let (width, height, rgba) = media::load_rgba(store.media_dir(), &name)?;
            Ok(ClipContent::Image {
                width,
                height,
                rgba,
            })
        }
    }
}

/// Tells every window that the stored history changed.
///
/// Every mutating command must call this. Without it the list has no way to learn
/// that rows moved, so it only refreshes when the filter changes — which is
/// exactly the stale-after-delete and reverting-checkbox behaviour.
pub(crate) fn notify_history_changed_pub(app: &AppHandle) {
    notify_history_changed(app);
}

/// Launches the isolated video & animated GIF editor in a self-contained child process.
#[tauri::command]
pub fn open_media_editor(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    theme_vars: Vec<(String, String)>,
    background_hex: String,
) -> Result<()> {
    crate::media_editor_bridge::launch(&app, &state, id, theme_vars, background_hex)
}

fn notify_history_changed(app: &AppHandle) {
    if let Err(e) = app.emit(EVENT_HISTORY_CHANGED, ()) {
        log::warn!("could not emit the history change event: {e}");
    }
    crate::sticky_bridge::notify_history_changed();
}

#[tauri::command]
pub fn set_pinned(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    pinned: bool,
) -> Result<()> {
    state.store.set_pinned(id, pinned)?;
    notify_history_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn delete_clip(app: AppHandle, state: State<'_, AppState>, id: i64) -> Result<usize> {
    let removed = state.store.delete_many(&[id])?;
    notify_history_changed(&app);
    Ok(removed)
}

#[tauri::command]
pub fn delete_clips(app: AppHandle, state: State<'_, AppState>, ids: Vec<i64>) -> Result<usize> {
    let removed = state.store.delete_many(&ids)?;
    notify_history_changed(&app);
    Ok(removed)
}

#[tauri::command]
pub fn clear_history(
    app: AppHandle,
    state: State<'_, AppState>,
    keep_pinned: Option<bool>,
) -> Result<usize> {
    let removed = state.store.clear(keep_pinned.unwrap_or(true))?;
    notify_history_changed(&app);
    Ok(removed)
}

#[tauri::command]
pub fn prune_history(app: AppHandle, state: State<'_, AppState>) -> Result<usize> {
    let removed = state.store.prune()?;
    if removed > 0 {
        notify_history_changed(&app);
    }
    Ok(removed)
}

#[tauri::command]
pub fn list_collections(state: State<'_, AppState>) -> Result<Vec<Collection>> {
    state.store.collections()
}

#[tauri::command]
pub fn create_collection(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    color: Option<String>,
) -> Result<Collection> {
    let created = state.store.create_collection(&name, color)?;
    notify_history_changed(&app);
    Ok(created)
}

#[tauri::command]
pub fn rename_collection(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    name: String,
) -> Result<()> {
    state.store.rename_collection(id, &name)?;
    notify_history_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn delete_collection(app: AppHandle, state: State<'_, AppState>, id: i64) -> Result<()> {
    state.store.delete_collection(id)?;
    notify_history_changed(&app);
    Ok(())
}

/// Marks a collection as an archive, which hides its clips from the history views
/// and protects them from clear-history and retention.
#[tauri::command]
pub fn set_collection_archived(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    archived: bool,
) -> Result<()> {
    state.store.set_collection_archived(id, archived)?;
    notify_history_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn set_clip_collections(
    app: AppHandle,
    state: State<'_, AppState>,
    clip_id: i64,
    collection_ids: Vec<i64>,
) -> Result<Vec<i64>> {
    let applied = state.store.set_clip_collections(clip_id, &collection_ids)?;
    // The list carries `collectionIds`, so it has to be re-read for the checkbox
    // to stay ticked; without this it flips back as soon as React re-renders.
    notify_history_changed(&app);
    Ok(applied)
}

/// Files a clip into exactly one archive, or `None` to bring it back.
#[tauri::command]
pub fn set_clip_archive(
    app: AppHandle,
    state: State<'_, AppState>,
    clip_id: i64,
    archive_id: Option<i64>,
) -> Result<Vec<i64>> {
    let applied = state.store.set_clip_archive(clip_id, archive_id)?;
    notify_history_changed(&app);
    Ok(applied)
}

/// Files a clip into the hidden archive behind the GIF shelf, or releases it.
#[tauri::command]
pub fn set_clip_saved_gif(
    app: AppHandle,
    state: State<'_, AppState>,
    clip_id: i64,
    saved: bool,
) -> Result<Vec<i64>> {
    let applied = state.store.set_saved_gif(clip_id, saved)?;
    notify_history_changed(&app);
    Ok(applied)
}

#[tauri::command]
pub fn list_tags(state: State<'_, AppState>) -> Result<Vec<Tag>> {
    state.store.tags()
}

#[tauri::command]
pub fn set_clip_tags(
    app: AppHandle,
    state: State<'_, AppState>,
    clip_id: i64,
    tags: Vec<String>,
) -> Result<Vec<String>> {
    let applied = state.store.set_clip_tags(clip_id, &tags)?;
    notify_history_changed(&app);
    Ok(applied)
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state.store.settings()
}

#[tauri::command]
pub fn update_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    patch: serde_json::Value,
) -> Result<Settings> {
    let before = state.store.settings();
    let after = state.store.update_settings(&patch)?;

    if patch.get("maxItems").is_some()
        || patch.get("maxAgeDays").is_some()
        || patch.get("maxAgeHours").is_some()
        || patch.get("secretMaxAgeMins").is_some()
    {
        match state.store.prune() {
            Ok(removed) if removed > 0 => notify_history_changed(&app),
            Ok(_) => {}
            Err(e) => log::warn!("could not apply the updated retention settings: {e}"),
        }
    }

    // Print Screen belongs to the Snipping Tool until its per-user handler is
    // turned off, so the key has to be taken before the binding is registered —
    // and given back if the registration then fails. Turning the option off does
    // it in the other order: release the binding first, then the key.
    let taking_print_screen = after.print_screen_capture && !before.print_screen_capture;
    let giving_back_print_screen = before.print_screen_capture && !after.print_screen_capture;

    if taking_print_screen {
        match crate::printscreen::claim() {
            Ok(previous) => {
                // Recorded so turning the option off can restore exactly this.
                state
                    .store
                    .update_settings(&serde_json::json!({ "printScreenPrevious": previous }))?;
            }
            Err(e) => {
                if let Err(revert) = state
                    .store
                    .update_settings(&serde_json::json!({ "printScreenCapture": false }))
                {
                    log::error!("could not clear the Print Screen option: {revert}");
                }
                return Err(e);
            }
        }
    }

    if let Err(e) = save_shortcuts(&state.store, &before, &after, |previous, next| {
        crate::hotkey::apply(&app, previous, next)
    }) {
        if taking_print_screen {
            // The binding never took, so the key goes back where it was.
            if let Err(restore) = crate::printscreen::release(before.print_screen_previous) {
                log::error!("could not give Print Screen back: {restore}");
            }
        }
        return Err(e);
    }

    if giving_back_print_screen
        && let Err(e) = crate::printscreen::release(before.print_screen_previous)
    {
        log::warn!("could not give Print Screen back: {e}");
    }

    if after.launch_at_login != before.launch_at_login {
        apply_autostart(&app, after.launch_at_login);
    }

    if after.show_in_taskbar != before.show_in_taskbar {
        crate::window::set_taskbar_visibility(&app, after.show_in_taskbar);
    }

    if after.always_on_top != before.always_on_top {
        crate::window::set_always_on_top(&app, after.always_on_top);
    }

    // A new theme changes the colour the native window paints behind the page, so
    // the next window to open has no flash of the old one.
    if after.theme != before.theme {
        crate::window::apply_theme_background(&app);
    }

    // The settings window is a separate webview; without this the main window
    // would keep its old theme and layout until it was reopened.
    let _ = app.emit(EVENT_SETTINGS_CHANGED, &after);
    crate::sticky_bridge::notify_settings_changed(after.clone());

    // The `::` trigger follows the switch, the token and the deny-list, so it is
    // handed the settings that were just stored rather than the ones the hook was
    // built with. Cheap and idempotent when nothing it cares about changed.
    crate::autocomplete::apply(&app, &after);

    Ok(after)
}

fn apply_autostart(app: &AppHandle, enabled: bool) {
    let manager = app.autolaunch();
    let outcome = if enabled {
        manager.enable()
    } else {
        manager.disable()
    };
    if let Err(e) = outcome {
        log::warn!("could not update the launch-at-login setting: {e}");
    }
}

/// Rebinds the global shortcuts after a settings change.
///
/// Windows refuses an accelerator another application owns. That refusal is
/// reported to the caller rather than swallowed, and the combination that used to
/// work stays registered (`hotkey::apply` puts it back) and stays stored, so a
/// rejected candidate can never replace a working shortcut.
///
/// `rebind` is passed in so the rollback can be exercised without a window station.
fn save_shortcuts(
    store: &Store,
    before: &Settings,
    after: &Settings,
    rebind: impl FnOnce(&crate::hotkey::Bindings, &crate::hotkey::Bindings) -> Result<()>,
) -> Result<()> {
    let previous = crate::hotkey::Bindings::from_settings(before);
    let next = crate::hotkey::Bindings::from_settings(after);
    if previous == next {
        return Ok(());
    }

    if let Err(e) = rebind(&previous, &next) {
        if let Err(revert) = store.update_settings(&shortcut_patch(before)) {
            log::error!("could not restore the previous shortcut: {revert}");
        }
        return Err(e);
    }
    Ok(())
}

/// The stored shortcut fields, for putting them back after a rejection.
fn shortcut_patch(settings: &Settings) -> serde_json::Value {
    serde_json::json!({
        "hotkey": settings.hotkey,
        "pauseHotkey": settings.pause_hotkey,
        "captureRegionHotkey": settings.capture_region_hotkey,
        "captureWindowHotkey": settings.capture_window_hotkey,
        "captureScreenHotkey": settings.capture_screen_hotkey,
        "captureScrollingHotkey": settings.capture_scrolling_hotkey,
        "captureTextHotkey": settings.capture_text_hotkey,
        "capturePreviousHotkey": settings.capture_previous_hotkey,
        "pickColorHotkey": settings.pick_color_hotkey,
        "rulerHotkey": settings.ruler_hotkey,
        "newClipHotkey": settings.new_clip_hotkey,
        "recordHotkey": settings.record_hotkey,
        "recordStopHotkey": settings.record_stop_hotkey,
        "recordPauseHotkey": settings.record_pause_hotkey,
        "stackPasteHotkey": settings.stack_paste_hotkey,
        "printScreenCapture": settings.print_screen_capture,
        "printScreenPrevious": settings.print_screen_previous,
    })
}

/// Validates a candidate hotkey without persisting it, so the settings UI can
/// report a conflict while the user is still typing.
#[tauri::command]
pub fn validate_hotkey(hotkey: String) -> Result<String> {
    hotkey
        .parse::<tauri_plugin_global_shortcut::Shortcut>()
        .map(|shortcut| shortcut.to_string())
        .map_err(|e| AppError::msg(format!("`{hotkey}` is not a valid shortcut: {e}")))
}

#[tauri::command]
pub fn hide_window(app: AppHandle) {
    window::hide(&app);
}

#[tauri::command]
pub fn toggle_window(app: AppHandle) {
    paste::capture_foreground(window::own_window_handle(&app));
    window::toggle(&app);
}

/// Opens Windows Explorer with the clip's file selected (or its folder).
#[tauri::command]
pub fn reveal_clip(state: State<'_, AppState>, id: i64) -> Result<()> {
    let path = state.store.reveal_path(id)?;
    tauri_plugin_opener::reveal_item_in_dir(&path)
        .map_err(|e| AppError::msg(format!("could not show {}: {e}", path.display())))
}

/// Finds an installed KeptCraft and answers with the image editor command line
/// that points Kept's Edit buttons at it; `None` when it is not installed.
#[tauri::command]
pub fn detect_keptcraft() -> Option<String> {
    crate::editor::detect_keptcraft().map(|exe| crate::editor::keptcraft_command(&exe))
}

/// Opens an image clip in the external editor chosen in Settings.
#[tauri::command]
pub fn edit_clip(app: AppHandle, state: State<'_, AppState>, id: i64) -> Result<()> {
    let editor = state.store.settings().image_editor;
    if editor.trim().is_empty() {
        return Err(AppError::msg(
            "choose an image editor in Settings to use this button",
        ));
    }
    let path = state.store.image_file_to_edit(id)?;
    let mut command = crate::editor::command_for(&editor, &path)?;
    let program = crate::editor::program_of(&editor)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| editor.clone());
    // What the file looks like before the editor touches it, so a session that
    // changed nothing does not cost a re-encode.
    let before = crate::media::FileStamp::of(&path);
    // Editors that export their own file never touch `path`; their output folder is
    // where the edit has to be found.
    let export = crate::editor::export_dir(&editor);
    // Detached on purpose: the editor outlives this call, and Kept has no
    // reason to wait for it to close.
    let mut child = command
        .spawn()
        .map_err(|e| AppError::msg(format!("could not launch {program}: {e}")))?;

    // Editors are GUI programs, so a rejected command line dies with its complaint
    // on a console nobody sees — exactly the "nothing happened" a wrong flag
    // produces. A quick non-zero exit is the only evidence available, so report it
    // instead of leaving the button looking broken.
    std::thread::sleep(std::time::Duration::from_millis(500));
    if let Ok(Some(status)) = child.try_wait() {
        if !status.success() {
            return Err(AppError::msg(format!(
                "{program} stopped straight away ({status}); check the arguments after the program in Settings"
            )));
        }
        // Exited cleanly already: either it handed the file to a copy that was
        // already running, or it is a launcher of some kind. Neither tells us when
        // the save happens, so the file itself has to.
        watch_file(app, id, path, before, export, None);
    } else {
        watch_file(app, id, path, before, export, Some(child));
    }
    Ok(())
}

/// How long to keep checking a file for a save when no process is holding the
/// editor open. Long enough for any single edit, short enough to stop eventually.
const WATCH_FOR_SAVE: std::time::Duration = std::time::Duration::from_secs(30 * 60);
/// Interval between checks while a running editor is the only thing left to watch
/// for, and while a save that was just seen is settling.
const LIVE_WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);
/// Interval between checks when nothing is changing yet: a live editor that has not
/// saved, or one that took the file and exited at once. A `stat` a second is
/// nothing, and it is what keeps a save from waiting on the poll to be noticed.
const WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);
/// How many identical readings in a row mean the editor has finished writing.
const SETTLED_READINGS: u8 = 2;

/// Follows the file an editor was handed, so one completed save produces one
/// rebuild.
///
/// A stamp that just changed may still be growing — editors write in chunks — so a
/// change only counts once the same stamp has been read `SETTLED_READINGS` times in
/// a row. `baseline` is the state the clip was last rebuilt from, which is what
/// keeps a settled save from rebuilding twice: the readings that confirm it all
/// compare equal to it afterwards.
#[derive(Debug)]
struct SaveWatch {
    baseline: Option<crate::media::FileStamp>,
    current: Option<crate::media::FileStamp>,
    settled: u8,
}

impl SaveWatch {
    fn new(before: Option<crate::media::FileStamp>) -> Self {
        Self {
            baseline: before,
            current: before,
            settled: 0,
        }
    }

    /// Feeds one reading in, returning the stamp the clip was last rebuilt from
    /// when the file has settled on content the clip does not have yet.
    fn settled_change(
        &mut self,
        stamp: Option<crate::media::FileStamp>,
    ) -> Option<Option<crate::media::FileStamp>> {
        if stamp == self.current {
            self.settled = self.settled.saturating_add(1);
        } else {
            self.current = stamp;
            // This reading is the first of the pair that confirms the change.
            self.settled = 1;
        }
        if self.settled < SETTLED_READINGS || self.current == self.baseline {
            return None;
        }
        let previous = self.baseline;
        self.baseline = self.current;
        // The confirmed reading is spent: the next change starts a fresh pair.
        self.settled = SETTLED_READINGS;
        Some(previous)
    }

    /// Whether a save is still settling, which is when checks are worth making.
    fn pending(&self) -> bool {
        self.current != self.baseline
    }

    /// Whether the newest reading has been confirmed, so nothing more is coming.
    fn quiet(&self) -> bool {
        self.settled >= SETTLED_READINGS
    }
}

/// How long without a new export ends that watch.
///
/// The editor's window can stay open indefinitely, and an editor's save folder can
/// be the media folder itself; watching it for ever would adopt the next screenshot
/// taken into it as an edit of this clip.
const EXPORT_QUIET_AFTER: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// Image formats the store can read back, so the only ones worth adopting.
const EXPORT_EXTENSIONS: [&str; 3] = ["png", "jpg", "jpeg"];

/// The names in `dir` right now, which are what the editor has not written yet.
fn listing(dir: &Path) -> std::collections::HashSet<std::ffi::OsString> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name())
        .collect()
}

/// The newest image in `dir` that was not there when the watch began.
fn newest_export(
    dir: &Path,
    known: &std::collections::HashSet<std::ffi::OsString>,
) -> Option<(std::path::PathBuf, crate::media::FileStamp)> {
    let mut newest: Option<(std::path::PathBuf, crate::media::FileStamp)> = None;
    for entry in std::fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        // A name that was already there is not this edit, and one the store wrote
        // itself would rebuild the clip from its own previous output.
        let managed = name
            .to_str()
            .is_some_and(crate::media::is_managed_name);
        if known.contains(&name) || managed {
            continue;
        }
        let path = entry.path();
        let readable = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                EXPORT_EXTENSIONS
                    .iter()
                    .any(|known| ext.eq_ignore_ascii_case(known))
            });
        if !readable {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let stamp = crate::media::FileStamp {
            len: meta.len(),
            modified: meta.modified().ok(),
        };
        let Some(modified) = stamp.modified else {
            continue;
        };
        if newest
            .as_ref()
            .and_then(|(_, seen)| seen.modified)
            .is_none_or(|seen| seen <= modified)
        {
            newest = Some((path, stamp));
        }
    }
    newest
}

/// Watches the folder an export-only editor writes its results into.
///
/// The editor names those files itself, so the result is the newest image that
/// appears after the watch begins — the names already in the folder are recorded on
/// the first look and never taken for an edit. A file is only taken once a second look
/// agrees it has stopped changing, and each one is taken once, so saving twice adopts
/// the second save rather than repeating the first. The folder is listed on every
/// check: a directory's own timestamp is not reliably updated when a file lands in
/// it, and a media folder of a few hundred files lists in a few milliseconds.
struct ExportWatch {
    dir: std::path::PathBuf,
    /// Names present when the watch started.
    known: std::collections::HashSet<std::ffi::OsString>,
    started: bool,
    /// When the folder last offered something new, so a stale watch can stop.
    last_seen: std::time::Instant,
    candidate: Option<(std::path::PathBuf, crate::media::FileStamp)>,
    adopted: Option<(std::path::PathBuf, crate::media::FileStamp)>,
}

impl ExportWatch {
    fn new(dir: std::path::PathBuf) -> Self {
        Self {
            dir,
            known: std::collections::HashSet::new(),
            started: false,
            last_seen: std::time::Instant::now(),
            candidate: None,
            adopted: None,
        }
    }

    /// The file the editor has finished writing, if any.
    fn settled(&mut self) -> Option<std::path::PathBuf> {
        if !self.started {
            // The first look only records what is already there.
            self.started = true;
            self.known = listing(&self.dir);
            return None;
        }

        let newest = newest_export(&self.dir, &self.known);
        if newest != self.candidate {
            self.last_seen = std::time::Instant::now();
            self.candidate = newest;
            // The listing that found a file is not yet proof it is complete.
            return None;
        }

        let (path, stamp) = self.candidate.clone()?;
        if crate::media::FileStamp::of(&path) != Some(stamp) {
            return None;
        }
        if self.adopted.as_ref() == Some(&(path.clone(), stamp)) {
            return None;
        }
        self.adopted = Some((path.clone(), stamp));
        Some(path)
    }

    /// How long the folder has been quiet, for ending a watch nobody is saving to.
    fn idle_for(&self) -> std::time::Duration {
        self.last_seen.elapsed()
    }
}

/// Rebuilds the clip's image files whenever the editor saves over them.
///
/// The editor's window usually outlives the save — Paint stays open until the user
/// closes it — so the file is watched beside the process, and a save is picked up
/// as it lands instead of only when the editor quits. An editor that hands the file
/// to a copy already running exits at once, and then the file is all there is to
/// watch, until `WATCH_FOR_SAVE` gives up on it.
///
/// An editor that exports its own file instead of saving over the one it opened
/// never touches `path` at all, so `export` names the folder it writes into and the
/// newest image there is adopted as the edit.
///
/// A change is only acted on once the stamp has read the same twice in a row, so a
/// half-written PNG is never decoded.
fn watch_file(
    app: AppHandle,
    id: i64,
    path: std::path::PathBuf,
    before: Option<crate::media::FileStamp>,
    export: Option<std::path::PathBuf>,
    mut child: Option<std::process::Child>,
) {
    let spawned = std::thread::Builder::new()
        .name("editor-watch".into())
        .spawn(move || {
            let deadline = std::time::Instant::now() + WATCH_FOR_SAVE;
            // With no process to wait on, the deadline is the only ending.
            let handoff = child.is_none();
            let mut watch = SaveWatch::new(before);
            let mut exports = export.map(ExportWatch::new);
            let mut running = !handoff;
            let mut rebuilt = false;

            loop {
                // Brisk while a save is settling, patient at all other times.
                std::thread::sleep(if watch.pending() { LIVE_WATCH_INTERVAL } else { WATCH_INTERVAL });

                if running {
                    running = matches!(
                        child.as_mut().map(std::process::Child::try_wait),
                        Some(Ok(None))
                    );
                }

                let stamp = crate::media::FileStamp::of(&path);
                if let Some(previous) = watch.settled_change(stamp) {
                    // A missing file is the editor between a delete and a rewrite.
                    if stamp.is_some() {
                        let state = app.state::<AppState>();
                        match state.store.refresh_image_files(id, &path, previous) {
                            Ok(true) => {
                                log::info!("clip {id} changed on disk; rebuilt its image files");
                                rebuilt = true;
                                let _ = app.emit(EVENT_HISTORY_CHANGED, ());
                            }
                            Ok(false) => {}
                            Err(e) => {
                                log::warn!("could not rebuild the image files for clip {id}: {e}")
                            }
                        }
                    }
                }

                // A folder that has gone quiet stops being watched: the editor may
                // still be open, but nothing it writes now belongs to this edit.
                if exports
                    .as_ref()
                    .is_some_and(|watch| watch.idle_for() > EXPORT_QUIET_AFTER)
                {
                    exports = None;
                }

                // An export-only editor leaves the opened file alone, so its result
                // is whatever it has just written into its own folder.
                if let Some(export) = exports.as_mut().and_then(ExportWatch::settled) {
                    let state = app.state::<AppState>();
                    match state.store.refresh_image_files(id, &export, None) {
                        Ok(true) => {
                            log::info!("clip {id} adopted {}", export.display());
                            rebuilt = true;
                            let _ = app.emit(EVENT_HISTORY_CHANGED, ());
                        }
                        Ok(false) => {}
                        Err(e) => {
                            log::warn!("could not adopt {} for clip {id}: {e}", export.display())
                        }
                    }
                }

                if !running {
                    // A child that exited leaves nothing more to wait for once the
                    // last save has settled — unless an export folder is still being
                    // watched, which has its own quiet window: the editor may have
                    // handed the file to a window this process no longer owns.
                    let finished = watch.quiet()
                        && exports
                            .as_ref()
                            .is_none_or(|export| export.idle_for() > EXPORT_QUIET_AFTER);
                    if !handoff && finished {
                        break;
                    }
                    if handoff && std::time::Instant::now() >= deadline {
                        break;
                    }
                }
            }

            // Once the row points somewhere else, the file the editor was given is
            // only a working copy, and it would outlive the clip as litter. A
            // hand-off watch leaves it alone: the program that took the file may
            // still have it open, and stopping the watch is not proof it closed.
            if rebuilt && !handoff {
                let state = app.state::<AppState>();
                let replaced = state
                    .store
                    .image_file_to_edit(id)
                    .map(|current| current != path)
                    .unwrap_or(false);
                if replaced {
                    let _ = std::fs::remove_file(&path);
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("could not watch for the edited image: {e}");
    }
}

/// Opens the dedicated folder that belongs to an archive collection.
#[tauri::command]
pub fn reveal_archive(state: State<'_, AppState>, id: i64) -> Result<()> {
    let name = state.store.collection_name(id)?;
    if !state.store.is_archived(id) {
        return Err(AppError::msg("only archive collections have a folder"));
    }
    let dir = crate::storage::ensure_archive_dir(state.store.data_dir(), &name)?;
    tauri_plugin_opener::open_path(dir, None::<&str>)
        .map_err(|e| AppError::msg(format!("could not open the archive folder: {e}")))
}

/// Opens the folder holding the database, key blob and media files.
///
/// Shared by the command and the tray menu.
pub fn open_data_dir(app: &AppHandle) -> Result<()> {
    let dir = app
        .state::<AppState>()
        .store
        .data_dir()
        .to_string_lossy()
        .to_string();
    tauri_plugin_opener::open_path(dir, None::<&str>)
        .map_err(|e| AppError::msg(format!("could not open the data folder: {e}")))
}

#[tauri::command]
pub fn reveal_data_dir(app: AppHandle) -> Result<()> {
    open_data_dir(&app)
}

/// Reports where the clips live and where the default location is.
#[tauri::command]
pub fn storage_info(app: AppHandle, state: State<'_, AppState>) -> Result<StorageInfo> {
    let default_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::msg(format!("could not resolve the default data folder: {e}")))?;
    Ok(crate::storage::info(
        &default_dir,
        state.store.data_dir(),
    ))
}

/// Opens the window that shows what a released version contains.
#[tauri::command]
pub fn open_whats_new_window(app: AppHandle) -> Result<()> {
    crate::window::show_whats_new(&app);
    Ok(())
}

/// Names the sync service that owns `path`, when one does.
///
/// The settings page asks before it moves a live database into Dropbox or Google
/// Drive, where a client can copy files mid-transaction.
#[tauri::command]
pub fn storage_cloud_service(path: String) -> Option<String> {
    crate::storage::cloud_service(std::path::Path::new(path.trim())).map(str::to_string)
}

/// Copies the history to `path`, points the app at it and restarts.
///
/// Restarting rather than hot-swapping the store guarantees no thread keeps a
/// handle on the old files, and it re-runs the startup retention pass against the
/// new location. The command therefore never returns.
#[tauri::command]
pub fn set_storage_dir(
    app: AppHandle,
    state: State<'_, AppState>,
    path: String,
) -> Result<()> {
    let target = std::path::PathBuf::from(path.trim());
    if !target.is_absolute() {
        return Err(AppError::msg("choose an absolute folder path"));
    }
    let default_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::msg(format!("could not resolve the default data folder: {e}")))?;

    // Stop capturing first: anything copied from here on belongs after the
    // snapshot and would be lost by the restart anyway.
    state.watcher.stop();
    crate::storage::relocate(&state.store, &default_dir, &target)?;
    log::info!("moving the data folder to {}; restarting", target.display());
    app.restart();
}

/// Reports whether the store already holds anything, so the app can decide to
/// introduce itself on first launch.
#[tauri::command]
pub fn history_is_empty(state: State<'_, AppState>) -> bool {
    state.store.is_empty()
}

#[allow(dead_code)]
fn state_of(app: &AppHandle) -> Arc<crate::store::Store> {
    Arc::clone(&app.state::<AppState>().store)
}

// ---------------------------------------------------------------------------
// Private mode
// ---------------------------------------------------------------------------

/// Reports whether capture is currently paused, so the UI can show an indicator.
#[tauri::command]
pub fn capture_state(app: AppHandle) -> PauseState {
    pause_state(&app)
}

/// Pauses clipboard capture for `minutes`, or until the app restarts.
#[tauri::command]
pub fn pause_capture(
    app: AppHandle,
    minutes: Option<u32>,
    until_restart: Option<bool>,
) -> PauseState {
    let watcher = Arc::clone(&app.state::<AppState>().watcher);
    if until_restart.unwrap_or(false) {
        watcher.pause_until_restart();
        log::info!("capture paused until restart");
    } else {
        let minutes = u64::from(minutes.unwrap_or(15).clamp(1, 24 * 60));
        watcher.pause_for(std::time::Duration::from_secs(minutes * 60));
        log::info!("capture paused for {minutes} minute(s)");
        // A timed pause ends on its own, with no event to react to, so tell the
        // tray when to stop offering "Resume capture".
        schedule_tray_refresh(&app, std::time::Duration::from_secs(minutes * 60));
    }
    let state = watcher.pause_state();
    emit_pause_state(&app, &state);
    state
}

fn schedule_tray_refresh(app: &AppHandle, after: std::time::Duration) {
    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("tray-refresh".into())
        .spawn(move || {
            std::thread::sleep(after + std::time::Duration::from_millis(500));
            crate::tray::refresh(&handle);
        });
    if let Err(e) = spawned {
        log::warn!("could not schedule the tray refresh: {e}");
    }
}

#[tauri::command]
pub fn resume_capture(app: AppHandle) -> PauseState {
    let watcher = Arc::clone(&app.state::<AppState>().watcher);
    watcher.resume();
    log::info!("capture resumed");
    let state = watcher.pause_state();
    emit_pause_state(&app, &state);
    state
}

pub fn pause_state(app: &AppHandle) -> PauseState {
    app.state::<AppState>().watcher.pause_state()
}

fn emit_pause_state(app: &AppHandle, state: &PauseState) {
    if let Err(e) = app.emit(crate::clipboard::EVENT_CAPTURE_PAUSED, state.clone()) {
        log::warn!("could not emit the pause state: {e}");
    }
    // The tray menu swaps "Pause capture" for "Resume capture" with this state.
    crate::tray::refresh(app);
}

/// Flips the private-mode pause; used by the tray menu and the pause shortcut.
pub fn toggle_pause(app: &AppHandle) -> PauseState {
    if pause_state(app).paused {
        resume_capture(app.clone())
    } else {
        pause_capture(app.clone(), None, None)
    }
}

// ---------------------------------------------------------------------------
// Tags
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn rename_tag(app: AppHandle, state: State<'_, AppState>, id: i64, name: String) -> Result<()> {
    state.store.rename_tag(id, &name)?;
    notify_history_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn delete_tag(app: AppHandle, state: State<'_, AppState>, id: i64) -> Result<()> {
    state.store.delete_tag(id)?;
    notify_history_changed(&app);
    Ok(())
}

#[tauri::command]
pub fn set_tag_color(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    color: Option<String>,
) -> Result<()> {
    state.store.set_tag_color(id, color.as_deref())?;
    notify_history_changed(&app);
    Ok(())
}

// ---------------------------------------------------------------------------
// Bulk actions
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn set_pinned_many(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<i64>,
    pinned: bool,
) -> Result<usize> {
    let changed = state.store.set_pinned_many(&ids, pinned)?;
    notify_history_changed(&app);
    Ok(changed)
}

#[tauri::command]
pub fn add_tags_many(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<i64>,
    tags: Vec<String>,
) -> Result<usize> {
    let changed = state.store.add_tags_many(&ids, &tags)?;
    notify_history_changed(&app);
    Ok(changed)
}

#[tauri::command]
pub fn add_to_collection(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<i64>,
    collection_id: i64,
) -> Result<usize> {
    let changed = state.store.add_to_collection_many(&ids, collection_id)?;
    notify_history_changed(&app);
    Ok(changed)
}

// ---------------------------------------------------------------------------
// Saving and opening payloads
// ---------------------------------------------------------------------------

/// Copies a clip's payload into `dir`, returning what was written.
#[tauri::command]
pub fn save_clip(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    dir: String,
) -> Result<SaveReport> {
    let target = std::path::PathBuf::from(dir.trim());
    if !target.is_absolute() {
        return Err(AppError::msg("choose an absolute folder path"));
    }
    let report = state.store.save_clip(id, &target)?;
    log::info!("saved clip {id} to {}", target.display());
    notify_history_changed(&app);
    Ok(report)
}

/// Writes one clip to the exact file a "Save as…" dialog returned.
#[tauri::command]
pub fn save_clip_as(
    state: State<'_, AppState>,
    id: i64,
    path: String,
    format: String,
) -> Result<String> {
    let target = std::path::PathBuf::from(path.trim());
    if !target.is_absolute() {
        return Err(AppError::msg("choose an absolute file path"));
    }
    let format = SaveFormat::parse(&format)?;
    let written = state.store.save_clip_as(id, &target, format)?;
    log::info!("saved clip {id} as {}", target.display());
    Ok(written)
}

/// The file name a save dialog should offer for a clip.
#[tauri::command]
pub fn suggest_save_name(state: State<'_, AppState>, id: i64, format: String) -> Result<String> {
    state.store.suggest_save_name(id, SaveFormat::parse(&format)?)
}

/// Exports several clips into one folder, used by the bulk bar.
#[tauri::command]
pub fn save_clips(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<i64>,
    dir: String,
    by_kind: Option<bool>,
) -> Result<SaveReport> {
    let target = std::path::PathBuf::from(dir.trim());
    if !target.is_absolute() {
        return Err(AppError::msg("choose an absolute folder path"));
    }
    if ids.is_empty() {
        return Ok(SaveReport::default());
    }
    let report = state.store.save_clips(&ids, &target, by_kind.unwrap_or(false))?;
    log::info!("exported {} clip(s) to {}", ids.len(), target.display());
    notify_history_changed(&app);
    Ok(report)
}

/// Writes a GIF converted from a video clip to the file the user chose.
///
/// The clip stays as it is: an export is a copy in another format, not a new clip.
#[tauri::command]
pub async fn export_gif(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    path: String,
) -> Result<String> {
    let target = std::path::PathBuf::from(path.trim());
    if !target.is_absolute() {
        return Err(AppError::msg("choose an absolute file path"));
    }
    let is_gif = target
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gif"));
    if !is_gif {
        return Err(AppError::msg("the file has to end in .gif"));
    }
    let video = state.store.media_dir().join(format!("{id}.mp4"));
    if !video.is_file() {
        return Err(AppError::msg("this clip has no video file to convert"));
    }
    let settings = state.store.settings();
    let ffmpeg = recorder::ffmpeg_path(&settings).ok_or_else(|| {
        AppError::msg(
            "exporting a GIF needs FFmpeg, which was not found. Install it from Settings → Screen Recording.",
        )
    })?;
    let (fps, width) = (settings.gif_export_fps, settings.gif_export_width);
    let written = target.to_string_lossy().into_owned();

    // Off the main thread: an encoding pass is minutes of work, and a synchronous
    // command would hold the window's message loop for all of it.
    let job = begin_gif_job();
    let cancel = Arc::clone(&job);
    let filed = tauri::async_runtime::spawn_blocking(move || {
        let report = |percent: u8| {
            let _ = app.emit(
                EVENT_GIF_PROGRESS,
                serde_json::json!({ "id": id, "percent": percent }),
            );
        };
        recorder::gif_with_cancel(
            &ffmpeg,
            &video,
            &target,
            fps,
            width,
            &report,
            Some(&cancel),
        )
    })
    .await
    .map_err(|e| AppError::msg(format!("the GIF conversion could not run: {e}")))?;
    end_gif_job(&job);
    filed?;
    log::info!("exported clip {id} as a GIF to {written}");
    Ok(written)
}

/// Emitted while a video is being turned into a GIF, as a percentage.
pub const EVENT_GIF_PROGRESS: &str = "gif:progress";

/// Converts a video clip into a GIF and files it as a new image clip.
///
/// The original keeps its video: the GIF is a second, smaller copy that can be
/// pasted into a chat. Its poster is taken from the GIF's own first frame, so what
/// the list shows is what the moving image starts with. Progress goes out as
/// [`EVENT_GIF_PROGRESS`] because the conversion can take a while for a long clip.
#[tauri::command]
pub async fn export_gif_clip(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    quality: String,
) -> Result<i64> {
    let quality = recorder::GifQuality::from_key(&quality)
        .ok_or_else(|| AppError::msg("choose low, medium or high quality"))?;
    let store = Arc::clone(&state.store);
    let settings = store.settings();
    let ffmpeg = recorder::ffmpeg_path(&settings).ok_or_else(|| {
        AppError::msg(
            "exporting a GIF needs FFmpeg, which was not found. Install it from Settings → Screen Recording.",
        )
    })?;
    let video = store
        .video_path(id)
        .ok_or_else(|| AppError::msg("this clip has no video file to convert"))?;

    // A temp folder of its own: the GIF being written must not appear in the media
    // folder until there is a clip to name it after.
    let work = std::env::temp_dir().join(format!("kept-gif-{id}-{}", std::process::id()));
    std::fs::create_dir_all(&work)?;
    let cleanup = work.clone();
    let out = work.join("clip.gif");
    let (width, fps) = quality.size();

    // Off the main thread: the conversion, its poster and filing the new clip are
    // all blocking work, and a synchronous command would freeze the window for the
    // whole of a large conversion.
    let job = begin_gif_job();
    let cancel = Arc::clone(&job);
    let report_app = app.clone();
    let filed = tauri::async_runtime::spawn_blocking(move || {
        let report = |percent: u8| {
            let _ = report_app.emit(
                EVENT_GIF_PROGRESS,
                serde_json::json!({ "id": id, "percent": percent }),
            );
        };
        recorder::gif_with_cancel(
            &ffmpeg,
            &video,
            &out,
            fps,
            width,
            &report,
            Some(&cancel),
        )?;
        let poster = work.join("poster.png");
        recorder::poster(&ffmpeg, &out, &poster)?;
        let (width, height, rgba) = media::load_rgba(&work, "poster.png")?;
        let new = build_new_clip(
            ClipContent::Image {
                width,
                height,
                rgba,
            },
            Some("GIF".into()),
        );
        let new_id = match store.insert_clip(new)? {
            crate::store::InsertOutcome::Inserted(id) | crate::store::InsertOutcome::Duplicate(id) => id,
        };
        let bytes = std::fs::read(&out)?;
        store.attach_motion(new_id, crate::animated::MotionKind::Gif, &bytes)?;
        store.refresh(new_id)?;
        Ok::<i64, AppError>(new_id)
    })
    .await
    .map_err(|e| AppError::msg(format!("the GIF conversion could not run: {e}")))?;
    end_gif_job(&job);
    let _ = std::fs::remove_dir_all(&cleanup);
    let new_id = filed?;

    notify_history_changed(&app);
    let _ = app.emit(
        EVENT_GIF_PROGRESS,
        serde_json::json!({ "id": id, "percent": 100 }),
    );
    log::info!(
        "clip {id} became a {} GIF: clip {new_id}",
        quality.label()
    );
    Ok(new_id)
}

/// The conversion the Cancel button would stop, if one is running.
///
/// One slot: the interface shows one progress bar, and a second conversion starts
/// its own job. The bar is keyed by clip id, so the newer conversion never moves
/// the older one's percentage.
static GIF_JOB: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn begin_gif_job() -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    match GIF_JOB.lock() {
        Ok(mut slot) => *slot = Some(Arc::clone(&flag)),
        Err(e) => log::warn!("could not record the GIF job: {e}"),
    }
    flag
}

/// Clears the slot, but only when it still holds this job.
fn end_gif_job(flag: &Arc<AtomicBool>) {
    match GIF_JOB.lock() {
        Ok(mut slot) => {
            if slot.as_ref().is_some_and(|current| Arc::ptr_eq(current, flag)) {
                *slot = None;
            }
        }
        Err(e) => log::warn!("could not clear the GIF job: {e}"),
    }
}

/// Stops the GIF conversion in flight. Does nothing when nothing is converting.
#[tauri::command]
pub fn cancel_gif_export() {
    match GIF_JOB.lock() {
        Ok(slot) => {
            if let Some(flag) = slot.as_ref() {
                flag.store(true, Ordering::Relaxed);
            }
        }
        Err(e) => log::warn!("could not reach the GIF job: {e}"),
    }
}

/// Emitted while clips are being converted, once per finished item.
pub const EVENT_CONVERT_PROGRESS: &str = "convert:progress";

/// The conversion "Cancel" would stop. One slot, for the same reason the GIF job
/// has one: the interface shows a single bar.
static CONVERT_JOB: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

fn begin_convert_job() -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    match CONVERT_JOB.lock() {
        Ok(mut slot) => *slot = Some(Arc::clone(&flag)),
        Err(e) => log::warn!("could not record the conversion job: {e}"),
    }
    flag
}

fn end_convert_job(flag: &Arc<AtomicBool>) {
    match CONVERT_JOB.lock() {
        Ok(mut slot) => {
            if slot.as_ref().is_some_and(|current| Arc::ptr_eq(current, flag)) {
                *slot = None;
            }
        }
        Err(e) => log::warn!("could not clear the conversion job: {e}"),
    }
}

/// Stops the conversion in flight, between items of a batch or at the next step
/// of a single one.
#[tauri::command]
pub fn cancel_conversion() {
    match CONVERT_JOB.lock() {
        Ok(slot) => {
            if let Some(flag) = slot.as_ref() {
                flag.store(true, Ordering::Relaxed);
            }
        }
        Err(e) => log::warn!("could not reach the conversion job: {e}"),
    }
}

/// The file name a "Convert to…" dialog should offer.
#[tauri::command]
pub fn suggest_convert_name(
    state: State<'_, AppState>,
    id: i64,
    format: String,
) -> Result<String> {
    let format = convert::ConvertFormat::parse(&format)?;
    state.store.convert_name(id, format)
}

/// Converts one clip and writes the result to the file the user chose.
///
/// The clip is left exactly as it is: a conversion is a copy in another format,
/// not a new clip and not a replacement. A video target re-encodes through FFmpeg,
/// which is why the job reports its way along like a GIF export does.
#[tauri::command]
pub async fn convert_clip(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    path: String,
    format: String,
) -> Result<String> {
    let target = std::path::PathBuf::from(path.trim());
    if !target.is_absolute() {
        return Err(AppError::msg("choose an absolute file path"));
    }
    let format = convert::ConvertFormat::parse(&format)?;
    let source = state.store.clip_source(id)?;
    let written = target.to_string_lossy().into_owned();
    let settings = state.store.settings();
    let ffmpeg = recorder::ffmpeg_path(&settings);
    let label = format.filter_name();

    // Off the main thread: laying out a PDF, encoding a large image or re-encoding a
    // video is real work, and a synchronous command would hold the window's message
    // loop for the whole of it.
    let job = begin_convert_job();
    let inner = Arc::clone(&job);
    let progress_app = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        // Built here rather than outside, so the closure owns what it reports with.
        let report = |percent: u8| {
            let _ = progress_app.emit(
                EVENT_CONVERT_PROGRESS,
                serde_json::json!({
                    "done": 0,
                    "total": 1,
                    "label": label,
                    "percent": percent,
                }),
            );
        };
        let ctx = convert::ConvertContext {
            cancel: &inner,
            progress: &report,
            ffmpeg: ffmpeg.as_deref(),
            gif_fps: settings.gif_export_fps,
            gif_width: settings.gif_export_width,
        };
        convert::convert_to_file(&source, format, &target, &ctx)
    })
    .await
    .map_err(|e| AppError::msg(format!("the conversion could not run: {e}")))?;
    end_convert_job(&job);
    result?;
    log::info!("converted clip {id} to {}", format.key());
    Ok(written)
}

/// Converts one clip and files the result as a new clip in history.
///
/// Only the formats a clip can hold are offered here: text targets come back as a
/// text clip, image targets as an image clip. A PDF or a Word file has nowhere to
/// belong in the history, so those are file exports only.
///
/// Resolves with `None` when the conversion produced exactly what the clip already
/// holds. Kept's de-duplication would otherwise fold the result into the source row
/// and bump it, which looks like the clip was edited rather than converted.
#[tauri::command]
pub async fn convert_clip_to_clip(
    app: AppHandle,
    state: State<'_, AppState>,
    id: i64,
    format: String,
) -> Result<Option<i64>> {
    let format = convert::ConvertFormat::parse(&format)?;
    let source = state.store.clip_source(id)?;
    let store = Arc::clone(&state.store);
    let label = format.filter_name();
    let original = store.content_hash(id)?;

    let job = begin_convert_job();
    let made = tauri::async_runtime::spawn_blocking(move || -> Result<Option<i64>> {
        let new = match convert::convert_for_clip(&source, format)? {
            convert::ClipConversion::Text(text) => {
                build_new_clip(ClipContent::Text(text), Some(label.into()))
            }
            convert::ClipConversion::Image {
                width,
                height,
                rgba,
            } => build_new_clip(ClipContent::Image { width, height, rgba }, Some(label.into())),
        };
        // A lossless target (PNG, WebP, an already-plain text clip turned into plain
        // text) leaves the payload identical. Filing it would de-duplicate onto the
        // source itself, so there is genuinely nothing new to add.
        if new.content_hash == original {
            return Ok(None);
        }
        Ok(match store.insert_clip(new)? {
            crate::store::InsertOutcome::Inserted(id)
            | crate::store::InsertOutcome::Duplicate(id) => Some(id),
        })
    })
    .await
    .map_err(|e| AppError::msg(format!("the conversion could not run: {e}")))?;
    end_convert_job(&job);
    let new_id = made?;
    if let Some(new_id) = new_id {
        notify_history_changed(&app);
        log::info!("clip {id} became {label} clip {new_id}");
    } else {
        log::info!("clip {id} already holds exactly what {label} would produce");
    }
    Ok(new_id)
}

/// What a batch conversion wrote, made and left out.
#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertReport {
    /// Files written, for a conversion that asked for a folder.
    pub written: Vec<String>,
    /// Clips filed, for a conversion that asked for new clips.
    pub created: Vec<i64>,
    /// Clips the target format cannot describe, which were left alone.
    pub skipped: usize,
    /// Why an item failed, one line each.
    pub failed: Vec<String>,
}

/// Converts several clips at once, either into a folder or into new clips.
///
/// Incompatible clips are counted and skipped rather than failing the whole run:
/// a selection of screenshots and a note should still produce the images.
#[tauri::command]
pub async fn convert_clips(
    app: AppHandle,
    state: State<'_, AppState>,
    ids: Vec<i64>,
    format: String,
    dir: Option<String>,
    as_clips: Option<bool>,
) -> Result<ConvertReport> {
    let format = convert::ConvertFormat::parse(&format)?;
    let as_clips = as_clips.unwrap_or(false);
    let target = match (as_clips, dir.as_deref()) {
        (true, _) => None,
        (false, Some(dir)) => {
            let folder = std::path::PathBuf::from(dir.trim());
            if !folder.is_absolute() {
                return Err(AppError::msg("choose an absolute folder path"));
            }
            if !folder.is_dir() {
                return Err(AppError::msg("that folder no longer exists"));
            }
            Some(folder)
        }
        (false, None) => return Err(AppError::msg("choose a folder to convert into")),
    };

    let store = Arc::clone(&state.store);
    let total = ids.len();
    let label = format.filter_name();
    let progress_app = app.clone();
    let settings = state.store.settings();
    let ffmpeg = recorder::ffmpeg_path(&settings);

    let job = begin_convert_job();
    let cancel = Arc::clone(&job);
    let report = tauri::async_runtime::spawn_blocking(move || {
        let mut report = ConvertReport::default();
        for (index, id) in ids.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            // A video re-encode reports its own percentage; the bar also carries the
            // place in a batch, so both move together.
            let tick = |percent: u8| {
                let _ = progress_app.emit(
                    EVENT_CONVERT_PROGRESS,
                    serde_json::json!({
                        "done": index + 1,
                        "total": total,
                        "label": label,
                        "percent": percent,
                    }),
                );
            };
            let ctx = convert::ConvertContext {
                cancel: &cancel,
                progress: &tick,
                ffmpeg: ffmpeg.as_deref(),
                gif_fps: settings.gif_export_fps,
                gif_width: settings.gif_export_width,
            };
            let outcome = (|| -> Result<bool> {
                let source = store.clip_source(*id)?;
                match &target {
                    Some(folder) => {
                        let name = store.convert_name(*id, format)?;
                        let path = unique_path(folder, &name);
                        convert::convert_to_file(&source, format, &path, &ctx)?;
                        report.written.push(path.to_string_lossy().into_owned());
                        Ok(true)
                    }
                    None => {
                        let new = match convert::convert_for_clip(&source, format)? {
                            convert::ClipConversion::Text(text) => {
                                build_new_clip(ClipContent::Text(text), Some(label.into()))
                            }
                            convert::ClipConversion::Image {
                                width,
                                height,
                                rgba,
                            } => build_new_clip(
                                ClipContent::Image { width, height, rgba },
                                Some(label.into()),
                            ),
                        };
                        // Identical payload: filing it would de-duplicate onto the
                        // source, so there is nothing to add and nothing to report.
                        if new.content_hash == store.content_hash(*id)? {
                            return Ok(false);
                        }
                        let filed = match store.insert_clip(new)? {
                            crate::store::InsertOutcome::Inserted(id)
                            | crate::store::InsertOutcome::Duplicate(id) => id,
                        };
                        report.created.push(filed);
                        Ok(true)
                    }
                }
            })();
            match outcome {
                Ok(true) => {}
                // A clip that already holds the result is skipped, not failed: the
                // user asked for a conversion and the history is already in that
                // state.
                Ok(false) => report.skipped += 1,
                // "Cannot convert" is not a failure either: the clip simply had
                // nothing to give this format.
                Err(AppError::Message(message))
                    if message.contains("cannot be converted") || message.contains("holds an image, not")
                        || message.contains("no image to convert") =>
                {
                    report.skipped += 1;
                }
                Err(e) => report.failed.push(format!("clip {id}: {e}")),
            }
            let _ = progress_app.emit(
                EVENT_CONVERT_PROGRESS,
                serde_json::json!({
                    "done": index + 1,
                    "total": total,
                    "label": label,
                    "percent": serde_json::Value::Null,
                }),
            );
        }
        report
    })
    .await
    .map_err(|e| AppError::msg(format!("the conversion could not run: {e}")))?;
    end_convert_job(&job);

    if !report.created.is_empty() {
        notify_history_changed(&app);
    }
    log::info!(
        "converted {} clip(s) to {}: {} written, {} filed, {} skipped, {} failed",
        total,
        format.key(),
        report.written.len(),
        report.created.len(),
        report.skipped,
        report.failed.len()
    );
    Ok(report)
}

/// A path in `folder` that does not exist yet, suffixing ` (2)`, ` (3)` … as needed.
fn unique_path(folder: &std::path::Path, name: &str) -> std::path::PathBuf {
    let candidate = folder.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let file = std::path::Path::new(name);
    let stem = file
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".to_string());
    let extension = file
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    for copy in 2..10_000 {
        let candidate = folder.join(format!("{stem} ({copy}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    folder.join(name)
}

/// Writes one Markdown note per text clip, skipping images and file lists.
///
/// The folder is the one from the settings unless the caller resolved a
/// different one by asking the user. It must already exist: a vault that moved
/// should report the problem rather than gain an empty folder.
#[tauri::command]
pub fn export_markdown(
    state: State<'_, AppState>,
    ids: Vec<i64>,
    dir: String,
) -> Result<MarkdownExport> {
    let target = std::path::PathBuf::from(dir.trim());
    if !target.is_absolute() {
        return Err(AppError::msg("choose an absolute folder path"));
    }
    if ids.is_empty() {
        return Ok(MarkdownExport {
            written: Vec::new(),
            skipped: 0,
        });
    }
    let settings = state.store.settings();
    let export = state.store.export_markdown(
        &ids,
        &target,
        settings.markdown_front_matter,
        settings.markdown_date_prefix,
    )?;
    log::info!(
        "exported {} Markdown note(s) to {} ({} skipped)",
        export.written.len(),
        target.display(),
        export.skipped
    );
    Ok(export)
}

/// Puts arbitrary text on the clipboard and records it in the history.
///
/// Used by the emoji browser, the colour-preview copy buttons, the colour-scheme
/// copy and the error banner. A clipboard manager that swallows its own copies
/// looks broken: the tick says something happened, so the text has to be in the
/// history afterwards. `source` is what the list shows in its Source column.
#[tauri::command]
pub fn copy_text(
    app: AppHandle,
    state: State<'_, AppState>,
    text: String,
    source: Option<String>,
) -> Result<()> {
    let result = copy_text_inner(&app, &state, &text, source.as_deref());
    copy_outcome(&state, &result);
    result
}

pub(crate) fn copy_text_from_bridge(
    app: &AppHandle,
    state: &AppState,
    text: &str,
    source: Option<&str>,
) -> Result<()> {
    let result = copy_text_inner(app, state, text, source);
    copy_outcome(state, &result);
    result
}

/// Copies a colour scheme swatch and records it as a colour clip.
#[tauri::command]
pub fn copy_color(app: AppHandle, state: State<'_, AppState>, hex: String) -> Result<i64> {
    let normalized = crate::color::parse(hex.trim())
        .ok_or_else(|| AppError::msg("that is not a color"))?;
    let content = ClipContent::Text(normalized.clone());
    let hash = clipboard::write(&content)?;
    // The explicit insert below is the only history entry this write should make.
    state.watcher.suppress_hash(hash);
    let new = NewClip {
        content,
        content_hash: hashing::of_str(&normalized),
        source_app: Some("Color scheme".into()),
        search_text: search::normalize(&normalized),
        preview: normalized.clone(),
        html: None,
        rtf: None,
    };
    let id = match state.store.insert_clip(new)? {
        crate::store::InsertOutcome::Inserted(id)
        | crate::store::InsertOutcome::Duplicate(id) => id,
    };
    notify_history_changed(&app);
    Ok(id)
}

fn copy_text_inner(
    app: &AppHandle,
    state: &AppState,
    text: &str,
    source: Option<&str>,
) -> Result<()> {
    if text.is_empty() {
        return Err(AppError::msg("there is nothing to copy"));
    }
    let content = ClipContent::Text(text.to_string());
    let hash = clipboard::write(&content)?;
    // Recorded just below, so the watcher must not record the same write again.
    state.watcher.suppress_hash(hash);
    let new = build_new_clip(content, Some(source.unwrap_or("Kept").to_string()));
    // The clipboard write already succeeded; a history that refuses the entry must
    // not turn a good copy into a reported failure.
    match state.store.insert_clip(new) {
        Ok(_) => notify_history_changed(app),
        Err(e) => log::warn!("could not record a value copied inside the app: {e}"),
    }
    Ok(())
}

/// Files a generated colour scheme into a new "Color Palette N" archive.
#[tauri::command]
pub fn save_color_palette(
    app: AppHandle,
    state: State<'_, AppState>,
    colors: Vec<String>,
) -> Result<Collection> {
    let mut cleaned: Vec<String> = Vec::new();
    for raw in colors {
        let hex = crate::color::parse(raw.trim())
            .ok_or_else(|| AppError::msg(format!("\"{}\" is not a color", raw.trim())))?;
        if !cleaned.iter().any(|seen| seen.eq_ignore_ascii_case(&hex)) {
            cleaned.push(hex);
        }
    }
    if cleaned.is_empty() {
        return Err(AppError::msg("there are no colors to save"));
    }
    let archive = state.store.create_palette_archive(&cleaned)?;
    // Filing a palette is a successful action like a copy, so it gets the same tick.
    sound::play(&state.store.settings(), sound::Outcome::Copied);
    notify_history_changed(&app);
    Ok(archive)
}

/// Opens a link from a clip in the default browser.
#[tauri::command]
pub fn open_url(url: String) -> Result<()> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(AppError::msg("only http and https links can be opened"));
    }
    tauri_plugin_opener::open_url(trimmed, None::<&str>)
        .map_err(|e| AppError::msg(format!("could not open the link: {e}")))
}

/// Opens the default mail client with an email clip as the recipient.
#[tauri::command]
pub fn open_email(email: String) -> Result<()> {
    let trimmed = email.trim();
    if !is_email_address(trimmed) {
        return Err(AppError::msg("that does not look like an email address"));
    }
    tauri_plugin_opener::open_url(format!("mailto:{trimmed}"), None::<&str>)
        .map_err(|e| AppError::msg(format!("could not open the mail client: {e}")))
}

/// A deliberately small check: one local part, one dotted domain, no spaces.
fn is_email_address(value: &str) -> bool {
    !value.is_empty()
        && !value.chars().any(char::is_whitespace)
        && value.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && !domain.starts_with('.')
        })
}

/// Reveals any absolute path in Explorer, used by the content-aware actions.
#[tauri::command]
pub fn reveal_path(path: String) -> Result<()> {
    let target = std::path::PathBuf::from(path.trim());
    if !target.is_absolute() || !target.exists() {
        return Err(AppError::msg("that path no longer exists"));
    }
    tauri_plugin_opener::reveal_item_in_dir(&target)
        .map_err(|e| AppError::msg(format!("could not show {}: {e}", target.display())))
}

/// Opens a path with its default application (a folder, or the file itself).
#[tauri::command]
pub fn open_path(path: String) -> Result<()> {
    let target = std::path::PathBuf::from(path.trim());
    if !target.exists() {
        return Err(AppError::msg("that path no longer exists"));
    }
    tauri_plugin_opener::open_path(target, None::<&str>)
        .map_err(|e| AppError::msg(format!("could not open that path: {e}")))
}

/// Writes a message the window showed as an error into the log.
///
/// The banner is the only place some failures appear — a clipboard the system
/// refused, a file an editor would not take, a link that would not load — so
/// without this the log would be missing exactly what the user saw.
#[tauri::command]
pub fn report_error(message: String) {
    let text = message.trim();
    if !text.is_empty() {
        log::warn!("shown to the user: {text}");
    }
}

/// Shows the log file in Explorer, creating it first so there is something to find.
///
/// The file name belongs to the logging plugin, so the newest `.log` in the log
/// folder is used rather than a name guessed here.
#[tauri::command]
pub fn reveal_error_log(app: AppHandle) -> Result<()> {
    let dir = app
        .path()
        .app_log_dir()
        .map_err(|e| AppError::msg(format!("could not find the log folder: {e}")))?;
    std::fs::create_dir_all(&dir)?;
    let newest = std::fs::read_dir(&dir).ok().and_then(|entries| {
        entries
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("log"))
            })
            .max_by_key(|entry| entry.metadata().ok().and_then(|meta| meta.modified().ok()))
            .map(|entry| entry.path())
    });
    match newest {
        Some(path) => tauri_plugin_opener::reveal_item_in_dir(&path)
            .map_err(|e| AppError::msg(format!("could not show the log: {e}"))),
        None => tauri_plugin_opener::open_path(dir, None::<&str>)
            .map_err(|e| AppError::msg(format!("could not open the log folder: {e}"))),
    }
}

/// Rich flavours of a text clip, fetched on demand so lists stay small.
#[tauri::command]
pub fn get_rich_text(state: State<'_, AppState>, id: i64) -> Result<RichText> {
    state.store.rich_text(id)
}

#[cfg(test)]
mod tests {
    use super::{
        ExportWatch, SaveWatch, build_new_clip, build_stack_document, escape_rtf, file_url,
        import_paths, is_email_address, listing, newest_export, push_rtf_image, read_text_file,
        rtf_looks_well_formed, save_shortcuts, text_clip_body, typed_text_clip,
    };

    use crate::error::AppError;
    use crate::models::{ClipContent, NewClip};
    use crate::store::{InsertOutcome, Store, test_store};

    fn insert_text(store: &Store, body: &str) -> i64 {
        match store
            .insert_clip(typed_text_clip(body.to_string()).expect("non-empty text"))
            .expect("insert")
        {
            InsertOutcome::Inserted(id) | InsertOutcome::Duplicate(id) => id,
        }
    }

    fn insert_image(store: &Store, seed: u8) -> i64 {
        let (width, height) = (4u32, 3u32);
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for i in 0..(width * height) {
            rgba.extend_from_slice(&[seed, (i % 256) as u8, 200, 255]);
        }
        let content = ClipContent::Image {
            width,
            height,
            rgba,
        };
        let new = NewClip {
            content_hash: crate::hashing::of_content(&content),
            content,
            source_app: None,
            search_text: String::new(),
            preview: "Image".into(),
            html: None,
            rtf: None,
        };
        match store.insert_clip(new).expect("insert image") {
            InsertOutcome::Inserted(id) | InsertOutcome::Duplicate(id) => id,
        }
    }

    #[test]
    fn a_lossless_conversion_matches_the_source_and_adds_nothing() {
        // The guard behind `convert_clip_to_clip` returning `None`. Kept stores
        // images as PNG, so converting one to PNG is the same payload: filing it
        // would de-duplicate onto the source and bump that clip instead of adding
        // a new one.
        let (store, _dir) = test_store();
        let id = insert_image(&store, 40);
        let source = store.clip_source(id).unwrap();

        let png = match crate::convert::convert_for_clip(&source, crate::convert::ConvertFormat::Png)
            .unwrap()
        {
            crate::convert::ClipConversion::Image {
                width,
                height,
                rgba,
            } => build_new_clip(ClipContent::Image { width, height, rgba }, None),
            _ => panic!("an image clip converts to an image"),
        };
        assert_eq!(png.content_hash, store.content_hash(id).unwrap());

        // JPEG is lossy, so the pixels change and a genuinely new clip appears.
        let jpeg =
            match crate::convert::convert_for_clip(&source, crate::convert::ConvertFormat::Jpeg)
                .unwrap()
            {
                crate::convert::ClipConversion::Image {
                    width,
                    height,
                    rgba,
                } => build_new_clip(ClipContent::Image { width, height, rgba }, None),
                _ => panic!("an image clip converts to an image"),
            };
        assert_ne!(jpeg.content_hash, store.content_hash(id).unwrap());
    }

    #[test]
    fn a_plain_text_conversion_of_plain_text_is_the_same_payload() {
        let (store, _dir) = test_store();
        let id = insert_text(&store, "Just a line of text.");
        let source = store.clip_source(id).unwrap();
        let plain =
            match crate::convert::convert_for_clip(&source, crate::convert::ConvertFormat::Text)
                .unwrap()
            {
                crate::convert::ClipConversion::Text(text) => text,
                _ => panic!("a text clip converts to text"),
            };
        assert_eq!(plain, "Just a line of text.");
        assert_eq!(
            build_new_clip(ClipContent::Text(plain), None).content_hash,
            store.content_hash(id).unwrap()
        );
    }

    #[test]
    fn a_text_capture_keeps_the_words_and_drops_the_edges() {        // Recognition pads a screenshot with the blank line above and below the
        // paragraph and a trailing space on the last line; the clip should hold
        // neither, or the paste is not what was on screen.
        assert_eq!(
            text_clip_body("\n  CopyPaste OCR 2026  \n").as_deref(),
            Some("CopyPaste OCR 2026")
        );
        // A blank area comes back as whitespace rather than as nothing at all.
        assert_eq!(text_clip_body("  \n\t\n"), None);
        assert_eq!(text_clip_body(""), None);
    }

    /// The two halves the command joins: the engine over a real screenshot, and
    /// the rule that turns its answer into a clip body. Runs wherever the OCR
    /// tests run, so all three platforms prove it.
    #[test]
    fn a_screenshot_of_words_becomes_the_text_clip_body() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("ocr-sample.png");
        let source = image::open(&fixture)
            .expect("the OCR fixture must decode")
            .to_rgba8();
        let (width, height) = source.dimensions();
        let text = match crate::ocr::extract_text(&source.into_raw(), width, height) {
            Ok(text) => text,
            Err(e) => {
                eprintln!("skipping: no OCR engine is installed ({e})");
                return;
            }
        };
        let body = text_clip_body(&text).expect("the fixture has words in it");
        assert!(body.to_lowercase().contains("copypaste"), "got {body:?}");
        assert_eq!(body, body.trim(), "the clip holds no edge whitespace");
    }

    /// The revert patch that runs when a combination is refused has to carry
    /// every shortcut the settings column can write, or the refused one stays on
    /// that action while the others go back. `capturePreviousHotkey` was missing.
    #[test]
    fn a_rejected_shortcut_puts_back_every_shortcut_it_touched() {
        let shortcuts = serde_json::json!({
            "hotkey": "Alt+V",
            "pauseHotkey": "Ctrl+Alt+P",
            "newClipHotkey": "Ctrl+Alt+N",
            "captureRegionHotkey": "Ctrl+Alt+1",
            "captureWindowHotkey": "Ctrl+Alt+2",
            "captureScreenHotkey": "Ctrl+Alt+3",
            "captureScrollingHotkey": "Ctrl+Alt+4",
            "captureTextHotkey": "Ctrl+Alt+5",
            "capturePreviousHotkey": "Ctrl+Alt+6",
            "pickColorHotkey": "Ctrl+Alt+7",
            "rulerHotkey": "Ctrl+Alt+8",
            "recordHotkey": "Ctrl+Alt+9",
            "recordStopHotkey": "Ctrl+Alt+0",
            "recordPauseHotkey": "Ctrl+Shift+9",
            "stackPasteHotkey": "Ctrl+Alt+V",
        });
        let settings: crate::settings::Settings =
            serde_json::from_value(shortcuts.clone()).expect("the fixture is a settings row");

        let restored = serde_json::to_value(
            serde_json::from_value::<crate::settings::Settings>(super::shortcut_patch(&settings))
                .expect("the revert patch is a settings row"),
        )
        .unwrap();

        // Every key in the fixture is a field the settings column writes, so the
        // patch that runs after a refusal has to carry the same value back.
        for (key, value) in shortcuts.as_object().expect("an object") {
            assert_eq!(restored.get(key), Some(value), "{key} was not put back");
        }
    }

    #[test]
    fn a_placed_frame_becomes_the_screen_rectangle_around_it() {
        // A second monitor at 150%: the overlay's own origin is not zero, and the
        // frame's CSS pixels are not screen pixels.
        let rect = super::frame_to_screen(1_920, -120, 1.5, 40.0, 20.0, 640.0, 360.0);

        assert_eq!((rect.left, rect.top), (1_980, -90));
        assert_eq!((rect.right, rect.bottom), (2_940, 450));
    }

    #[cfg(windows)]
    #[test]
    fn a_frame_dragged_past_the_edge_is_pulled_back_on_screen() {
        use crate::capture::{Rect, virtual_bounds};

        let bounds = virtual_bounds();
        let width = 2_000.min(bounds.width());
        let height = 2_000.min(bounds.height());
        let rect = super::clamp_to_desktop(Rect::new(
            bounds.right - 10,
            bounds.bottom - 10,
            bounds.right + 1_990,
            bounds.bottom + 1_990,
        ));

        // The far corner is pinned to the edge of the desktop and the frame keeps
        // as much of its size as the screen has room for.
        assert_eq!((rect.right, rect.bottom), (bounds.right, bounds.bottom));
        assert_eq!((rect.right - rect.left, rect.bottom - rect.top), (width, height));
    }

    #[test]
    fn a_rejected_shortcut_leaves_the_stored_value_unchanged() {
        let (store, _dir) = test_store();
        let before = store
            .update_settings(&serde_json::json!({ "captureRegionHotkey": "Ctrl+Shift+R" }))
            .unwrap();
        let after = store
            .update_settings(&serde_json::json!({ "captureRegionHotkey": "Ctrl+Shift+K" }))
            .unwrap();

        // The OS owns Ctrl+Shift+K, which is exactly what `rebind` reports.
        let rejected = save_shortcuts(&store, &before, &after, |_, _| {
            Err(AppError::msg(
                "`Ctrl+Shift+K` could not be registered for the region screenshot",
            ))
        });

        assert!(rejected.is_err(), "the conflict reaches the caller");
        assert_eq!(
            store.settings().capture_region_hotkey,
            "Ctrl+Shift+R",
            "the refused combination never replaces the stored one"
        );
    }

    #[test]
    fn an_unchanged_shortcut_is_not_reregistered() {
        let (store, _dir) = test_store();
        let before = store.settings();
        let after = store
            .update_settings(&serde_json::json!({ "autoPaste": true }))
            .unwrap();

        let rebound = save_shortcuts(&store, &before, &after, |_, _| {
            panic!("an unrelated setting must not touch the shortcuts")
        });
        assert!(rebound.is_ok());
    }

    #[test]
    fn email_addresses_are_checked_loosely() {
        assert!(is_email_address("hello@example.com"));
        assert!(is_email_address("first.last+tag@mail.example.co.uk"));
        assert!(!is_email_address(""));
        assert!(!is_email_address("hello"));
        assert!(!is_email_address("hello@example"));
        assert!(!is_email_address("hello @example.com"));
        assert!(!is_email_address("hello@example@com"));
        assert!(!is_email_address("@example.com"));
        assert!(!is_email_address("hello@.com"));
    }

    #[test]
    fn typed_text_is_refused_when_blank() {
        assert!(typed_text_clip(String::new()).is_err());
        assert!(typed_text_clip("  \n\t ".into()).is_err());
    }

    #[test]
    fn typed_clips_use_the_capture_preview_and_hash() {
        let text = "First line\nsecond line";
        let clip = typed_text_clip(text.into()).unwrap();
        assert_eq!(clip.preview, "First line second line");
        assert_eq!(clip.content_hash, crate::hashing::of_str(text));
        assert_eq!(clip.source_app.as_deref(), Some("New clip"));
        assert_eq!(clip.search_text, crate::search::normalize(text));
    }

    #[test]
    fn typed_markdown_is_stored_with_a_markdown_badge() {
        let (store, _dir) = test_store();
        let clip = typed_text_clip("# Release notes\n\n- one\n- two".into()).unwrap();
        let id = match store.insert_clip(clip).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert_eq!(
            store.detail(id).unwrap().summary.content_kind.as_deref(),
            Some("markdown")
        );
    }

    #[test]
    fn typed_plain_text_is_not_flagged_as_markdown() {
        let (store, _dir) = test_store();
        let clip =
            typed_text_clip("Remember to call the bank about the invoice".into()).unwrap();
        let id = match store.insert_clip(clip).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert!(store.detail(id).unwrap().summary.content_kind.is_none());
    }

    /// A file of a given size, last written at a given second.
    fn stamp(len: u64, secs: u64) -> crate::media::FileStamp {
        crate::media::FileStamp {
            len,
            modified: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)),
        }
    }

    #[test]
    fn an_unsaved_file_is_never_rebuilt() {
        let mut watch = SaveWatch::new(Some(stamp(10, 1)));
        assert!(watch.settled_change(Some(stamp(10, 1))).is_none());
        assert!(watch.settled_change(Some(stamp(10, 1))).is_none());
        assert!(watch.quiet(), "identical readings are as settled as it gets");
        assert!(!watch.pending(), "so the watch can afford to be patient");
    }

    #[test]
    fn a_save_is_rebuilt_once_it_settles_and_only_once() {
        let mut watch = SaveWatch::new(Some(stamp(10, 1)));
        assert!(
            watch.settled_change(Some(stamp(20, 2))).is_none(),
            "one reading could still be a half-written file"
        );
        assert!(watch.pending(), "a changed stamp keeps the checks brisk");
        assert_eq!(
            watch.settled_change(Some(stamp(20, 2))),
            Some(Some(stamp(10, 1))),
            "the save is rebuilt from what the clip last held"
        );
        assert!(
            watch.settled_change(Some(stamp(20, 2))).is_none(),
            "the readings that confirm one save must not rebuild it twice"
        );
        assert!(!watch.pending());
    }

    #[test]
    fn a_second_save_in_the_same_session_is_rebuilt_too() {
        let mut watch = SaveWatch::new(Some(stamp(10, 1)));
        watch.settled_change(Some(stamp(20, 2)));
        watch.settled_change(Some(stamp(20, 2)));
        assert!(
            watch.settled_change(Some(stamp(30, 3))).is_none(),
            "the editor's later save starts a new settle"
        );
        assert_eq!(
            watch.settled_change(Some(stamp(30, 3))),
            Some(Some(stamp(20, 2))),
            "and is rebuilt in its own right"
        );
    }

    #[test]
    fn a_deleted_file_settles_without_content_to_read() {
        let mut watch = SaveWatch::new(Some(stamp(10, 1)));
        assert!(watch.settled_change(None).is_none());
        assert_eq!(
            watch.settled_change(None),
            Some(Some(stamp(10, 1))),
            "the caller is told the file changed, and reads nothing from it"
        );
        assert!(watch.quiet());
    }

    #[test]
    fn the_newest_export_is_the_edit() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"not an image").unwrap();
        std::fs::write(dir.path().join("Screenshot 1.png"), b"first").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(dir.path().join("Screenshot 2.png"), b"second").unwrap();

        // What the folder held before the watch began.
        let mut known = std::collections::HashSet::new();
        known.insert(std::ffi::OsString::from("Screenshot 1.png"));

        let newest = newest_export(dir.path(), &known);
        assert_eq!(
            newest.map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned()),
            Some("Screenshot 2.png".to_string()),
            "the last save wins, and a file that was already there never does"
        );
        assert!(
            newest_export(dir.path(), &listing(dir.path())).is_none(),
            "nothing new in the folder means nothing to adopt"
        );
    }

    #[test]
    fn an_export_is_adopted_once_it_has_settled_and_once_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("older.png"), b"older").unwrap();
        let mut watch = ExportWatch::new(dir.path().to_path_buf());
        assert_eq!(
            watch.settled(),
            None,
            "the first look only records what is already there"
        );

        let saved = dir.path().join("Screenshot 2026-10-30 at 09.52.28.png");
        std::fs::write(&saved, b"pixels").unwrap();
        assert_eq!(
            watch.settled(),
            None,
            "a file that has just appeared is not proof it is complete"
        );
        assert_eq!(watch.settled(), Some(saved.clone()));
        assert_eq!(watch.settled(), None, "the same export is not adopted twice");
    }

    #[test]
    fn a_second_export_is_adopted_in_its_own_right() {
        let dir = tempfile::tempdir().unwrap();
        let mut watch = ExportWatch::new(dir.path().to_path_buf());
        assert_eq!(watch.settled(), None, "an empty folder is still a snapshot");

        let first = dir.path().join("first.png");
        std::fs::write(&first, b"first").unwrap();
        assert_eq!(watch.settled(), None, "the new file is listed first");
        assert_eq!(watch.settled(), Some(first));

        std::thread::sleep(std::time::Duration::from_millis(20));
        let second = dir.path().join("second.png");
        std::fs::write(&second, b"second").unwrap();
        assert_eq!(watch.settled(), None, "the newer file starts its own settle");
        assert_eq!(watch.settled(), Some(second));
    }

    #[test]
    fn the_stores_own_files_are_never_taken_for_an_edit() {
        let dir = tempfile::tempdir().unwrap();
        let nothing_known = std::collections::HashSet::new();
        // What the store writes when it rebuilds a clip — and the editor can be made
        // to save into that very folder.
        std::fs::write(
            dir.path().join("0123456789abcdef0123456789abcdef.png"),
            b"image",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("0123456789abcdef0123456789abcdef.thumb.png"),
            b"thumb",
        )
        .unwrap();
        assert!(
            newest_export(dir.path(), &nothing_known).is_none(),
            "a rebuild must never feed the watch that asked for it"
        );

        std::fs::write(
            dir.path().join("Screenshot 2026-10-30 at 09.52.28.png"),
            b"edit",
        )
        .unwrap();
        let newest = newest_export(dir.path(), &nothing_known);
        assert_eq!(
            newest.map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned()),
            Some("Screenshot 2026-10-30 at 09.52.28.png".to_string()),
            "the editor's own file is still found beside them"
        );
    }

    /// "Copy all" has to stay in queue order, keep every text item, and carry an
    /// image in *both* rich flavours: Windows and macOS read one or the other
    /// depending on the application being pasted into.
    #[test]
    fn a_stack_copy_keeps_order_and_carries_images_as_rich_text() {
        let (store, _dir) = test_store();
        let text = insert_text(&store, "first line\nsecond line");
        let image = insert_image(&store, 7);
        store.stack_push(&[text]).unwrap();
        store
            .stack_push_lines(&["literal <tag> & {}".to_string()])
            .unwrap();
        store.stack_push(&[image]).unwrap();

        let document = build_stack_document(&store).unwrap();
        let plain: Vec<&str> = document.plain.split('\n').collect();
        assert_eq!(plain[0], "first line");
        assert_eq!(plain[1], "second line");
        assert_eq!(plain[2], "literal <tag> & {}");
        assert!(plain[3].ends_with(".png"), "got {:?}", plain[3]);
        assert_eq!(document.outcome.items, 3);
        assert_eq!(document.outcome.images, 1);
        assert_eq!(document.outcome.skipped, 0);

        assert!(document.html.contains("data:image/png;base64,"));
        assert!(document.html.contains("&lt;tag&gt; &amp; {}"));
        assert!(document.rtf.contains("\\pict\\pngblip"));
        assert!(document.rtf.contains("\\{"), "braces are escaped");
        assert!(document.rtf.ends_with('}'), "the document is closed");
    }

    #[test]
    fn an_empty_stack_has_nothing_to_copy() {
        let (store, _dir) = test_store();
        assert!(build_stack_document(&store).is_err());
    }

    /// RTF's `\uN?` carries a signed 16-bit value, so a UTF-16 unit above
    /// `0x7fff` — the surrogate pair of an emoji, many CJK characters — has to be
    /// written as its negative counterpart. Word discards the whole stream over an
    /// unusable one, and then pastes the next flavour down: the plain text, which
    /// is where the images' file paths came from.
    #[test]
    fn wide_code_units_are_spelled_as_signed_rtf_escapes() {
        assert_eq!(escape_rtf("\u{1f4ca}"), "\\u-10179?\\u-9014?");
        assert_eq!(escape_rtf("\u{8000}"), "\\u-32768?");
        // Units that already fit stay as themselves.
        assert_eq!(escape_rtf("\u{201c}x\u{201d}"), "\\u8220?x\\u8221?");
        assert_eq!(escape_rtf("\u{2026}"), "\\u8230?");
        // The metacharacters are still escaped.
        assert_eq!(escape_rtf("a{b}\\c\u{2014}"), "a\\{b\\}\\\\c\\u8212?");
    }

    /// The check that decides whether the RTF flavour is published at all.
    #[test]
    fn the_rtf_check_catches_what_a_reader_would_refuse() {
        assert!(rtf_looks_well_formed("{\\rtf1\\ansi\\u-10179?text\\par}"));
        assert!(rtf_looks_well_formed("{\\rtf1 a \\{ b \\} c \\\\ d}"));
        assert!(
            !rtf_looks_well_formed("{\\rtf1\\u55357?x}"),
            "an escape outside the signed range is exactly what Word rejects"
        );
        assert!(!rtf_looks_well_formed("{\\rtf1 still open"));
        assert!(!rtf_looks_well_formed("{\\rtf1} one too many }"));
    }

    #[test]
    fn a_file_url_keeps_the_path_readable_in_html() {
        let path = std::path::Path::new(r"Z:\kept\media\a picture.png");
        assert_eq!(
            file_url(path).unwrap(),
            "file:///Z:/kept/media/a%20picture.png"
        );
    }

    /// A 4K screenshot fits in a control word only until it is multiplied by 15;
    /// past that the goal has to be scaled down, and the aspect ratio with it.
    #[test]
    fn a_picture_too_wide_for_an_rtf_control_word_is_scaled_down() {
        let mut rtf = String::new();
        push_rtf_image(&mut rtf, &[0u8], Some(8000), Some(6000));
        assert!(rtf.contains("\\picwgoal32767"), "got {rtf}");
        assert!(rtf.contains("\\pichgoal24575"), "got {rtf}");
        assert!(rtf_looks_well_formed(&format!("{{{rtf}}}")));
    }

    /// Dropping the same file twice queues the clip that is already there rather
    /// than failing or making a second copy — which is what lets a stack hold a
    /// clip twice.
    #[test]
    fn a_dropped_file_maps_to_the_clip_it_creates_and_then_to_the_same_one() {
        let (store, _dir) = test_store();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "dropped body").unwrap();
        let paths = vec![file.to_string_lossy().into_owned()];

        let first = import_paths(&store, &paths).unwrap();
        assert_eq!(first.len(), 1);
        assert!(first[0].1, "the first drop creates a clip");

        let second = import_paths(&store, &paths).unwrap();
        assert_eq!(second[0].0, first[0].0, "the same file maps to the same clip");
        assert!(!second[0].1, "a duplicate is not counted as new");
    }

    /// A vector picture parses as UTF-8, so it used to become a text clip and
    /// paste its markup. It has to stay a file.
    #[test]
    fn a_dropped_svg_is_a_file_rather_than_text() {
        let dir = tempfile::tempdir().unwrap();
        let svg = dir.path().join("logo.svg");
        std::fs::write(&svg, r#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#).unwrap();
        assert!(
            read_text_file(&svg).is_none(),
            "a vector picture must not become a text clip"
        );

        let txt = dir.path().join("note.txt");
        std::fs::write(&txt, "plain words").unwrap();
        assert_eq!(read_text_file(&txt).as_deref(), Some("plain words"));
    }
}
