/**
 * TypeScript mirrors of the Rust DTOs.
 *
 * Field names match the `#[serde(rename_all = "camelCase")]` shape the backend
 * emits, so these interfaces can be trusted as-is at the IPC boundary.
 */

export type ClipKind = "text" | "image" | "files";

export interface ClipSummary {
  id: number;
  kind: ClipKind;
  preview: string;
  byteSize: number;
  sourceApp: string | null;
  pinned: boolean;
  /** Unix milliseconds. */
  createdAt: number;
  /** Unix milliseconds; advances whenever the clip is copied again. */
  updatedAt: number;
  copyCount: number;
  width: number | null;
  height: number | null;
  /** Media file names, turned into URLs by `mediaUrl`. */
  thumbFile: string | null;
  imageFile: string | null;
  /** The clip's media is encrypted and the vault is locked, so it cannot be shown. */
  mediaLocked: boolean;
  fileCount: number;
  charCount: number;
  /** Paste-stack items splitting this text clip would produce; 0 when it can't split. */
  splitItemCount: number;
  /** True when an image clip has recognised, non-empty text. */
  hasOcr: boolean;
  /** True when the user attached a note to the clip. */
  hasNote: boolean;
  /** Normalised `#rrggbb` when the whole text payload is a color code. */
  color: string | null;
  /** Derived shape of the payload: "color", "url", "email", "path" or "json". */
  contentKind: string | null;
  /** Absolute path of the stored image, for Explorer and drag targets. */
  imagePath: string | null;
  /** The originals a file clip was copied from; empty for every other kind. */
  filePaths: string[];
  /** True when the full animated GIF or video was recovered next to the still frame. */
  animated: boolean;
  /** True when that recovered asset is a video, so it renders as a player. */
  video: boolean;
  /** True while the GIF or video is still being fetched for this clip. */
  motionPending: boolean;
  /** Address the video was served from, when one was recorded. */
  videoUrl: string | null;
  collectionIds: number[];
  tags: string[];
  /** Confidence that the clip holds a credential: "low", "medium" or "high". */
  secretLevel: string | null;
  /** Faces the local detector found in an image clip; 0 otherwise. */
  faceCount: number;
  /** True when this link was stored after tracking parameters were stripped. */
  urlCleaned: boolean;
  /** True when a text clip carries HTML/RTF beside its plain text. */
  hasRich: boolean;
  /**
   * The formats this clip can be rewritten as, in menu order. Decided by the
   * backend from the payload's shape, so the menu never offers a conversion that
   * would fail; empty for a clip nothing can be made of.
   */
  convertTargets: string[];
}

export interface ClipDetail extends ClipSummary {
  /** Present for text clips. */
  text: string | null;
  /** Text recognised in an image clip, when there is any. */
  ocrText: string | null;
  /** A free-form note the user attached to the clip. */
  note: string | null;
  /** The link as copied, when its tracking parameters were stripped. */
  uncleanedUrl: string | null;
}

export interface RichText {
  html: string | null;
  rtf: string | null;
}

/** What a Markdown export wrote, and how many clips had no note body. */
export interface MarkdownExport {
  written: string[];
  skipped: number;
}

/**
 * What a save wrote, and the file-clip originals that had gone missing before it
 * could copy them. A vanished original is reported rather than failing the whole
 * export.
 */
export interface SaveReport {
  written: string[];
  missing: string[];
}

/** The form a clip is written in, chosen from the shape of its payload. */
export type SaveFormat =
  | "text"
  | "markdown"
  | "html"
  | "css"
  | "url"
  | "json"
  | "image"
  | "motion";

/** A target of "Convert to…". Documents, images and video never mix within one clip. */
export type ConvertFormat =
  | "pdf"
  | "docx"
  | "markdown"
  | "html"
  | "text"
  | "rtf"
  | "png"
  | "jpeg"
  | "webp"
  | "gif"
  | "bmp"
  | "ico"
  | "tiff"
  | "mp4"
  | "webm"
  | "mov";

/** What a batch conversion wrote, filed and left out. */
export interface ConvertReport {
  written: string[];
  created: number[];
  /** Clips the target format cannot describe, which were left alone. */
  skipped: number;
  /** One line per item that failed, with the reason. */
  failed: string[];
}

/** Progress of a running conversion, emitted once per finished item. */
export interface ConvertProgress {
  done: number;
  total: number;
  label: string;
  /** How far through the current item an encoder is, when one is running. */
  percent: number | null;
}

export interface ClipPage {
  items: ClipSummary[];
  total: number;
}

/** One row of the `::` auto-complete popup. Emoji rows are built in the interface. */
export interface QuickItem {
  /** The clip to paste; 0 for an emoji row. */
  id: number;
  /** `emoji` never comes from the backend — it is added by the popup itself. */
  kind: ClipKind | "emoji";
  label: string;
  detail: string | null;
  secret: boolean;
}

export interface ClipFilter {
  kind?: ClipKind | null;
  collectionId?: number | null;
  tag?: string | null;
  pinnedOnly?: boolean;
  colorsOnly?: boolean;
  /** Reach clips filed in archive collections, hidden by default. */
  includeArchived?: boolean;
  /** Substring match against the source application. */
  app?: string | null;
  /** Only clips captured before this Unix-millisecond timestamp. */
  before?: number | null;
  /** Only clips captured on or after this Unix-millisecond timestamp. */
  dayStart?: number | null;
  /** Only clips captured before this Unix-millisecond timestamp. */
  dayEnd?: number | null;
  /** Exact `#rrggbb` match. */
  color?: string | null;
  /** Derived payload shape: "url", "email", "path" or "json". */
  contentKind?: string | null;
  /** Only clips flagged as credential-like. */
  secretsOnly?: boolean;
  /** Only image clips the detector found a face in. */
  facesOnly?: boolean;
  /** Only image clips backed by a recovered animation. */
  animatedOnly?: boolean;
  /** Only clips whose recovered asset is a GIF. */
  gifOnly?: boolean;
  /** Only clips whose recovered asset is a video. */
  videoOnly?: boolean;
}

export interface Collection {
  id: number;
  name: string;
  color: string | null;
  /** Archive collections keep their clips out of history and bulk deletes. */
  archived: boolean;
  clipCount: number;
  createdAt: number;
}

export interface Tag {
  id: number;
  name: string;
  color: string | null;
  clipCount: number;
}

/** What a recording is doing, polled by the floating controls. */
export interface RecordStatus {
  phase: "idle" | "recording" | "paused";
  /** Milliseconds recorded so far, pauses excluded. */
  elapsedMs: number;
}

/** The encoder the recorder found, and the devices it can capture audio from. */
export interface RecordToolchain {
  /** False when no FFmpeg was found, which is what turns on the install button. */
  ready: boolean;
  /** Where the encoder was found. */
  path: string | null;
  /** DirectShow audio devices; a loopback one records what the machine plays. */
  devices: string[];
}

/** A named query kept in the settings and shown in the sidebar. */export interface SavedSearch {
  name: string;
  query: string;
}

/** One pinned entry in the GIF utility's top shelf. */
export interface GifFavorite {
  id: string;
  title: string;
  /** GIPHY animation address; empty for a clip saved from the history. */
  url: string;
  /** Smaller GIPHY animation used for the preview; empty for a clip. */
  previewUrl: string;
  /** Static frame used when the preview is not playing. */
  stillUrl: string;
  /** Set when the favourite is an image clip rather than a remote GIF. */
  clipId: number | null;
}

/** One GIPHY result, as the GIF browser needs it. */
export interface GifResult {
  id: string;
  title: string;
  /** Original animation, used when copying. */
  url: string;
  /** Smaller animation used for the grid. */
  previewUrl: string;
  /** Static frame shown while previews only animate on hover. */
  stillUrl: string;
  width: number;
  height: number;
}

export interface Stats {
  total: number;
  pinned: number;
  images: number;
  files: number;
  /** File-list clips that begin with a picture, which Images (All) also lists. */
  imageFiles: number;
  /** Clips that only live in archive collections. */
  archived: number;
  /** Text clips whose payload is a single color code. */
  colors: number;
  mediaBytes: number;
  databaseBytes: number;
}

/** Color tokens mirrored from the backend theme settings. */
export interface ThemeColors {
  canvas: string;
  panel: string;
  panel2: string;
  panel3: string;
  edge: string;
  edgeSoft: string;
  ink: string;
  inkDim: string;
  inkFaint: string;
  accent: string;
  accentHi: string;
  danger: string;
  /** The title bar row; `panel` when the palette predates the choice. */
  titleBar?: string;
  /** The search and tools row under it, on the same rule. */
  toolBar?: string;
}

export type ThemeMode = "dark" | "light" | "custom" | "theme";

/** History ordering, mirrored by the backend's `sortOrder` setting. */
export type SortOrder = "updated-desc" | "updated-asc" | "created-desc" | "created-asc";

/** Screenshot modes offered by the header's capture menu. */
export type CaptureMode = "region" | "window" | "screen" | "scrolling" | "text" | "qr";

/** The presets a video clip can be turned into a GIF at. */
export type GifQuality = "low" | "medium" | "high" | "original";

/**
 * Whether secret clips can be read right now.
 *
 * `none` means no vault has been made, so marking a clip secret will offer to
 * create one; `locked` means sealed clips read as empty until a passphrase is
 * given.
 */
export type VaultStatus = "none" | "locked" | "unlocked";

export type ViewMode = "list" | "grid";

/** Preferred layout per sidebar category. */
export interface ViewModes {
  all: ViewMode;
  text: ViewMode;
  images: ViewMode;
  files: ViewMode;
  colors: ViewMode;
  pinned: ViewMode;
  other: ViewMode;
}

export const DEFAULT_VIEW_MODES: ViewModes = {
  all: "list",
  text: "list",
  images: "grid",
  files: "list",
  colors: "grid",
  pinned: "list",
  other: "list",
};

export interface Theme {
  mode: ThemeMode;
  /** The bundled or imported preset in use, when `mode` is "theme". */
  id: string;
  colors: ThemeColors;
  /** Media file name of the picture spanning the two top rows; empty for none. */
  backgroundImage: string;
}

/** A named palette: bundled with Kept, or imported from a theme file. */
export interface ThemePreset {
  id: string;
  name: string;
  colors: ThemeColors;
  /** Colour of the capture overlays; the global setting when absent. */
  captureOutline?: string;
  /** Media file name of a picture spanning the two top rows, when it carries one. */
  backgroundImage?: string;
  author?: string;
  /** Bundled presets can be applied but not removed. */
  builtin: boolean;
}

/**
 * The shipped capture outline colour: the blue the overlays have always painted
 * with, so the option changes nothing until it is used.
 */
export const DEFAULT_CAPTURE_OUTLINE = "#d60000";

export interface StorageInfo {
  dataDir: string;
  defaultDir: string;
  custom: boolean;
  /** The sync service that owns the folder, when one does. */
  cloud: string | null;
}

export interface Settings {
  hotkey: string;  /** Shortcut that toggles the private capture pause. */
  pauseHotkey: string;
  /** Shortcut that opens the New clip window; empty means none. */
  newClipHotkey: string;
  /** Shortcut for a region capture; empty means the action has none. */
  captureRegionHotkey: string;
  /** Shortcut that captures the window the user clicks. */
  captureWindowHotkey: string;
  /** Shortcut that captures every monitor. */
  captureScreenHotkey: string;
  /** Shortcut that captures a scrolling window. */
  captureScrollingHotkey: string;
  /** Shortcut that captures a region and keeps the text found in it. */
  captureTextHotkey: string;
  /** Shortcut that samples a screen colour. */
  pickColorHotkey: string;
  /** Shortcut that opens the onscreen ruler; empty means none. */
  rulerHotkey: string;
  /** Shortcut that repeats the last capture area; empty means none. */
  capturePreviousHotkey: string;
  /** How the ruler prints measurements: "physical", "dip" or "both". */
  rulerUnits: "physical" | "dip" | "both";
  /** What the ruler's Copy button writes. */
  rulerCopyFormat: "px" | "pair" | "css" | "json";
  /** Snap ruler endpoints and guides to nearby edges. */
  rulerSnap: boolean;
  /** Grid the ruler snaps to, in physical pixels; 0 means off. */
  rulerSnapGrid: number;
  /** How far, in physical pixels, a snap may reach. */
  rulerSnapThreshold: number;
  /** Show the four edge rulers. */
  rulerEdgeRulers: boolean;
  /** Allow guides dragged out of the edge rulers. */
  rulerGuides: boolean;
  /** Last toolbar position, in physical screen pixels. */
  rulerToolbarPos: { x: number; y: number } | null;
  /** Shortcut that starts a screen recording; empty means none. */
  recordHotkey: string;
  /** Shortcut that stops the recording in progress. */
  recordStopHotkey: string;
  /** Shortcut that pauses or resumes the recording in progress. */
  recordPauseHotkey: string;
  /** Shortcut that pastes the next paste-stack item; empty means none. */
  stackPasteHotkey: string;
  /** An ffmpeg to use instead of the one on PATH. */
  recordFfmpegPath: string;
  /** Draw the pointer into the recording. */
  recordMouse: boolean;
  /** DirectShow audio device to record; empty records silent video. */
  recordAudioDevice: string;
  /** Frames per second asked of the desktop. */
  recordFps: number;
  /** Size the custom fixed-area option places, in pixels. */
  recordFixedWidth: number;
  recordFixedHeight: number;
  /** What a recording starts with: "region", "window", "screen" or "fixed:WxH". */
  recordMode: string;
  /** Let Print Screen start the default capture, taking the key from the Snipping Tool. */
  printScreenCapture: boolean;
  /** Fetch a preview picture for every copied link. Off by default. */
  linkPreviewsAuto: boolean;
  /** Strip tracking parameters from a copied link before the clip is stored. */
  stripUrlTrackers: boolean;
  /** What Windows' Print Screen setting was before the app changed it; bookkeeping only. */
  printScreenPrevious?: number | null;
  /** Keep HTML/RTF alongside the plain body and paste it back. */
  pasteRichText: boolean;
  /** Empty the clipboard a while after a clip is reused. */
  autoClearClipboard: boolean;
  /** Seconds before the clipboard is emptied; 0 means as soon as the overlay hides. */
  autoClearDelaySecs: number;
  autoPaste: boolean;
  pasteDelayMs: number;
  launchAtLogin: boolean;
  startHidden: boolean;
  hideOnBlur: boolean;
  /** Keep the overlay above other applications. */
  alwaysOnTop: boolean;
  showInTaskbar: boolean;
  /** Show the eyedropper and capture group in the title bar. */
  showTitlebarCaptureIcons: boolean;
  captureImages: boolean;
  captureFiles: boolean;
  /** Screenshot mode remembered by the header button. */
  captureMode: CaptureMode;
  preferImagesOverText: boolean;
  ignoreSensitive: boolean;
  ignoredApps: string[];
  /** Open the `::` auto-complete popup while typing in any application. */
  quickPasteEnabled: boolean;
  /** Characters that open the popup, with no whitespace. */
  quickPasteToken: string;
  /** Process names the token does nothing in. */
  quickPasteDeniedApps: string[];
  /** Let the popup offer text clips. */
  quickPasteText: boolean;
  /** Let the popup offer emoji, matched by name. */
  quickPasteEmoji: boolean;
  /** Look for faces in screenshots, so images can be filtered as People. */
  detectFaces: boolean;
  /** Minutes a clip marked secret survives; 0 keeps it under ordinary retention. */
  secretMaxAgeMins: number;
  /** Text size of the quick preview, in percent; 100 is the designed size. */
  previewTextScale: number;
  maxItems: number;
  maxAgeDays: number;
  /** Sub-day retention; both age limits apply, 0 disables one. */
  maxAgeHours: number;
  maxTextBytes: number;
  maxImageBytes: number;
  pollIntervalMs: number;
  /** "list" or "grid", per history category. */
  viewModes: ViewModes;
  /** Card size multiplier for the grid view (0.6 – 2.0). */
  gridScale: number;
  /** Card size overrides keyed by history subsection, so each keeps its zoom. */
  gridScales: Record<string, number>;
  /** Preview size multiplier for the emoji browser (0.6 – 2.0). */
  emojiScale: number;
  /** Close the overlay when a clip is activated with a double click. */
  closeOnDoubleClick: boolean;
  /** Whether the right-hand preview pane is expanded. */
  detailPaneOpen: boolean;
  /** Width of the preview pane in CSS pixels. */
  detailPaneWidth: number;
  /** Interface scale in percent; 100 is the designed size (70 – 200). */
  textScale: number;
  sortOrder: SortOrder;
  theme: Theme;
  /** Colour of the capture overlays' border, highlight, chip and crosshair. */
  captureOutline: string;
  /** Seconds to wait before a screenshot is taken; 0 is the delay switched off. */
  captureDelaySecs: number;
  /** Hide the app before a screenshot; off leaves it in the picture. */
  hideOnCapture: boolean;
  /** Play the copy sound for every capture the watcher takes. */
  soundOnCapture: boolean;
  /** Frames per second of a GIF exported from a video clip. */
  gifExportFps: number;
  /** Width of that GIF in pixels; 0 keeps the video's own width. */
  gifExportWidth: number;
  /** Check GitHub for a newer release; off disables the schedule entirely. */
  autoUpdate: boolean;
  /** Unix milliseconds of the last update check. */
  lastUpdateCheck: number;
  /** A release the user skipped, so the update window stops offering it. */
  skippedUpdateVersion: string;
  /** Saved queries shown as smart views in the sidebar. */
  savedSearches: SavedSearch[];
  /** Emoji pinned to the top of the emoji browser. */
  emojiFavorites: string[];
  /** Optional personal GIPHY key; the public test key is used when empty. */
  giphyApiKey: string;
  /** Play a short tick when a copy succeeds. */
  copySound: boolean;
  /** WAV for a successful copy; empty plays the bundled tick. */
  copySoundFile: string;
  /** Play a lower tone when a copy fails. */
  copyFailSound: boolean;
  /** WAV for a failed copy; empty plays the bundled failure sound. */
  copyFailSoundFile: string;
  /** Flag clips that look like they hold a credential. */
  flagSecrets: boolean;
  /** Also flag keyword-and-entropy matches. */
  secretHeuristics: boolean;
  /** Leave flagged secrets out of history entirely. */
  skipSecretCapture: boolean;
  /** GIFs pinned to the top of the GIF utility. */
  gifFavorites: GifFavorite[];
  /** GIF preview size multiplier (0.6 – 2.0). */
  gifScale: number;
  /** Keep GIF previews looping; off plays them only while hovered. */
  gifLoop: boolean;
  /** Folder one-click Markdown exports go to; empty asks each time. */
  markdownExportDir: string;
  /** Folder the last save used, so the next dialog starts there. */
  lastSaveDir: string;
  /** Precede exported notes with YAML front matter. */
  markdownFrontMatter: boolean;
  /** Prefix note filenames with the capture date. */
  markdownDatePrefix: boolean;
  /** Executable that image clips open in from their Edit button; empty hides it. */
  imageEditor: string;
  /** How many archives the sidebar lists before offering "Show all". */
  sidebarListLimit: number;
  /** Whether the left-hand filter sidebar is showing. */
  sidebarOpen: boolean;
  /** Whether the text payload sub-types are expanded in the sidebar. */
  textExpanded: boolean;
  /** Whether the image sub-types are expanded in the sidebar. */
  imagesExpanded: boolean;
  /** Sidebar sections the user collapsed; History is never collapsible. */
  sidebarCollapsed: string[];
  /** Sidebar section ids in the user's drag order; empty keeps the built-in one. */
  sidebarSectionOrder: string[];
  /** Preview-pane section ids in the user's drag order. */
  detailSectionOrder: string[];
  /** Preview-pane section ids folded shut. */
  detailCollapsed: string[];
  /** Per-archive content and note visibility. */
  archiveDisplay: ArchiveDisplay[];
  /** Set once the first-run wizard has been finished or skipped. */
  setupComplete: boolean;
}

/** Per-archive choices for what list rows and cards reveal. */
export interface ArchiveDisplay {
  archiveId: number;
  listContent: boolean;
  listNotes: boolean;
  cardContent: boolean;
  cardNotes: boolean;
}

export const DEFAULT_ARCHIVE_DISPLAY: Omit<ArchiveDisplay, "archiveId"> = {
  listContent: true,
  listNotes: true,
  cardContent: true,
  cardNotes: true,
};

/** One of the text payload shapes broken out under "Text". */
export type TextContentKind = "url" | "email" | "path" | "json" | "markdown";

export const TEXT_CONTENT_LABEL: Record<TextContentKind, string> = {
  url: "Link",
  email: "Email",
  path: "Path",
  json: "JSON",
  markdown: "Markdown",
};

/** Sidebar selection, kept separate from the filter sent to the backend. */
export type SidebarView =
  | { kind: "all" }
  | { kind: "text" }
  | { kind: "content"; contentKind: TextContentKind }
  | { kind: "secrets" }
  | { kind: "image" }
  | { kind: "screenshots" }
  | { kind: "recordings" }
  | { kind: "people" }
  | { kind: "gif" }
  | { kind: "video" }
  | { kind: "files" }
  | { kind: "colors" }
  | { kind: "pinned" }
  | { kind: "collection"; id: number; name: string }
  | { kind: "tag"; name: string }
  | { kind: "search"; name: string; query: string }
  | { kind: "emoji" }
  | { kind: "gifs" };

export function viewLabel(view: SidebarView): string {
  switch (view.kind) {
    case "all":
      return "All clips";
    case "text":
      return "Text";
    case "content":
      return TEXT_CONTENT_LABEL[view.contentKind];
    case "secrets":
      return "Secrets";
    case "image":
      return "Images";
    case "screenshots":
      return "Screenshots";
    case "recordings":
      return "Screen recordings";
    case "people":
      return "People";
    case "gif":
      return "GIFs";
    case "video":
      return "Video";
    case "files":
      return "Files";
    case "colors":
      return "Colors";
    case "pinned":
      return "Pinned";
    case "collection":
      return view.name;
    case "tag":
      return `#${view.name}`;
    case "search":
      return view.name;
    case "emoji":
      return "Emoji";
    case "gifs":
      return "My GIFs";
  }
}

export function viewFilter(view: SidebarView): ClipFilter {
  switch (view.kind) {
    case "all":
      return {};
    case "text":
      return { kind: "text" };
    case "content":
      return { kind: "text", contentKind: view.contentKind };
    case "secrets":
      return { secretsOnly: true };
    case "image":
      return { kind: "image" };
    case "screenshots":
      // Every capture this app takes is filed under the "Screenshot" source.
      return { kind: "image", app: "Screenshot" };
    case "recordings":
      // Recordings are image clips whose MP4 sits beside the poster frame, filed
      // under their own source so an ordinary screenshot is never caught here.
      return { kind: "image", app: "Screen recording" };
    case "people":
      return { kind: "image", facesOnly: true };
    case "gif":
      // Any clip kind can carry a recovered GIF, and a video is its own view.
      return { gifOnly: true };
    case "video":
      return { videoOnly: true };
    case "files":
      return { kind: "files" };
    case "colors":
      return { colorsOnly: true };
    case "pinned":
      return { pinnedOnly: true };
    case "collection":
      return { collectionId: view.id };
    case "tag":
      return { tag: view.name };
    case "search":
      // A saved search is a query string, folded in by `parseSearch`.
      return {};
    case "emoji":
    case "gifs":
      return {};
  }
}

/** The query a saved search should type into the search bar. */
export function viewQuery(view: SidebarView): string {
  return view.kind === "search" ? view.query : "";
}

/**
 * One item in the paste stack: either a stored clip or a line split out of a text
 * clip, never both. Rows are addressed by `id`, so removing one renumbers nothing.
 */
export interface StackEntry {
  id: number;
  clip: ClipSummary | null;
  text: string | null;
}

/** What splitting a text clip produced. */
export interface SplitOutcome {
  /** Items the split found in the clip. */
  total: number;
  /** How many of them the stack had room for. */
  queued: number;
}

/** What "Copy all" put into one clipboard record. */
export interface StackCopyOutcome {
  /** Stack items that made it into the record. */
  items: number;
  /** Images carried inside the rich-text flavours. */
  images: number;
  /** Images that only contributed their path (too large or missing on disk). */
  skipped: number;
}

/** What a drop onto the Stacks window took: the clips queued, and the queue after. */
export interface StackDropOutcome {
  queued: number;
  total: number;
}

/** The row a typed clip was stored as, and whether it was new. */
export interface TypedClipOutcome {
  id: number;
  created: boolean;
}

/** A rectangle in physical screen pixels. */
export interface RulerRect {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/** Everything the Linux ruler overlay needs to draw its first frame. */
export interface RulerContext {
  bounds: RulerRect;
  /** Visible windows, in screen pixels, for window snapping. */
  windows: RulerRect[];
  /** The desktop under the overlay, as a PNG data URL (null when ungrabbable). */
  snapshot: string | null;
  units: Settings["rulerUnits"];
  copyFormat: Settings["rulerCopyFormat"];
  snap: boolean;
  snapGrid: number;
  snapThreshold: number;
  edgeRulers: boolean;
  guides: boolean;
  /** Where the toolbar was last left, in screen pixels. */
  toolbarPos: { x: number; y: number } | null;
  /** True when the page has to paint the snapshot behind the ruler. */
  opaque: boolean;
}
