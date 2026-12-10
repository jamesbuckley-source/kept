/**
 * Typed wrappers around the Tauri command surface.
 *
 * Everything the UI can do to the backend goes through here, so the rest of the
 * frontend never hand-builds an `invoke` payload. Argument names are camelCase
 * because Tauri maps snake_case Rust parameters onto camelCase keys on the wire.
 */

import { convertFileSrc, invoke } from "@tauri-apps/api/core";

import type {
  ClipDetail,
  ClipFilter,
  ClipPage,
  Collection,
  ConvertFormat,
  ConvertReport,
  GifFavorite,
  GifQuality,
  GifResult,
  MarkdownExport,
  QuickItem,
  RecordStatus,
  RecordToolchain,
  RichText,
  RulerContext,
  SaveFormat,
  SaveReport,
  Settings,
  StackCopyOutcome,
  StackDropOutcome,
  StackEntry,
  ThemeColors,
  ThemePreset,
  SplitOutcome,
  Stats,
  TypedClipOutcome,
  VaultStatus,
  StorageInfo,
  Tag,
} from "./types";

export type { GifResult };

/** Searches GIPHY; an empty query returns trending GIFs. */
export function searchGiphy(query: string, limit = 24): Promise<GifResult[]> {
  return invoke<GifResult[]>("search_giphy", { query, limit });
}

/** Downloads a GIPHY GIF and puts the file on the clipboard. */
export function copyGif(url: string, hideWindow = false): Promise<void> {
  return invoke("copy_gif", { url, hideWindow });
}

/** Copies a GIF file added to the utility earlier. `file` is its media name. */
export function copyCustomGif(file: string, hideWindow = true): Promise<void> {
  return invoke("copy_custom_gif", { file, hideWindow });
}

/** Copies a local GIF into the utility's media folder and returns a shelf entry. */
export function importCustomGif(path: string): Promise<GifFavorite> {
  return invoke<GifFavorite>("import_custom_gif", { path });
}

/** Marks or unmarks a clip as a secret from the properties pane. */
export function setClipSecret(id: number, secret: boolean): Promise<void> {
  return invoke("set_clip_secret", { id, secret });
}

/** The vault's state: "none", "locked" or "unlocked". */
export function vaultStatus(): Promise<VaultStatus> {
  return invoke<VaultStatus>("vault_status");
}

/** Creates the vault and leaves it open for this run. */
export function createVault(passphrase: string): Promise<void> {
  return invoke("create_vault", { passphrase });
}

export function unlockVault(passphrase: string): Promise<void> {
  return invoke("unlock_vault", { passphrase });
}

/** Forgets the key until it is unlocked again. Sealed clips stay sealed. */
export function lockVault(): Promise<void> {
  return invoke("lock_vault");
}

/** Rewraps the data key; the sealed clips themselves are not touched. */
export function changeVaultPassphrase(current: string, next: string): Promise<void> {
  return invoke("change_vault_passphrase", { current, next });
}

/** Adds or clears the user's note on a clip. */
export function setClipNote(id: number, note: string | null): Promise<string | null> {
  return invoke<string | null>("set_clip_note", { id, note });
}

/** Replaces the body of a text clip after an inline edit. */
export function setClipText(id: number, text: string): Promise<void> {
  return invoke("set_clip_text", { id, text });
}

/** Minimises the window and waits for the next click to sample a screen colour. */
export function pickScreenColor(): Promise<void> {
  return invoke("pick_screen_color");
}

/** Hides the window and opens the onscreen ruler. */
export function openRuler(): Promise<void> {
  return invoke("open_ruler");
}

/** What the ruler overlay needs to draw its first frame. */
export function rulerContext(): Promise<RulerContext> {
  return invoke<RulerContext>("ruler_context");
}

/** Re-takes the desktop snapshot under the overlay (F5). */
export function rulerRefresh(): Promise<RulerContext> {
  return invoke<RulerContext>("ruler_refresh");
}

/** Saves the ruler's own options, e.g. its toolbar position. */
export function rulerPatch(patch: Record<string, unknown>): Promise<void> {
  return invoke("ruler_patch", { patch });
}

/** Puts a measured value on the clipboard and into history. */
export function rulerCopy(text: string): Promise<void> {
  return invoke("ruler_copy", { text });
}
/** Makes the overlay click-through (locked) or interactive again. */
export function rulerLock(locked: boolean): Promise<void> {
  return invoke("ruler_lock", { locked });
}

/** Closes the overlay and releases the shortcuts it holds. */
export function rulerOverlayClose(): Promise<void> {
  return invoke("ruler_overlay_close");
}

/** Hides the window and captures the rectangle the user drags on screen. */
export function captureScreenRegion(): Promise<void> {
  return invoke("capture_screen_region");
}

/** Hides the window and captures the window the user clicks. */
export function captureScreenWindow(): Promise<void> {
  return invoke("capture_screen_window");
}

/** Hides the window and repeats the area the last capture covered. */
export function capturePreviousArea(): Promise<void> {
  return invoke("capture_previous_area");
}

/** Hides the window and captures every monitor at once. */
export function captureWholeScreen(): Promise<void> {
  return invoke("capture_whole_screen");
}

/** Picks a window, scrolls it to the end and captures the whole length. */
export function captureScrollingWindow(): Promise<void> {
  return invoke("capture_scrolling_window");
}

/** Hides the window, frames a region and keeps the text found inside it. */
export function captureTextRegion(): Promise<void> {
  return invoke("capture_text_region");
}

/** Hides the window, frames a region and reads the QR code inside it. */
export function captureQrRegion(): Promise<void> {
  return invoke("capture_qr_region");
}

/** A KeptCraft release, and the build inside it this machine would download. */
export interface KeptCraftRelease {
  /** The tag it was published under, such as `v0.3.0-beta.2`. */
  version: string;
  asset: {
    name: string;
    url: string;
    size: number;
    /** Lower-case hex SHA-256, checked before anything runs. */
    sha256: string;
  };
}

/** The newest KeptCraft build for this machine, without downloading it. */
export function keptcraftRelease(): Promise<KeptCraftRelease> {
  return invoke<KeptCraftRelease>("keptcraft_release");
}

/**
 * Downloads the newest KeptCraft, checks its SHA-256 against the published digest
 * and starts the installer. Resolves with a sentence naming where it landed.
 */
export function installKeptCraft(): Promise<string> {
  return invoke<string>("install_keptcraft");
}

/** Every palette the Appearance page offers: bundled first, then imported. */
export function themesList(): Promise<ThemePreset[]> {
  return invoke<ThemePreset[]>("themes_list");
}

/** The permanent archive the Add Clip Note button writes into. */
export function clipNotes(): Promise<Collection> {
  return invoke<Collection>("clip_notes");
}

/** What reading a theme file produced. */
export interface ThemeImportResult {
  theme: ThemePreset;
  /** True when an import landed on a name that already existed. */
  replaced: boolean;
}

/** Imports a theme from a `.zip` holding a theme.json, or from a bare `.json`. */
export function themeImport(path: string): Promise<ThemeImportResult> {
  return invoke<ThemeImportResult>("theme_import", { path });
}

/** Deletes an imported theme; bundled presets are refused by the backend. */
export function themeRemove(id: string): Promise<void> {
  return invoke("theme_remove", { id });
}

/**
 * Saves the palette on screen as a theme of its own, under a name the user typed.
 *
 * A picture that is only the working slot is copied under the new theme's name by
 * the backend, so the saved theme keeps its own picture once that slot is reused.
 */
export function themeSave(input: {
  name: string;
  colors: ThemeColors;
  captureOutline?: string;
  backgroundImage?: string;
}): Promise<ThemePreset> {
  return invoke<ThemePreset>("theme_save", {
    name: input.name,
    colors: input.colors,
    captureOutline: input.captureOutline ?? null,
    backgroundImage: input.backgroundImage || null,
  });
}

/**
 * Stores a picture for the two top rows, or clears it when `path` is empty.
 *
 * The backend keeps its own copy, so the returned name is what the theme stores
 * and what the window loads; the picked file may be moved afterwards.
 */
export function themeBackground(path: string): Promise<string> {
  return invoke<string>("theme_background", { path });
}

/** A QR code read out of a picture. */
export interface ScannedCode {
  /** Exactly what the code holds. */
  text: string;
  /** The address a browser can load, when the payload is one. */
  url: string | null;
}

/** The QR codes in a stored picture, read on demand. */
export function clipQr(id: number): Promise<ScannedCode[]> {
  return invoke<ScannedCode[]>("clip_qr", { id });
}

export function createQrCode(id: number): Promise<number> {
  return invoke<number>("create_qr_code", { id });
}

/** The macOS privacy grants the capture and paste features need. */
export interface MacosPermissions {
  macos: boolean;
  screenRecording: boolean;
  accessibility: boolean;
}

/** Which grants Kept holds; every one reads true off macOS. */
export function permissions(): Promise<MacosPermissions> {
  return invoke<MacosPermissions>("permissions");
}

/**
 * Asks for one grant: the system prompt where there is one, and the settings
 * pane where the switch is the only way in.
 */
export function requestPermission(
  grant: "screenRecording" | "accessibility",
): Promise<MacosPermissions> {
  return invoke<MacosPermissions>("request_permission", { grant });
}

/** Shows the screen-recording toolbar, where a recording is started. */
export function openRecordBar(): Promise<void> {
  return invoke("open_record_bar");
}

/** The encoder and the audio devices it can see. */
export function recordToolchain(): Promise<RecordToolchain> {
  return invoke<RecordToolchain>("record_toolchain");
}

/** Installs FFmpeg with winget; macOS and Linux answer with what to run instead. */
export function installFfmpeg(): Promise<string> {
  return invoke<string>("install_ffmpeg");
}

/** What the recording is doing, for the timer and the button states. */
export function recordStatus(): Promise<RecordStatus> {
  return invoke<RecordStatus>("record_status");
}

/** Starts recording a region the user drags on screen. */
export function recordRegion(): Promise<void> {
  return invoke("record_region");
}

/** Starts recording the window the user clicks. */
export function recordWindow(): Promise<void> {
  return invoke("record_window");
}

/** Starts recording every monitor at once. */
export function recordScreen(): Promise<void> {
  return invoke("record_screen");
}

/** Opens the placement frame for a recording of a fixed size. */
export function recordFixed(width: number, height: number): Promise<void> {
  return invoke("record_fixed", { width, height });
}

/** Stops a screenshot countdown that is already running. */
export function cancelCaptureDelay(): Promise<void> {
  return invoke("cancel_capture_delay");
}

/** Records an error the window showed, so it is in the log as well as the banner. */
export function reportError(message: string): Promise<void> {
  return invoke("report_error", { message });
}

/** Shows the log file in Explorer. */
export function revealErrorLog(): Promise<void> {
  return invoke("reveal_error_log");
}

/** Writes a GIF converted from a video clip to `path`, and answers with it. */
export function exportGif(id: number, path: string): Promise<string> {
  return invoke("export_gif", { id, path });
}

/**
 * Converts a video clip into a GIF at `quality` and files it as a new clip,
 * answering with the new clip's id. `gif:progress` events report the way along.
 */
export function exportGifClip(
  id: number,
  quality: GifQuality,
): Promise<number> {
  return invoke("export_gif_clip", { id, quality });
}

/** Launches the isolated video & animated GIF editor in its own process. */
export function openMediaEditor(
  id: number,
  themeVars: [string, string][],
  backgroundHex: string,
): Promise<void> {
  return invoke("open_media_editor", { id, themeVars, backgroundHex });
}

export type MediaOutputFormat = "mp4" | "gif" | "webm" | "webp" | "mov";

export interface MediaCropRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface MediaEditSpec {
  startMs: number;
  endMs: number;
  crop: MediaCropRect | null;
  rotate: number;
  flipH: boolean;
  flipV: boolean;
  speed: number;
  reverse: boolean;
  mute: boolean;
  resizeWidth: number;
  fps: number;
  format: MediaOutputFormat;
}

export interface MediaProbeInfo {
  durationMs: number;
  width: number;
  height: number;
  fps: number;
  hasAudio: boolean;
  isGif: boolean;
}

export interface MediaEditorBootstrap {
  clipId: number;
  clipTitle: string;
  isGif: boolean;
  ffmpegAvailable: boolean;
  info: MediaProbeInfo | null;
  probeError: string | null;
  previewUrl: string | null;
  filmstripUrls: string[];
  themeVars: [string, string][];
  lastSaveDir: string | null;
}

/** Editor-process IPC: loads session info, builds GIF preview proxy & filmstrip. */
export function editorBootstrap(): Promise<MediaEditorBootstrap> {
  return invoke<MediaEditorBootstrap>("editor_bootstrap");
}

/** Editor-process IPC: renders the edited media to a chosen path on disk. */
export function editorExportFile(path: string, spec: MediaEditSpec): Promise<string> {
  return invoke<string>("editor_export_file", { path, spec });
}

/** Editor-process IPC: renders and sends the result back to Kept (`new_clip` | `replace_clip`). */
export function editorSaveToKept(
  mode: "new_clip" | "replace_clip",
  spec: MediaEditSpec,
): Promise<string> {
  return invoke<string>("editor_save_to_kept", { mode, spec });
}

/** Editor-process IPC: extracts a single PNG frame at `timeMs` and saves it to Kept. */
export function editorGrabFrame(
  timeMs: number,
  crop: MediaCropRect | null,
  rotate: number,
  flipH: boolean,
  flipV: boolean,
): Promise<string> {
  return invoke<string>("editor_grab_frame", { timeMs, crop, rotate, flipH, flipV });
}

/** Editor-process IPC: cancels any active FFmpeg render. */
export function editorCancelRender(): Promise<void> {
  return invoke("editor_cancel_render");
}

/**
 * Starts the fixed-size recording once the frame has been placed.
 *
 * The rectangle is relative to the placement window, in CSS pixels.
 */
export function recordFixedArea(
  x: number,
  y: number,
  width: number,
  height: number,
): Promise<void> {
  return invoke("record_fixed_area", { x, y, width, height });
}

export function recordPause(): Promise<void> {
  return invoke("record_pause");
}

export function recordResume(): Promise<void> {
  return invoke("record_resume");
}

/** Ends the recording; the backend answers once the file is saved. */
export function recordStop(): Promise<void> {
  return invoke("record_stop");
}

/** A shelf entry that points at a GIF rather than a stored clip. */
export function gifFavoriteFromResult(result: GifResult): GifFavorite {
  return {
    id: `giphy:${result.id}`,
    title: result.title,
    url: result.url,
    previewUrl: result.previewUrl,
    stillUrl: result.stillUrl,
    clipId: null,
  };
}

export interface ListArgs {
  filter?: ClipFilter;
  query?: string;
  limit?: number;
  offset?: number;
}

export function listClips({ filter, query, limit, offset }: ListArgs = {}): Promise<ClipPage> {
  return invoke<ClipPage>("list_clips", { filter, query, limit, offset });
}

export function getClip(id: number): Promise<ClipDetail> {
  return invoke<ClipDetail>("get_clip", { id });
}

export function getStats(): Promise<Stats> {
  return invoke<Stats>("get_stats");
}

/**
 * Puts a clip back on the clipboard. `autoPaste` overrides the stored setting for
 * this one action, and `hideWindow` lets a hover copy leave the overlay open.
 */
export function copyClip(id: number, autoPaste?: boolean, hideWindow = true): Promise<void> {
  return invoke("copy_clip", { id, autoPaste, hideWindow });
}

/**
 * Copies a link with its tracking parameters removed. Answers the names it
 * dropped, which is empty when the stored link was already clean.
 */
export function copyCleanUrl(
  id: number,
  autoPaste?: boolean,
  hideWindow = false,
): Promise<string[]> {
  return invoke<string[]>("copy_clean_url", { id, autoPaste, hideWindow });
}

/** Copies a link back exactly as it was copied, before its trackers were stripped. */
export function copyUncleanedUrl(
  id: number,
  autoPaste?: boolean,
  hideWindow = false,
): Promise<void> {
  return invoke("copy_uncleaned_url", { id, autoPaste, hideWindow });
}

export function setPinned(id: number, pinned: boolean): Promise<void> {
  return invoke("set_pinned", { id, pinned });
}

/**
 * The rows the `::` popup shows.
 *
 * One call serves both states: nothing typed answers the clips used most
 * recently, and two characters or more answers a search. Emoji are matched in the
 * interface, where the names live.
 */
export function quickItems(query: string, limit = 10): Promise<QuickItem[]> {
  return invoke<QuickItem[]>("quick_items", { query, limit });
}

/** Pastes a clip into the window the popup was opened from. */
export function quickCommitClip(id: number): Promise<void> {
  return invoke("quick_commit_clip", { id });
}

/** Pastes literal text: what an emoji row commits. */
export function quickCommitText(text: string): Promise<void> {
  return invoke("quick_commit_text", { text });
}

/** Dismisses the popup without pasting anything. */
export function quickClose(): Promise<void> {
  return invoke("quick_close");
}

// ---- paste stack -----------------------------------------------------------

/** The queue, in paste order. */
export function stackList(): Promise<StackEntry[]> {
  return invoke<StackEntry[]>("stack_list");
}

/** Queues clips; resolves with how many were added, which is fewer at the cap. */
export function stackPush(ids: number[]): Promise<number> {
  return invoke<number>("stack_push", { ids });
}

/** Splits a text clip into one queued item per line. */
export function stackSplit(id: number): Promise<SplitOutcome> {
  return invoke<SplitOutcome>("stack_split", { id });
}

export function stackRemove(id: number): Promise<void> {
  return invoke("stack_remove", { id });
}

export function stackClear(): Promise<void> {
  return invoke("stack_clear");
}

/** Replaces the queue with a collection's clips, in view order. */
export function stackFromCollection(collectionId: number): Promise<number> {
  return invoke<number>("stack_from_collection", { collectionId });
}

/** Pops the stack out into its own always-on-top window. */
export function openStackWindow(): Promise<void> {
  return invoke("open_stack_window");
}

/** Closes that window and puts the panel back in the main window. */
export function closeStackWindow(): Promise<void> {
  return invoke("close_stack_window");
}

/** Pastes the next queued item; resolves false when there was nothing queued. */
export function stackPasteNext(): Promise<boolean> {
  return invoke<boolean>("stack_paste_next");
}

/**
 * Copies every queued item into one clipboard record, leaving the queue alone.
 * Text and images travel as plain text, HTML and RTF.
 */
export function stackCopyAll(): Promise<StackCopyOutcome> {
  return invoke<StackCopyOutcome>("stack_copy_all");
}

/**
 * Pastes every queued item, one at a time, each in its own native shape.
 * The queue is left alone, like Copy all.
 */
export function stackPasteAll(): Promise<StackCopyOutcome> {
  return invoke<StackCopyOutcome>("stack_paste_all");
}

/** Puts the text recognised in an image on the clipboard instead of the image. */
export function copyOcrText(id: number, hideWindow = true): Promise<void> {
  return invoke("copy_ocr_text", { id, hideWindow });
}

/** Puts only the clip's video file on the clipboard, without its address. */
export function copyVideoFile(id: number, hideWindow = true): Promise<void> {
  return invoke("copy_video_file", { id, hideWindow });
}

/** Puts the address the clip's video came from on the clipboard. */
export function copyVideoUrl(id: number, hideWindow = true): Promise<void> {
  return invoke("copy_video_url", { id, hideWindow });
}

/** Puts the path the clip's video file is stored at on the clipboard. */
export function copyVideoPath(id: number, hideWindow = true): Promise<void> {
  return invoke("copy_video_path", { id, hideWindow });
}

/** Puts a file clip's original paths on the clipboard, one per line. */
export function copyFilePaths(id: number, hideWindow = true): Promise<void> {
  return invoke("copy_file_paths", { id, hideWindow });
}

/** Puts an image clip's stored file path on the clipboard as text. */
export function copyImagePath(id: number, hideWindow = true): Promise<void> {
  return invoke("copy_image_path", { id, hideWindow });
}

/** Copies the still frame a video clip shows, rather than the video file. */
export function copyClipThumbnail(id: number, hideWindow = true): Promise<void> {
  return invoke("copy_clip_thumbnail", { id, hideWindow });
}

/** Stops the GIF conversion in flight, if there is one. */
export function cancelGifExport(): Promise<void> {
  return invoke("cancel_gif_export");
}

/** The file name a "Convert to…" dialog should offer for this clip. */
export function suggestConvertName(id: number, format: ConvertFormat): Promise<string> {
  return invoke<string>("suggest_convert_name", { id, format });
}

/**
 * Converts one clip and writes the result to `path`, leaving the clip alone.
 * Resolves with the path actually written.
 */
export function convertClip(id: number, path: string, format: ConvertFormat): Promise<string> {
  return invoke<string>("convert_clip", { id, path, format });
}

/**
 * Converts one clip and files the result as a new clip, resolving with its id.
 *
 * Text targets become a text clip, image targets an image clip; PDF, Word and RTF
 * have nowhere to live in the history, so they are file exports only. Resolves
 * with `null` when the conversion produced exactly what the clip already holds,
 * so nothing new was added.
 */
export function convertClipToClip(id: number, format: ConvertFormat): Promise<number | null> {
  return invoke<number | null>("convert_clip_to_clip", { id, format });
}

/**
 * Converts several clips in one background run, into `dir` or into new clips.
 *
 * Clips the format cannot describe are counted as skipped rather than failing the
 * run, so a mixed selection still produces everything that fits.
 */
export function convertClips(
  ids: number[],
  format: ConvertFormat,
  options: { dir?: string; asClips?: boolean },
): Promise<ConvertReport> {
  return invoke<ConvertReport>("convert_clips", {
    ids,
    format,
    dir: options.dir ?? null,
    asClips: options.asClips ?? false,
  });
}

/** Stops the conversion in flight, between items of a batch. */
export function cancelConversion(): Promise<void> {
  return invoke("cancel_conversion");
}

/** Opens the folder holding the clip's file and selects it. */
export function revealSaveLocation(id: number): Promise<void> {
  return invoke("reveal_save_location", { id });
}

/** Playing time of a clip's video in milliseconds, or null when it has none. */
export function clipLength(id: number): Promise<number | null> {
  return invoke<number | null>("clip_length", { id });
}

/**
 * Reads an image clip's dominant colours, extracting and storing them on the
 * first call so later visits are instant.
 */
export function ensureColorScheme(id: number): Promise<string[]> {
  return invoke<string[]>("ensure_color_scheme", { id });
}

/** A colour sampled from an image preview, and the scheme it now belongs to. */
export interface PickedColor {
  hex: string;
  /** False when the scheme already held the colour and was left alone. */
  added: boolean;
  colors: string[];
}

/**
 * Adds the colour under one point of an image to that clip's scheme.
 *
 * `x` and `y` are 0..1 across the image, so the size the preview is drawn at
 * never has to be known here.
 */
export function addSchemeColor(id: number, x: number, y: number): Promise<PickedColor> {
  return invoke<PickedColor>("add_scheme_color", { id, x, y });
}

/** Creates history entries from files dropped onto the window. */
export function importDroppedFiles(paths: string[]): Promise<number> {
  return invoke<number>("import_dropped_files", { paths });
}

/** Imports dropped files and pushes the resulting clips onto the queue. */
export function stackDropFiles(paths: string[]): Promise<StackDropOutcome> {
  return invoke<StackDropOutcome>("stack_drop_files", { paths });
}

/** Opens the settings page in its own decorated window. */
export function openSettingsWindow(): Promise<void> {
  return invoke("open_settings_window");
}

/** Opens settings scrolled to one section, by slug, e.g. "screen-recording". */
export function openSettingsSection(section: string): Promise<void> {
  return invoke("open_settings_section", { section });
}

/** Opens the setup wizard in its own window. */
export function openWizardWindow(): Promise<void> {
  return invoke("open_wizard_window");
}

/** Opens the window that shows what a released version contains. */
export function openWhatsNewWindow(): Promise<void> {
  return invoke("open_whats_new_window");
}

/** Opens the small window used to type a new clip. */
export function openAddClipWindow(id?: number): Promise<void> {
  return invoke("open_add_clip_window", { id: id ?? null });
}

/** Opens a stored clip in its own always-on-top window. */
export function openStickyClipWindow(id: number): Promise<void> {
  return invoke("open_sticky_clip_window", { id });
}

/**
 * Stores typed text as a new clip without touching the clipboard.
 *
 * `created` is false when the text matched a clip that was already stored, so
 * auto-save knows not to start rewriting that older clip.
 */
export function createTextClip(text: string): Promise<TypedClipOutcome> {
  return invoke<TypedClipOutcome>("create_text_clip", { text });
}

export function deleteClip(id: number): Promise<number> {
  return invoke<number>("delete_clip", { id });
}

export function deleteClips(ids: number[]): Promise<number> {
  return invoke<number>("delete_clips", { ids });
}

export function clearHistory(keepPinned = true): Promise<number> {
  return invoke<number>("clear_history", { keepPinned });
}

/** Applies the retention policy immediately instead of waiting for the next copy. */
export function pruneHistory(): Promise<number> {
  return invoke<number>("prune_history");
}

export function listCollections(): Promise<Collection[]> {
  return invoke<Collection[]>("list_collections");
}

export function createCollection(name: string, color?: string): Promise<Collection> {
  return invoke<Collection>("create_collection", { name, color });
}

export function renameCollection(id: number, name: string): Promise<void> {
  return invoke("rename_collection", { id, name });
}

export function deleteCollection(id: number): Promise<void> {
  return invoke("delete_collection", { id });
}

/** Moves a collection in or out of the archive set. */
export function setCollectionArchived(id: number, archived: boolean): Promise<void> {
  return invoke("set_collection_archived", { id, archived });
}

/** Opens Explorer at the clip's stored file, or at its original folder. */
export function revealClip(id: number): Promise<void> {
  return invoke("reveal_clip", { id });
}

/** Opens Explorer at an archive collection's dedicated folder. */
export function revealArchive(id: number): Promise<void> {
  return invoke("reveal_archive", { id });
}

/** Opens an image clip in the external editor set in settings. */
export function editClip(id: number): Promise<void> {
  return invoke("edit_clip", { id });
}

export function storageInfo(): Promise<StorageInfo> {
  return invoke<StorageInfo>("storage_info");
}

/** Copies the history to `path` and restarts; never resolves on success. */
export function setStorageDir(path: string): Promise<void> {
  return invoke("set_storage_dir", { path });
}

/**
 * Names the sync service `path` belongs to, when one does. Kept asks before it
 * puts a live database into a folder a cloud client rewrites behind it.
 */
export function storageCloudService(path: string): Promise<string | null> {
  return invoke<string | null>("storage_cloud_service", { path });
}

export function setClipCollections(clipId: number, collectionIds: number[]): Promise<number[]> {
  return invoke<number[]>("set_clip_collections", { clipId, collectionIds });
}

/** Files a clip into exactly one archive, or `null` to bring it back out. */
export function setClipArchive(clipId: number, archiveId: number | null): Promise<number[]> {
  return invoke<number[]>("set_clip_archive", { clipId, archiveId });
}

/**
 * Keeps a clip in the hidden archive behind the GIF shelf, or releases it.
 *
 * Saved clips leave the history until they are taken off the shelf again.
 */
export function setClipSavedGif(clipId: number, saved: boolean): Promise<number[]> {
  return invoke<number[]>("set_clip_saved_gif", { clipId, saved });
}

/**
 * Exports several clips into one folder. `byKind` sorts them into `Images`,
 * `Text` and `Files` subfolders.
 */
export function saveClips(ids: number[], dir: string, byKind = false): Promise<SaveReport> {
  return invoke<SaveReport>("save_clips", { ids, dir, byKind });
}

/** Writes text clips as Markdown notes; images and file clips are skipped. */
export function exportMarkdown(ids: number[], dir: string): Promise<MarkdownExport> {
  return invoke<MarkdownExport>("export_markdown", { ids, dir });
}

/** Puts arbitrary text on the clipboard (the emoji browser). */
/** Copies text the app produced — an emoji, a colour value — and records it. */
export function copyText(text: string, source?: string): Promise<void> {
  return invoke("copy_text", { text, source });
}

/** Copies an extracted scheme colour and records it as a colour clip. */
export function copyColor(hex: string): Promise<number> {
  return invoke<number>("copy_color", { hex });
}

/** Files a generated scheme into a new "Color Palette N" archive. */
export function saveColorPalette(colors: string[]): Promise<Collection> {
  return invoke<Collection>("save_color_palette", { colors });
}

/** Fetches the page's preview picture and stores the thumbnail on the clip. */
export function loadLinkPreview(id: number): Promise<string> {
  return invoke<string>("load_link_preview", { id });
}

export function listTags(): Promise<Tag[]> {
  return invoke<Tag[]>("list_tags");
}

export function setClipTags(clipId: number, tags: string[]): Promise<string[]> {
  return invoke<string[]>("set_clip_tags", { clipId, tags });
}

export function renameTag(id: number, name: string): Promise<void> {
  return invoke("rename_tag", { id, name });
}

export function deleteTag(id: number): Promise<void> {
  return invoke("delete_tag", { id });
}

export function setTagColor(id: number, color: string | null): Promise<void> {
  return invoke("set_tag_color", { id, color });
}

// ---- bulk actions ---------------------------------------------------------

export function setPinnedMany(ids: number[], pinned: boolean): Promise<number> {
  return invoke<number>("set_pinned_many", { ids, pinned });
}

export function addTagsMany(ids: number[], tags: string[]): Promise<number> {
  return invoke<number>("add_tags_many", { ids, tags });
}

export function addToCollection(ids: number[], collectionId: number): Promise<number> {
  return invoke<number>("add_to_collection", { ids, collectionId });
}

// ---- payloads -------------------------------------------------------------

/** Copies a clip's payload into `dir`, returning what was written. */
export function saveClip(id: number, dir: string): Promise<SaveReport> {
  return invoke<SaveReport>("save_clip", { id, dir });
}

/** Writes one clip to the exact file a "Save as…" dialog returned. */
export function saveClipAs(id: number, path: string, format: SaveFormat): Promise<string> {
  return invoke<string>("save_clip_as", { id, path, format });
}

/** The file name a save dialog should offer for this clip and format. */
export function suggestSaveName(id: number, format: SaveFormat): Promise<string> {
  return invoke<string>("suggest_save_name", { id, format });
}

/** Opens an http(s) link from a clip in the default browser. */
export function openUrl(url: string): Promise<void> {
  return invoke("open_url", { url });
}

/** Opens the default mail client for an email clip. */
export function openEmail(email: string): Promise<void> {
  return invoke("open_email", { email });
}

/** Reveals any absolute path in Explorer. */
export function revealPath(path: string): Promise<void> {
  return invoke("reveal_path", { path });
}

/** Opens a path with its default application. */
export function openPath(path: string): Promise<void> {
  return invoke("open_path", { path });
}

/** Rich flavours captured with a text clip. */
export function getRichText(id: number): Promise<RichText> {
  return invoke<RichText>("get_rich_text", { id });
}

// ---- private mode ---------------------------------------------------------

export interface PauseState {
  paused: boolean;
  /** Unix-millisecond deadline of a timed pause. */
  until: number | null;
  /** True while paused "until restart". */
  indefinite: boolean;
}

export function captureState(): Promise<PauseState> {
  return invoke<PauseState>("capture_state");
}

export function pauseCapture(minutes?: number, untilRestart?: boolean): Promise<PauseState> {
  return invoke<PauseState>("pause_capture", { minutes, untilRestart });
}

export function resumeCapture(): Promise<PauseState> {
  return invoke<PauseState>("resume_capture");
}

export function getSettings(): Promise<Settings> {
  return invoke<Settings>("get_settings");
}

// ---- onscreen ruler -------------------------------------------------------
// The macOS ruler window draws its own shapes but asks the backend for every
// string it shows, so both ports report measurements identically.

/** One measurement, in physical screen pixels. */
export type RulerMeasurement =
  | { kind: "distance"; a: [number, number]; b: [number, number] }
  | { kind: "box"; left: number; top: number; right: number; bottom: number }
  | { kind: "angle"; vertex: [number, number]; a: [number, number]; b: [number, number] };

export interface RulerSetup {
  /** Top-left of the display in the desktop's coordinate space. */
  origin: [number, number];
  /** Width and height of the display, in physical pixels. */
  width: number;
  height: number;
  /** Backing scale of the display: 2 on a Retina screen. */
  scale: number;
  /** Dots per inch implied by the scale. */
  dpi: number;
  /** Spacing between numbered ruler ticks, in physical pixels. */
  tickStep: number;
}

export interface RulerReadout {
  primary: string;
  secondary: string;
  /** What the Copy button writes. */
  copy: string;
}

export function rulerSetup(): Promise<RulerSetup> {
  return invoke<RulerSetup>("ruler_setup");
}

export function rulerMeasurementText(
  measurement: RulerMeasurement,
  units: string,
  format: string,
  dpi: number,
): Promise<RulerReadout> {
  return invoke<RulerReadout>("ruler_measurement_text", { measurement, units, format, dpi });
}

/** A bare pixel length — a guide's position — in the chosen units. */
export function rulerLengthText(px: number, units: string, dpi: number): Promise<string> {
  return invoke<string>("ruler_length_text", { px, units, dpi });
}

/** Copies the measurement to the clipboard and history; resolves with the text. */
export function rulerCopyMeasurement(
  measurement: RulerMeasurement,
  units: string,
  format: string,
  dpi: number,
): Promise<string> {
  return invoke<string>("ruler_copy_measurement", { measurement, units, format, dpi });
}

/** Makes the overlay click-through, or gives the clicks back. */
export function rulerSetLocked(locked: boolean): Promise<void> {
  return invoke("ruler_set_locked", { locked });
}

/** Closes the ruler and releases anything a lock took over. */
export function rulerClose(): Promise<void> {
  return invoke("ruler_close");
}

export function updateSettings(patch: Partial<Settings>): Promise<Settings> {
  return invoke<Settings>("update_settings", { patch });
}

/** Reports whether a hotkey string parses, without saving it. */
export function validateHotkey(hotkey: string): Promise<string> {
  return invoke<string>("validate_hotkey", { hotkey });
}

/**
 * Finds an installed KeptCraft and answers with the image editor command line
 * that points at it; null when it is not installed.
 */
export function detectKeptCraft(): Promise<string | null> {
  return invoke<string | null>("detect_keptcraft");
}

export function hideWindow(): Promise<void> {
  return invoke("hide_window");
}

export function toggleWindow(): Promise<void> {
  return invoke("toggle_window");
}

export function revealDataDir(): Promise<void> {
  return invoke("reveal_data_dir");
}

/**
 * The loopback server videos are played from, once the backend has answered.
 *
 * WebKitGTK hands a `<video>` to GStreamer, which only opens addresses it has a
 * source for — http, file, blob — so a recording on the custom `media:` scheme
 * fails with "src not supported". Linux therefore publishes them over a loopback
 * port and reports the address at startup; Windows plays them from the scheme and
 * reports nothing, which leaves every URL as it was.
 */
let videoBase: string | null = null;

export function setVideoBase(base: string | null): void {
  videoBase = base;
}

/** The address the backend serves videos from, or `null` where none is needed. */
export function videoBaseUrl(): Promise<string | null> {
  return invoke<string | null>("video_base");
}

/** True for the file names a `<video>` element is given. */
function isVideoFile(fileName: string): boolean {
  return /\.(mp4|webm|m4v)$/i.test(fileName);
}

/**
 * Builds a `media:` URL for a stored image file name.
 *
 * `convertFileSrc` produces the platform-correct form of the custom `media`
 * scheme registered in `lib.rs`; the backend handler accepts a bare file name.
 * Videos go to the loopback server instead, where one is running.
 */
export function mediaUrl(fileName: string): string {
  if (videoBase && isVideoFile(fileName)) {
    return `${videoBase}/${encodeURIComponent(fileName)}`;
  }
  return convertFileSrc(fileName, "media");
}

/** Normalises the string error Tauri hands back into something displayable. */
export function errorMessage(error: unknown): string {
  if (typeof error === "string") return error;
  if (error instanceof Error) return error.message;
  return "Something went wrong.";
}
