//! User-visible configuration, persisted one row per field.
//!
//! Storing fields individually (rather than a single JSON blob) means a partial
//! patch from the settings UI only rewrites the keys it touches, and a truncated
//! write can never lose the whole configuration.

use std::collections::HashMap;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// The summon key a fresh install starts with. Option+V would type a dead key in
/// most layouts, so a Mac gets the Command+Shift+V shape instead.
#[cfg(windows)]
pub const DEFAULT_HOTKEY: &str = "Alt+V";
#[cfg(target_os = "linux")]
pub const DEFAULT_HOTKEY: &str = "Alt+V";
#[cfg(target_os = "macos")]
pub const DEFAULT_HOTKEY: &str = "Super+Shift+V";

/// The paste stack's chord. Option+Shift+V types a dead key on a Mac for the same
/// reason Option+V does, so it moves to Command+Option+V there.
#[cfg(not(target_os = "macos"))]
pub const DEFAULT_STACK_HOTKEY: &str = "Alt+Shift+V";
#[cfg(target_os = "macos")]
pub const DEFAULT_STACK_HOTKEY: &str = "Super+Alt+V";

/// The key that pauses a screen recording, on the same rule as the summon key.
#[cfg(not(target_os = "macos"))]
pub const DEFAULT_PAUSE_HOTKEY: &str = "Ctrl+Alt+P";
#[cfg(target_os = "macos")]
pub const DEFAULT_PAUSE_HOTKEY: &str = "Super+Alt+P";

/// The blue the capture overlays painted before the outline became a setting.
pub const DEFAULT_CAPTURE_OUTLINE: &str = "#d60000";

/// The narrowest and widest the quick preview's text may be set, in percent. Below
/// this a monospace character stops being a character; above it a short line is one
/// word per row.
pub const PREVIEW_TEXT_MIN: u32 = 70;
pub const PREVIEW_TEXT_MAX: u32 = 250;

/// Every color the interface paints with. The frontend maps these onto the CSS
/// custom properties Tailwind's `@theme` block declares, so a theme swap is a
/// handful of variable writes rather than a second stylesheet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThemeColors {
    pub canvas: String,
    pub panel: String,
    pub panel2: String,
    pub panel3: String,
    pub edge: String,
    pub edge_soft: String,
    pub ink: String,
    pub ink_dim: String,
    pub ink_faint: String,
    pub accent: String,
    pub accent_hi: String,
    pub danger: String,
    /// The title bar row. Optional so a palette written before the row had its
    /// own colour keeps painting it with `panel`, as it always did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title_bar: Option<String>,
    /// The search and tools row under the title bar, on the same rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_bar: Option<String>,
}

impl ThemeColors {
    /// The palette the app shipped with.
    pub fn dark() -> Self {
        ThemeColors {
            canvas: "#0b0e14".into(),
            panel: "#12161f".into(),
            panel2: "#181d29".into(),
            panel3: "#1f2533".into(),
            edge: "#252c3b".into(),
            edge_soft: "#1c2230".into(),
            ink: "#e7eaf0".into(),
            ink_dim: "#99a3b5".into(),
            ink_faint: "#6a7488".into(),
            accent: "#6d8cff".into(),
            accent_hi: "#8aa2ff".into(),
            danger: "#ff6b6b".into(),
            title_bar: Some("#0e121a".into()),
            tool_bar: Some("#151a25".into()),
        }
    }

    pub fn light() -> Self {
        ThemeColors {
            canvas: "#eef1f6".into(),
            panel: "#ffffff".into(),
            panel2: "#f5f7fb".into(),
            panel3: "#e6eaf2".into(),
            edge: "#d2d8e4".into(),
            edge_soft: "#e6eaf2".into(),
            ink: "#1b2130".into(),
            ink_dim: "#525d75".into(),
            ink_faint: "#8590a6".into(),
            accent: "#3559d6".into(),
            accent_hi: "#2748b8".into(),
            danger: "#cf3b3b".into(),
            title_bar: Some("#f7f9fd".into()),
            tool_bar: Some("#ffffff".into()),
        }
    }

    /// Fills any slot that is not a usable hex colour with the shipped dark one.
    pub(crate) fn sanitized(mut self) -> Self {
        let defaults = ThemeColors::dark();
        for (slot, fallback) in [
            (&mut self.canvas, defaults.canvas),
            (&mut self.panel, defaults.panel),
            (&mut self.panel2, defaults.panel2),
            (&mut self.panel3, defaults.panel3),
            (&mut self.edge, defaults.edge),
            (&mut self.edge_soft, defaults.edge_soft),
            (&mut self.ink, defaults.ink),
            (&mut self.ink_dim, defaults.ink_dim),
            (&mut self.ink_faint, defaults.ink_faint),
            (&mut self.accent, defaults.accent),
            (&mut self.accent_hi, defaults.accent_hi),
            (&mut self.danger, defaults.danger),
        ] {
            *slot = normalize_hex(slot).unwrap_or(fallback);
        }
        // A missing row colour is left missing rather than filled with the dark
        // one, so an older palette keeps following its own panel colour.
        self.title_bar = self.title_bar.take().and_then(|value| normalize_hex(&value));
        self.tool_bar = self.tool_bar.take().and_then(|value| normalize_hex(&value));
        self
    }
}

impl Default for ThemeColors {
    fn default() -> Self {
        ThemeColors::dark()
    }
}

/// Lower-cases a `#rrggbb` value, rejecting anything a color input could not have
/// produced so that a hand-edited config cannot inject arbitrary CSS.
pub(crate) fn normalize_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let digits = trimmed.strip_prefix('#')?;
    if digits.len() != 6 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", digits.to_ascii_lowercase()))
}

/// Preferred layout per history category.
///
/// Each sidebar entry keeps its own choice, so images can default to cards while
/// text stays in rows. Collections and tags share the `other` slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ViewModes {
    pub all: String,
    pub text: String,
    pub images: String,
    pub files: String,
    pub colors: String,
    pub pinned: String,
    pub other: String,
}

impl Default for ViewModes {
    fn default() -> Self {
        ViewModes {
            all: "list".into(),
            text: "list".into(),
            images: "grid".into(),
            files: "list".into(),
            colors: "grid".into(),
            pinned: "list".into(),
            other: "list".into(),
        }
    }
}

impl ViewModes {
    fn sanitized(mut self) -> Self {
        fn clean(value: &mut String) {
            if value != "grid" {
                *value = "list".into();
            }
        }
        clean(&mut self.all);
        clean(&mut self.text);
        clean(&mut self.images);
        clean(&mut self.files);
        clean(&mut self.colors);
        clean(&mut self.pinned);
        clean(&mut self.other);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Theme {
    /// "dark", "light", "custom" or "theme".
    pub mode: String,
    /// The bundled or imported preset in use, when `mode` is "theme".
    pub id: String,
    /// Only consulted in custom and preset mode; kept so switching back and forth
    /// does not lose hand-picked colors.
    pub colors: ThemeColors,
    /// Name in the media folder of the picture painted behind the title bar and
    /// the toolbar; empty for no picture. A name rather than a path keeps the
    /// webview on the one scheme it is already allowed to load pictures from.
    pub background_image: String,
}

impl Default for Theme {
    fn default() -> Self {
        Theme {
            mode: "dark".into(),
            id: String::new(),
            colors: ThemeColors::dark(),
            background_image: String::new(),
        }
    }
}

impl Theme {
    fn sanitized(mut self) -> Self {
        if !matches!(
            self.mode.as_str(),
            "dark" | "light" | "custom" | "theme"
        ) {
            self.mode = "dark".into();
        }
        // An id is a file name, so anything else is dropped rather than trusted.
        let plain = !self.id.is_empty()
            && self.id.chars().count() <= 60
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !plain {
            self.id.clear();
            if self.mode == "theme" {
                // A preset that cannot be named is the palette already stored.
                self.mode = "custom".into();
            }
        }
        self.colors = self.colors.sanitized();
        // Only a name the media allowlist would serve is worth keeping: anything
        // else could never be drawn, and a path here would be a filesystem probe.
        if !crate::media::is_safe_name(&self.background_image) {
            self.background_image.clear();
        }
        self
    }

    /// The colour a native window should paint before its page draws.
    ///
    /// The built-in modes use their own palette's canvas; custom and preset modes
    /// use the stored one, which `sanitized` has already checked is a hex colour.
    pub fn canvas(&self) -> String {
        match self.mode.as_str() {
            "light" => ThemeColors::light().canvas,
            "custom" | "theme" => self.colors.canvas.clone(),
            _ => ThemeColors::dark().canvas,
        }
    }
}

/// Where the ruler's toolbar was last dragged to, in physical screen pixels.
///
/// Kept as a plain pair so a settings row cannot smuggle a monitor index or a
/// size in; the ruler clamps the position to the virtual screen when it opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct RulerToolbarPos {
    pub x: i32,
    pub y: i32,
}

/// Bare media names the GIF utility may store for imported files.
///
/// Mirrors `media::resolve`'s allowlist, so a hand-edited settings row cannot
/// point the shelf at a path outside the media folder.
fn is_custom_gif_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.to_ascii_lowercase().ends_with(".gif")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        && !name.contains("..")
}

/// A named query shown in the sidebar. The query is stored verbatim, operators included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSearch {
    pub name: String,
    pub query: String,
}

/// One entry in the GIF utility's top shelf.
///
/// Remote GIFs carry their GIPHY addresses; clips saved from the history only
/// carry the clip id, so the browser can resolve a fresh thumbnail.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GifFavorite {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub preview_url: String,
    /// Static frame used while the animation is paused (hover-to-play).
    #[serde(default)]
    pub still_url: String,
    #[serde(default)]
    pub clip_id: Option<i64>,
}

/// Per-archive display choices for the history list and cards.
///
/// Some archives exist to keep material out of sight, so their clips can hide
/// the preview text and the note marker independently in each layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArchiveDisplay {
    pub archive_id: i64,
    /// Show the clip preview in list rows.
    pub list_content: bool,
    /// Show the note marker in list rows.
    pub list_notes: bool,
    /// Show the clip preview on cards.
    pub card_content: bool,
    /// Show the note marker on cards.
    pub card_notes: bool,
}

impl Default for ArchiveDisplay {
    fn default() -> Self {
        ArchiveDisplay {
            archive_id: 0,
            list_content: true,
            list_notes: true,
            card_content: true,
            card_notes: true,
        }
    }
}

/// Longest trigger token the `::` popup accepts. Kept short so the hook only has
/// to remember a handful of characters.
pub const MAX_TOKEN_CHARS: usize = 6;

/// Applications the `::` popup never opens in, until the user says otherwise.
///
/// Password managers, where a history popup is the last thing a password field
/// should offer, and the terminals, whose own syntax is full of colons.
pub const DEFAULT_QUICK_DENIED: &[&str] = &[
    "1password.exe",
    "bitwarden.exe",
    "dashlane.exe",
    "keepass.exe",
    "keepassxc.exe",
    "lastpass.exe",
    "cmd.exe",
    "conhost.exe",
    "powershell.exe",
    "pwsh.exe",
    "windowsterminal.exe",
    "wt.exe",
    "mintty.exe",
    "alacritty.exe",
    "wezterm-gui.exe",
    "conemu.exe",
    "conemu64.exe",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Global shortcut that summons the window.
    pub hotkey: String,
    /// Shortcut that toggles the private capture pause.
    pub pause_hotkey: String,
    /// Shortcut that opens the New clip window. Empty means none, which is the
    /// default: the toolbar button is the usual way in.
    pub new_clip_hotkey: String,
    /// Shortcut that captures a region. Empty means the action has none, which is
    /// the default: a fresh install must not claim any of these.
    pub capture_region_hotkey: String,
    /// Shortcut that captures the clicked window; empty means none.
    pub capture_window_hotkey: String,
    /// Shortcut that captures every monitor; empty means none.
    pub capture_screen_hotkey: String,
    /// Shortcut that captures a scrolling window; empty means none.
    pub capture_scrolling_hotkey: String,
    /// Shortcut that captures a region and keeps the text found in it; empty
    /// means none.
    pub capture_text_hotkey: String,
    /// Shortcut for the screen colour picker; empty means none.
    pub pick_color_hotkey: String,
    /// Shortcut that opens the onscreen ruler; empty means none.
    pub ruler_hotkey: String,
    /// Shortcut that captures the last area again; empty means none.
    pub capture_previous_hotkey: String,
    /// Shortcut that starts a screen recording; empty means none. The mode it
    /// starts is the one the record toolbar last used.
    pub record_hotkey: String,
    /// Shortcut that stops the recording in progress; empty means none.
    pub record_stop_hotkey: String,
    /// Shortcut that pauses or resumes the recording in progress; empty means none.
    pub record_pause_hotkey: String,
    /// Shortcut that pastes the next item in the paste stack and removes it. Empty
    /// means the stack can only be used from its panel.
    pub stack_paste_hotkey: String,
    /// How the recorder is reached: an `ffmpeg` on `PATH`, or this executable.
    /// Empty means "look on PATH", which is what a winget install gives you.
    pub record_ffmpeg_path: String,
    /// Draw the pointer into the recording.
    pub record_mouse: bool,
    /// DirectShow name of the audio device to record, empty for silent video.
    /// A loopback device such as "Stereo Mix" captures what the machine plays.
    pub record_audio_device: String,
    /// Frames per second the recorder asks the desktop for.
    pub record_fps: u32,
    /// Size the custom fixed-area option places, in pixels. The mode string keeps
    /// the numbers actually used, so a shortcut start needs nothing else.
    pub record_fixed_width: u32,
    pub record_fixed_height: u32,
    /// What the record toolbar starts when it has no better answer: "region",
    /// "window", "screen", or "fixed:1920x1080".
    pub record_mode: String,
    /// Let Print Screen start a capture. The key belongs to the Snipping Tool
    /// until its handler is turned off, so turning this on also changes a
    /// per-user Windows setting; see `printscreen`.
    pub print_screen_capture: bool,
    /// What that Windows setting was before the app changed it, so turning the
    /// option off gives the key back exactly as it was found. `None` means the
    /// value was absent. Bookkeeping only: nothing in the interface shows it.
    #[serde(default)]
    pub print_screen_previous: Option<u32>,
    /// Keep rich text (HTML/RTF) alongside the plain body and paste it back.
    pub paste_rich_text: bool,
    /// Empty the Windows clipboard a while after a clip is reused.
    pub auto_clear_clipboard: bool,
    /// Seconds before the clipboard is emptied; 0 means "as soon as the overlay hides".
    pub auto_clear_delay_secs: u32,
    /// Paste into the previously focused window after selecting a clip.
    pub auto_paste: bool,
    /// Hide the overlay after a clip is activated with a double click.
    pub close_on_double_click: bool,
    /// Grace period between hiding our window and sending Ctrl+V.
    pub paste_delay_ms: u32,
    pub launch_at_login: bool,
    /// Start with the window hidden; the tray icon and hotkey bring it up.
    pub start_hidden: bool,
    /// Hide the window when it loses focus. Off by default: the window is an
    /// inspection surface, and it vanishing when you click away to look something
    /// up is worse than the slight clutter of leaving it open.
    pub hide_on_blur: bool,
    /// Keep the window above other applications.
    pub always_on_top: bool,    /// Keep a taskbar button. Off makes the app tray-only.
    pub show_in_taskbar: bool,
    /// Show the eyedropper and capture group in the title bar. Off leaves the
    /// header to the settings and window buttons; the sidebar strip still
    /// captures, and the hotkeys are untouched.
    pub show_titlebar_capture_icons: bool,
    pub capture_images: bool,
    pub capture_files: bool,
    /// Screenshot mode the header button remembers: "region", "window",
    /// "screen", "scrolling" or "text". Unknown values fall back to "region".
    pub capture_mode: String,
    /// How the ruler prints measurements: "physical", "dip" or "both".
    pub ruler_units: String,
    /// What the ruler's Copy button writes: "px", "pair", "css" or "json".
    pub ruler_copy_format: String,
    /// Snap ruler endpoints and guides to nearby edges.
    pub ruler_snap: bool,
    /// Grid the ruler snaps to, in physical pixels. `0` means no grid.
    pub ruler_snap_grid: u32,
    /// How far, in physical pixels, a snap may reach.
    pub ruler_snap_threshold: u32,
    /// Show the four edge rulers.
    pub ruler_edge_rulers: bool,
    /// Allow guides dragged out of the edge rulers.
    pub ruler_guides: bool,
    /// Last toolbar position, in physical screen pixels.
    pub ruler_toolbar_pos: Option<RulerToolbarPos>,
    /// When a copy exposes both text and a bitmap, prefer the bitmap.
    pub prefer_images_over_text: bool,
    /// Honour the opt-out formats password managers publish.
    pub ignore_sensitive: bool,
    /// Lower-cased process names whose copies are never recorded.
    pub ignored_apps: Vec<String>,
    /// Open the `::` auto-complete popup while typing. Off by default: it needs a
    /// system-wide keyboard hook, which is not something to switch on unasked.
    pub quick_paste_enabled: bool,
    /// The characters that open the popup, with no whitespace.
    pub quick_paste_token: String,
    /// Lower-cased process names the token does nothing in.
    pub quick_paste_denied_apps: Vec<String>,
    /// Let the popup offer text clips.
    pub quick_paste_text: bool,
    /// Let the popup offer emoji, matched by name.
    pub quick_paste_emoji: bool,
    /// Look for faces in screenshots, so images can be filtered as People.
    pub detect_faces: bool,
    /// How long a clip marked secret survives, in minutes. `0` means it is kept
    /// under the ordinary retention rules like any other clip. Applies even to
    /// pinned and archived clips: pinning a secret must not keep it past its
    /// expiry.
    pub secret_max_age_mins: u32,
    /// Oldest items are pruned past this count. `0` means unlimited.
    pub max_items: u32,
    /// `0` means unlimited.
    pub max_age_days: u32,
    /// Sub-day retention for people who want the history to forget within hours.
    /// Both age limits apply; `0` disables the one it belongs to.
    pub max_age_hours: u32,
    pub max_text_bytes: u64,
    pub max_image_bytes: u64,
    pub poll_interval_ms: u64,
    /// Preferred layout per history category.
    pub view_modes: ViewModes,
    /// Card size multiplier for the grid view.
    pub grid_scale: f64,
    /// Card size overrides keyed by history subsection, so each keeps its zoom.
    pub grid_scales: HashMap<String, f64>,
    /// Preview size multiplier for the emoji browser.
    pub emoji_scale: f64,
    /// Whether the right-hand preview pane is expanded.
    pub detail_pane_open: bool,
    /// Width of the preview pane in CSS pixels, until the user drags its edge.
    pub detail_pane_width: u32,
    /// Interface scale in percent; 100 is the designed size.
    pub text_scale: u32,
    /// Text size of the quick preview, in percent; 100 is the designed size. Kept
    /// apart from the interface scale, because a clip is read on its own.
    pub preview_text_scale: u32,
    /// Ordering used by the history list: "updated-desc", "updated-asc",
    /// "created-desc" or "created-asc".
    pub sort_order: String,
    /// Saved queries that appear as smart views in the sidebar.
    pub saved_searches: Vec<SavedSearch>,
    /// Emoji pinned to the top of the emoji browser.
    pub emoji_favorites: Vec<String>,
    /// Optional personal GIPHY API key; the documented public key is used when empty.
    pub giphy_api_key: String,
    /// GIFs pinned to the top of the GIF utility.
    pub gif_favorites: Vec<GifFavorite>,
    /// GIF preview size multiplier, mirroring the card-size control.
    pub gif_scale: f64,
    /// Keep GIF previews looping; off plays them only while hovered.
    pub gif_loop: bool,
    /// Folder one-click Markdown exports go to. Empty asks for one each time.
    pub markdown_export_dir: String,
    /// Folder the last "Save as…" or export used, so the next one starts there.
    /// Empty means the dialog opens wherever the system puts it.
    pub last_save_dir: String,
    /// A release the user chose to skip, so the update window stops offering it.
    /// Empty means nothing is skipped; a newer version is offered again.
    pub skipped_update_version: String,
    /// Precede each exported note with YAML front matter.
    pub markdown_front_matter: bool,
    /// Prefix note filenames with the capture date.
    pub markdown_date_prefix: bool,
    /// How many archives the sidebar lists before offering "Show all".
    pub sidebar_list_limit: u32,
    /// Whether the left-hand filter sidebar is showing.
    pub sidebar_open: bool,
    /// Whether the sidebar's text payload sub-types are expanded.
    pub text_expanded: bool,
    /// Whether the sidebar's image sub-types are expanded.
    pub images_expanded: bool,
    /// Sidebar sections the user collapsed. History is never collapsible.
    pub sidebar_collapsed: Vec<String>,
    /// Sidebar section ids in the order the user dragged them into; empty keeps
    /// the built-in order.
    pub sidebar_section_order: Vec<String>,
    /// Preview-pane section ids in the user's order, as above.
    pub detail_section_order: Vec<String>,
    /// Preview-pane section ids folded shut, like the sidebar's list.
    pub detail_collapsed: Vec<String>,
    /// Per-archive content and note visibility.
    pub archive_display: Vec<ArchiveDisplay>,
    /// Play a short tick when a copy succeeds.
    pub copy_sound: bool,
    /// WAV file for a successful copy; empty plays the bundled tick.
    pub copy_sound_file: String,
    /// Play a lower tone when a copy fails.
    pub copy_fail_sound: bool,
    /// WAV file for a failed copy; empty plays the bundled failure sound.
    pub copy_fail_sound_file: String,
    /// Flag clips that look like they hold a credential.
    pub flag_secrets: bool,
    /// Also flag keyword-and-entropy matches; slightly noisier, so opt-in.
    pub secret_heuristics: bool,
    /// Leave secrets out of history entirely instead of flagging them.
    pub skip_secret_capture: bool,
    /// Fetch a preview picture for every copied link.
    ///
    /// Off by default: a clipboard manager that quietly calls out for every address
    /// you copy is a different product from one that never leaves the machine.
    pub link_previews_auto: bool,
    /// Strip tracking parameters from copied links before the clip is stored.
    ///
    /// On by default, because the address that was actually copied is kept beside
    /// the clean one and can be copied back at any time. Cleaning happens locally
    /// and only ever touches a link that is the whole payload.
    pub strip_url_trackers: bool,
    /// Play the copy sound for every capture the watcher takes, not only for the
    /// copies made from inside the app. Off by default.
    pub sound_on_capture: bool,
    /// Serialised and sent with each poll rather than kept as a Rust theme, so the
    /// palette in the settings window and this crate cannot disagree.
    pub theme: Theme,
    /// Colour of the outlines drawn over the screen while a capture is aimed: the
    /// region border, the window highlight, the size chip and the colour picker's
    /// crosshair marker. Chrome only, never part of the captured pixels.
    pub capture_outline: String,
    /// Seconds to wait, counting down on screen, before a screenshot is taken.
    /// Zero is the delay switched off, which is what the capture strip's clock
    /// toggles.
    pub capture_delay_secs: u32,
    /// Move the app out of the way before a screenshot. Off leaves it on screen, so
    /// the app itself can be what is being photographed.
    pub hide_on_capture: bool,
    /// Frames per second of a GIF exported from a video clip.
    pub gif_export_fps: u32,
    /// Width of that GIF in pixels; zero keeps the video's own width.
    pub gif_export_width: u32,
    /// Executable that image clips open in from their Edit button. Empty hides
    /// every Edit affordance, since there would be nothing to launch.
    pub image_editor: String,
    /// Check GitHub for a newer release; off disables the schedule entirely.
    pub auto_update: bool,
    /// Unix milliseconds of the last check, so the daily schedule survives a
    /// restart instead of hammering the API every launch.
    pub last_update_check: i64,
    /// Set once the first-run wizard has been finished or deliberately skipped.
    /// Existing installations are backfilled to `true` by the store migration.
    pub setup_complete: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hotkey: DEFAULT_HOTKEY.to_string(),
            pause_hotkey: DEFAULT_PAUSE_HOTKEY.to_string(),
            new_clip_hotkey: String::new(),
            capture_region_hotkey: String::new(),
            capture_window_hotkey: String::new(),
            capture_screen_hotkey: String::new(),
            capture_scrolling_hotkey: String::new(),
            capture_text_hotkey: String::new(),
            pick_color_hotkey: String::new(),
            ruler_hotkey: String::new(),
            capture_previous_hotkey: String::new(),
            record_hotkey: String::new(),
            record_stop_hotkey: String::new(),
            record_pause_hotkey: String::new(),
            stack_paste_hotkey: DEFAULT_STACK_HOTKEY.to_string(),
            record_ffmpeg_path: String::new(),
            record_mouse: true,
            record_audio_device: String::new(),
            record_fps: 30,
            record_fixed_width: 1280,
            record_fixed_height: 720,
            record_mode: "region".into(),
            print_screen_capture: false,
            print_screen_previous: None,
            paste_rich_text: true,
            auto_clear_clipboard: false,
            auto_clear_delay_secs: 30,
            auto_paste: false,
            close_on_double_click: true,
            paste_delay_ms: 120,
            launch_at_login: false,
            start_hidden: true,
            hide_on_blur: false,
            always_on_top: false,
            show_in_taskbar: true,
            show_titlebar_capture_icons: true,
            capture_images: true,
            capture_files: true,
            capture_mode: "region".into(),
            ruler_units: "physical".into(),
            ruler_copy_format: "px".into(),
            ruler_snap: true,
            ruler_snap_grid: 0,
            ruler_snap_threshold: 8,
            ruler_edge_rulers: true,
            ruler_guides: true,
            ruler_toolbar_pos: None,
            prefer_images_over_text: false,
            ignore_sensitive: true,
            ignored_apps: Vec::new(),
            quick_paste_enabled: false,
            quick_paste_token: "::".into(),
            quick_paste_denied_apps: DEFAULT_QUICK_DENIED
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            quick_paste_text: true,
            quick_paste_emoji: true,
            detect_faces: true,
            secret_max_age_mins: 0,
            max_items: 2000,
            max_age_days: 0,
            max_age_hours: 0,
            max_text_bytes: 5 * 1024 * 1024,
            max_image_bytes: 32 * 1024 * 1024,
            poll_interval_ms: 350,
            view_modes: ViewModes::default(),
            grid_scale: 1.0,
            grid_scales: HashMap::new(),
            emoji_scale: 1.0,
            detail_pane_open: true,
            detail_pane_width: 286,
            text_scale: 100,
            preview_text_scale: 100,
            sort_order: "updated-desc".into(),
            saved_searches: Vec::new(),
            emoji_favorites: Vec::new(),
            giphy_api_key: String::new(),
            gif_favorites: Vec::new(),
            gif_scale: 1.0,
            gif_loop: true,
            markdown_export_dir: String::new(),
            last_save_dir: String::new(),
            skipped_update_version: String::new(),
            markdown_front_matter: true,
            markdown_date_prefix: true,
            sidebar_list_limit: 6,
            sidebar_open: true,
            text_expanded: false,
            images_expanded: false,
            sidebar_collapsed: vec![
                "collections".into(),
                "archives".into(),
                "tags".into(),
                "utilities".into(),
            ],
            sidebar_section_order: Vec::new(),
            detail_section_order: Vec::new(),
            detail_collapsed: Vec::new(),
            archive_display: Vec::new(),
            copy_sound: true,
            copy_sound_file: String::new(),
            copy_fail_sound: true,
            copy_fail_sound_file: String::new(),
            flag_secrets: true,
            secret_heuristics: false,
            skip_secret_capture: false,
            link_previews_auto: false,
            strip_url_trackers: true,
            sound_on_capture: false,
            theme: Theme::default(),
            capture_outline: DEFAULT_CAPTURE_OUTLINE.into(),
            capture_delay_secs: 0,
            hide_on_capture: true,
            gif_export_fps: 12,
            gif_export_width: 720,
            image_editor: String::new(),
            auto_update: true,
            last_update_check: 0,
            setup_complete: false,
        }
    }
}

impl Settings {
    /// Clamps values into ranges the rest of the app can rely on. Applied after
    /// every load and patch so that hand-edited or stale rows cannot produce an
    /// infinite poll interval or a zero-byte text cap.
    pub fn sanitized(mut self) -> Self {
        self.poll_interval_ms = self.poll_interval_ms.clamp(120, 5_000);
        // libx264 refuses an odd frame size and a frame rate no desktop can keep
        // up with, so both ends are clamped before ffmpeg ever sees them.
        self.record_fps = self.record_fps.clamp(5, 60);
        // An 8K frame is a legitimate wish and a 1-pixel one is not.
        self.record_fixed_width = self.record_fixed_width.clamp(64, 7_680);
        self.record_fixed_height = self.record_fixed_height.clamp(64, 4_320);
        self.paste_delay_ms = self.paste_delay_ms.min(2_000);
        self.max_items = self.max_items.min(100_000);
        self.max_age_days = self.max_age_days.min(3_650);
        self.max_age_hours = self.max_age_hours.min(87_600);
        self.auto_clear_delay_secs = self.auto_clear_delay_secs.min(3_600);
        // Too narrow to read, too wide to leave the list any room. The floor matches
        // the drag handle's, so a stored width cannot be narrower than the header's
        // row of buttons needs.
        self.detail_pane_width = self.detail_pane_width.clamp(168, 1_600);
        self.last_update_check = self.last_update_check.max(0);
        self.max_text_bytes = self.max_text_bytes.clamp(1024, 64 * 1024 * 1024);
        self.max_image_bytes = self.max_image_bytes.clamp(1024, 512 * 1024 * 1024);
        // A hand-edited or stale row could deserialize as NaN, and `clamp` would
        // propagate NaN into the layout, so screen it out first.
        if !self.grid_scale.is_finite() {
            self.grid_scale = 1.0;
        }
        self.grid_scale = self.grid_scale.clamp(0.6, 2.0);
        for value in self.grid_scales.values_mut() {
            if !value.is_finite() {
                *value = 1.0;
            }
            *value = value.clamp(0.6, 2.0);
        }
        if !self.emoji_scale.is_finite() {
            self.emoji_scale = 1.0;
        }
        self.emoji_scale = self.emoji_scale.clamp(0.6, 2.0);
        if !self.gif_scale.is_finite() {
            self.gif_scale = 1.0;
        }
        self.gif_scale = self.gif_scale.clamp(0.6, 2.0);
        self.sidebar_list_limit = self.sidebar_list_limit.clamp(3, 50);
        self.text_scale = self.text_scale.clamp(70, 200);
        self.preview_text_scale = self
            .preview_text_scale
            .clamp(PREVIEW_TEXT_MIN, PREVIEW_TEXT_MAX);
        self.theme = self.theme.sanitized();
        // A hand-edited row must never leave the overlay unpaintable, so anything
        // that is not a hex colour falls back to the shipped blue.
        self.capture_outline = normalize_hex(&self.capture_outline)
            .unwrap_or_else(|| DEFAULT_CAPTURE_OUTLINE.to_string());
        // A minute is enough to arrange a screen; an hour is a stuck machine.
        self.capture_delay_secs = self.capture_delay_secs.min(60);
        // Below five the GIF stops reading as motion; above thirty it is heavier
        // than the video it came from.
        self.gif_export_fps = self.gif_export_fps.clamp(5, 30);
        // Zero means "keep the video's width"; the ceiling is 4K.
        self.gif_export_width = self.gif_export_width.min(3_840);
        if !matches!(
            self.sort_order.as_str(),
            "updated-desc" | "updated-asc" | "created-desc" | "created-asc"
        ) {
            self.sort_order = "updated-desc".into();
        }
        if !matches!(
            self.capture_mode.as_str(),
            "region" | "window" | "screen" | "scrolling" | "text"
        ) {
            self.capture_mode = "region".into();
        }
        if !matches!(self.ruler_units.as_str(), "physical" | "dip" | "both") {
            self.ruler_units = "physical".into();
        }
        if !matches!(
            self.ruler_copy_format.as_str(),
            "px" | "pair" | "css" | "json"
        ) {
            self.ruler_copy_format = "px".into();
        }
        self.ruler_snap_grid = self.ruler_snap_grid.min(100);
        self.ruler_snap_threshold = self.ruler_snap_threshold.clamp(2, 32);
        if let Some(pos) = self.ruler_toolbar_pos.as_mut() {
            // The ruler clamps the panel to the real desktop when it opens; this
            // only keeps a hand-edited row from overflowing the arithmetic.
            pos.x = pos.x.clamp(-100_000, 100_000);
            pos.y = pos.y.clamp(-100_000, 100_000);
        }
        self.view_modes = self.view_modes.sanitized();

        self.hotkey = self.hotkey.trim().to_string();
        if self.hotkey.is_empty() {
            self.hotkey = DEFAULT_HOTKEY.to_string();
        }
        self.pause_hotkey = self.pause_hotkey.trim().to_string();
        if self.pause_hotkey.is_empty() {
            self.pause_hotkey = DEFAULT_PAUSE_HOTKEY.to_string();
        }
        // The capture shortcuts are an opt-in extra, so they share only the trim
        // rule with the two above: an empty field means "no shortcut" and must
        // survive sanitising as empty rather than falling back to a default.
        for shortcut in [
            &mut self.capture_region_hotkey,
            &mut self.capture_window_hotkey,
            &mut self.capture_screen_hotkey,
            &mut self.capture_scrolling_hotkey,
            &mut self.capture_text_hotkey,
            &mut self.pick_color_hotkey,
            &mut self.ruler_hotkey,
            &mut self.capture_previous_hotkey,
            &mut self.new_clip_hotkey,
            &mut self.stack_paste_hotkey,
        ] {
            let trimmed = shortcut.trim().to_string();
            *shortcut = trimmed;
        }
        self.saved_searches = {
            let mut seen: Vec<String> = Vec::new();
            let mut cleaned: Vec<SavedSearch> = Vec::new();
            for search in std::mem::take(&mut self.saved_searches) {
                let name = search.name.trim().to_string();
                let query = search.query.trim().to_string();
                if name.is_empty() || query.is_empty() {
                    continue;
                }
                if seen.iter().any(|existing| existing.eq_ignore_ascii_case(&name)) {
                    continue;
                }
                seen.push(name.clone());
                cleaned.push(SavedSearch { name, query });
                if cleaned.len() >= 25 {
                    break;
                }
            }
            cleaned
        };
        self.emoji_favorites = {
            let mut cleaned: Vec<String> = Vec::new();
            for emoji in std::mem::take(&mut self.emoji_favorites) {
                let emoji = emoji.trim().to_string();
                if emoji.is_empty() || cleaned.contains(&emoji) {
                    continue;
                }
                cleaned.push(emoji);
                if cleaned.len() >= 200 {
                    break;
                }
            }
            cleaned
        };
        self.giphy_api_key = self.giphy_api_key.trim().chars().take(200).collect();
        // An empty folder is meaningful: it asks for one at export time, so a
        // cleared value must survive sanitising as empty.
        self.markdown_export_dir = self
            .markdown_export_dir
            .trim()
            .chars()
            .take(1_000)
            .collect();
        self.last_save_dir = self.last_save_dir.trim().chars().take(1_000).collect();
        self.skipped_update_version = self
            .skipped_update_version
            .trim()
            .chars()
            .take(40)
            .collect();
        // Same for the editor: empty means "no editor", so it has to survive.
        self.image_editor = self.image_editor.trim().chars().take(1_000).collect();
        self.copy_sound_file = self.copy_sound_file.trim().chars().take(500).collect();
        self.copy_fail_sound_file = self
            .copy_fail_sound_file
            .trim()
            .chars()
            .take(500)
            .collect();
        self.gif_favorites = {
            let mut cleaned: Vec<GifFavorite> = Vec::new();
            for favorite in std::mem::take(&mut self.gif_favorites) {
                let clip_id = favorite.clip_id.filter(|id| *id > 0);
                let title = favorite.title.trim().chars().take(160).collect::<String>();
                let mut id = favorite.id.trim().to_string();
                if id.is_empty() {
                    id = match clip_id {
                        Some(clip_id) => format!("clip:{clip_id}"),
                        None => continue,
                    };
                }
                if cleaned
                    .iter()
                    .any(|existing| existing.id.eq_ignore_ascii_case(&id))
                {
                    continue;
                }
                let (url, preview_url, still_url) = match clip_id {
                    Some(_) => (String::new(), String::new(), String::new()),
                    None if id.starts_with("local:") => {
                        // Imported GIF files live in the media folder, so their
                        // preview is a bare file name rather than a remote URL.
                        let file = favorite.preview_url.trim().to_string();
                        if !is_custom_gif_name(&file) {
                            continue;
                        }
                        (String::new(), file, String::new())
                    }
                    None => {
                        let url = favorite.url.trim().to_string();
                        if crate::giphy::validate_url(&url).is_err() {
                            continue;
                        }
                        let preview = favorite.preview_url.trim();
                        let preview = if crate::giphy::validate_url(preview).is_ok() {
                            preview.to_string()
                        } else {
                            url.clone()
                        };
                        let still = favorite.still_url.trim();
                        let still = if crate::giphy::validate_url(still).is_ok() {
                            still.to_string()
                        } else {
                            preview.clone()
                        };
                        (url, preview, still)
                    }
                };
                cleaned.push(GifFavorite {
                    id,
                    title,
                    url,
                    preview_url,
                    still_url,
                    clip_id,
                });
                if cleaned.len() >= 100 {
                    break;
                }
            }
            cleaned
        };
        self.ignored_apps = normalise_apps(&self.ignored_apps);

        // The trigger token is compared character by character against what the
        // keyboard types, so whitespace and control characters can never be part of
        // it, and an empty field falls back to `::` rather than disabling the
        // popup in a way the settings page cannot show.
        self.quick_paste_token = self
            .quick_paste_token
            .chars()
            .filter(|c| !c.is_whitespace() && !c.is_control())
            .take(MAX_TOKEN_CHARS)
            .collect();
        if self.quick_paste_token.is_empty() {
            self.quick_paste_token = "::".into();
        }
        self.quick_paste_denied_apps = normalise_apps(&self.quick_paste_denied_apps);

        // Only known sections can be collapsed, and History is always visible.
        let known = ["collections", "archives", "tags", "utilities", "saved", "text"];
        self.sidebar_collapsed = self
            .sidebar_collapsed
            .iter()
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| known.contains(&name.as_str()))
            .fold(Vec::new(), |mut kept: Vec<String>, name| {
                if !kept.contains(&name) {
                    kept.push(name);
                }
                kept
            });

        self.archive_display = {
            let mut cleaned: Vec<ArchiveDisplay> = Vec::new();
            for entry in std::mem::take(&mut self.archive_display) {
                if entry.archive_id <= 0
                    || cleaned.iter().any(|existing| existing.archive_id == entry.archive_id)
                {
                    continue;
                }
                cleaned.push(entry);
                if cleaned.len() >= 200 {
                    break;
                }
            }
            cleaned
        };
        self
    }
}

/// Trims, lower-cases and de-duplicates a list of process names.
///
/// Both deny-lists in the app are compared case-insensitively against the name
/// Windows reports for a window, so the same name spelled two ways has to collapse
/// to one entry.
fn normalise_apps(apps: &[String]) -> Vec<String> {
    let mut cleaned: Vec<String> = Vec::new();
    for app in apps {
        let name = app.trim().to_ascii_lowercase();
        if name.is_empty() || cleaned.contains(&name) {
            continue;
        }
        cleaned.push(name);
        if cleaned.len() >= 100 {
            break;
        }
    }
    cleaned
}

pub fn load(conn: &Connection) -> Result<Settings> {
    let defaults = serde_json::to_value(Settings::default())?;
    let mut merged = match defaults {
        serde_json::Value::Object(map) => map,
        _ => {
            return Err(AppError::msg(
                "settings defaults must serialize to an object",
            ));
        }
    };

    let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (key, raw) = row?;
        // Unknown keys are ignored rather than fatal: a config written by a newer
        // build should not brick an older one.
        if !merged.contains_key(&key) {
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(value) => {
                merged.insert(key, value);
            }
            Err(e) => log::warn!("ignoring malformed setting `{key}`: {e}"),
        }
    }

    let settings: Settings = serde_json::from_value(serde_json::Value::Object(merged))?;
    Ok(settings.sanitized())
}

pub fn save(conn: &Connection, settings: &Settings) -> Result<()> {
    let value = serde_json::to_value(settings)?;
    let map = match value {
        serde_json::Value::Object(map) => map,
        _ => return Err(AppError::msg("settings must serialize to an object")),
    };
    let mut stmt = conn.prepare(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
    )?;
    for (key, value) in map {
        stmt.execute(params![key, value.to_string()])?;
    }
    Ok(())
}

/// Applies a partial update and returns the full, clamped result.
pub fn apply_patch(conn: &Connection, patch: &serde_json::Value) -> Result<Settings> {
    let mut current = serde_json::to_value(load(conn)?)?;
    let patch = patch
        .as_object()
        .ok_or_else(|| AppError::msg("settings patch must be a JSON object"))?;
    let target = current
        .as_object_mut()
        .ok_or_else(|| AppError::msg("settings must serialize to an object"))?;

    for (key, value) in patch {
        // Silently dropping unknown keys keeps the API forward-compatible.
        if target.contains_key(key) {
            target.insert(key.clone(), value.clone());
        } else {
            log::warn!("ignoring unknown setting `{key}`");
        }
    }

    let updated: Settings = serde_json::from_value(current)?;
    let updated = updated.sanitized();
    save(conn, &updated)?;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;

    fn memory_store() -> store::Store {
        store::Store::open_in_memory().unwrap()
    }

    #[test]
    fn appearance_defaults_and_clamping() {
        let store = memory_store();
        let defaults = store.settings();
        assert!(defaults.show_in_taskbar, "the taskbar button is on by default");
        assert_eq!(defaults.view_modes.images, "grid", "images default to cards");
        assert_eq!(defaults.view_modes.text, "list");
        assert_eq!(defaults.view_modes.all, "list");
        assert_eq!(defaults.text_scale, 100);
        assert!((defaults.grid_scale - 1.0).abs() < f64::EPSILON);
        assert!(defaults.grid_scales.is_empty());
        assert!((defaults.emoji_scale - 1.0).abs() < f64::EPSILON);
        assert!(defaults.close_on_double_click, "double-click still dismisses by default");

        let clamped = store
            .update_settings(&serde_json::json!({
                "textScale": 900,
                "gridScale": 99.0,
                "gridScales": { "images": 0.1, "text": 9.0 },
                "emojiScale": 0.1,
                "viewModes": { "text": "nonsense", "images": "grid", "other": "grid" }
            }))
            .unwrap();
        assert_eq!(clamped.text_scale, 200, "text scale is capped");
        assert!((clamped.grid_scale - 2.0).abs() < f64::EPSILON, "card scale is capped");
        assert!((clamped.grid_scales["images"] - 0.6).abs() < f64::EPSILON);
        assert!((clamped.grid_scales["text"] - 2.0).abs() < f64::EPSILON);
        assert!((clamped.emoji_scale - 0.6).abs() < f64::EPSILON);
        assert_eq!(
            clamped.view_modes.text, "list",
            "an unknown view falls back to list"
        );
        assert_eq!(clamped.view_modes.images, "grid");
        assert_eq!(clamped.view_modes.other, "grid");
    }

    #[test]
    fn defaults_are_returned_when_nothing_is_persisted() {
        let store = memory_store();
        let settings = store.settings();
        assert_eq!(settings.hotkey, DEFAULT_HOTKEY);
        assert!(!settings.auto_paste, "auto-paste defaults off");
        assert!(settings.start_hidden);
        assert!(
            !settings.always_on_top,
            "the window is not pinned on top by default"
        );
        assert_eq!(settings.max_age_hours, 0, "hourly retention is off by default");
        assert_eq!(settings.theme.mode, "dark");
        assert_eq!(settings.theme.colors, ThemeColors::dark());
        assert!(
            !settings.setup_complete,
            "a fresh install has not been through the wizard"
        );
    }

    #[test]
    fn titlebar_capture_icons_show_by_default_and_the_choice_persists() {
        let store = memory_store();
        assert!(
            store.settings().show_titlebar_capture_icons,
            "a fresh install keeps the title-bar capture icons"
        );

        let hidden = store
            .update_settings(&serde_json::json!({ "showTitlebarCaptureIcons": false }))
            .unwrap();
        assert!(!hidden.show_titlebar_capture_icons);
        // Hiding the header group is a chrome preference only.
        assert!(hidden.capture_images, "image capture is unaffected");
        assert_eq!(
            hidden.capture_mode, "region",
            "the remembered capture mode is unaffected"
        );

        // A second patch re-reads the stored settings first, so this proves the
        // choice was written rather than only held in memory.
        let kept = store
            .update_settings(&serde_json::json!({ "maxItems": 3000 }))
            .unwrap();
        assert!(
            !kept.show_titlebar_capture_icons,
            "the choice survives a reload from the store"
        );
        assert_eq!(kept.max_items, 3_000);

        let shown = store
            .update_settings(&serde_json::json!({ "showTitlebarCaptureIcons": true }))
            .unwrap();
        assert!(shown.show_titlebar_capture_icons, "showing them again sticks");
    }

    /// Print Screen is opt-in, and the bookkeeping value only appears once the
    /// option has actually taken the key.
    #[test]
    fn print_screen_capture_is_off_until_asked_for() {
        let store = memory_store();
        let settings = store.settings();
        assert!(!settings.print_screen_capture, "a fresh install leaves the key alone");
        assert_eq!(
            settings.print_screen_previous, None,
            "nothing has been changed, so there is nothing to restore"
        );

        let updated = store
            .update_settings(&serde_json::json!({
                "printScreenCapture": true,
                "printScreenPrevious": 1,
            }))
            .unwrap();
        assert!(updated.print_screen_capture);
        assert_eq!(updated.print_screen_previous, Some(1));
        assert_eq!(store.settings().print_screen_previous, Some(1));
    }

    /// The preview's text size is its own scale, and a hand-edited value cannot
    /// take the text somewhere it cannot be read.
    #[test]
    fn the_preview_text_size_is_clamped_and_defaults_to_the_designed_size() {
        let store = memory_store();
        assert_eq!(store.settings().preview_text_scale, 100);

        let bigger = store
            .update_settings(&serde_json::json!({ "previewTextScale": 150 }))
            .unwrap();
        assert_eq!(bigger.preview_text_scale, 150);

        let too_small = store
            .update_settings(&serde_json::json!({ "previewTextScale": 10 }))
            .unwrap();
        assert_eq!(too_small.preview_text_scale, PREVIEW_TEXT_MIN);

        let too_big = store
            .update_settings(&serde_json::json!({ "previewTextScale": 900 }))
            .unwrap();
        assert_eq!(too_big.preview_text_scale, PREVIEW_TEXT_MAX);
    }

    #[test]
    fn capture_mode_defaults_to_region_and_rejects_unknown_values() {
        let store = memory_store();
        assert_eq!(
            store.settings().capture_mode,
            "region",
            "a fresh install captures a region"
        );

        let updated = store
            .update_settings(&serde_json::json!({ "captureMode": "window" }))
            .unwrap();
        assert_eq!(updated.capture_mode, "window");
        assert_eq!(store.settings().capture_mode, "window");

        let reset = store
            .update_settings(&serde_json::json!({ "captureMode": "nonsense" }))
            .unwrap();
        assert_eq!(
            reset.capture_mode, "region",
            "an unknown mode falls back to region"
        );
    }

    #[test]
    fn setup_completion_persists() {
        let store = memory_store();
        let updated = store
            .update_settings(&serde_json::json!({ "setupComplete": true }))
            .unwrap();
        assert!(updated.setup_complete);
        assert!(store.settings().setup_complete);
    }

    #[test]
    fn theme_mode_and_colors_are_sanitized() {
        let store = memory_store();
        let updated = store
            .update_settings(&serde_json::json!({
                "theme": {
                    "mode": "neon",
                    "colors": { "canvas": "not-a-color", "accent": "#ABC123" }
                }
            }))
            .unwrap();
        assert_eq!(updated.theme.mode, "dark", "unknown modes fall back to dark");
        assert_eq!(
            updated.theme.colors.canvas,
            ThemeColors::dark().canvas,
            "an unparseable color keeps the shipped value"
        );
        assert_eq!(
            updated.theme.colors.accent, "#abc123",
            "hex values are lower-cased"
        );

        let light = store
            .update_settings(&serde_json::json!({ "theme": { "mode": "light" } }))
            .unwrap();
        assert_eq!(light.theme.mode, "light");
    }

    #[test]
    fn a_palette_from_before_the_top_rows_had_colors_still_loads() {
        let store = memory_store();
        let loaded = store
            .update_settings(&serde_json::json!({
                "theme": {
                    "mode": "custom",
                    "colors": { "canvas": "#123456", "panel": "#1a2436" }
                }
            }))
            .unwrap();
        assert_eq!(
            loaded.theme.colors.title_bar, None,
            "the frontend falls back to the surface colour rather than a dark one"
        );
        assert_eq!(loaded.theme.colors.tool_bar, None);

        let painted = store
            .update_settings(&serde_json::json!({
                "theme": {
                    "mode": "custom",
                    "colors": { "titleBar": "#111111", "toolBar": "not-a-color" }
                }
            }))
            .unwrap();
        assert_eq!(painted.theme.colors.title_bar.as_deref(), Some("#111111"));
        assert_eq!(painted.theme.colors.tool_bar, None);
    }

    #[test]
    fn the_top_background_image_must_be_a_media_name() {
        let store = memory_store();
        let kept = store
            .update_settings(&serde_json::json!({
                "theme": { "backgroundImage": "theme-background.jpg" }
            }))
            .unwrap();
        assert_eq!(kept.theme.background_image, "theme-background.jpg");

        for junk in ["../../secrets.png", "C:/Users/me/wall.png", "wall paper.png"] {
            let cleared = store
                .update_settings(&serde_json::json!({ "theme": { "backgroundImage": junk } }))
                .unwrap();
            assert_eq!(cleared.theme.background_image, "", "{junk} was kept");
        }
    }

    #[test]
    fn a_preset_theme_keeps_its_id_and_its_palette() {
        let store = memory_store();
        let preset = crate::themes::builtin("midnight").expect("a bundled preset");
        let applied = store
            .update_settings(&serde_json::json!({
                "theme": { "mode": "theme", "id": preset.id, "colors": preset.colors }
            }))
            .unwrap();
        assert_eq!(applied.theme.mode, "theme");
        assert_eq!(applied.theme.id, "midnight");
        assert_eq!(
            applied.theme.canvas(),
            preset.colors.canvas,
            "the window paints the preset's canvas, not the dark default"
        );

        // An id is a file name, so anything else is dropped rather than trusted.
        let junk = store
            .update_settings(&serde_json::json!({
                "theme": { "mode": "theme", "id": "../secrets" }
            }))
            .unwrap();
        assert_eq!(junk.theme.id, "", "a path is not an id");
        assert_eq!(
            junk.theme.mode, "custom",
            "a preset nobody can name is the palette already stored"
        );
    }

    #[test]
    fn settings_written_before_themes_had_ids_still_load() {
        let store = memory_store();
        // The shape an older build wrote: a mode and a palette, no id.
        let loaded = store
            .update_settings(&serde_json::json!({
                "theme": { "mode": "custom", "colors": { "canvas": "#123456" } }
            }))
            .unwrap();
        assert_eq!(loaded.theme.mode, "custom");
        assert_eq!(loaded.theme.id, "");
        assert_eq!(loaded.theme.canvas(), "#123456");
    }

    #[test]
    fn the_capture_outline_sanitiser_keeps_hex_and_rejects_the_rest() {
        assert_eq!(normalize_hex(" #A1B2C3 ").as_deref(), Some("#a1b2c3"));
        assert_eq!(normalize_hex("#abcdef").as_deref(), Some("#abcdef"));
        assert_eq!(normalize_hex("#12345"), None, "a short value is rejected");
        assert_eq!(normalize_hex("abcdef"), None, "the hash is required");
        assert_eq!(normalize_hex("#gggggg"), None, "non-hex digits are rejected");
        assert_eq!(normalize_hex(""), None);
    }

    #[test]
    fn the_capture_sound_is_off_unless_it_is_asked_for() {
        let store = memory_store();
        assert!(
            !store.settings().sound_on_capture,
            "a sound on every Ctrl+C is opt-in"
        );
        let on = store
            .update_settings(&serde_json::json!({ "soundOnCapture": true }))
            .unwrap();
        assert!(on.sound_on_capture);
    }

    #[test]
    fn the_app_hides_for_a_screenshot_unless_it_is_asked_not_to() {
        let store = memory_store();
        assert!(
            store.settings().hide_on_capture,
            "a screenshot should not catch the app by default"
        );
        let kept = store
            .update_settings(&serde_json::json!({ "hideOnCapture": false }))
            .unwrap();
        assert!(!kept.hide_on_capture, "the app stays on screen when asked");
    }

    #[test]
    fn the_capture_delay_defaults_to_off_and_stops_at_a_minute() {
        let store = memory_store();
        assert_eq!(store.settings().capture_delay_secs, 0, "shipped off");

        let on = store
            .update_settings(&serde_json::json!({ "captureDelaySecs": 5 }))
            .unwrap();
        assert_eq!(on.capture_delay_secs, 5);
        assert_eq!(store.settings().capture_delay_secs, 5);

        let capped = store
            .update_settings(&serde_json::json!({ "captureDelaySecs": 5_000 }))
            .unwrap();
        assert_eq!(capped.capture_delay_secs, 60, "a minute is the ceiling");

        let off = store
            .update_settings(&serde_json::json!({ "captureDelaySecs": 0 }))
            .unwrap();
        assert_eq!(off.capture_delay_secs, 0, "the clock toggles it back off");
    }

    #[test]
    fn the_gif_export_size_is_clamped_to_what_a_gif_can_hold() {
        let store = memory_store();
        let defaults = store.settings();
        assert_eq!(defaults.gif_export_fps, 12);
        assert_eq!(defaults.gif_export_width, 720);

        let wide = store
            .update_settings(&serde_json::json!({ "gifExportFps": 90, "gifExportWidth": 9_000 }))
            .unwrap();
        assert_eq!(wide.gif_export_fps, 30);
        assert_eq!(wide.gif_export_width, 3_840);

        let slow = store
            .update_settings(&serde_json::json!({ "gifExportFps": 1, "gifExportWidth": 0 }))
            .unwrap();
        assert_eq!(slow.gif_export_fps, 5);
        assert_eq!(slow.gif_export_width, 0, "zero is the video's own width");
    }

    #[test]
    fn the_capture_outline_defaults_and_falls_back_to_it() {
        let store = memory_store();
        assert_eq!(store.settings().capture_outline, DEFAULT_CAPTURE_OUTLINE);

        let updated = store
            .update_settings(&serde_json::json!({ "captureOutline": "#AABBCC" }))
            .unwrap();
        assert_eq!(updated.capture_outline, "#aabbcc", "hex values are lower-cased");
        assert_eq!(store.settings().capture_outline, "#aabbcc");

        // An unparseable colour must not fail the update: it resets the default.
        let reset = store
            .update_settings(&serde_json::json!({ "captureOutline": "not-a-colour" }))
            .unwrap();
        assert_eq!(reset.capture_outline, DEFAULT_CAPTURE_OUTLINE);
        assert_eq!(store.settings().capture_outline, DEFAULT_CAPTURE_OUTLINE);
    }

    #[test]
    fn hourly_retention_is_clamped() {
        let store = memory_store();
        let updated = store
            .update_settings(&serde_json::json!({ "maxAgeHours": 999_999 }))
            .unwrap();
        assert_eq!(updated.max_age_hours, 87_600);
    }

    #[test]
    fn patch_round_trips_and_reports_full_settings() {
        let store = memory_store();
        let updated = store
            .update_settings(&serde_json::json!({ "autoPaste": true, "maxItems": 42 }))
            .unwrap();
        assert!(updated.auto_paste);
        assert_eq!(updated.max_items, 42);
        // Untouched fields must keep their defaults.
        assert_eq!(updated.hotkey, DEFAULT_HOTKEY);

        let reloaded = store.settings();
        assert!(reloaded.auto_paste);
        assert_eq!(reloaded.max_items, 42);
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let store = memory_store();
        let updated = store
            .update_settings(&serde_json::json!({ "pollIntervalMs": 5, "pasteDelayMs": 99_999 }))
            .unwrap();
        assert_eq!(updated.poll_interval_ms, 120);
        assert_eq!(updated.paste_delay_ms, 2_000);
    }

    #[test]
    fn wrong_type_is_rejected_without_corrupting_state() {
        let store = memory_store();
        assert!(
            store
                .update_settings(&serde_json::json!({ "autoPaste": "yes please" }))
                .is_err()
        );
        assert!(!store.settings().auto_paste);
    }

    #[test]
    fn empty_hotkey_falls_back_to_default() {
        let store = memory_store();
        let updated = store
            .update_settings(&serde_json::json!({ "hotkey": "   " }))
            .unwrap();
        assert_eq!(updated.hotkey, DEFAULT_HOTKEY);
    }

    #[test]
    fn capture_shortcuts_default_to_none_and_are_trimmed() {
        let store = memory_store();
        let defaults = store.settings();
        assert_eq!(
            defaults.capture_region_hotkey, "",
            "a fresh install claims nothing"
        );
        assert_eq!(defaults.capture_window_hotkey, "");
        assert_eq!(defaults.capture_screen_hotkey, "");
        assert_eq!(defaults.capture_scrolling_hotkey, "");
        assert_eq!(defaults.pick_color_hotkey, "");
        assert_eq!(defaults.ruler_hotkey, "");
        assert_eq!(defaults.capture_previous_hotkey, "");

        let updated = store
            .update_settings(&serde_json::json!({
                "captureRegionHotkey": "  Ctrl+Shift+R  ",
                "pickColorHotkey": "   ",
            }))
            .unwrap();
        assert_eq!(
            updated.capture_region_hotkey, "Ctrl+Shift+R",
            "the same trim rule as the other keys"
        );
        assert_eq!(
            updated.pick_color_hotkey, "",
            "an empty capture shortcut means none, never a default"
        );
    }

    #[test]
    fn ruler_options_default_sanely_and_reject_unknown_values() {
        let store = memory_store();
        let defaults = store.settings();
        assert_eq!(defaults.ruler_units, "physical");
        assert_eq!(defaults.ruler_copy_format, "px");
        assert!(defaults.ruler_snap);
        assert_eq!(defaults.ruler_snap_grid, 0);
        assert_eq!(defaults.ruler_snap_threshold, 8);
        assert!(defaults.ruler_edge_rulers);
        assert!(defaults.ruler_guides);
        assert!(defaults.ruler_toolbar_pos.is_none());

        let updated = store
            .update_settings(&serde_json::json!({
                "rulerUnits": "furlongs",
                "rulerCopyFormat": "yaml",
                "rulerSnapGrid": 9_000,
                "rulerSnapThreshold": 1,
                "rulerToolbarPos": { "x": 999_999, "y": -999_999 },
            }))
            .unwrap();
        assert_eq!(updated.ruler_units, "physical");
        assert_eq!(updated.ruler_copy_format, "px");
        assert_eq!(updated.ruler_snap_grid, 100);
        assert_eq!(updated.ruler_snap_threshold, 2);
        let position = updated.ruler_toolbar_pos.expect("a stored position");
        assert_eq!((position.x, position.y), (100_000, -100_000));
    }

    #[test]
    fn ignored_apps_are_normalised_and_deduplicated() {
        let store = memory_store();
        let updated = store
            .update_settings(
                &serde_json::json!({ "ignoredApps": [" KeePassXC.EXE ", "keepassxc.exe", ""] }),
            )
            .unwrap();
        assert_eq!(updated.ignored_apps, vec!["keepassxc.exe"]);
    }

    #[test]
    fn quick_paste_is_off_by_default_and_offers_text_and_emoji() {
        let store = memory_store();
        let defaults = store.settings();
        assert!(
            !defaults.quick_paste_enabled,
            "a system-wide keyboard hook is never switched on unasked"
        );
        assert_eq!(defaults.quick_paste_token, "::");
        assert!(defaults.quick_paste_text && defaults.quick_paste_emoji);
        assert!(
            defaults
                .quick_paste_denied_apps
                .iter()
                .any(|app| app == "keepassxc.exe"),
            "the password managers are pre-denied"
        );
    }

    #[test]
    fn quick_paste_token_loses_whitespace_and_is_never_empty() {
        let store = memory_store();
        let spaced = store
            .update_settings(&serde_json::json!({ "quickPasteToken": " : : " }))
            .unwrap();
        assert_eq!(spaced.quick_paste_token, "::");

        // An empty field falls back rather than leaving the popup unreachable.
        let empty = store
            .update_settings(&serde_json::json!({ "quickPasteToken": "   " }))
            .unwrap();
        assert_eq!(empty.quick_paste_token, "::");

        let long = store
            .update_settings(&serde_json::json!({ "quickPasteToken": "abcdefghij" }))
            .unwrap();
        assert_eq!(long.quick_paste_token.chars().count(), MAX_TOKEN_CHARS);
    }

    #[test]
    fn quick_paste_deny_list_is_normalised_like_the_capture_list() {
        let store = memory_store();
        let updated = store
            .update_settings(
                &serde_json::json!({ "quickPasteDeniedApps": [" KeepassXC.EXE ", "keepassxc.exe", ""] }),
            )
            .unwrap();
        assert_eq!(updated.quick_paste_denied_apps, vec!["keepassxc.exe"]);
    }

    #[test]
    fn private_mode_and_auto_clear_defaults_are_sane() {
        let store = memory_store();
        let defaults = store.settings();
        assert_eq!(defaults.pause_hotkey, DEFAULT_PAUSE_HOTKEY);
        assert!(
            !defaults.auto_clear_clipboard,
            "the clipboard is not emptied unless asked"
        );
        assert_eq!(defaults.auto_clear_delay_secs, 30);
        assert!(defaults.paste_rich_text, "rich text round-trips by default");

        let clamped = store
            .update_settings(&serde_json::json!({
                "pauseHotkey": "  ",
                "autoClearDelaySecs": 99_999
            }))
            .unwrap();
        assert_eq!(
            clamped.pause_hotkey, DEFAULT_PAUSE_HOTKEY,
            "an empty pause key resets"
        );
        assert_eq!(clamped.auto_clear_delay_secs, 3_600, "the delay is capped");
    }

    #[test]
    fn preview_pane_width_and_emoji_favourites_are_sanitised() {
        let store = memory_store();
        assert_eq!(store.settings().detail_pane_width, 286);
        assert!(store.settings().emoji_favorites.is_empty());

        let clamped = store
            .update_settings(&serde_json::json!({
                "detailPaneWidth": 40,
                "emojiFavorites": [" 🎉 ", "🎉", "", "🚀"]
            }))
            .unwrap();
        assert_eq!(
            clamped.detail_pane_width, 168,
            "too narrow for the header's row of buttons"
        );
        assert_eq!(clamped.emoji_favorites, vec!["🎉".to_string(), "🚀".to_string()]);

        let wide = store
            .update_settings(&serde_json::json!({ "detailPaneWidth": 9_999 }))
            .unwrap();
        assert_eq!(wide.detail_pane_width, 1_600);
    }

    #[test]
    fn sidebar_and_archive_display_settings_are_sanitised() {
        let store = memory_store();
        assert!(
            store.settings().sidebar_collapsed.contains(&"collections".to_string()),
            "sidebar lists start folded so the history has room"
        );
        assert!(store.settings().archive_display.is_empty());

        let updated = store
            .update_settings(&serde_json::json!({
                "sidebarCollapsed": ["Collections", " tags ", "history", "collections", "", "bogus"],
                "archiveDisplay": [
                    {
                        "archiveId": 4,
                        "listContent": false,
                        "listNotes": true,
                        "cardContent": true,
                        "cardNotes": false
                    },
                    { "archiveId": 4, "listContent": true },
                    { "archiveId": 0, "listContent": false }
                ]
            }))
            .unwrap();

        assert_eq!(
            updated.sidebar_collapsed,
            vec!["collections".to_string(), "tags".to_string()],
            "unknown, History and duplicate names are dropped"
        );
        assert_eq!(updated.archive_display.len(), 1, "duplicate and empty ids are dropped");
        let entry = updated.archive_display[0];
        assert_eq!(entry.archive_id, 4);
        assert!(!entry.list_content);
        assert!(entry.list_notes);
        assert!(entry.card_content);
        assert!(!entry.card_notes);

        // Defaults fill any field the stored entry omits.
        store
            .update_settings(&serde_json::json!({
                "archiveDisplay": [{ "archiveId": 9 }]
            }))
            .unwrap();
        let relaxed = store.settings().archive_display;
        assert!(relaxed[0].list_content && relaxed[0].card_notes);
    }

    #[test]
    fn gif_settings_are_clamped_and_sanitised() {
        let store = memory_store();
        assert_eq!(store.settings().giphy_api_key, "");
        assert!(store.settings().gif_favorites.is_empty());
        assert!((store.settings().gif_scale - 1.0).abs() < f64::EPSILON);
        assert!(store.settings().gif_loop, "GIFs loop by default");

        let updated = store
            .update_settings(&serde_json::json!({
                "giphyApiKey": "  personal-key  ",
                "gifScale": 9.0,
                "gifLoop": false,
                "gifFavorites": [
                    {
                        "id": "giphy:abc",
                        "title": "  Dancing cat  ",
                        "url": "https://media.giphy.com/media/abc/giphy.gif",
                        "previewUrl": "https://media.giphy.com/media/abc/200w.gif",
                        "stillUrl": "https://media.giphy.com/media/abc/200w_s.gif",
                        "clipId": null
                    },
                    {
                        "id": "giphy:bad",
                        "title": "Not GIPHY",
                        "url": "https://example.com/a.gif",
                        "previewUrl": "",
                        "clipId": null
                    },
                    { "id": "clip:7", "title": "Image", "clipId": 7 },
                    { "id": "clip:7", "title": "Duplicate", "clipId": 7 },
                    {
                        "id": "local:custom-abc.gif",
                        "title": "  My GIF  ",
                        "url": "",
                        "previewUrl": "custom-abc.gif",
                        "clipId": null
                    },
                    {
                        "id": "local:evil",
                        "title": "Traversal",
                        "url": "",
                        "previewUrl": "../secret.gif",
                        "clipId": null
                    }
                ]
            }))
            .unwrap();

        assert_eq!(updated.giphy_api_key, "personal-key");
        assert!((updated.gif_scale - 2.0).abs() < f64::EPSILON);
        assert!(!updated.gif_loop, "the hover-to-play choice sticks");
        assert_eq!(
            updated.gif_favorites[0].still_url,
            "https://media.giphy.com/media/abc/200w_s.gif"
        );
        assert_eq!(
            updated.gif_favorites.len(),
            3,
            "unsafe URLs, traversal names and duplicates are dropped"
        );
        assert_eq!(updated.gif_favorites[0].title, "Dancing cat");
        assert_eq!(updated.gif_favorites[1].id, "clip:7");
        assert_eq!(updated.gif_favorites[1].clip_id, Some(7));
        assert!(updated.gif_favorites[1].url.is_empty());
        assert_eq!(updated.gif_favorites[2].id, "local:custom-abc.gif");
        assert_eq!(updated.gif_favorites[2].preview_url, "custom-abc.gif");
    }

    #[test]
    fn markdown_export_settings_are_sanitised() {
        let store = memory_store();
        let defaults = store.settings();
        assert_eq!(
            defaults.markdown_export_dir, "",
            "a fresh install asks for a folder each time"
        );
        assert!(
            defaults.markdown_front_matter,
            "front matter is on by default"
        );
        assert!(
            defaults.markdown_date_prefix,
            "dates prefix names by default"
        );

        let updated = store
            .update_settings(&serde_json::json!({
                "markdownExportDir": "  C:\\Users\\me\\Vault  ",
                "markdownFrontMatter": false
            }))
            .unwrap();
        assert_eq!(updated.markdown_export_dir, "C:\\Users\\me\\Vault");
        assert!(!updated.markdown_front_matter);
        assert!(
            updated.markdown_date_prefix,
            "an untouched field keeps its default"
        );

        let cleared = store
            .update_settings(&serde_json::json!({ "markdownExportDir": "   " }))
            .unwrap();
        assert_eq!(
            cleared.markdown_export_dir, "",
            "clearing the folder restores ask-each-time"
        );
    }

    /// The Edit buttons hang off this one string, so the camelCase key has to
    /// round-trip and a padded path has to arrive trimmed.
    #[test]
    fn the_image_editor_setting_round_trips_and_clears() {
        let store = memory_store();
        assert_eq!(
            store.settings().image_editor,
            "",
            "no editor is chosen on a fresh install"
        );

        let updated = store
            .update_settings(&serde_json::json!({
                "imageEditor": "  C:\\Program Files\\ShotCraft\\shotcraft.exe  "
            }))
            .unwrap();
        assert_eq!(
            updated.image_editor, "C:\\Program Files\\ShotCraft\\shotcraft.exe",
            "the path is stored as the dialog handed it over, trimmed"
        );

        let cleared = store
            .update_settings(&serde_json::json!({ "imageEditor": "" }))
            .unwrap();
        assert_eq!(cleared.image_editor, "", "clearing hides the Edit buttons");
    }

    #[test]
    fn saved_searches_are_trimmed_deduplicated_and_capped() {
        let store = memory_store();
        let updated = store
            .update_settings(&serde_json::json!({
                "savedSearches": [
                    { "name": "  Links  ", "query": "  kind:url  " },
                    { "name": "links", "query": "kind:image" },
                    { "name": "  ", "query": "kind:text" },
                    { "name": "Empty query", "query": "   " }
                ]
            }))
            .unwrap();
        assert_eq!(
            updated.saved_searches,
            vec![SavedSearch {
                name: "Links".into(),
                query: "kind:url".into(),
            }],
            "a duplicate name in different case is dropped, keeping the first"
        );
    }
}
