//! Bridge between the main Kept process and isolated `--media-editor` child processes.
//!
//! Kept hosts a single token-authenticated loopback HTTP callback endpoint so any
//! isolated editor process can ask Kept to:
//! - `new_clip`: file a rendered MP4 or GIF as a new clip in history
//! - `replace_clip`: replace an existing clip's MP4/GIF and poster in place
//! - `grab_frame`: file an extracted PNG frame as a new image clip
//!
//! Because all SQLite writes happen inside Kept's own process, the child editor never
//! opens `copypaste.db` and cannot corrupt or lock Kept's history.

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use tauri::{AppHandle, Manager};

use crate::animated::MotionKind;
use crate::error::{AppError, Result};
use crate::media_editor::EditorSessionManifest;
use crate::media_editor_app::EditorCallbackPayload;
use crate::models::{ClipContent, NewClip};
use crate::{AppState, hashing, recorder};

struct CallbackServer {
    url: String,
    token: String,
}

static CALLBACK: OnceLock<CallbackServer> = OnceLock::new();

/// Ensures the loopback callback server is running and returns `(url, token)`.
fn ensure_callback_server(app: &AppHandle) -> Result<(&'static str, &'static str)> {
    if let Some(existing) = CALLBACK.get() {
        return Ok((&existing.url, &existing.token));
    }

    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| AppError::msg(format!("could not start editor callback listener: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| AppError::msg(format!("could not read callback listener port: {e}")))?
        .port();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let url = format!("http://127.0.0.1:{port}/editor-callback");

    let app_handle = app.clone();
    let expected_token = token.clone();
    std::thread::Builder::new()
        .name("editor-callback-server".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let app = app_handle.clone();
                let expected = expected_token.clone();
                let _ = std::thread::Builder::new()
                    .name("editor-callback-req".into())
                    .spawn(move || handle_connection(stream, &app, &expected));
            }
        })
        .map_err(|e| AppError::msg(format!("could not start editor callback thread: {e}")))?;

    let _ = CALLBACK.set(CallbackServer { url, token });
    let server = CALLBACK
        .get()
        .ok_or_else(|| AppError::msg("callback server failed to initialize"))?;
    Ok((&server.url, &server.token))
}

/// Spawns an isolated `kept --media-editor <manifest.json>` child process for `clip_id`.
pub fn launch(
    app: &AppHandle,
    state: &AppState,
    clip_id: i64,
    theme_vars: Vec<(String, String)>,
    background_hex: String,
) -> Result<()> {
    let store = Arc::clone(&state.store);
    let summary = store
        .summary(clip_id)
        .ok_or_else(|| AppError::NotFound(format!("clip {clip_id}")))?;
    if summary.media_locked {
        return Err(AppError::msg(
            "this clip is sealed in the vault — unlock the vault first",
        ));
    }

    let (kind, source_path) = store
        .motion(clip_id)
        .ok_or_else(|| AppError::msg("this clip has no video or animated GIF to edit"))?;
    if !source_path.is_file() {
        return Err(AppError::msg("the clip's media file is no longer on disk"));
    }

    let settings = store.settings();
    let ffmpeg_path = recorder::ffmpeg_path(&settings);
    let (callback_url, callback_token) = ensure_callback_server(app)?;

    let session_id = uuid::Uuid::new_v4().simple().to_string();
    let work_dir = std::env::temp_dir().join(format!("kept-media-editor-{session_id}"));
    std::fs::create_dir_all(&work_dir)?;

    let clip_title = if summary.preview.trim().is_empty() {
        format!("Clip #{clip_id}")
    } else {
        summary.preview.chars().take(48).collect()
    };

    let manifest = EditorSessionManifest {
        clip_id,
        clip_title,
        source_path,
        is_gif: !kind.is_video(),
        ffmpeg_path,
        work_dir: work_dir.clone(),
        callback_url: callback_url.to_string(),
        callback_token: callback_token.to_string(),
        theme_vars,
        background_hex,
        last_save_dir: if settings.last_save_dir.trim().is_empty() {
            None
        } else {
            Some(settings.last_save_dir.clone())
        },
    };

    let manifest_path = work_dir.join("manifest.json");
    let json = serde_json::to_string_pretty(&manifest)
        .map_err(|e| AppError::msg(format!("could not serialise editor session: {e}")))?;
    std::fs::write(&manifest_path, json)?;

    let exe = std::env::current_exe()
        .map_err(|e| AppError::msg(format!("could not locate Kept executable: {e}")))?;

    Command::new(exe)
        .arg("--media-editor")
        .arg(&manifest_path)
        .spawn()
        .map_err(|e| {
            let _ = std::fs::remove_dir_all(&work_dir);
            AppError::msg(format!("could not start the media editor process: {e}"))
        })?;

    log::info!("launched isolated media editor for clip {clip_id}");
    Ok(())
}

fn handle_connection(stream: TcpStream, app: &AppHandle, expected_token: &str) {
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
    if method != "POST" || target != "/editor-callback" {
        write_http(&mut out, 404, "Not Found");
        return;
    }

    let mut content_len: usize = 0;
    let mut token: Option<String> = None;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            } else if k.trim().eq_ignore_ascii_case("x-kept-token") {
                token = Some(v.trim().to_string());
            }
        }
    }

    if token.as_deref() != Some(expected_token) {
        write_http(&mut out, 401, "unauthorized");
        return;
    }
    if content_len == 0 || content_len > 256 * 1024 {
        write_http(&mut out, 400, "invalid payload size");
        return;
    }

    let mut body = vec![0u8; content_len];
    if reader.read_exact(&mut body).is_err() {
        write_http(&mut out, 400, "incomplete body");
        return;
    }

    let payload: EditorCallbackPayload = match serde_json::from_slice(&body) {
        Ok(p) => p,
        Err(e) => {
            write_http(&mut out, 400, &format!("invalid json: {e}"));
            return;
        }
    };

    match apply_callback(app, &payload) {
        Ok(msg) => write_http(&mut out, 200, &msg),
        Err(e) => write_http(&mut out, 500, &e.to_string()),
    }
}

fn apply_callback(app: &AppHandle, payload: &EditorCallbackPayload) -> Result<String> {
    let state = app.state::<AppState>();
    let store = Arc::clone(&state.store);
    let settings = store.settings();
    let file = &payload.file_path;
    if !file.is_file() {
        return Err(AppError::msg("the rendered file was not found"));
    }

    match payload.action.as_str() {
        "grab_frame" => {
            let decoded = image::open(file)
                .map_err(|e| AppError::msg(format!("could not read grabbed frame: {e}")))?
                .to_rgba8();
            let (width, height) = (decoded.width(), decoded.height());
            let new = build_clip(
                ClipContent::Image {
                    width,
                    height,
                    rgba: decoded.into_raw(),
                },
                Some("Media editor".into()),
            );
            store.insert_clip(new)?;
            crate::commands::notify_history_changed_pub(app);
            Ok("Saved frame as a new image clip.".into())
        }
        "new_clip" | "replace_clip" => {
            let motion_kind = match payload.kind.as_str() {
                "gif" => MotionKind::Gif,
                "mp4" => MotionKind::Video,
                other => return Err(AppError::msg(format!("unsupported clip kind: {other}"))),
            };
            let ffmpeg = recorder::ffmpeg_path(&settings)
                .ok_or_else(|| AppError::msg("FFmpeg was not found"))?;
            let poster_path = file.with_extension("poster.png");
            recorder::poster(&ffmpeg, file, &poster_path)?;
            let poster_rgba = image::open(&poster_path)
                .map_err(|e| AppError::msg(format!("could not read poster frame: {e}")))?
                .to_rgba8();
            let _ = std::fs::remove_file(&poster_path);
            let (width, height) = (poster_rgba.width(), poster_rgba.height());
            let media_bytes = std::fs::read(file)?;

            if payload.action == "replace_clip" {
                store.replace_motion_clip(
                    payload.clip_id,
                    motion_kind,
                    &media_bytes,
                    width,
                    height,
                    poster_rgba.as_raw(),
                )?;
                crate::commands::notify_history_changed_pub(app);
                Ok("Replaced clip in Kept.".into())
            } else {
                let source_label = if motion_kind.is_video() {
                    "Edited video"
                } else {
                    "Edited GIF"
                };
                let new = build_clip(
                    ClipContent::Image {
                        width,
                        height,
                        rgba: poster_rgba.into_raw(),
                    },
                    Some(source_label.into()),
                );
                let new_id = match store.insert_clip(new)? {
                    crate::store::InsertOutcome::Inserted(id)
                    | crate::store::InsertOutcome::Duplicate(id) => id,
                };
                store.attach_motion(new_id, motion_kind, &media_bytes)?;
                store.refresh(new_id)?;
                crate::commands::notify_history_changed_pub(app);
                Ok("Saved as a new clip in Kept.".into())
            }
        }
        other => Err(AppError::msg(format!("unknown editor action: {other}"))),
    }
}

fn build_clip(content: ClipContent, source_app: Option<String>) -> NewClip {
    let content_hash = hashing::of_content(&content);
    let preview = match &content {
        ClipContent::Image { width, height, .. } => format!("Image ({width}×{height})"),
        _ => String::new(),
    };
    NewClip {
        content,
        content_hash,
        source_app,
        search_text: String::new(),
        preview,
        html: None,
        rtf: None,
    }
}

fn write_http(out: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    let bytes = body.as_bytes();
    let _ = write!(
        out,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    let _ = out.write_all(bytes);
}

/// Removes any orphaned `kept-media-editor-*` temp directories older than 12 hours.
pub fn cleanup_stale_sessions() {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else {
        return;
    };
    let cutoff = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(12 * 3600));
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("kept-media-editor-") {
            continue;
        }
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .zip(cutoff)
            .is_none_or(|(modified, limit)| modified < limit);
        if stale {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn replace_motion_clip_updates_motion_bytes_and_dimensions() {
        let dir = std::env::temp_dir().join(format!(
            "kept-replace-motion-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::open(&dir).unwrap();

        let initial_rgba = vec![255u8; 4 * 4 * 4];
        let clip = build_clip(
            ClipContent::Image {
                width: 4,
                height: 4,
                rgba: initial_rgba,
            },
            Some("Test".into()),
        );
        let id = match store.insert_clip(clip).unwrap() {
            crate::store::InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.attach_motion(id, MotionKind::Video, b"old-mp4").unwrap();
        assert!(store.video_path(id).is_some());

        let new_rgba = vec![128u8; 8 * 6 * 4];
        store
            .replace_motion_clip(id, MotionKind::Gif, b"new-gif-bytes", 8, 6, &new_rgba)
            .unwrap();

        let (kind, path) = store.motion(id).expect("motion should exist");
        assert_eq!(kind, MotionKind::Gif);
        assert_eq!(std::fs::read(&path).unwrap(), b"new-gif-bytes");
        assert!(!store.media_dir().join(format!("{id}.mp4")).exists());

        let summary = store.summary(id).unwrap();
        assert_eq!(summary.width, Some(8));
        assert_eq!(summary.height, Some(6));
        assert!(summary.animated);
        assert!(!summary.video);

        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
