//! FFmpeg-backed media editing engine for Kept's isolated video & animated GIF editor.
//!
//! All heavy encoding runs through the FFmpeg binary discovered by [`crate::recorder::ffmpeg_path`].
//! The filtergraph builder is pure so every combination of trim, spatial crop, rotate/flip,
//! speed, reverse, resize, audio stripping, and output format can be unit-tested without
//! spawning a subprocess.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// Message returned when a render is cancelled by the user.
pub const RENDER_CANCELLED: &str = "render cancelled";

/// Output container / codec supported by Save As and history export.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputFormat {
    Mp4,
    Gif,
    Webm,
    Webp,
    Mov,
}

impl OutputFormat {
    pub fn supports_audio(self) -> bool {
        matches!(self, Self::Mp4 | Self::Webm | Self::Mov)
    }

    pub fn requires_even_dimensions(self) -> bool {
        matches!(self, Self::Mp4 | Self::Webm | Self::Mov)
    }
}

/// Spatial crop rectangle in source pixel coordinates (before rotation/flip).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Complete non-destructive edit specification sent from the editor UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditSpec {
    /// Trim start in milliseconds (inclusive).
    pub start_ms: u64,
    /// Trim end in milliseconds (0 or >= duration means full end).
    pub end_ms: u64,
    /// Optional spatial crop in source pixels.
    pub crop: Option<CropRect>,
    /// Clockwise rotation in degrees: 0, 90, 180, or 270.
    #[serde(default)]
    pub rotate: u16,
    #[serde(default)]
    pub flip_h: bool,
    #[serde(default)]
    pub flip_v: bool,
    /// Playback speed multiplier (clamped to 0.25..=4.0).
    #[serde(default = "default_speed")]
    pub speed: f64,
    #[serde(default)]
    pub reverse: bool,
    /// Strip audio track when true.
    #[serde(default)]
    pub mute: bool,
    /// Target output width in pixels (0 = keep current width).
    #[serde(default)]
    pub resize_width: u32,
    /// Target FPS for GIF / WebP (0 = keep source / default 15 for GIF).
    #[serde(default)]
    pub fps: u32,
    /// Output format.
    pub format: OutputFormat,
}

fn default_speed() -> f64 {
    1.0
}

impl EditSpec {
    /// Expected output duration in seconds, used to calculate progress percentage.
    pub fn expected_output_seconds(&self, source_duration_ms: u64) -> f64 {
        let start = self.start_ms.min(source_duration_ms);
        let end = if self.end_ms == 0 || self.end_ms > source_duration_ms {
            source_duration_ms
        } else {
            self.end_ms
        };
        let span_ms = end.saturating_sub(start);
        if span_ms == 0 {
            return 0.0;
        }
        let speed = self.speed.clamp(0.25, 4.0);
        (span_ms as f64 / 1000.0) / speed
    }
}

/// Metadata probed from the source video or animated GIF.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaInfo {
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub has_audio: bool,
    pub is_gif: bool,
}

/// Probes a video or GIF file using `ffmpeg -hide_banner -i <input>`.
pub fn probe_media(ffmpeg: &Path, input: &Path) -> Result<MediaInfo> {
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-i"])
        .arg(input)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_console(&mut command);

    let output = command
        .output()
        .map_err(|e| AppError::msg(format!("could not run FFmpeg to inspect media: {e}")))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut info = parse_ffmpeg_probe(&stderr, input);

    // Fallback to MP4 container header parser when FFmpeg reports N/A duration.
    if info.duration_ms == 0
        && let Some(ms) = crate::media::video_duration_ms(input)
    {
        info.duration_ms = ms;
    }

    if info.width == 0 || info.height == 0 {
        return Err(AppError::msg(format!(
            "could not read dimensions of {}",
            input.display()
        )));
    }
    Ok(info)
}

/// Parses FFmpeg's stderr banner for duration, resolution, FPS, and audio presence.
pub fn parse_ffmpeg_probe(stderr: &str, input: &Path) -> MediaInfo {
    let is_gif = input
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gif"));

    let mut duration_ms = 0u64;
    if let Some(at) = stderr.find("Duration:") {
        let rest = &stderr[at + "Duration:".len()..];
        if let Some(stamp) = rest.split(',').next() {
            let secs = timestamp_seconds(stamp);
            if secs > 0.0 {
                duration_ms = (secs * 1000.0).round() as u64;
            }
        }
    }

    let mut width = 0u32;
    let mut height = 0u32;
    let mut fps = 0.0f64;
    let mut has_audio = false;

    for line in stderr.lines() {
        let trimmed = line.trim();
        if trimmed.contains("Audio:") {
            has_audio = true;
        }
        if trimmed.contains("Video:") && width == 0 {
            if let Some((w, h)) = parse_dimensions(trimmed) {
                width = w;
                height = h;
            }
            if let Some(f) = parse_fps(trimmed) {
                fps = f;
            }
        }
    }

    if fps <= 0.0 {
        fps = if is_gif { 15.0 } else { 30.0 };
    }

    MediaInfo {
        duration_ms,
        width,
        height,
        fps,
        has_audio: has_audio && !is_gif,
        is_gif,
    }
}

fn parse_dimensions(video_line: &str) -> Option<(u32, u32)> {
    // Look for comma-separated tokens containing `<digits>x<digits>` (ignoring e.g. `0x0` or hex).
    for segment in video_line.split(',') {
        let token = segment.trim().split_whitespace().next().unwrap_or("");
        if let Some((w_str, h_str)) = token.split_once('x')
            && !w_str.is_empty()
            && !h_str.is_empty()
            && w_str.chars().all(|c| c.is_ascii_digit())
            && h_str.chars().all(|c| c.is_ascii_digit())
            && let (Ok(w), Ok(h)) = (w_str.parse::<u32>(), h_str.parse::<u32>())
            && w >= 2
            && h >= 2
        {
            return Some((w, h));
        }
    }
    None
}

fn parse_fps(video_line: &str) -> Option<f64> {
    for segment in video_line.split(',') {
        let s = segment.trim();
        if let Some(val) = s.strip_suffix(" fps")
            && let Ok(f) = val.trim().parse::<f64>()
            && f > 0.0
        {
            return Some(f);
        }
    }
    for segment in video_line.split(',') {
        let s = segment.trim();
        if let Some(val) = s.strip_suffix(" tbr")
            && let Ok(f) = val.trim().parse::<f64>()
            && f > 0.0
        {
            return Some(f);
        }
    }
    None
}

/// Converts an animated GIF into a fast, scrubbable MP4 proxy in `out` so the HTML5
/// `<video>` element can scrub, step frames, and preview playback speed smoothly.
/// Final exports still run against the original GIF.
pub fn build_gif_preview_proxy(ffmpeg: &Path, gif: &Path, out_mp4: &Path) -> Result<()> {
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(gif)
        .args([
            "-movflags",
            "+faststart",
            "-pix_fmt",
            "yuv420p",
            "-vf",
            "scale=trunc(iw/2)*2:trunc(ih/2)*2",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-crf",
            "18",
            "-an",
        ])
        .arg(out_mp4)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_console(&mut command);

    let output = command
        .output()
        .map_err(|e| AppError::msg(format!("could not build GIF preview proxy: {e}")))?;
    if !output.status.success() || !out_mp4.is_file() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::msg(format!(
            "could not build GIF preview: {}",
            first_line(&detail)
        )));
    }
    Ok(())
}

/// Generates evenly-spaced JPEG filmstrip thumbnails into `out_dir`, returning their file names
/// in chronological order.
pub fn generate_filmstrip(
    ffmpeg: &Path,
    input: &Path,
    duration_ms: u64,
    count: usize,
    out_dir: &Path,
) -> Result<Vec<String>> {
    std::fs::create_dir_all(out_dir)?;
    let count = count.clamp(1, 24);
    let secs = (duration_ms as f64 / 1000.0).max(0.1);
    let rate = (count as f64 / secs).max(0.05);
    let vf = format!("fps={rate:.4},scale=-1:64:flags=fast_bilinear");
    let pattern = out_dir.join("thumb_%02d.jpg");

    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(input)
        .args(["-vf", &vf, "-frames:v", &count.to_string(), "-q:v", "6"])
        .arg(&pattern)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_console(&mut command);

    let output = command
        .output()
        .map_err(|e| AppError::msg(format!("could not generate timeline thumbnails: {e}")))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        log::warn!("filmstrip generation failed: {}", first_line(&detail));
    }

    let mut names: Vec<String> = std::fs::read_dir(out_dir)?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("thumb_") && name.ends_with(".jpg") {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    Ok(names)
}

/// Builds the exact FFmpeg command-line arguments for an [`EditSpec`].
///
/// Pure function so every option combination can be unit-tested without FFmpeg.
pub fn build_edit_args(
    input: &Path,
    output: &Path,
    info: &MediaInfo,
    spec: &EditSpec,
) -> Result<Vec<String>> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ];

    let start_ms = spec.start_ms.min(info.duration_ms);
    let end_ms = if spec.end_ms == 0 || spec.end_ms > info.duration_ms {
        info.duration_ms
    } else {
        spec.end_ms
    };
    if info.duration_ms > 0 && end_ms <= start_ms {
        return Err(AppError::msg(
            "the end time has to be after the start time",
        ));
    }

    // Input-side seek before `-i` keeps decoding fast, and `-t` bounds what is buffered
    // (critical when `reverse` is enabled).
    if start_ms > 0 {
        args.push("-ss".into());
        args.push(format_ms_seconds(start_ms));
    }
    if info.duration_ms > 0 && (start_ms > 0 || end_ms < info.duration_ms) {
        let span_ms = end_ms.saturating_sub(start_ms);
        args.push("-t".into());
        args.push(format_ms_seconds(span_ms));
    }

    args.push("-i".into());
    args.push(input.to_string_lossy().into_owned());

    // Build video filter chain.
    let mut vfilters: Vec<String> = Vec::new();

    if let Some(crop) = spec.crop {
        let x = crop.x.min(info.width.saturating_sub(2));
        let y = crop.y.min(info.height.saturating_sub(2));
        let max_w = info.width.saturating_sub(x);
        let max_h = info.height.saturating_sub(y);
        let mut w = crop.width.clamp(2, max_w.max(2));
        let mut h = crop.height.clamp(2, max_h.max(2));
        if spec.format.requires_even_dimensions() {
            w = (w / 2) * 2;
            h = (h / 2) * 2;
            w = w.max(2);
            h = h.max(2);
        }
        vfilters.push(format!("crop={w}:{h}:{x}:{y}"));
    }

    match spec.rotate % 360 {
        90 => vfilters.push("transpose=1".into()),
        180 => {
            vfilters.push("hflip".into());
            vfilters.push("vflip".into());
        }
        270 => vfilters.push("transpose=2".into()),
        _ => {}
    }

    if spec.flip_h {
        vfilters.push("hflip".into());
    }
    if spec.flip_v {
        vfilters.push("vflip".into());
    }

    let speed = spec.speed.clamp(0.25, 4.0);
    if (speed - 1.0).abs() > 0.001 {
        let factor = 1.0 / speed;
        vfilters.push(format!("setpts={factor:.4}*PTS"));
    }

    if spec.reverse {
        vfilters.push("reverse".into());
    }

    if spec.resize_width > 0 {
        let target_w = spec.resize_width.clamp(16, 3_840);
        let target_w = if spec.format.requires_even_dimensions() {
            ((target_w / 2) * 2).max(16)
        } else {
            target_w
        };
        let height_expr = if spec.format.requires_even_dimensions() {
            "-2"
        } else {
            "-1"
        };
        vfilters.push(format!("scale={target_w}:{height_expr}:flags=lanczos"));
    } else if spec.format.requires_even_dimensions() {
        // Ensure even dimensions for yuv420p codecs even if source or crop was odd.
        vfilters.push("scale=trunc(iw/2)*2:trunc(ih/2)*2".into());
    }

    // Format-specific video filters and codec options.
    match spec.format {
        OutputFormat::Gif => {
            let fps = if spec.fps > 0 {
                spec.fps.clamp(5, 30)
            } else {
                15
            };
            vfilters.push(format!("fps={fps}"));
            let chain = format!(
                "{},split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=sierra2_4a",
                vfilters.join(",")
            );
            args.push("-vf".into());
            args.push(chain);
            args.push("-loop".into());
            args.push("0".into());
            args.push("-an".into());
        }
        OutputFormat::Webp => {
            let fps = if spec.fps > 0 {
                spec.fps.clamp(5, 30)
            } else {
                15
            };
            vfilters.push(format!("fps={fps}"));
            args.push("-vf".into());
            args.push(vfilters.join(","));
            args.extend([
                "-c:v".into(),
                "libwebp".into(),
                "-lossless".into(),
                "0".into(),
                "-q:v".into(),
                "75".into(),
                "-loop".into(),
                "0".into(),
                "-an".into(),
            ]);
        }
        OutputFormat::Mp4 => {
            if !vfilters.is_empty() {
                args.push("-vf".into());
                args.push(vfilters.join(","));
            }
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-crf".into(),
                "20".into(),
                "-preset".into(),
                "medium".into(),
                "-movflags".into(),
                "+faststart".into(),
            ]);
            push_audio_args(&mut args, info, spec, "aac");
        }
        OutputFormat::Mov => {
            if !vfilters.is_empty() {
                args.push("-vf".into());
                args.push(vfilters.join(","));
            }
            args.extend([
                "-c:v".into(),
                "libx264".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
                "-crf".into(),
                "20".into(),
                "-preset".into(),
                "medium".into(),
            ]);
            push_audio_args(&mut args, info, spec, "aac");
        }
        OutputFormat::Webm => {
            if !vfilters.is_empty() {
                args.push("-vf".into());
                args.push(vfilters.join(","));
            }
            args.extend([
                "-c:v".into(),
                "libvpx-vp9".into(),
                "-crf".into(),
                "30".into(),
                "-b:v".into(),
                "0".into(),
                "-pix_fmt".into(),
                "yuv420p".into(),
            ]);
            push_audio_args(&mut args, info, spec, "libopus");
        }
    }

    args.extend(["-progress".into(), "pipe:1".into(), "-nostats".into()]);
    args.push(output.to_string_lossy().into_owned());
    Ok(args)
}

fn push_audio_args(args: &mut Vec<String>, info: &MediaInfo, spec: &EditSpec, codec: &str) {
    if spec.mute || !info.has_audio || !spec.format.supports_audio() {
        args.push("-an".into());
        return;
    }

    let mut afilters: Vec<String> = Vec::new();
    let speed = spec.speed.clamp(0.25, 4.0);
    if (speed - 1.0).abs() > 0.001 {
        afilters.extend(atempo_chain(speed));
    }
    if spec.reverse {
        afilters.push("areverse".into());
    }
    if !afilters.is_empty() {
        args.push("-af".into());
        args.push(afilters.join(","));
    }
    args.push("-c:a".into());
    args.push(codec.into());
}

/// FFmpeg's `atempo` accepts `0.5..=2.0`, so speeds outside that range chain two stages.
pub fn atempo_chain(speed: f64) -> Vec<String> {
    let mut remaining = speed.clamp(0.25, 4.0);
    let mut stages = Vec::new();
    while remaining > 2.0 + 0.001 {
        stages.push("atempo=2.0".into());
        remaining /= 2.0;
    }
    while remaining < 0.5 - 0.001 {
        stages.push("atempo=0.5".into());
        remaining /= 0.5;
    }
    if (remaining - 1.0).abs() > 0.001 || stages.is_empty() {
        stages.push(format!("atempo={remaining:.4}"));
    }
    stages
}

/// Renders `input` to `output` according to `spec`, reporting percentage progress and
/// honouring `cancel`.
pub fn render_edit(
    ffmpeg: &Path,
    input: &Path,
    output: &Path,
    info: &MediaInfo,
    spec: &EditSpec,
    progress: &dyn Fn(u8),
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let args = build_edit_args(input, output, info, spec)?;
    let expected_secs = spec.expected_output_seconds(info.duration_ms);

    let mut command = Command::new(ffmpeg);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut command);

    let mut child = command
        .spawn()
        .map_err(|e| AppError::msg(format!("could not run FFmpeg: {e}")))?;

    let errors = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = std::io::Read::read_to_string(&mut pipe, &mut text);
            text
        })
    });

    let stopped = || cancel.is_some_and(|flag| flag.load(Ordering::Relaxed));
    let mut last = u8::MAX;
    if let Some(stdout) = child.stdout.take() {
        for line in std::io::BufReader::new(stdout).lines().map_while(|l| l.ok()) {
            if stopped() {
                let _ = child.kill();
                break;
            }
            let secs = if let Some(us) = line.strip_prefix("out_time_us=") {
                us.trim().parse::<f64>().ok().map(|v| v / 1_000_000.0)
            } else if let Some(stamp) = line.strip_prefix("out_time=") {
                Some(timestamp_seconds(stamp))
            } else {
                None
            };
            if let Some(elapsed) = secs
                && expected_secs > 0.0
            {
                let pct = ((elapsed / expected_secs) * 100.0).clamp(0.0, 99.0) as u8;
                if pct != last {
                    last = pct;
                    progress(pct);
                }
            }
        }
    }

    let status = child
        .wait()
        .map_err(|e| AppError::msg(format!("could not finish FFmpeg render: {e}")))?;

    if stopped() {
        let _ = std::fs::remove_file(output);
        return Err(AppError::msg(RENDER_CANCELLED));
    }

    if !status.success() || !output.is_file() {
        let _ = std::fs::remove_file(output);
        let detail = errors
            .and_then(|handle| handle.join().ok())
            .unwrap_or_default();
        return Err(AppError::msg(format!(
            "the file could not be rendered: {}",
            first_line(&detail)
        )));
    }
    progress(100);
    Ok(())
}

/// Extracts a single PNG frame at `time_ms`, applying active crop, rotation, and flip.
pub fn grab_frame(
    ffmpeg: &Path,
    input: &Path,
    out_png: &Path,
    info: &MediaInfo,
    time_ms: u64,
    crop: Option<CropRect>,
    rotate: u16,
    flip_h: bool,
    flip_v: bool,
) -> Result<()> {
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ];
    let clamped_ms = time_ms.min(info.duration_ms);
    if clamped_ms > 0 {
        args.push("-ss".into());
        args.push(format_ms_seconds(clamped_ms));
    }
    args.push("-i".into());
    args.push(input.to_string_lossy().into_owned());

    let mut vfilters: Vec<String> = Vec::new();
    if let Some(c) = crop {
        let x = c.x.min(info.width.saturating_sub(1));
        let y = c.y.min(info.height.saturating_sub(1));
        let w = c.width.clamp(1, info.width.saturating_sub(x).max(1));
        let h = c.height.clamp(1, info.height.saturating_sub(y).max(1));
        vfilters.push(format!("crop={w}:{h}:{x}:{y}"));
    }
    match rotate % 360 {
        90 => vfilters.push("transpose=1".into()),
        180 => {
            vfilters.push("hflip".into());
            vfilters.push("vflip".into());
        }
        270 => vfilters.push("transpose=2".into()),
        _ => {}
    }
    if flip_h {
        vfilters.push("hflip".into());
    }
    if flip_v {
        vfilters.push("vflip".into());
    }
    if !vfilters.is_empty() {
        args.push("-vf".into());
        args.push(vfilters.join(","));
    }

    args.extend(["-frames:v".into(), "1".into()]);
    args.push(out_png.to_string_lossy().into_owned());

    let mut command = Command::new(ffmpeg);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_console(&mut command);

    let output = command
        .output()
        .map_err(|e| AppError::msg(format!("could not run FFmpeg to grab frame: {e}")))?;
    if !output.status.success() || !out_png.is_file() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::msg(format!(
            "could not grab frame: {}",
            first_line(&detail)
        )));
    }
    Ok(())
}

/// Formats milliseconds as `SS.mmm` seconds for FFmpeg `-ss` / `-t`.
pub fn format_ms_seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}

fn timestamp_seconds(stamp: &str) -> f64 {
    let mut parts = stamp.trim().split(':');
    let (Some(hours), Some(minutes), Some(seconds)) = (parts.next(), parts.next(), parts.next())
    else {
        return 0.0;
    };
    let hours: f64 = hours.trim().parse().unwrap_or(0.0);
    let minutes: f64 = minutes.trim().parse().unwrap_or(0.0);
    let seconds: f64 = seconds.trim().parse().unwrap_or(0.0);
    hours * 3600.0 + minutes * 60.0 + seconds
}

fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("unknown FFmpeg error")
        .to_string()
}

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_command: &mut Command) {}

/// Session manifest written by the main Kept process and passed to the isolated
/// `--media-editor <manifest.json>` child process.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorSessionManifest {
    pub clip_id: i64,
    pub clip_title: String,
    pub source_path: PathBuf,
    pub is_gif: bool,
    pub ffmpeg_path: Option<PathBuf>,
    pub work_dir: PathBuf,
    /// Loopback URL (`http://127.0.0.1:<port>/editor-callback`) hosted by Kept.
    pub callback_url: String,
    /// Per-session bearer token required by the callback server.
    pub callback_token: String,
    /// Theme CSS custom properties (`--color-*`) so the child matches Kept with no flash.
    pub theme_vars: Vec<(String, String)>,
    /// Native window background hex color (e.g. `#0b0e14`).
    pub background_hex: String,
    /// Default save directory from Kept settings, if any.
    pub last_save_dir: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_video_info() -> MediaInfo {
        MediaInfo {
            duration_ms: 10_000,
            width: 1280,
            height: 720,
            fps: 30.0,
            has_audio: true,
            is_gif: false,
        }
    }

    fn base_spec(format: OutputFormat) -> EditSpec {
        EditSpec {
            start_ms: 0,
            end_ms: 10_000,
            crop: None,
            rotate: 0,
            flip_h: false,
            flip_v: false,
            speed: 1.0,
            reverse: false,
            mute: false,
            resize_width: 0,
            fps: 0,
            format,
        }
    }

    #[test]
    fn parses_typical_mp4_probe_output() {
        let stderr = r#"
Input #0, mov,mp4,m4a,3gp,3g2,mj2, from 'clip.mp4':
  Duration: 00:00:12.50, start: 0.000000, bitrate: 1420 kb/s
  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), 1920x1080, 1280 kb/s, 60 fps, 60 tbr, 15360 tbn
  Stream #0:1[0x2](und): Audio: aac (LC) (mp4a / 0x6134706D), 48000 Hz, stereo, fltp, 128 kb/s
"#;
        let info = parse_ffmpeg_probe(stderr, Path::new("clip.mp4"));
        assert_eq!(info.duration_ms, 12_500);
        assert_eq!(info.width, 1920);
        assert_eq!(info.height, 1080);
        assert!((info.fps - 60.0).abs() < 0.01);
        assert!(info.has_audio);
        assert!(!info.is_gif);
    }

    #[test]
    fn parses_gif_probe_output_without_audio() {
        let stderr = r#"
Input #0, gif, from 'anim.gif':
  Duration: 00:00:03.20, bitrate: 512 kb/s
  Stream #0:0: Video: gif, bgra, 480x270, 12.50 fps, 12.50 tbr, 100 tbn
"#;
        let info = parse_ffmpeg_probe(stderr, Path::new("anim.gif"));
        assert_eq!(info.duration_ms, 3_200);
        assert_eq!(info.width, 480);
        assert_eq!(info.height, 270);
        assert!((info.fps - 12.5).abs() < 0.01);
        assert!(!info.has_audio);
        assert!(info.is_gif);
    }

    #[test]
    fn builds_mp4_args_with_trim_crop_rotate_speed_and_reverse() {
        let info = sample_video_info();
        let mut spec = base_spec(OutputFormat::Mp4);
        spec.start_ms = 1_500;
        spec.end_ms = 6_500;
        spec.crop = Some(CropRect {
            x: 10,
            y: 20,
            width: 641,
            height: 361,
        });
        spec.rotate = 90;
        spec.flip_h = true;
        spec.speed = 2.0;
        spec.reverse = true;

        let args = build_edit_args(Path::new("in.mp4"), Path::new("out.mp4"), &info, &spec)
            .expect("args should build");
        let joined = args.join(" ");

        assert!(joined.contains("-ss 1.500 -t 5.000 -i in.mp4"));
        // Crop dimensions rounded to even for libx264.
        assert!(joined.contains("crop=640:360:10:20"));
        assert!(joined.contains("transpose=1"));
        assert!(joined.contains("hflip"));
        assert!(joined.contains("setpts=0.5000*PTS"));
        assert!(joined.contains("reverse"));
        assert!(joined.contains("-af atempo=2.0000,areverse"));
        assert!(joined.contains("-c:v libx264"));
        assert!(joined.contains("-c:a aac"));
    }

    #[test]
    fn builds_gif_args_with_palette_and_no_audio() {
        let info = sample_video_info();
        let mut spec = base_spec(OutputFormat::Gif);
        spec.fps = 12;
        spec.resize_width = 480;

        let args = build_edit_args(Path::new("in.mp4"), Path::new("out.gif"), &info, &spec)
            .expect("gif args should build");
        let joined = args.join(" ");

        assert!(joined.contains("scale=480:-1:flags=lanczos,fps=12,split[s0][s1]"));
        assert!(joined.contains("palettegen=stats_mode=diff"));
        assert!(joined.contains("-loop 0"));
        assert!(joined.contains("-an"));
    }

    #[test]
    fn builds_webm_webp_and_mov_formats() {
        let info = sample_video_info();

        let webm = build_edit_args(
            Path::new("in.mp4"),
            Path::new("out.webm"),
            &info,
            &base_spec(OutputFormat::Webm),
        )
        .unwrap()
        .join(" ");
        assert!(webm.contains("-c:v libvpx-vp9"));
        assert!(webm.contains("-c:a libopus"));

        let webp = build_edit_args(
            Path::new("in.mp4"),
            Path::new("out.webp"),
            &info,
            &base_spec(OutputFormat::Webp),
        )
        .unwrap()
        .join(" ");
        assert!(webp.contains("-c:v libwebp"));
        assert!(webp.contains("-an"));

        let mut mov_spec = base_spec(OutputFormat::Mov);
        mov_spec.mute = true;
        let mov = build_edit_args(Path::new("in.mp4"), Path::new("out.mov"), &info, &mov_spec)
            .unwrap()
            .join(" ");
        assert!(mov.contains("-c:v libx264"));
        assert!(mov.contains("-an"));
    }

    #[test]
    fn rejects_invalid_trim_range() {
        let info = sample_video_info();
        let mut spec = base_spec(OutputFormat::Mp4);
        spec.start_ms = 5_000;
        spec.end_ms = 5_000;
        assert!(build_edit_args(Path::new("in.mp4"), Path::new("out.mp4"), &info, &spec).is_err());
    }

    #[test]
    fn chains_atempo_outside_half_to_double() {
        assert_eq!(atempo_chain(4.0), vec!["atempo=2.0", "atempo=2.0000"]);
        assert_eq!(atempo_chain(0.25), vec!["atempo=0.5", "atempo=0.5000"]);
    }

    #[test]
    fn expected_duration_accounts_for_trim_and_speed() {
        let mut spec = base_spec(OutputFormat::Mp4);
        spec.start_ms = 2_000;
        spec.end_ms = 8_000;
        spec.speed = 2.0;
        assert!((spec.expected_output_seconds(10_000) - 3.0).abs() < 0.001);
    }
}
