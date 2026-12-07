//! Self-contained child-process Tauri runtime for Kept's video & animated GIF editor.
//!
//! Launched via `kept --media-editor <manifest.json>` from [`crate::main`], *before*
//! `tauri-plugin-single-instance`, the tray icon, the clipboard watcher, or SQLite are
//! initialised. Heavy FFmpeg renders, webview memory, or an unexpected crash stay
//! completely isolated from the main Kept process.

use std::io::{BufRead, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use crate::error::{AppError, Result};
use crate::media_editor::{
    self, CropRect, EditSpec, EditorSessionManifest, MediaInfo, OutputFormat,
};

/// Event emitted while an export or save-to-Kept render is in progress.
pub const EVENT_EDITOR_PROGRESS: &str = "editor:progress";

/// Payload posted from the isolated editor back to Kept's loopback callback server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorCallbackPayload {
    /// `"new_clip"`, `"replace_clip"`, or `"grab_frame"`.
    pub action: String,
    pub clip_id: i64,
    /// Absolute path to the rendered file inside the session work directory.
    pub file_path: PathBuf,
    /// `"mp4"`, `"gif"`, or `"png"`.
    pub kind: String,
}

/// Information sent to the frontend when the media editor window boots.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorBootstrap {
    pub clip_id: i64,
    pub clip_title: String,
    pub is_gif: bool,
    pub ffmpeg_available: bool,
    pub info: Option<MediaInfo>,
    pub probe_error: Option<String>,
    /// URL serving the playable/scrubbable `<video>` stream (original MP4 or fast proxy for GIF).
    pub preview_url: Option<String>,
    /// Chronological filmstrip thumbnail URLs for the timeline.
    pub filmstrip_urls: Vec<String>,
    pub theme_vars: Vec<(String, String)>,
    pub last_save_dir: Option<String>,
}

struct EditorState {
    manifest: EditorSessionManifest,
    /// Loopback HTTP prefix (`http://127.0.0.1:<port>/<token>`) serving session files.
    media_base: String,
    /// Probed media metadata once ready.
    info: Mutex<Option<MediaInfo>>,
    /// Active render cancellation flag.
    cancel: Mutex<Option<Arc<AtomicBool>>>,
}

/// Entry point for `kept --media-editor <manifest.json>`.
pub fn run(manifest_path: &Path, context: tauri::Context<tauri::Wry>) {
    let raw = match std::fs::read_to_string(manifest_path) {
        Ok(raw) => raw,
        Err(e) => {
            eprintln!("could not read media editor session manifest: {e}");
            std::process::exit(1);
        }
    };
    let manifest: EditorSessionManifest = match serde_json::from_str(&raw) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("invalid media editor session manifest: {e}");
            std::process::exit(1);
        }
    };

    let bg = parse_hex_color(&manifest.background_hex).unwrap_or(tauri::window::Color(11, 14, 20, 255));
    let work_dir_for_server = manifest.work_dir.clone();
    let source_for_server = manifest.source_path.clone();
    let media_base = start_session_media_server(source_for_server, work_dir_for_server)
        .unwrap_or_default();

    let title = if manifest.is_gif {
        format!("Edit GIF — {}", manifest.clip_title)
    } else {
        format!("Edit Video — {}", manifest.clip_title)
    };
    let cleanup_dir = manifest.work_dir.clone();

    let state = EditorState {
        manifest,
        media_base,
        info: Mutex::new(None),
        cancel: Mutex::new(None),
    };

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(state)
        .setup(move |app| {
            let window = tauri::WebviewWindowBuilder::new(
                app,
                "media-editor",
                tauri::WebviewUrl::App("index.html?window=media-editor".into()),
            )
            .title(&title)
            .inner_size(1060.0, 740.0)
            .min_inner_size(740.0, 560.0)
            .background_color(bg)
            .center()
            .build()?;
            let _ = window.set_focus();
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            editor_bootstrap,
            editor_export_file,
            editor_save_to_kept,
            editor_grab_frame,
            editor_cancel_render,
        ])
        .build(context);

    match result {
        Ok(app) => {
            app.run(move |_handle, event| {
                if let tauri::RunEvent::Exit = event {
                    let _ = std::fs::remove_dir_all(&cleanup_dir);
                }
            });
        }
        Err(e) => {
            eprintln!("error while running Kept Media Editor: {e}");
            let _ = std::fs::remove_dir_all(&cleanup_dir);
            std::process::exit(1);
        }
    }
}

#[tauri::command]
async fn editor_bootstrap(state: State<'_, EditorState>) -> Result<EditorBootstrap> {
    let manifest = state.manifest.clone();
    let media_base = state.media_base.clone();

    let Some(ffmpeg) = manifest.ffmpeg_path.clone() else {
        return Ok(EditorBootstrap {
            clip_id: manifest.clip_id,
            clip_title: manifest.clip_title,
            is_gif: manifest.is_gif,
            ffmpeg_available: false,
            info: None,
            probe_error: Some(
                "FFmpeg was not found. Install it from Kept → Settings → Screen Recording.".into(),
            ),
            preview_url: None,
            filmstrip_urls: Vec::new(),
            theme_vars: manifest.theme_vars,
            last_save_dir: manifest.last_save_dir,
        });
    };

    let source = manifest.source_path.clone();
    let work_dir = manifest.work_dir.clone();
    let is_gif = manifest.is_gif;

    let prepared = tauri::async_runtime::spawn_blocking(move || {
        let info = media_editor::probe_media(&ffmpeg, &source)?;
        let preview_name = if is_gif {
            let proxy = work_dir.join("preview.mp4");
            media_editor::build_gif_preview_proxy(&ffmpeg, &source, &proxy)?;
            "preview.mp4".to_string()
        } else {
            "source".to_string()
        };

        let thumbs_dir = work_dir.join("thumbs");
        let proxy_path = work_dir.join("preview.mp4");
        let thumb_source = if is_gif { &proxy_path } else { &source };
        let thumb_names = media_editor::generate_filmstrip(
            &ffmpeg,
            thumb_source,
            info.duration_ms,
            12,
            &thumbs_dir,
        )
        .unwrap_or_default();

        Ok::<(MediaInfo, String, Vec<String>), AppError>((info, preview_name, thumb_names))
    })
    .await
    .map_err(|e| AppError::msg(format!("could not prepare media editor: {e}")))?;

    match prepared {
        Ok((info, preview_name, thumb_names)) => {
            if let Ok(mut slot) = state.info.lock() {
                *slot = Some(info.clone());
            }
            let preview_url = format!("{media_base}/{preview_name}");
            let filmstrip_urls = thumb_names
                .into_iter()
                .map(|n| format!("{media_base}/thumbs/{n}"))
                .collect();
            Ok(EditorBootstrap {
                clip_id: manifest.clip_id,
                clip_title: manifest.clip_title,
                is_gif: manifest.is_gif,
                ffmpeg_available: true,
                info: Some(info),
                probe_error: None,
                preview_url: Some(preview_url),
                filmstrip_urls,
                theme_vars: manifest.theme_vars,
                last_save_dir: manifest.last_save_dir,
            })
        }
        Err(e) => Ok(EditorBootstrap {
            clip_id: manifest.clip_id,
            clip_title: manifest.clip_title,
            is_gif: manifest.is_gif,
            ffmpeg_available: true,
            info: None,
            probe_error: Some(e.to_string()),
            preview_url: None,
            filmstrip_urls: Vec::new(),
            theme_vars: manifest.theme_vars,
            last_save_dir: manifest.last_save_dir,
        }),
    }
}

#[tauri::command]
async fn editor_export_file(
    app: AppHandle,
    state: State<'_, EditorState>,
    path: String,
    spec: EditSpec,
) -> Result<String> {
    let target = PathBuf::from(path.trim());
    if !target.is_absolute() {
        return Err(AppError::msg("choose an absolute file path"));
    }
    let ffmpeg = state
        .manifest
        .ffmpeg_path
        .clone()
        .ok_or_else(|| AppError::msg("FFmpeg is required to export media"))?;
    let info = state
        .info
        .lock()
        .ok()
        .and_then(|s| s.clone())
        .ok_or_else(|| AppError::msg("media has not finished loading yet"))?;
    let source = state.manifest.source_path.clone();

    let cancel = begin_cancel(&state);
    let cancel_worker = Arc::clone(&cancel);
    let report_app = app.clone();
    let target_clone = target.clone();

    let res = tauri::async_runtime::spawn_blocking(move || {
        let progress = |percent: u8| {
            let _ = report_app.emit(EVENT_EDITOR_PROGRESS, serde_json::json!({ "percent": percent }));
        };
        media_editor::render_edit(
            &ffmpeg,
            &source,
            &target_clone,
            &info,
            &spec,
            &progress,
            Some(&cancel_worker),
        )
    })
    .await
    .map_err(|e| AppError::msg(format!("render task failed: {e}")))?;

    clear_cancel(&state, &cancel);
    res?;
    Ok(target.to_string_lossy().into_owned())
}

#[tauri::command]
async fn editor_save_to_kept(
    app: AppHandle,
    state: State<'_, EditorState>,
    mode: String,
    mut spec: EditSpec,
) -> Result<String> {
    if mode != "new_clip" && mode != "replace_clip" {
        return Err(AppError::msg("mode must be new_clip or replace_clip"));
    }
    // History clips store either MP4 or GIF motion assets.
    let kind = match spec.format {
        OutputFormat::Gif => "gif",
        _ => {
            spec.format = OutputFormat::Mp4;
            "mp4"
        }
    };

    let ffmpeg = state
        .manifest
        .ffmpeg_path
        .clone()
        .ok_or_else(|| AppError::msg("FFmpeg is required to save edits"))?;
    let info = state
        .info
        .lock()
        .ok()
        .and_then(|s| s.clone())
        .ok_or_else(|| AppError::msg("media has not finished loading yet"))?;

    let source = state.manifest.source_path.clone();
    let out_file = state
        .manifest
        .work_dir
        .join(format!("out-{}.{kind}", uuid::Uuid::new_v4().simple()));

    let cancel = begin_cancel(&state);
    let cancel_worker = Arc::clone(&cancel);
    let report_app = app.clone();
    let out_clone = out_file.clone();

    let res = tauri::async_runtime::spawn_blocking(move || {
        let progress = |percent: u8| {
            let _ = report_app.emit(EVENT_EDITOR_PROGRESS, serde_json::json!({ "percent": percent }));
        };
        media_editor::render_edit(
            &ffmpeg,
            &source,
            &out_clone,
            &info,
            &spec,
            &progress,
            Some(&cancel_worker),
        )
    })
    .await
    .map_err(|e| AppError::msg(format!("render task failed: {e}")))?;

    clear_cancel(&state, &cancel);
    res?;

    let payload = EditorCallbackPayload {
        action: mode.clone(),
        clip_id: state.manifest.clip_id,
        file_path: out_file.clone(),
        kind: kind.to_string(),
    };
    let response = post_callback(
        &state.manifest.callback_url,
        &state.manifest.callback_token,
        &payload,
    )
    .await;
    let _ = std::fs::remove_file(&out_file);
    response
}

#[tauri::command]
async fn editor_grab_frame(
    state: State<'_, EditorState>,
    time_ms: u64,
    crop: Option<CropRect>,
    rotate: u16,
    flip_h: bool,
    flip_v: bool,
) -> Result<String> {
    let ffmpeg = state
        .manifest
        .ffmpeg_path
        .clone()
        .ok_or_else(|| AppError::msg("FFmpeg is required to grab a frame"))?;
    let info = state
        .info
        .lock()
        .ok()
        .and_then(|s| s.clone())
        .ok_or_else(|| AppError::msg("media has not finished loading yet"))?;
    let source = state.manifest.source_path.clone();
    let out_png = state
        .manifest
        .work_dir
        .join(format!("frame-{}.png", uuid::Uuid::new_v4().simple()));
    let out_clone = out_png.clone();

    tauri::async_runtime::spawn_blocking(move || {
        media_editor::grab_frame(
            &ffmpeg, &source, &out_clone, &info, time_ms, crop, rotate, flip_h, flip_v,
        )
    })
    .await
    .map_err(|e| AppError::msg(format!("frame grab failed: {e}")))??;

    let payload = EditorCallbackPayload {
        action: "grab_frame".into(),
        clip_id: state.manifest.clip_id,
        file_path: out_png.clone(),
        kind: "png".into(),
    };
    let response = post_callback(
        &state.manifest.callback_url,
        &state.manifest.callback_token,
        &payload,
    )
    .await;
    let _ = std::fs::remove_file(&out_png);
    response
}

#[tauri::command]
fn editor_cancel_render(state: State<'_, EditorState>) {
    if let Ok(slot) = state.cancel.lock()
        && let Some(flag) = slot.as_ref()
    {
        flag.store(true, Ordering::Relaxed);
    }
}

fn begin_cancel(state: &EditorState) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    if let Ok(mut slot) = state.cancel.lock() {
        *slot = Some(Arc::clone(&flag));
    }
    flag
}

fn clear_cancel(state: &EditorState, flag: &Arc<AtomicBool>) {
    if let Ok(mut slot) = state.cancel.lock()
        && slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, flag))
    {
        *slot = None;
    }
}

async fn post_callback(
    url: &str,
    token: &str,
    payload: &EditorCallbackPayload,
) -> Result<String> {
    let client = reqwest::Client::new();
    let resp = client
        .post(url)
        .header("X-Kept-Token", token)
        .json(payload)
        .send()
        .await
        .map_err(|e| {
            AppError::msg(format!(
                "could not reach Kept to save the clip (is Kept still running?): {e}"
            ))
        })?;

    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AppError::msg(if body.trim().is_empty() {
            format!("Kept refused the save (HTTP {status})")
        } else {
            body.trim().to_string()
        }));
    }
    Ok(if body.trim().is_empty() {
        "Saved to Kept.".into()
    } else {
        body.trim().to_string()
    })
}

/// Starts a tiny loopback HTTP server restricted strictly to the session's source file
/// and working directory, supporting HTTP Range requests so `<video>` seeks instantaneously.
fn start_session_media_server(source: PathBuf, work_dir: PathBuf) -> Option<String> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let base = format!("http://127.0.0.1:{port}/{token}");
    let serving_token = token.clone();

    std::thread::Builder::new()
        .name("editor-media-server".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let source = source.clone();
                let work_dir = work_dir.clone();
                let token = serving_token.clone();
                let _ = std::thread::Builder::new()
                    .name("editor-media-req".into())
                    .spawn(move || serve_session_request(stream, &token, &source, &work_dir));
            }
        })
        .ok()?;

    Some(base)
}

fn serve_session_request(stream: TcpStream, token: &str, source: &Path, work_dir: &Path) {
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
    if method != "GET" && method != "HEAD" {
        let _ = write!(out, "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n");
        return;
    }

    let mut range_header: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("range")
        {
            range_header = Some(v.trim().to_string());
        }
    }

    let path_only = target.split('?').next().unwrap_or(target);
    let prefix = format!("/{token}/");
    let Some(rel) = path_only.strip_prefix(&prefix) else {
        let _ = write!(out, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    if rel.contains("..") || rel.contains('\\') {
        let _ = write!(out, "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        return;
    }

    let file_path = if rel == "source" {
        source.to_path_buf()
    } else if rel == "preview.mp4" {
        work_dir.join("preview.mp4")
    } else if let Some(thumb) = rel.strip_prefix("thumbs/") {
        if thumb.contains('/') || thumb.contains("..") {
            let _ = write!(out, "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
            return;
        }
        work_dir.join("thumbs").join(thumb)
    } else {
        let _ = write!(out, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return;
    };

    let Ok(mut file) = std::fs::File::open(&file_path) else {
        let _ = write!(out, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    let total_len = meta.len();
    let content_type = match file_path.extension().and_then(|e| e.to_str()) {
        Some(e) if e.eq_ignore_ascii_case("mp4") => "video/mp4",
        Some(e) if e.eq_ignore_ascii_case("gif") => "image/gif",
        Some(e) if e.eq_ignore_ascii_case("jpg") || e.eq_ignore_ascii_case("jpeg") => "image/jpeg",
        Some(e) if e.eq_ignore_ascii_case("png") => "image/png",
        _ => "application/octet-stream",
    };

    let (status_line, start, end) = if let Some(range) = range_header
        && let Some((s, e)) = parse_byte_range(&range, total_len)
    {
        ("HTTP/1.1 206 Partial Content", s, e)
    } else {
        ("HTTP/1.1 200 OK", 0, total_len.saturating_sub(1))
    };

    let len = if total_len == 0 { 0 } else { end - start + 1 };
    let mut header = format!(
        "{status_line}\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nContent-Length: {len}\r\nAccess-Control-Allow-Origin: *\r\n"
    );
    if status_line.starts_with("HTTP/1.1 206") {
        header.push_str(&format!("Content-Range: bytes {start}-{end}/{total_len}\r\n"));
    }
    header.push_str("Connection: close\r\n\r\n");

    if out.write_all(header.as_bytes()).is_err() || method == "HEAD" || len == 0 {
        return;
    }

    if file.seek(SeekFrom::Start(start)).is_err() {
        return;
    }
    let mut remaining = len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        match file.read(&mut buf[..to_read]) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.write_all(&buf[..n]).is_err() {
                    break;
                }
                remaining -= n as u64;
            }
        }
    }
}

fn parse_byte_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.strip_prefix("bytes=")?.split(',').next()?.trim();
    let (s_str, e_str) = spec.split_once('-')?;
    if s_str.is_empty() {
        let suffix: u64 = e_str.parse().ok()?;
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s_str.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if e_str.is_empty() {
        total - 1
    } else {
        e_str.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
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
