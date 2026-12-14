//! Kept — a local-only clipboard history for Windows.
//!
//! Architecture in one paragraph: a background thread watches the Windows
//! clipboard sequence number and writes new payloads into SQLite. The database
//! stores clip bodies and previews as plain text (an older encrypted format is
//! migrated on startup). A global
//! hotkey summons a frameless overlay window whose frontend talks to this backend
//! through the commands in [`commands`]. Image bytes live beside the database and
//! are served to the webview through a dedicated `media` URI scheme.

mod animated;
mod autocomplete;
mod backdrops;
mod capture;
mod clipboard;
mod color;
mod commands;
mod convert;
mod countdown;
mod crypto;
mod editor;
mod error;
mod faces;
mod giphy;
mod hashing;
mod hotkey;
mod keptcraft;
mod legacy;
mod markdown;
mod media;
mod media_cache;
mod media_editor;
mod media_editor_app;
mod media_editor_bridge;
#[cfg(not(windows))]
mod media_server;
#[cfg(target_os = "macos")]
mod macos_capture;
#[cfg(target_os = "macos")]
mod macos_clipboard;
#[cfg(target_os = "macos")]
mod macos_permissions;
mod models;
mod ocr;
mod palette;
mod paste;
mod picker;
mod preview;
mod printscreen;
mod qr;
mod recorder;
mod ruler;
mod search;
mod secrets;
mod settings;
mod sound;
mod sticky_app;
mod sticky_bridge;
mod storage;
mod stitch;
mod themes;
mod store;
mod tray;
#[cfg(windows)]
mod uia;
mod url_clean;
mod vault;
mod window;

use std::sync::Arc;

use tauri::{Emitter, Manager, RunEvent};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_global_shortcut::{Shortcut, ShortcutEvent, ShortcutState};

use crate::clipboard::Watcher;
use crate::store::Store;

/// State shared between the setup hook, the tray, the hotkey handler and the IPC
/// commands.
pub struct AppState {
    pub store: Arc<Store>,
    pub watcher: Arc<Watcher>,
    /// Local copies of media already served, so a cloud-backed history folder is
    /// not asked for the same thumbnail every time it scrolls past.
    pub media_cache: Arc<media_cache::MediaCache>,
    /// The screen recording in progress, shared by the toolbar, the floating
    /// controls and the shortcuts that stop or pause it.
    pub recorder: Arc<recorder::Recorder>,
}

/// The Tauri context for this process.
///
/// Expanded in exactly one place: `generate_context!` embeds an info-plist symbol
/// on macOS, so two expansions in one crate collide at link time. The process
/// picks one of [`run`] / [`run_media_editor`] and hands it the context.
pub fn context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

/// Entry point for the isolated media-editor child process (`kept --media-editor <manifest>`).
pub fn run_media_editor(manifest_path: &std::path::Path, context: tauri::Context<tauri::Wry>) {
    media_editor_app::run(manifest_path, context);
}

/// Entry point for the isolated sticky-window host process (`kept --sticky-host <manifest>`).
pub fn run_sticky_host(manifest_path: &std::path::Path, context: tauri::Context<tauri::Wry>) {
    sticky_app::run(manifest_path, context);
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run(context: tauri::Context<tauri::Wry>) {
    tauri::Builder::default()
        // Must be registered before anything else: it decides whether this process
        // is the instance that gets to own the tray icon and the global hotkey.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            // A second launch (Start Menu, taskbar, double-clicking the exe) should
            // surface the running instance rather than spawn a rival tray icon and
            // a shortcut that cannot register twice.
            log::info!("another instance was launched; showing the existing window");
            window::show(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(
            tauri_plugin_log::Builder::new()
                .level(log::LevelFilter::Info)
                .build(),
        )
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(on_shortcut)
                .build(),
        )
        // Serves image bytes to the webview. A custom scheme is used instead of the
        // asset protocol so no filesystem scope has to be granted to the frontend.
        .register_asynchronous_uri_scheme_protocol("media", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let path = request.uri().path().to_string();
            // Players ask for a range so they can seek; without it a video only
            // scrubs once the whole file has arrived.
            let range = request
                .headers()
                .get("range")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            std::thread::spawn(move || responder.respond(serve_media(&app, &path, range.as_deref())));
        })
        // Closing is hiding. This is a tray app whose entire value is being there
        // when the hotkey is pressed, so destroying the window on Alt+F4 would
        // silently kill the clipboard watcher. Quitting is the tray menu's job.
        .on_window_event(|win, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && win.label() == window::WINDOW_LABEL
            {
                api.prevent_close();
                if let Err(e) = win.hide() {
                    log::warn!("could not hide the window on close: {e}");
                }
            }
        })
        .setup(|app| {
            setup(app)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_clips,
            commands::get_clip,
            commands::get_stats,
            commands::set_clip_text,
            commands::set_clip_note,
            commands::set_clip_secret,
            commands::vault_status,
            commands::create_vault,
            commands::unlock_vault,
            commands::lock_vault,
            commands::change_vault_passphrase,
            commands::pick_screen_color,
            commands::open_ruler,
            ruler::ruler_setup,
            ruler::ruler_measurement_text,
            ruler::ruler_length_text,
            ruler::ruler_copy_measurement,
            ruler::ruler_set_locked,
            ruler::ruler_close,
            commands::ruler_context,
            commands::ruler_refresh,
            commands::ruler_patch,
            commands::ruler_copy,
            commands::ruler_lock,
            commands::ruler_overlay_close,
            commands::capture_screen_region,
            commands::capture_screen_window,
            commands::capture_whole_screen,
    commands::capture_previous_area,
    commands::capture_scrolling_window,
    commands::capture_text_region,
    commands::capture_qr_region,
    commands::cancel_capture_delay,
    commands::permissions,
    commands::request_permission,
    commands::open_record_bar,
    commands::record_toolchain,
    commands::install_ffmpeg,
    commands::record_status,
    commands::record_region,
    commands::record_window,
    commands::record_screen,
    commands::record_fixed,
    commands::record_fixed_area,
    commands::record_pause,
    commands::record_resume,
    commands::record_stop,
    commands::clip_length,
    commands::video_base,
            commands::open_settings_window,
            commands::open_settings_section,
            commands::open_add_clip_window,
    commands::open_wizard_window,
            commands::open_sticky_clip_window,
            commands::create_text_clip,
            commands::import_dropped_files,
            commands::stack_drop_files,
            commands::search_giphy,
            commands::copy_gif,
            commands::import_custom_gif,
            commands::copy_custom_gif,
            commands::load_link_preview,
            commands::copy_clip,
            commands::copy_video_file,
            commands::copy_video_url,
            commands::copy_video_path,
            commands::copy_file_paths,
            commands::copy_image_path,
            commands::copy_clip_thumbnail,
            commands::reveal_save_location,
            commands::set_pinned,
            commands::delete_clip,
            commands::delete_clips,
            commands::clear_history,
            commands::prune_history,
            commands::list_collections,
            commands::create_collection,
            commands::rename_collection,
            commands::delete_collection,
            commands::set_clip_collections,
            commands::set_clip_archive,
            commands::set_clip_saved_gif,
            commands::list_tags,
            commands::set_clip_tags,
            commands::rename_tag,
            commands::delete_tag,
            commands::set_tag_color,
            commands::set_pinned_many,
            commands::add_tags_many,
            commands::add_to_collection,
            commands::save_clip,
            commands::save_clip_as,
            commands::suggest_save_name,
            commands::save_clips,
            commands::export_gif,
            commands::export_gif_clip,
            commands::cancel_gif_export,
            commands::convert_clip,
            commands::convert_clip_to_clip,
            commands::convert_clips,
            commands::cancel_conversion,
            commands::suggest_convert_name,
            commands::open_media_editor,
            commands::export_markdown,
            commands::copy_text,
            commands::copy_clean_url,
            commands::copy_uncleaned_url,
            commands::copy_color,
            commands::save_color_palette,
            commands::open_url,
            commands::open_email,
            commands::reveal_path,
            commands::open_path,
    commands::report_error,
    commands::reveal_error_log,
            commands::get_rich_text,
            commands::capture_state,
            commands::pause_capture,
            commands::resume_capture,
            commands::set_collection_archived,
            commands::copy_ocr_text,
            commands::clip_qr,
            commands::create_qr_code,
            commands::keptcraft_release,
            commands::install_keptcraft,
            commands::themes_list,
            commands::theme_import,
            commands::theme_save,
            commands::theme_remove,
            commands::theme_background,
            commands::clip_notes,
            commands::ensure_color_scheme,
            commands::add_scheme_color,
            commands::reveal_clip,
commands::edit_clip,
commands::detect_keptcraft,
            commands::reveal_archive,
            commands::get_settings,
            commands::update_settings,
            commands::validate_hotkey,
            commands::hide_window,
            commands::toggle_window,
            commands::reveal_data_dir,
            commands::storage_info,
            commands::storage_cloud_service,
            commands::open_whats_new_window,
            commands::set_storage_dir,
            commands::history_is_empty,
            commands::stack_list,
            commands::stack_push,
            commands::stack_split,
            commands::stack_remove,
            commands::stack_clear,
            commands::stack_from_collection,
            commands::stack_copy_all,
            commands::stack_paste_all,
            commands::stack_paste_next,
            commands::open_stack_window,
            commands::close_stack_window,
            commands::quick_items,
            commands::quick_commit_clip,
            commands::quick_commit_text,
            commands::quick_close,
        ])
        .build(context)
        .expect("error while building the tauri application")
        .run(|app, event| {
            if let RunEvent::Exit = event {
                hotkey::release(app);
                autocomplete::stop();
                if let Some(state) = app.try_state::<AppState>() {
                    state.watcher.stop();
                }
                log::info!("shutting down");
            }
        });
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();

    let data_dir = app.path().app_data_dir()?;
    let default_dir = data_dir.clone();
    // Before anything reads the folder: an installation upgrading from Kept
    // keeps its history pointer in the old identifier's folder, and opening a store
    // first would create an empty database beside it.
    legacy::migrate_from_copypaste(&default_dir);
    let data_dir = storage::active_dir(&default_dir);
    log::info!("data directory: {}", data_dir.display());
    // Says up front whether the screenshot tools and auto-paste can work, so a
    // user reporting "nothing happens" can be answered from the log rather than
    // by guessing at System Settings.
    #[cfg(target_os = "macos")]
    log::info!(
        "macOS permissions: screen recording {}, accessibility {}",
        if macos_permissions::screen_recording_granted() {
            "granted"
        } else {
            "not granted"
        },
        if macos_permissions::accessibility_granted() {
            "granted"
        } else {
            "not granted"
        }
    );

    let store = Arc::new(Store::open(&data_dir)?);
    // The pictures behind the two top rows ship in the binary; the media folder has
    // to hold them before a preset that names one can draw it.
    match backdrops::install(store.media_dir()) {
        Ok(0) => {}
        Ok(count) => log::info!("stored {count} bundled theme picture(s)"),
        Err(e) => log::warn!("could not store the bundled theme pictures: {e}"),
    }
    // A move completed on the previous run: the old copy is no longer in use.
    storage::cleanup_previous(&default_dir, store.data_dir());
    media_editor_bridge::cleanup_stale_sessions();

    // Images captured before text recognition existed are processed once, in the
    // background, so startup never blocks on them.
    {
        let ocr_store = Arc::clone(&store);
        let ocr_app = handle.clone();
        let spawned = std::thread::Builder::new()
            .name("ocr-backfill".into())
            .spawn(move || {
                let processed = ocr_store.ocr_pending();
                if processed > 0 {
                    log::info!("recognised text in {processed} existing image(s)");
                    let _ = ocr_app.emit(clipboard::EVENT_HISTORY_CHANGED, ());
                }
                // Copied image files captured before their cards showed a preview.
                let previewed = ocr_store.file_thumbnails_pending();
                if previewed > 0 {
                    log::info!("previewed {previewed} copied image file(s)");
                    let _ = ocr_app.emit(clipboard::EVENT_HISTORY_CHANGED, ());
                }
                if !ocr_store.settings().detect_faces {
                    return;
                }
                let found = ocr_store.faces_pending();
                if found > 0 {
                    log::info!("looked for faces in {found} existing image(s)");
                    let _ = ocr_app.emit(clipboard::EVENT_HISTORY_CHANGED, ());
                }
            });
        if let Err(e) = spawned {
            log::warn!("could not start the image backfill thread: {e}");
        }
    }
    let watcher = Arc::new(Watcher::new());
    let settings = store.settings();

    // Retention is also enforced at capture time, but a database left untouched for
    // weeks should not stay oversized until the next copy happens.
    match store.prune() {
        Ok(0) => {}
        Ok(removed) => log::info!("startup retention pass removed {removed} clip(s)"),
        Err(e) => log::warn!("startup retention pass failed: {e}"),
    }

    app.manage(AppState {
        store: Arc::clone(&store),
        watcher: Arc::clone(&watcher),
        // The cache lives beside the app's own data, never in the history folder:
        // that may be the cloud drive this exists to take the load off.
        media_cache: Arc::new(media_cache::MediaCache::open(
            app.path().app_cache_dir()?.join("media"),
        )),
        recorder: Arc::new(recorder::Recorder::new()),
    });

    // WebKitGTK only plays a video from an address GStreamer has a source for, and
    // `media:` is not one: recordings are streamed from a loopback port instead.
    // Started after the state above so the handler can serve from it.
    #[cfg(not(windows))]
    if let Some(base) = media_server::start(handle.clone()) {
        log::info!("serving videos from {base}");
    }

    // Applied before the window is ever shown so the taskbar button matches the
    // saved setting from the very first paint.
    window::set_taskbar_visibility(&handle, settings.show_in_taskbar);
    // The config declares the window not-on-top; the preference decides.
    window::set_always_on_top(&handle, settings.always_on_top);
    // The main window starts hidden, so this paints the native background before
    // the first frame can show the platform default through it.
    window::apply_theme_background(&handle);

    if let Err(e) = tray::install(&handle) {
        // A missing tray icon degrades discoverability, but the hotkey still works.
        log::warn!("could not create the tray icon: {e}");
    }

    let bindings = hotkey::Bindings::from_settings(&settings);
    if let Err(e) = hotkey::apply(&handle, &hotkey::Bindings::default(), &bindings) {
        log::warn!("{e}");
        // The paste stack shortcut has a default, so another application owning it
        // would otherwise cost every capture shortcut on the first launch. It is
        // the newest and least essential of the opt-in set, so it gives way first.
        let without_stack = bindings.clone().without_stack_paste();
        if let Err(e) = hotkey::apply(&handle, &hotkey::Bindings::default(), &without_stack) {
            log::warn!("{e}");
            // A capture shortcut that another application owns, or a stale value
            // that no longer parses, must not cost the user the summon key.
            let summon_only = without_stack.without_capture_shortcuts();
            if let Err(e) = hotkey::apply(&handle, &hotkey::Bindings::default(), &summon_only) {
                log::warn!("{e}");
            }
        }
    }

    sync_autostart(&handle, settings.launch_at_login);
    watcher.start(handle.clone(), Arc::clone(&store));
    // Pastes started from Kept's own buttons paste into whatever the user was in
    // before they clicked, which only something watching the front can answer.
    paste::start_foreground_tracker(handle.clone());

    // Off unless the user asked for it, but adopted here so a stored "on" installs
    // the hook at launch rather than at the next settings write.
    autocomplete::apply(&handle, &settings);

    // Prepare the sticky host executable in the background so the first sticky
    // window does not wait for the copy/icon patch after a Kept update.
    crate::sticky_bridge::warm_up(&handle);

    // Stay out of the way on every launch except the very first, where the window
    // doubles as an explanation of what just installed itself.
    if !settings.start_hidden || store.is_empty() {
        window::show(&handle);
    }

    Ok(())
}

fn sync_autostart(app: &tauri::AppHandle, enabled: bool) {
    use tauri_plugin_autostart::ManagerExt;
    let manager = app.autolaunch();
    let outcome = if enabled {
        manager.enable()
    } else {
        manager.disable()
    };
    if let Err(e) = outcome {
        log::warn!("could not sync the launch-at-login setting: {e}");
    }
}

fn on_shortcut(app: &tauri::AppHandle, shortcut: &Shortcut, event: ShortcutEvent) {
    if event.state() != ShortcutState::Pressed {
        return;
    }
    // While the ruler is locked click-through it owns Esc globally, so the
    // overlay can be given its clicks back without reaching for the mouse.
    if shortcut.to_string().eq_ignore_ascii_case("escape") && ruler::unlock(app) {
        return;
    }
    let settings = app.state::<AppState>().store.settings();
    // The pause shortcut is a toggle and must never summon the window: it exists
    // for the moments when the user does not want anything recorded or shown.
    if shortcut
        .to_string()
        .eq_ignore_ascii_case(&settings.pause_hotkey)
    {
        commands::toggle_pause(app);
        return;
    }
    // Print Screen takes the default capture type, so the key and the header
    // split button always mean the same thing.
    if hotkey::is_print_screen(shortcut, &settings) {
        commands::run_capture_shortcut(app, hotkey::default_capture(&settings));
        return;
    }
    // A shortcut of its own for the small New clip window, for people who write
    // clips by hand often enough that the toolbar button is a detour.
    if hotkey::is_new_clip(shortcut, &settings) {
        window::show_add_clip(app, None);
        return;
    }
    // The paste stack pastes into another application, so only a global shortcut
    // can drive it while that application is in front.
    if hotkey::is_stack_paste(shortcut, &settings) {
        commands::stack_paste_next_from_shortcut(app);
        return;
    }
    // A capture shortcut runs the very command its toolbar button calls, so the
    // keyboard and the button cannot drift apart.
    if let Some(action) = hotkey::capture_action(shortcut, &settings) {
        commands::run_capture_shortcut(app, action);
        return;
    }
    // Recording is the one action that has to work while another app is in front,
    // which is exactly what a global shortcut is for.
    if let Some(action) = hotkey::record_action(shortcut, &settings) {
        commands::run_record_shortcut(app, action);
        return;
    }
    // Capture the outgoing foreground window *before* showing ours, so that a later
    // auto-paste knows where the keystroke should land.
    paste::capture_foreground(window::own_window_handle(app));
    window::toggle(app);
}

/// The bytes behind one media file, as the webview's scheme handler answers them.
///
/// Shared with the loopback server that plays videos on Linux, so the allowlist,
/// sealing, caching, content type and range handling exist once.
pub(crate) fn serve_media(
    app: &tauri::AppHandle,
    path: &str,
    range: Option<&str>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::Response;

    fn not_found() -> Response<Vec<u8>> {
        Response::builder()
            .status(404)
            .body(Vec::new())
            .expect("a static 404 response is always valid")
    }
    // Only the final segment matters: thumbnails and full images live in the same
    // directory under distinct names, so a bare file name is unambiguous. Taking
    // the last segment (rather than a fixed `/kind/name` shape) also lets the
    // frontend hand a plain name to `convertFileSrc`, which percent-encodes its
    // whole argument and would mangle an embedded separator.
    //
    // `media::resolve` is the allowlist that keeps traversal out.
    let name = path.rsplit('/').next().unwrap_or_default();

    let Some(state) = app.try_state::<AppState>() else {
        return not_found();
    };

    /// Builds the response for a full payload, answering a range request from it.
    ///
    /// File names are random UUIDs, so the bytes behind a name never change, which
    /// is what lets the window keep them.
    fn respond(bytes: &[u8], name: &str, range: Option<&str>) -> Response<Vec<u8>> {
        let content_type = media_content_type(name);
        let (status, body, content_range) = match range.and_then(|value| parse_range(value, bytes.len()))
        {
            Some((start, end)) => (
                206,
                bytes[start..=end].to_vec(),
                Some(format!("bytes {start}-{end}/{}", bytes.len())),
            ),
            None => (200, bytes.to_vec(), None),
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

    // Sealed media is decrypted per request and never cached, so its existence has
    // to be checked before anything local is handed out.
    if !state.store.media_is_sealed(name) {
        // Thumbnails are small and immutable: once read, they are served from the
        // local cache without touching the history folder at all. That is what makes
        // scrolling a history on a cloud drive keep up.
        if media_cache::is_thumbnail(name) {
            if let Some(bytes) = state.media_cache.thumbnail(name) {
                return respond(&bytes, name, range);
            }
        } else if media_cache::is_still(name) {
            if let Some(bytes) = state.media_cache.image(name) {
                return respond(&bytes, name, range);
            }
        }
    }

    if media::resolve(state.store.media_dir(), name).is_none() {
        return not_found();
    }
    // A cloud folder streams files on demand and reports failures while it is busy,
    // so reads are gated and retried rather than turned into a broken image.
    let bytes = match state
        .media_cache
        .read(|| state.store.media_bytes(name))
    {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return not_found(),
        Err(e) => {
            log::warn!("could not read {name} for the window: {e}");
            return not_found();
        }
    };
    if !state.store.media_is_sealed(name) {
        if media_cache::is_thumbnail(name) {
            state.media_cache.store_thumbnail(name, &bytes);
        } else if media_cache::is_still(name) {
            state.media_cache.store_image(name, &bytes);
        }
    }

    respond(&bytes, name, range)
}

/// The byte range a player asked for, clamped to the file.
///
/// Only the first range of a multi-range request is honoured: the media scheme
/// serves local files, and players ask for one range at a time.
pub(crate) fn parse_range(value: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let spec = value.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (start, end) = spec.split_once('-')?;
    let (start, end) = if start.trim().is_empty() {
        // `-500` means the last 500 bytes.
        let suffix: usize = end.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        (total.saturating_sub(suffix), total - 1)
    } else {
        let start: usize = start.parse().ok()?;
        let end = if end.trim().is_empty() {
            total - 1
        } else {
            end.parse::<usize>().ok()?.min(total - 1)
        };
        (start, end)
    };
    if start > end || start >= total {
        return None;
    }
    Some((start, end))
}

/// Content type for a media file, chosen by extension.
///
/// A `<video>` element refuses bytes labelled as an image, so the animation and
/// video assets each get their own type rather than the PNG default.
pub(crate) fn media_content_type(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".gif") {
        "image/gif"
    } else if lower.ends_with(".mp4") {
        "video/mp4"
    } else {
        "image/png"
    }
}

#[cfg(test)]
mod tests {
    use super::{media_content_type, parse_range};

    #[test]
    fn media_files_are_served_with_their_own_content_type() {
        assert_eq!(media_content_type("12.png"), "image/png");
        assert_eq!(media_content_type("12.thumb.png"), "image/png");
        assert_eq!(media_content_type("12.gif"), "image/gif");
        assert_eq!(media_content_type("12.mp4"), "video/mp4");
        assert_eq!(media_content_type("custom-abc.MP4"), "video/mp4");
    }

    #[test]
    fn a_range_request_is_clamped_to_the_file() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=100-", 1000), Some((100, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        // A player may ask for more than there is; the tail is what it gets.
        assert_eq!(parse_range("bytes=900-5000", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=0-0", 1000), Some((0, 0)));
        assert_eq!(parse_range("bytes=0-99,200-299", 1000), Some((0, 99)));
    }

    #[test]
    fn an_unusable_range_falls_back_to_the_whole_file() {
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=200-100", 1000), None);
        assert_eq!(parse_range("bytes=-0", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
        assert_eq!(parse_range("garbage", 1000), None);
        assert_eq!(parse_range("bytes=0-1", 0), None);
    }
}
