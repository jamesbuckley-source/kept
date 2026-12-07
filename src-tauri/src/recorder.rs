//! Screen recording, encoded by an ffmpeg that is already on the machine.
//!
//! The app ships no encoder: H.264 with two audio sources is thousands of lines of
//! platform API that ffmpeg has already written, and a static build would cost more
//! than the rest of the installer put together. So this module owns the *session*
//! — discovery, arguments, pausing and concatenation — and nothing else. It writes
//! an MP4 to a temporary folder and hands the path back; turning that into a video
//! clip is the commands module's job, so a recording lands in the history through
//! exactly the same store path as any other clip.
//!
//! Pausing is a segment boundary rather than an encoder feature: ffmpeg cannot
//! pause, so `pause` closes the current file with the same `q` the encoder answers
//! to a keypress, and `resume` starts the next one. `stop` joins the segments with
//! the concat demuxer, which is a copy and so costs no quality.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::capture::Rect;
use crate::error::{AppError, Result};
use crate::settings::Settings;

/// How long the encoder is given to close its file after being asked to stop.
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
/// Poll interval while waiting for that.
const STOP_POLL: Duration = Duration::from_millis(40);
/// The audio device a winget install of FFmpeg is looked for under.
#[cfg(windows)]
const WINGET_PREFIX: &str = "gyan.ffmpeg";

/// One recording request, already resolved to a rectangle on the desktop.
#[derive(Debug, Clone)]
pub struct RecordRequest {
    pub rect: Rect,
    pub mouse: bool,
    /// DirectShow device name; empty records silent video.
    pub audio: String,
    pub fps: u32,
}

/// What the toolbar and the floating controls show.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordStatus {
    /// "idle", "recording" or "paused".
    pub phase: &'static str,
    /// Milliseconds recorded so far, pauses excluded.
    pub elapsed_ms: u64,
}

impl RecordStatus {
    const IDLE: Self = Self {
        phase: "idle",
        elapsed_ms: 0,
    };
}

/// A finished recording waiting to be turned into a clip.
pub struct Finished {
    pub video: PathBuf,
    pub width: u32,
    pub height: u32,
    /// Removed once the MP4 has been moved into the history's media folder.
    folder: PathBuf,
}

impl Finished {
    /// Drops the temporary folder, after the video has been filed away.
    pub fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

impl Drop for Finished {
    fn drop(&mut self) {
        // Belt and braces: a caller that never files the video must not leak it in
        // the temp folder for the rest of the session.
        if self.folder.is_dir() {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }
}

/// The recording in progress, if any.
pub struct Recorder {
    inner: Mutex<Option<Session>>,
}

impl Default for Recorder {
    fn default() -> Self {
        Self::new()
    }
}

impl Recorder {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }

    pub fn status(&self) -> RecordStatus {
        let slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_ref() {
            None => RecordStatus::IDLE,
            Some(session) => RecordStatus {
                phase: if session.paused_at.is_some() {
                    "paused"
                } else {
                    "recording"
                },
                elapsed_ms: session.elapsed().as_millis() as u64,
            },
        }
    }

    /// Opens the first segment. `ffmpeg` is the encoder the caller resolved, so a
    /// missing one has already been reported in its own words.
    pub fn start(&self, ffmpeg: &Path, request: RecordRequest) -> Result<()> {
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_some() {
            return Err(AppError::msg("a recording is already running"));
        }
        if request.rect.is_empty() {
            return Err(AppError::msg("there is nothing on screen to record"));
        }
        // AVFoundation waits for frames that a missing grant never delivers, so a
        // recording started without it looks like it is running and saves nothing.
        #[cfg(target_os = "macos")]
        if !crate::macos_permissions::screen_recording_granted() {
            return Err(crate::macos_permissions::screen_recording_denied());
        }
        let folder = std::env::temp_dir().join(format!(
            "kept-record-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&folder)?;
        let mut session = Session {
            folder,
            ffmpeg: ffmpeg.to_path_buf(),
            segments: Vec::new(),
            child: None,
            request,
            started: Instant::now(),
            paused_for: Duration::ZERO,
            paused_at: None,
            #[cfg(windows)]
            outline: None,
        };
        if let Err(e) = session.spawn_segment() {
            let _ = std::fs::remove_dir_all(&session.folder);
            return Err(e);
        }
        // Raised after the encoder is running, so a failure to start never leaves a
        // frame blinking around nothing.
        #[cfg(windows)]
        {
            session.outline = crate::capture::RecordOutline::show(session.request.rect);
        }
        *slot = Some(session);
        Ok(())
    }

    pub fn pause(&self) -> Result<()> {
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let session = slot
            .as_mut()
            .ok_or_else(|| AppError::msg("there is no recording to pause"))?;
        if session.paused_at.is_some() {
            return Ok(());
        }
        session.close_segment();
        session.paused_at = Some(Instant::now());
        Ok(())
    }

    pub fn resume(&self) -> Result<()> {
        let mut slot = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let session = slot
            .as_mut()
            .ok_or_else(|| AppError::msg("there is no recording to resume"))?;
        let Some(paused_at) = session.paused_at.take() else {
            return Ok(());
        };
        session.paused_for += paused_at.elapsed();
        session.spawn_segment()
    }

    /// Closes the recording and returns the joined file, or `None` when nothing
    /// was ever recorded.
    pub fn stop(&self) -> Result<Option<Finished>> {
        // The session is taken out of the lock before the encoder is closed: that
        // wait can last seconds, and a status poll must not be stuck behind it.
        let session = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(mut session) = session else {
            return Ok(None);
        };
        session.close_segment();
        if session.segments.is_empty() {
            let _ = std::fs::remove_dir_all(&session.folder);
            return Ok(None);
        }
        let video = session.join_segments()?;
        let rect = even_rect(session.request.rect);
        Ok(Some(Finished {
            video,
            width: rect.width().max(0) as u32,
            height: rect.height().max(0) as u32,
            folder: session.folder,
        }))
    }
}

struct Session {
    folder: PathBuf,
    ffmpeg: PathBuf,
    segments: Vec<PathBuf>,
    child: Option<Child>,
    request: RecordRequest,
    started: Instant,
    paused_for: Duration,
    paused_at: Option<Instant>,
    /// The blinking frame around the area being recorded, dropped with the session.
    #[cfg(windows)]
    outline: Option<crate::capture::RecordOutline>,
}

impl Session {
    fn elapsed(&self) -> Duration {
        let running = self
            .paused_at
            .map(|paused_at| paused_at.elapsed())
            .unwrap_or_default();
        self.started
            .elapsed()
            .saturating_sub(self.paused_for)
            .saturating_sub(running)
    }

    fn spawn_segment(&mut self) -> Result<()> {
        let out = self.folder.join(format!("{:03}.mp4", self.segments.len()));
        let mut command = Command::new(&self.ffmpeg);
        command
            .args(segment_args(&self.request, &out))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        hide_console(&mut command);
        let mut child = command
            .spawn()
            .map_err(|e| AppError::msg(format!("could not start FFmpeg: {e}")))?;
        // Drained on its own thread: a full stderr pipe would stall the encoder.
        if let Some(stderr) = child.stderr.take() {
            std::thread::spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(|line| line.ok()) {
                    log::warn!("ffmpeg: {line}");
                }
            });
        }
        self.segments.push(out);
        self.child = Some(child);
        Ok(())
    }

    /// Asks the encoder to close its file, then makes sure it did.
    fn close_segment(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Some(stdin) = child.stdin.as_mut() {
            let _ = stdin.write_all(b"q\n");
            let _ = stdin.flush();
        }
        // `q` is answered once the file's index is written; killing sooner would
        // leave an unplayable segment.
        let deadline = Instant::now() + STOP_TIMEOUT;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(STOP_POLL),
                Err(e) => {
                    log::warn!("could not wait for FFmpeg: {e}");
                    break;
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    /// Joins the segments into one file, or renames the single one.
    fn join_segments(&mut self) -> Result<PathBuf> {
        let out = self.folder.join("recording.mp4");
        if self.segments.len() == 1 {
            std::fs::rename(&self.segments[0], &out)?;
            return Ok(out);
        }
        let list = self.folder.join("segments.txt");
        let mut body = String::new();
        for segment in &self.segments {
            // The concat demuxer wants forward slashes and an escaped quote.
            let path = segment.to_string_lossy().replace('\\', "/").replace('\'', "'\\''");
            body.push_str(&format!("file '{path}'\n"));
        }
        std::fs::write(&list, body)?;

        let mut command = Command::new(&self.ffmpeg);
        command
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
            ])
            .arg(&list)
            .args(["-c", "copy", "-movflags", "+faststart"])
            .arg(&out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        hide_console(&mut command);
        let output = command
            .output()
            .map_err(|e| AppError::msg(format!("could not join the recording: {e}")))?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            return Err(AppError::msg(format!(
                "could not join the recording: {}",
                first_line(&detail)
            )));
        }
        Ok(out)
    }
}

/// The arguments for one segment: the desktop for the pixels, the chosen device
/// for the sound.
///
/// Kept separate from the process so the shape ffmpeg is handed can be tested.
pub fn segment_args(request: &RecordRequest, out: &Path) -> Vec<String> {
    let rect = even_rect(request.rect);
    let fps = request.fps.clamp(5, 60);
    let mut args: Vec<String> = vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ];
    args.extend(capture_input(rect, fps, request.mouse));
    // Only Windows has a device picker to choose from, so only Windows records a
    // device alongside the desktop.
    #[cfg(windows)]
    let audio = request.audio.trim();
    #[cfg(not(windows))]
    let audio = "";
    if !audio.is_empty() {
        args.extend([
            "-f".into(),
            "dshow".into(),
            "-i".into(),
            format!("audio={audio}"),
        ]);
    }
    args.extend([
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "veryfast".into(),
        "-crf".into(),
        "23".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        // A keyframe every two seconds keeps the pause segments cheap to join and
        // the result seekable.
        "-g".into(),
        (fps * 2).to_string(),
    ]);
    if !audio.is_empty() {
        args.extend([
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "128k".into(),
            "-ac".into(),
            "2".into(),
        ]);
    }
    args.push(out.to_string_lossy().into_owned());
    args
}

/// The desktop pixels for one segment: gdigrab, which takes the rectangle as
/// separate flags.
#[cfg(windows)]
fn capture_input(rect: Rect, fps: u32, mouse: bool) -> Vec<String> {
    vec![
        "-f".into(),
        "gdigrab".into(),
        "-framerate".into(),
        fps.to_string(),
        "-draw_mouse".into(),
        if mouse { "1" } else { "0" }.into(),
        "-offset_x".into(),
        rect.left.to_string(),
        "-offset_y".into(),
        rect.top.to_string(),
        "-video_size".into(),
        format!("{}x{}", rect.width(), rect.height()),
        "-i".into(),
        "desktop".into(),
    ]
}

/// The same pixels from X11: x11grab carries the origin inside the input name
/// (`:99+100,200`) rather than in flags of its own.
#[cfg(target_os = "linux")]
fn capture_input(rect: Rect, fps: u32, mouse: bool) -> Vec<String> {
    let display = std::env::var("DISPLAY")
        .ok()
        .filter(|display| !display.trim().is_empty())
        .unwrap_or_else(|| ":0".into());
    vec![
        "-f".into(),
        "x11grab".into(),
        "-framerate".into(),
        fps.to_string(),
        "-draw_mouse".into(),
        if mouse { "1" } else { "0" }.into(),
        // Odd sizes are already evened out, so this is the frame x11grab produces.
        "-video_size".into(),
        format!("{}x{}", rect.width(), rect.height()),
        "-i".into(),
        format!("{display}+{},{}", rect.left, rect.top),
    ]
}

/// The desktop pixels on macOS: AVFoundation's screen device, which is named
/// rather than indexed so a machine with more than one camera cannot shift it.
///
/// The device records a whole screen and has no rectangle of its own, which is why
/// region and window recording are refused on macOS for now; the rectangle this
/// receives is the desktop, and its size is the screen's own.
#[cfg(target_os = "macos")]
fn capture_input(_rect: Rect, fps: u32, mouse: bool) -> Vec<String> {
    vec![
        "-f".into(),
        "avfoundation".into(),
        "-framerate".into(),
        fps.to_string(),
        // The device's own default is yuv420p, which a screen input does not
        // support: the capture is asked for uyvy422 and the encoder converts.
        "-pixel_format".into(),
        "uyvy422".into(),
        "-capture_cursor".into(),
        if mouse { "1" } else { "0" }.into(),
        // `none` is the audio half of the input string: there is no audio source
        // in the device picker on macOS yet.
        "-i".into(),
        "Capture screen 0:none".into(),
    ]
}

/// libx264 refuses an odd frame size, so the rectangle loses its last column or
/// row when it has to.
pub fn even_rect(rect: Rect) -> Rect {
    let width = rect.width() - rect.width() % 2;
    let height = rect.height() - rect.height() % 2;
    Rect::new(rect.left, rect.top, rect.left + width.max(0), rect.top + height.max(0))
}

/// Writes one frame of `video` to `out`, for the still a video clip shows before it
/// plays.
pub fn poster(ffmpeg: &Path, video: &Path, out: &Path) -> Result<()> {
    // A tenth of a second in skips the fade-in most recordings start on, but a
    // recording shorter than that would produce nothing, so the retry starts at 0.
    for seek in ["0.1", "0"] {
        let mut command = Command::new(ffmpeg);
        command
            .args(["-hide_banner", "-loglevel", "error", "-y", "-ss", seek])
            .arg("-i")
            .arg(video)
            .args(["-frames:v", "1"])
            .arg(out)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        hide_console(&mut command);
        let output = command
            .output()
            .map_err(|e| AppError::msg(format!("could not read a frame from the recording: {e}")))?;
        if output.status.success() && out.is_file() {
            return Ok(());
        }
    }
    Err(AppError::msg(
        "could not read a frame from the recording, so it has no preview",
    ))
}

/// The message a conversion stopped by the Cancel button returns.
///
/// The interface compares against it to clear its progress bar quietly rather than
/// showing an error for something the user asked for.
pub const GIF_CANCELLED: &str = "GIF conversion cancelled";

/// How good an exported GIF should look: the width it is scaled to and the frame
/// rate it keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GifQuality {
    Low,
    Medium,
    High,
    /// The video's own size — no scaling at all.
    Original,
}

impl GifQuality {
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "original" => Some(Self::Original),
            _ => None,
        }
    }

    /// Width in pixels and frames per second this quality writes.
    ///
    /// High keeps a screen recording readable at full size; low is a chat-sized
    /// thumbnail. A width of zero means "leave it as it is", which is what original
    /// resolution asks for. A narrower video is never blown up, because
    /// `gif_filters` scales by width alone and FFmpeg would happily enlarge.
    pub fn size(self) -> (u32, u32) {
        match self {
            Self::Low => (480, 10),
            Self::Medium => (720, 15),
            Self::High => (1_080, 24),
            Self::Original => (0, 24),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Original => "original",
        }
    }
}

/// Converts a video into a GIF, reporting how far along it is, stoppable from
/// another thread.
///
/// FFmpeg's own progress stream is read a line at a time: `-progress pipe:1` writes
/// `out_time=` as it goes, and the clip's runtime turns that into a percentage. The
/// runtime comes from FFmpeg's report on the input, so no second tool is needed.
///
/// One filter graph builds the palette from the clip and applies it in the same
/// pass: a palette read from a single frame leaves a screen recording blotchy, and
/// the two-file dance (a `palette.png` beside the output) would leave a stray file
/// in whatever folder the user chose.
///
/// The cancel flag is checked as often as FFmpeg reports, which is several times a
/// second. Cancelling kills the encoder rather than letting it finish, because the
/// whole point is that a long conversion should stop when the user says so; the
/// caller decides what to do with the half-written file.
pub fn gif_with_cancel(
    ffmpeg: &Path,
    video: &Path,
    out: &Path,
    fps: u32,
    width: u32,
    progress: &dyn Fn(u8),
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let total = duration_of(ffmpeg, video).unwrap_or(0.0);
    let filters = gif_filters(fps, width);

    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(video)
        .args(["-vf", &filters, "-loop", "0", "-progress", "pipe:1", "-nostats"])
        .arg(out)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    let child = command
        .spawn()
        .map_err(|e| AppError::msg(format!("could not run FFmpeg: {e}")))?;

    let (detail, cancelled) = drive_encoder(child, total, progress, cancel);
    if cancelled {
        return Err(AppError::msg(GIF_CANCELLED));
    }
    if !out.is_file() {
        return Err(AppError::msg(format!(
            "the GIF could not be written: {}",
            first_line(&detail)
        )));
    }
    progress(99);
    Ok(())
}

/// What a video re-encode produces.
///
/// The set matches the media editor's export formats, so a clip can be converted
/// from the history without opening the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoTarget {
    Mp4,
    Mov,
    Webm,
    Webp,
    Gif,
}

impl VideoTarget {
    /// How the target is named in a message.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mp4 => "MP4",
            Self::Mov => "MOV",
            Self::Webm => "WebM",
            Self::Webp => "WebP",
            Self::Gif => "GIF",
        }
    }

    /// The FFmpeg container name, so the encoder does not have to guess it from a
    /// temporary file's extension.
    const fn container(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mov => "mov",
            Self::Webm => "webm",
            Self::Webp => "webp",
            Self::Gif => "gif",
        }
    }

    /// The encoder and quality arguments, minus the input and the output path.
    fn output_args(self, fps: u32, width: u32) -> Vec<String> {
        let mut args: Vec<String> = Vec::new();
        match self {
            // H.264 and AAC: what every player, chat window and phone reads.
            Self::Mp4 | Self::Mov => args.extend(
                [
                    "-c:v", "libx264", "-preset", "veryfast", "-crf", "20", "-pix_fmt", "yuv420p",
                    "-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart",
                ]
                .map(str::to_string),
            ),
            // VP9 and Opus, the pair a browser plays without a plugin.
            Self::Webm => args.extend(
                [
                    "-c:v", "libvpx-vp9", "-crf", "32", "-b:v", "0", "-row-mt", "1", "-c:a",
                    "libopus", "-b:a", "96k",
                ]
                .map(str::to_string),
            ),
            // Animated WebP has no audio track to carry.
            Self::Webp => args.extend(
                ["-c:v", "libwebp_anim", "-loop", "0", "-q:v", "70", "-an"].map(str::to_string),
            ),
            // The same palette pass Export as GIF uses, at the settings' rate.
            Self::Gif => {
                args.push("-vf".into());
                args.push(gif_filters(fps, width));
                args.extend(["-loop", "0"].map(str::to_string));
            }
        }
        args
    }
}

/// Re-encodes a video or animated GIF into another container.
///
/// Cancelling stops the encoder mid-file; the caller deletes whatever was half
/// written, which is why the output path is the caller's temporary file.
pub fn reencode_with_cancel(
    ffmpeg: &Path,
    source: &Path,
    out: &Path,
    target: VideoTarget,
    fps: u32,
    width: u32,
    progress: &dyn Fn(u8),
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let total = duration_of(ffmpeg, source).unwrap_or(0.0);
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-loglevel", "error", "-y", "-i"])
        .arg(source)
        .args(target.output_args(fps, width))
        .args(["-progress", "pipe:1", "-nostats", "-f", target.container()])
        .arg(out)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    let child = command
        .spawn()
        .map_err(|e| AppError::msg(format!("could not run FFmpeg: {e}")))?;

    let (detail, cancelled) = drive_encoder(child, total, progress, cancel);
    if cancelled {
        return Err(AppError::msg(format!("{} conversion cancelled", target.label())));
    }
    if !out.is_file() {
        return Err(AppError::msg(format!(
            "the {} could not be written: {}",
            target.label(),
            first_line(&detail)
        )));
    }
    progress(99);
    Ok(())
}

/// Reads an encoder's progress, stopping it when asked.
///
/// Returns its error output and whether the user cancelled. Shared with the GIF
/// export so both conversions report and stop the same way.
fn drive_encoder(
    mut child: Child,
    total: f64,
    progress: &dyn Fn(u8),
    cancel: Option<&AtomicBool>,
) -> (String, bool) {
    // Drained on its own thread: a pipe nobody reads fills up and stalls the encoder.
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
        for line in BufReader::new(stdout).lines().map_while(|line| line.ok()) {
            if stopped() {
                let _ = child.kill();
                break;
            }
            let Some(stamp) = line.strip_prefix("out_time=") else {
                continue;
            };
            if total <= 0.0 {
                continue;
            }
            // Stops at 99: the last percent belongs to the file actually landing.
            let percent = ((timestamp_seconds(stamp) / total) * 100.0).clamp(0.0, 99.0) as u8;
            if percent != last {
                last = percent;
                progress(percent);
            }
        }
    }

    let _ = child.wait();
    let detail = errors
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    (detail, stopped())
}

/// Runtime of a media file in seconds, read from FFmpeg's own report on it.
fn duration_of(ffmpeg: &Path, video: &Path) -> Option<f64> {
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-i"])
        .arg(video)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    let output = command.output().ok()?;
    let text = String::from_utf8_lossy(&output.stderr);
    let at = text.find("Duration:")?;
    let stamp = text[at + "Duration:".len()..].split(',').next()?.trim();
    Some(timestamp_seconds(stamp))
}

/// Seconds from an `HH:MM:SS.micro` stamp, as FFmpeg writes them.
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

/// The filter graph a GIF export runs.
///
/// Kept apart from the process so the arguments can be checked without FFmpeg: the
/// frame rate, an optional downscale and the palette passes are the whole of the
/// conversion's quality.
pub fn gif_filters(fps: u32, width: u32) -> String {
    let fps = fps.clamp(5, 30);
    let mut filters = format!("fps={fps}");
    if width > 0 {
        // -2 keeps the aspect ratio and lands on an even height, which the encoder
        // needs; a ludicrous width is pulled back to something a GIF can hold.
        filters.push_str(&format!(",scale={}:-2:flags=lanczos", width.clamp(16, 3_840)));
    }
    filters.push_str(
        ",split[s0][s1];[s0]palettegen=stats_mode=diff[p];[s1][p]paletteuse=dither=sierra2_4a",
    );
    filters
}

/// Moves a finished recording into the media folder.
///
/// `rename` is the right call when both ends are on one volume, and fails with a
/// cross-device error the moment they are not — which is the normal case for a
/// cloud-backed or portable history folder on another drive. Then it is a copy and
/// a delete, so a recording is never lost to the drive letter it landed on.
pub fn file_into_place(from: &Path, to: &Path) -> Result<()> {
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// The ffmpeg this app will use, if there is one.
///
/// A configured path wins; otherwise `ffmpeg` is taken from `PATH`, and finally
/// from the place an installer leaves it that `PATH` does not name: winget's
/// per-user folder on Windows, Homebrew's two prefixes on macOS.
pub fn ffmpeg_path(settings: &Settings) -> Option<PathBuf> {
    let configured = settings.record_ffmpeg_path.trim();
    if !configured.is_empty() {
        let path = PathBuf::from(configured);
        return path.is_file().then_some(path);
    }
    #[cfg(windows)]
    return probe_ffmpeg().or_else(winget_ffmpeg);
    #[cfg(not(windows))]
    probe_ffmpeg()
}

fn probe_ffmpeg() -> Option<PathBuf> {
    let mut command = Command::new("ffmpeg");
    command
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    hide_console(&mut command);
    if command.status().ok()?.success() {
        return Some(PathBuf::from("ffmpeg"));
    }
    // A GUI app inherits launchd's PATH, which has no Homebrew bin in it, so the
    // two prefixes Homebrew installs into are checked directly, along with the
    // per-user bin a downloaded build is usually unpacked into.
    #[cfg(target_os = "macos")]
    {
        let mut candidates = vec![
            PathBuf::from("/opt/homebrew/bin/ffmpeg"),
            PathBuf::from("/usr/local/bin/ffmpeg"),
        ];
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(PathBuf::from(home).join(".local/bin/ffmpeg"));
        }
        if let Some(found) = candidates.into_iter().find(|path| path.is_file()) {
            return Some(found);
        }
    }
    None
}

/// Where a winget install leaves ffmpeg, which `PATH` does not name until the next
/// sign-in.
#[cfg(windows)]
fn winget_ffmpeg() -> Option<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")?;
    let packages = PathBuf::from(base)
        .join("Microsoft")
        .join("WinGet")
        .join("Packages");
    for package in std::fs::read_dir(packages).ok()?.flatten() {
        let name = package.file_name().to_string_lossy().to_ascii_lowercase();
        if !name.starts_with(WINGET_PREFIX) {
            continue;
        }
        for build in std::fs::read_dir(package.path()).ok()?.flatten() {
            let candidate = build.path().join("bin").join("ffmpeg.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Installs FFmpeg with winget, for the machines that have neither a copy on
/// `PATH` nor a configured one.
#[cfg(windows)]
pub fn install_ffmpeg() -> Result<String> {
    let mut command = Command::new("winget");
    command
        .args([
            "install",
            "--id",
            "Gyan.FFmpeg",
            "-e",
            "--accept-package-agreements",
            "--accept-source-agreements",
            "--disable-interactivity",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    let output = command.output().map_err(|e| {
        AppError::msg(format!(
            "winget is not available on this machine, so FFmpeg has to be installed by hand: {e}"
        ))
    })?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() {
        return Err(AppError::msg(format!(
            "winget could not install FFmpeg: {}",
            first_line(&text)
        )));
    }
    Ok(first_line(&text))
}

/// There is no installer this app can run on macOS, so the answer says what to do
/// instead of pretending to try.
#[cfg(target_os = "macos")]
pub fn install_ffmpeg() -> Result<String> {
    Err(AppError::msg(
        "Screen recording needs FFmpeg, which has to be installed from Terminal on \
         macOS: `brew install ffmpeg` (or a build from ffmpeg.org). If it is \
         installed somewhere else, set its path in Settings → Screen recording.",
    ))
}

/// Linux installs come from the distribution, not from a command this app can
/// run on the user's behalf.
#[cfg(target_os = "linux")]
pub fn install_ffmpeg() -> Result<String> {
    Err(AppError::msg(
        "Screen recording needs FFmpeg, which has to come from the package \n         manager on Linux: `sudo apt install ffmpeg` (or the equivalent for \n         your distribution). If it is installed somewhere else, set its path \n         in Settings → Screen recording.",
    ))
}

/// The audio devices a DirectShow capture can be started with.
#[cfg(windows)]
pub fn audio_devices(ffmpeg: &Path) -> Vec<String> {
    let mut command = Command::new(ffmpeg);
    command
        .args(["-hide_banner", "-list_devices", "true", "-f", "dshow", "-i", "dummy"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    hide_console(&mut command);
    let Ok(output) = command.output() else {
        return Vec::new();
    };
    parse_devices(&String::from_utf8_lossy(&output.stderr))
}

/// The macOS recorder takes no audio source yet: the bar's device picker is
/// DirectShow's, and AVFoundation names its inputs differently.
#[cfg(target_os = "macos")]
pub fn audio_devices(_ffmpeg: &Path) -> Vec<String> {
    Vec::new()
}

/// X11 recordings are silent, for the same reason.
#[cfg(target_os = "linux")]
pub fn audio_devices(_ffmpeg: &Path) -> Vec<String> {
    Vec::new()
}

/// Pulls the audio device names out of `-list_devices` output.
///
/// Two shapes have to be understood. FFmpeg up to 8 grouped the list under
/// "DirectShow video devices" and "DirectShow audio devices" headers; FFmpeg 9
/// prints one flat list and tags each line `(audio)`, `(video)` or `(none)`
/// instead. The tag wins when it is there, and the section decides when it is not,
/// so one parser serves both.
#[cfg(windows)]
pub fn parse_devices(text: &str) -> Vec<String> {
    let mut devices: Vec<String> = Vec::new();
    let mut in_audio_section = false;
    for line in text.lines() {
        if line.contains("DirectShow video devices") {
            in_audio_section = false;
            continue;
        }
        if line.contains("DirectShow audio devices") {
            in_audio_section = true;
            continue;
        }
        if line.contains("Alternative name") {
            continue;
        }
        let Some(name) = quoted(line) else {
            continue;
        };
        let audio = if line.contains("(audio)") {
            true
        } else if line.contains("(video)") || line.contains("(none)") {
            false
        } else {
            in_audio_section
        };
        if audio && !devices.contains(&name) {
            devices.push(name);
        }
    }
    devices
}

#[cfg(windows)]
fn quoted(line: &str) -> Option<String> {
    let start = line.find('"')? + 1;
    let end = line[start..].find('"')? + start;
    Some(line[start..end].to_string())
}

/// The first line of a command's output, for an error message that fits in a toast.
fn first_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no output")
        .to_string()
}

/// Keeps a console window from flashing up for every encoder start.
fn hide_console(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = command;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gif_export_keeps_a_readable_rate_and_downscales_once() {
        let filters = gif_filters(12, 720);
        assert!(filters.starts_with("fps=12"), "{filters}");
        assert!(filters.contains("scale=720:-2:flags=lanczos"), "{filters}");
        // The palette has to be built from the clip and applied in the same graph,
        // or the colours band.
        assert!(filters.contains("palettegen"), "{filters}");
        assert!(filters.contains("paletteuse"), "{filters}");

        // Zero width means the video's own size, and a silly rate is pulled into
        // the range a GIF can hold.
        let original = gif_filters(0, 0);
        assert!(original.starts_with("fps=5"), "{original}");
        assert!(!original.contains("scale="), "{original}");
    }

    #[test]
    fn each_gif_quality_is_wider_and_faster_than_the_one_below_it() {
        let low = GifQuality::from_key("low").expect("low");
        let medium = GifQuality::from_key("medium").expect("medium");
        let high = GifQuality::from_key("high").expect("high");
        let original = GifQuality::from_key("original").expect("original");
        assert_eq!(low.size(), (480, 10));
        assert_eq!(medium.size(), (720, 15));
        assert_eq!(high.size(), (1_080, 24));
        // Zero width is "leave the video as it is", so nothing is scaled.
        assert_eq!(original.size(), (0, 24));
        assert!(!gif_filters(original.size().1, original.size().0).contains("scale="));
        assert!(low.size().0 < medium.size().0 && medium.size().0 < high.size().0);
        assert_eq!(GifQuality::from_key("ultra"), None);
        assert_eq!(high.label(), "high");
        assert_eq!(original.label(), "original");
    }

    #[test]
    fn ffmpeg_timestamps_become_seconds() {
        assert_eq!(timestamp_seconds("00:00:12.34"), 12.34);
        assert_eq!(timestamp_seconds("01:02:03.000000"), 3_723.0);
        assert_eq!(timestamp_seconds("00:00:00.00"), 0.0);
        assert_eq!(timestamp_seconds("nonsense"), 0.0);
    }

    fn request(rect: Rect, audio: &str, mouse: bool) -> RecordRequest {
        RecordRequest {
            rect,
            mouse,
            audio: audio.into(),
            fps: 30,
        }
    }

    #[test]
    fn a_silent_region_asks_only_for_the_desktop() {
        let args = segment_args(
            &request(Rect::new(100, 200, 900, 700), "", true),
            Path::new("out.mp4"),
        );
        let joined = args.join(" ");
        #[cfg(windows)]
        {
            assert!(joined.contains("-f gdigrab"), "{joined}");
            assert!(joined.contains("-offset_x 100 -offset_y 200"), "{joined}");
            assert!(joined.contains("-video_size 800x500"), "{joined}");
            assert!(joined.contains("-draw_mouse 1"), "{joined}");
        }
        #[cfg(target_os = "linux")]
        {
            assert!(joined.contains("-f x11grab"), "{joined}");
            assert!(joined.contains("+100,200"), "{joined}");
            assert!(joined.contains("-video_size 800x500"), "{joined}");
            assert!(joined.contains("-draw_mouse 1"), "{joined}");
        }
        // The screen device records a whole screen and takes no rectangle, so the
        // only thing the request can say about it is whether the pointer is drawn.
        #[cfg(target_os = "macos")]
        {
            assert!(joined.contains("-f avfoundation"), "{joined}");
            assert!(joined.contains("-capture_cursor 1"), "{joined}");
            // The screen device rejects the demuxer's default yuv420p, so the
            // capture format has to be named.
            assert!(joined.contains("-pixel_format uyvy422"), "{joined}");
            assert!(joined.contains("-i Capture screen 0:none"), "{joined}");
            assert!(!joined.contains("-video_size"), "{joined}");
        }
        assert!(!joined.contains("dshow"), "no device was chosen");
        assert!(!joined.contains("-c:a"), "silent video needs no audio codec");
        assert_eq!(args.last().unwrap(), "out.mp4");
    }

    #[cfg(windows)]
    #[test]
    fn a_negative_offset_is_passed_through_for_a_monitor_left_of_the_primary() {
        let args = segment_args(
            &request(Rect::new(-1920, 0, 0, 1080), "", false),
            Path::new("out.mp4"),
        );
        let joined = args.join(" ");
        assert!(joined.contains("-offset_x -1920"), "{joined}");
        assert!(joined.contains("-draw_mouse 0"), "{joined}");
    }

    /// x11grab spells the origin as part of its input name, so a monitor to the
    /// left of the primary is `:0+-1920,0`.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_negative_offset_is_carried_in_the_x11_input_name() {
        let args = segment_args(
            &request(Rect::new(-1920, 0, 0, 1080), "", false),
            Path::new("out.mp4"),
        );
        let joined = args.join(" ");
        assert!(joined.contains("+-1920,0"), "{joined}");
        assert!(joined.contains("-draw_mouse 0"), "{joined}");
    }

    /// There is no audio device picker off Windows, so a device named in the
    /// request must not turn into a dshow input ffmpeg cannot open.
    #[cfg(not(windows))]
    #[test]
    fn a_microphone_choice_is_ignored_where_the_picker_does_not_exist() {
        let args = segment_args(
            &request(Rect::new(0, 0, 640, 480), "Microphone (Realtek(R) Audio)", true),
            Path::new("out.mp4"),
        );
        let joined = args.join(" ");
        assert!(!joined.contains("dshow"), "{joined}");
        assert!(!joined.contains("-c:a"), "{joined}");
        assert!(
            joined.contains("-f x11grab") || joined.contains("-f avfoundation"),
            "{joined}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_chosen_device_becomes_a_dshow_input() {
        let args = segment_args(
            &request(
                Rect::new(0, 0, 640, 480),
                "Microphone (Realtek(R) Audio)",
                true,
            ),
            Path::new("out.mp4"),
        );
        let joined = args.join(" ");
        assert!(
            joined.contains("-f dshow -i audio=Microphone (Realtek(R) Audio)"),
            "{joined}"
        );
        assert!(joined.contains("-c:a aac"), "{joined}");
    }

    #[test]
    fn an_odd_rectangle_loses_its_last_column_not_the_whole_recording() {
        let rect = even_rect(Rect::new(10, 10, 645, 481));
        assert_eq!((rect.width(), rect.height()), (634, 470));
        assert_eq!((rect.left, rect.top), (10, 10));

        let args = segment_args(
            &request(Rect::new(10, 10, 645, 481), "", true),
            Path::new("out.mp4"),
        );
        // AVFoundation's screen device does its own sizing, so there is no size to
        // check there; the rectangle is still evened out for the other platforms.
        #[cfg(not(target_os = "macos"))]
        assert!(args.join(" ").contains("-video_size 634x470"));
        #[cfg(target_os = "macos")]
        let _ = args;
    }

    #[cfg(windows)]
    #[test]
    fn the_device_list_splits_audio_from_video() {
        let text = r#"
[dshow @ 000] "Integrated Camera" (video)
[dshow @ 000]   Alternative name "@device_pnp_\\?\usb#vid"
[dshow @ 000] DirectShow audio devices
[dshow @ 000]  "Microphone (Realtek(R) Audio)"
[dshow @ 000]   Alternative name "@device_cm_{33D9A762}\wave_{1F2E}"
[dshow @ 000]  "Stereo Mix (Realtek(R) Audio)"
"#;
        assert_eq!(
            parse_devices(text),
            vec![
                "Microphone (Realtek(R) Audio)".to_string(),
                "Stereo Mix (Realtek(R) Audio)".to_string()
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn ffmpeg_nine_tags_each_device_instead_of_grouping_them() {
        // Verbatim from FFmpeg 9.0.2, which prints no section headers at all: the
        // audio half of the list used to vanish because of it.
        let text = r#"ffmpeg version 9.0.2-full_build
[in#0 @ 000002dd] "Snap Camera" (video)
[in#0 @ 000002dd]   Alternative name "@device_pnp_\\?\root#camera#0000"
[in#0 @ 000002dd] "OBS-Camera" (none)
[in#0 @ 000002dd]   Alternative name "@device_sw_{860BB310-5D01-11D0-BD3B-00A0C911CE86}\{27B05C2D}"
[in#0 @ 000002dd] "Microphone (Yeti Stereo Microphone)" (audio)
[in#0 @ 000002dd]   Alternative name "@device_cm_{33D9A762-90C8-11D0-BD43-00A0C911CE86}\wave_{83E01E9F}"
[in#0 @ 000002dd] "OBS-Audio" (none)
[in#0 @ 000002dd] "Stereo Mix (Realtek(R) Audio)" (audio)
[in#0 @ 000002dd] "Microphone (Yeti Stereo Microphone)" (audio)
Error opening input file dummy.
"#;
        assert_eq!(
            parse_devices(text),
            vec![
                "Microphone (Yeti Stereo Microphone)".to_string(),
                "Stereo Mix (Realtek(R) Audio)".to_string()
            ],
            "audio in the flat list, listed once, and the video devices left out"
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_list_with_no_audio_section_offers_nothing() {
        assert!(parse_devices("[dshow @ 000] DirectShow video devices").is_empty());
    }

    #[test]
    fn a_finished_recording_is_moved_off_the_temp_folder() {
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("recording.mp4");
        std::fs::write(&source, b"pretend this is a movie").unwrap();
        let target = folder.path().join("7.mp4");

        file_into_place(&source, &target).unwrap();

        assert!(target.is_file(), "the clip's media has to exist");
        assert!(!source.exists(), "the temporary copy must not be left behind");
        assert_eq!(std::fs::read(&target).unwrap(), b"pretend this is a movie");
    }

    #[test]
    fn the_frame_rate_is_clamped_to_what_an_encoder_can_keep_up_with() {
        let mut fast = request(Rect::new(0, 0, 100, 100), "", true);
        fast.fps = 1_000;
        let args = segment_args(&fast, Path::new("out.mp4"));
        assert!(args.join(" ").contains("-framerate 60"));
    }

    /// Checks the whole discovery path against this machine's real FFmpeg: the
    /// encoder is found and its audio devices are parsed out of whatever list
    /// format the installed version prints. Run with
    /// `cargo test the_machines_audio_devices_are_found -- --ignored`.
    #[test]
    #[ignore = "needs FFmpeg and a capture device on this machine"]
    fn the_machines_audio_devices_are_found() {
        let ffmpeg = ffmpeg_path(&Settings::default()).expect("an encoder is needed");
        let devices = audio_devices(&ffmpeg);
        assert!(
            !devices.is_empty(),
            "no DirectShow audio devices were parsed from {}",
            ffmpeg.display()
        );
        println!("{}: {devices:?}", ffmpeg.display());
    }

    /// End-to-end smoke test: the argument list above, a real encoder, a real
    /// desktop. Ignored by default because it needs both, and because it takes a
    /// couple of seconds; run it with
    /// `cargo test recording_a_region_produces_a_playable_file -- --ignored`.
    #[test]
    #[ignore = "needs FFmpeg on PATH and a desktop to record"]
    fn recording_a_region_produces_a_playable_file() {
        let ffmpeg = ffmpeg_path(&Settings::default()).expect("ffmpeg is needed for this test");
        let folder = std::env::temp_dir().join("kept-record-test");
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let out = folder.join("smoke.mp4");

        let mut command = Command::new(&ffmpeg);
        command
            .args(segment_args(
                &request(Rect::new(0, 0, 320, 240), "", false),
                &out,
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        hide_console(&mut command);
        let mut child = command.spawn().expect("ffmpeg should start");
        std::thread::sleep(Duration::from_secs(2));
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"q\n")
            .expect("the encoder should accept the stop key");
        child.wait().expect("ffmpeg should finish");

        let size = std::fs::metadata(&out).expect("the recording should exist").len();
        assert!(size > 1_000, "a two second recording was only {size} bytes");

        // And the length the properties pane shows comes out of that file: FFmpeg
        // wrote a real MP4, so the header parse has to agree with the two seconds
        // that were recorded.
        let length = crate::media::video_duration_ms(&out).expect("a duration is readable");
        assert!(
            (1_500..=3_500).contains(&length),
            "a two second recording measured {length} ms"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }
}
