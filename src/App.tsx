import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { MouseEvent as ReactMouseEvent } from "react";
import type { DragEvent as ReactDragEvent } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { ask, open as openDialog, save } from "@tauri-apps/plugin-dialog";

import { AddClipForm } from "./components/AddClipForm";
import { ClipDetailPane } from "./components/ClipDetailPane";
import { ClipGrid } from "./components/ClipGrid";
import { ClipList, scrollRowIntoView } from "./components/ClipList";
import { ClipPreviewOverlay } from "./components/ClipPreviewOverlay";
import { StickyClipWindow } from "./components/StickyClipWindow";
import { displayHex } from "./components/ColorSwatch";
import { ContextMenu, type ContextMenuItem } from "./components/ContextMenu";
import { VaultPrompt } from "./components/VaultPrompt";
import { VaultGateProvider } from "./lib/vaultGate";
import { windowKind } from "./lib/windowKind";
import { isMac } from "./lib/platform";
import { EmojiBrowser } from "./components/EmojiBrowser";
import { GifBrowser } from "./components/GifBrowser";
import { WizardWindow } from "./components/WizardWindow";
import { PromptDialog } from "./components/PromptDialog";
import { CaptureCountdown } from "./components/CaptureCountdown";
import { Ruler } from "./components/Ruler";
import { RulerUnlock } from "./components/RulerUnlock";
import { RecordArea } from "./components/RecordArea";
import { RulerOverlay } from "./components/RulerOverlay";
import { PasteStackWindow } from "./components/PasteStackWindow";
import { RecordBar } from "./components/RecordBar";
import { WhatsNewDialog } from "./components/WhatsNewDialog";
import { WhatsNewWindow } from "./components/WhatsNewWindow";
import { MediaEditorWindow } from "./components/MediaEditorWindow";
import { SearchBar, type ViewMode } from "./components/SearchBar";
import { SettingsPanel } from "./components/SettingsPanel";
import { Sidebar } from "./components/Sidebar";
import { StatusBar } from "./components/StatusBar";
import { TitleBar } from "./components/TitleBar";
import { IconArchive, IconClose, IconCopy, IconExternal, IconFolder, IconGif, IconImage, IconList, IconMail, IconPencil, IconPin, IconPlus, IconQrCapture, IconSave, IconShield, IconStack, IconTag, IconText, IconTrash, IconVideo } from "./components/icons";
import { useDebounced, useHistory, useNow } from "./hooks/useHistory";
import { useSettings } from "./hooks/useSettings";
import { useStack } from "./hooks/useStack";
import { useUpdater } from "./hooks/useUpdater";
import { colorSchemeText } from "./lib/colorScheme";
import { fileUri, clipHasPreviewImage } from "./lib/format";
import { projectUrl, releaseUrl } from "./lib/links";
import type { EmojiEntry } from "./lib/emoji";
import {
  addSchemeColor,
  addTagsMany,
  changeVaultPassphrase,
  createVault,
  addToCollection,
  captureScreenRegion,
  captureScreenWindow,
  captureScrollingWindow,
  capturePreviousArea,
  captureTextRegion,
  captureQrRegion,
  captureWholeScreen,
  captureState,
  cancelGifExport,
  cancelConversion,
  clearHistory,
  convertClip,
  convertClipToClip,
  convertClips,
  suggestConvertName,
  copyClip,
  copyCleanUrl,
  copyColor,
  copyOcrText,
  copyText,
  copyUncleanedUrl,
  copyVideoFile,
  copyVideoUrl,
  copyVideoPath,
  copyFilePaths,
  copyImagePath,
  copyClipThumbnail,
  createCollection,
  createQrCode,
  deleteClip,
  deleteClips,
  deleteCollection,
  deleteTag,
  editClip,
  ensureColorScheme,
  errorMessage,
  exportGif,
  exportGifClip as exportGifClipIpc,
  exportMarkdown,
  getClip,
  getStats,
  hideWindow,
  importDroppedFiles,
  clipNotes,
  listClips,
  listCollections,
  listTags,
  openPath,
  openEmail,
  openAddClipWindow,
  openMediaEditor,
  openWizardWindow,
  openWhatsNewWindow,
  openRecordBar,
  openRuler,
  openStickyClipWindow,
  openSettingsWindow,
  openUrl,
  pauseCapture,
  pickScreenColor,
  pruneHistory,
  renameCollection,
  renameTag,
  reportError,
  resumeCapture,
  revealArchive,
  revealSaveLocation,
  revealDataDir,
  revealPath,
  saveClip,
  saveClipAs,
  suggestSaveName,
  saveClips,
  saveColorPalette,
  loadLinkPreview,
  mediaUrl,
  setClipArchive,
  setClipCollections,
  setClipSavedGif,
  setClipNote,
  lockVault,
  setClipSecret,
  unlockVault,
  vaultStatus as vaultStatusCall,
  setClipTags,
  setClipText,
  setCollectionArchived,
  setPinned,
  setPinnedMany,
  setTagColor,
  closeStackWindow,
  openStackWindow,
  stackClear,
  stackDropFiles,
  stackCopyAll,
  stackPasteAll,
  stackFromCollection,
  stackPasteNext,
  stackPush,
  stackRemove,
  stackSplit,
  setVideoBase,
  videoBaseUrl,
  type PauseState,
} from "./lib/ipc";
import type { ClipAction } from "./lib/actions";
import { parseSearch, removeToken } from "./lib/search";
import { bundledReleaseNotes, notesHighlights } from "./lib/releaseNotes";
import { applyTheme } from "./lib/theme";
import { tagColorMap } from "./lib/tagColor";
import {
  DEFAULT_ARCHIVE_DISPLAY,
  DEFAULT_VIEW_MODES,
  viewFilter,
  viewLabel,
  viewQuery,
  type ClipDetail,
  type ClipSummary,
  type Collection,
  type ConvertFormat,
  type ConvertProgress,
  type GifFavorite,
  type MarkdownExport,
  type SavedSearch,
  type SaveFormat,
  type SaveReport,
  type Settings,
  type SidebarView,
  type VaultStatus,
  type Stats,
  type CaptureMode,
  type GifQuality,
  type Tag,
  type ViewModes,
  type ArchiveDisplay,
} from "./lib/types";

type Route = "history" | "settings" | "add-clip";

/** Sent by the backend when the tray or hotkey wants a particular pane shown. */
const ROUTE_EVENT = "ui:route";
const HISTORY_CHANGED = "history:changed";
const CAPTURE_PAUSED = "capture:paused";
const COLOR_PICKED = "ui:color-picked";
const SCREENSHOT_CAPTURED = "ui:screenshot-captured";

/** Payload of `COLOR_PICKED`; `error` is set when sampling failed. */
interface ColorPickPayload {
  hex: string | null;
  id: number | null;
  error?: string | null;
}

/** Payload of `SCREENSHOT_CAPTURED`; `error` is set when the capture failed. */
interface ScreenshotPayload {
  id: number | null;
  /** False when the capture could not be put on the clipboard. */
  copied?: boolean;
  /** Set by a text capture, whose notice names words rather than a picture. */
  kind?: "image" | "text";
  /** Set by a QR capture, whose notice names the code rather than the words. */
  qr?: boolean;
  /** The link a scanned code holds, for the browser to open. */
  qrUrl?: string | null;
  error?: string | null;
}

/** The one-line questions the UI asks through `PromptDialog`. */
type Prompt =
  | { kind: "rename-tag"; tag: Tag }
  | { kind: "tag-color"; tag: Tag }
  | { kind: "bulk-tag" }
  | { kind: "bulk-collect" }
  | { kind: "bulk-archive" }
  | { kind: "new-collection" }
  | { kind: "new-archive" }
  | { kind: "save-search" }
  | { kind: "rename-search"; search: SavedSearch };

/** True when the user, not FFmpeg, ended a GIF conversion. */
function isGifCancelled(error: unknown): boolean {
  return errorMessage(error).toLowerCase().includes("cancelled");
}

/** Reports a Markdown export, folder included, in the notice strip. */
function markdownNotice(exported: MarkdownExport, dir: string): string {
  const notes = `${exported.written.length} note${exported.written.length === 1 ? "" : "s"}`;
  const skipped =
    exported.skipped > 0
      ? ` Skipped ${exported.skipped} clip${exported.skipped === 1 ? "" : "s"} that ${exported.skipped === 1 ? "is" : "are"} not text.`
      : "";
  const head =
    exported.written.length === 0
      ? `Nothing to export to ${dir}.`
      : `Exported ${notes} to ${dir}.`;
  return head + skipped;
}

/** One way a clip can leave the app. */
interface SaveChoice {
  label: string;
  format: SaveFormat;
  /** What the file dialog calls this kind of file. */
  filterName: string;
  extensions: string[];
}

/**
 * The ways a clip can be saved, in the order they make sense for its shape.
 *
 * A clip is not just "one thing to write": a link is useful as a shortcut a
 * double-click opens, a colour as a stylesheet property, and a GIF or video keeps
 * its movement instead of collapsing to a single frame.
 */
function saveChoices(clip: ClipSummary): SaveChoice[] {
  if (clip.kind === "image") {
    if (!clip.animated) {
      return [
        { label: "Save image…", format: "image", filterName: "PNG image", extensions: ["png"] },
      ];
    }
    return [
      clip.video
        ? { label: "Save video…", format: "motion", filterName: "MP4 video", extensions: ["mp4"] }
        : { label: "Save GIF…", format: "motion", filterName: "GIF image", extensions: ["gif"] },
      { label: "Save still frame…", format: "image", filterName: "PNG image", extensions: ["png"] },
    ];
  }
  if (clip.kind === "files") return [];

  switch (clip.contentKind) {
    case "color":
      return [
        { label: "Save as text…", format: "text", filterName: "Text", extensions: ["txt"] },
        { label: "Save as CSS…", format: "css", filterName: "CSS", extensions: ["css"] },
      ];
    case "url":
      return [
        {
          label: "Save shortcut…",
          format: "url",
          filterName: "Internet shortcut",
          extensions: ["url"],
        },
        { label: "Save as text…", format: "text", filterName: "Text", extensions: ["txt"] },
      ];
    case "json":
      return [{ label: "Save as JSON…", format: "json", filterName: "JSON", extensions: ["json"] }];
    case "markdown":
      return [
        {
          label: "Save as Markdown…",
          format: "markdown",
          filterName: "Markdown",
          extensions: ["md"],
        },
        { label: "Save as text…", format: "text", filterName: "Text", extensions: ["txt"] },
      ];
    default: {
      const choices: SaveChoice[] = [
        { label: "Save as text…", format: "text", filterName: "Text", extensions: ["txt"] },
      ];
      if (clip.hasRich) {
        choices.push({
          label: "Save styled copy…",
          format: "html",
          filterName: "HTML",
          extensions: ["html"],
        });
      }
      return choices;
    }
  }
}

/**
 * How every conversion target is named and filtered.
 *
 * Kept in step with `ConvertFormat::filter_name` on the backend, which is what a
 * batch report and the menu's wording are built from.
 */
const CONVERT_INFO: Record<
  ConvertFormat,
  { label: string; filterName: string; extensions: string[] }
> = {
  pdf: { label: "PDF document", filterName: "PDF document", extensions: ["pdf"] },
  docx: { label: "Word document", filterName: "Word document", extensions: ["docx"] },
  markdown: { label: "Markdown", filterName: "Markdown", extensions: ["md"] },
  html: { label: "HTML page", filterName: "HTML page", extensions: ["html"] },
  text: { label: "Plain text", filterName: "Plain text", extensions: ["txt"] },
  rtf: { label: "Rich text", filterName: "Rich text", extensions: ["rtf"] },
  png: { label: "PNG image", filterName: "PNG image", extensions: ["png"] },
  jpeg: { label: "JPEG image", filterName: "JPEG image", extensions: ["jpg", "jpeg"] },
  webp: { label: "WebP image", filterName: "WebP image", extensions: ["webp"] },
  gif: { label: "GIF image", filterName: "GIF image", extensions: ["gif"] },
  bmp: { label: "BMP image", filterName: "BMP image", extensions: ["bmp"] },
  ico: { label: "Icon", filterName: "Icon", extensions: ["ico"] },
  tiff: { label: "TIFF image", filterName: "TIFF image", extensions: ["tiff", "tif"] },
  mp4: { label: "MP4 video", filterName: "MP4 video", extensions: ["mp4"] },
  webm: { label: "WebM video", filterName: "WebM video", extensions: ["webm"] },
  mov: { label: "MOV video", filterName: "MOV video", extensions: ["mov"] },
};

/**
 * Targets that can become a new clip.
 *
 * A PDF, a Word file, an RTF document or a re-encoded video has nowhere to live in
 * the history, so those are file exports only. Everything else is a payload a clip
 * can hold.
 */
const NEW_CLIP_FORMATS = new Set<ConvertFormat>([
  "markdown",
  "html",
  "text",
  "png",
  "jpeg",
  "webp",
  "gif",
  "bmp",
  "ico",
  "tiff",
]);

/**
 * Whether one clip can be converted into a new clip in `format`.
 *
 * A video or animated GIF clip cannot: its targets are animated containers, and a
 * clip made from one would only hold a still or a re-encode Kept cannot store.
 */
function canBecomeClip(clip: ClipSummary, format: ConvertFormat): boolean {
  return NEW_CLIP_FORMATS.has(format) && !clip.animated;
}

/** The targets the backend decided this clip can be rewritten as. */
function convertChoices(clip: ClipSummary): ConvertFormat[] {
  return clip.convertTargets as ConvertFormat[];
}

/** The last segment of a path, for naming a file in a notice. */
function fileNameOf(path: string): string {
  return path.split(/[\\/]/).pop() || path;
}
/** The folder a file sits in. */
function folderOf(path: string): string {
  const cut = Math.max(path.lastIndexOf("\\"), path.lastIndexOf("/"));
  return cut > 0 ? path.slice(0, cut) : "";
}

/** Joins a folder and a name using the separator that folder already has. */
function joinPath(dir: string, name: string): string {
  if (!dir) return name;
  const separator = dir.includes("\\") ? "\\" : "/";
  return `${dir.replace(/[\\/]+$/, "")}${separator}${name}`;
}

/** What a folder export says afterwards, vanished originals included. */
function saveReportNotice(report: SaveReport, folder: string): string {
  const files = `${report.written.length} file${report.written.length === 1 ? "" : "s"}`;
  const missing =
    report.missing.length > 0
      ? ` ${report.missing.length} original${report.missing.length === 1 ? " was" : "s were"} no longer there.`
      : "";
  return `Saved ${files} to ${folder}.${missing}`;
}

/**
 * Asks before a secret is written out.
 *
 * A saved secret is plain text on disk, which is the one thing the vault exists
 * to prevent happening by accident.
 */
async function confirmSecretSave(clips: ClipSummary[]): Promise<boolean> {
  const secrets = clips.filter((clip) => clip.secretLevel).length;
  if (secrets === 0) return true;
  const subject = secrets === 1 ? "This clip is" : `${secrets} of these clips are`;
  return ask(`${subject} encrypted. Saving writes the plain text to disk, outside the vault.`, {
    title: "Save a secret",
    kind: "warning",
    okLabel: "Save anyway",
    cancelLabel: "Cancel",
  });
}

function MainApp() {
  // The settings and add-clip windows load the same bundle and are identified by
  // their window label, so each starts on its own page and closes with its own
  // chrome.
  const windowLabel = windowKind();
  const standaloneSettings = windowLabel === "settings";
  const [route, setRoute] = useState<Route>(
    windowLabel === "settings" ? "settings" : windowLabel === "add-clip" ? "add-clip" : "history",
  );
  const [view, setView] = useState<SidebarView>({ kind: "all" });
  const [query, setQuery] = useState("");
  const [selectedId, setSelectedId] = useState<number | null>(null);
  /** The clip shown in the Space preview, or null when it is closed. */
  const [previewId, setPreviewId] = useState<number | null>(null);
  const [detail, setDetail] = useState<ClipDetail | null>(null);
  const [loadingDetail, setLoadingDetail] = useState(false);
  /**
   * The colour scheme of the image on screen. The properties pane and the
   * preview's colour row show the same swatches, so it lives here once.
   */
  const [scheme, setScheme] = useState<{ clipId: number; colors: string[] } | null>(null);
  const [schemeBusy, setSchemeBusy] = useState(false);
  const [schemeError, setSchemeError] = useState<string | null>(null);
  /** The clip whose payload `detail` holds, so refreshes never blank the pane. */
  const detailClipId = useRef<number | null>(null);
  const [collections, setCollections] = useState<Collection[]>([]);
  /** The permanent archive holding Add Clip Note notes, with its count. */
  const [notesArchive, setNotesArchive] = useState<Collection | null>(null);
  const [tags, setTags] = useState<Tag[]>([]);
  const [stats, setStats] = useState<Stats | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  /**
   * The one button the current notice carries, such as revealing a save. Keyed
   * by the text it belongs to, so a later notice cannot inherit it.
   */
  const [noticeAction, setNoticeAction] = useState<{
    text: string;
    label: string;
    run: () => void;
  } | null>(null);
  /** Raises a notice, with the single button it deserves when there is one. */
  const announce = useCallback(
    (text: string, action?: { label: string; run: () => void }) => {
      setNotice(text);
      setNoticeAction(action ? { text, ...action } : null);
    },
    [],
  );
  const [error, setError] = useState<string | null>(null);
  /** Bumped after every mutation so derived data is re-fetched. */
  const [dataVersion, setDataVersion] = useState(0);
  /** A GIF conversion in flight, as the percentage the backend has reached. */
  const [gifJob, setGifJob] = useState<{ id: number; percent: number } | null>(null);
  /** A "Convert to…" run in flight: how far along and what is being made. */
  const [convertJob, setConvertJob] = useState<ConvertProgress | null>(null);
  /** The clip the progress bar belongs to, so another conversion cannot move it. */
  const gifJobId = useRef<number | null>(null);  /** Clips picked with Ctrl/Shift click, for the bulk bar. */
  const [selectedIds, setSelectedIds] = useState<number[]>([]);
  /** Include clips filed in archive collections in the current search. */
  const [includeArchived, setIncludeArchived] = useState(false);
  const [pause, setPause] = useState<PauseState | null>(null);
  const [prompt, setPrompt] = useState<Prompt | null>(null);
  /**
   * The clips a "New collection…" or "New archive…" prompt should file once it has
   * a name.
   *
   * Kept beside the prompt rather than inside it, because the dialog is a plain
   * string field and this is the target list it was opened for.
   */
  const [newTargets, setNewTargets] = useState<number[]>([]);
  /** A Markdown export waiting on the "write a likely secret to disk" answer. */
  const [pendingMarkdown, setPendingMarkdown] = useState<{
    ids: number[];
    dir: string;
    hide: boolean;
    secrets: number;
  } | null>(null);
  /** Highlighted while files are dragged over the window. */
  const [dragging, setDragging] = useState(false);
  /** How the last drop onto the stack window went. */
  const [stackDropStatus, setStackDropStatus] = useState<string | null>(null);
  /** The button the paste stack panel hangs off, or null while it is closed. */

  const searchRef = useRef<HTMLInputElement | null>(null);
  const { settings, error: settingsError, patch, refresh: refreshSettings, clearError } = useSettings();
  const now = useNow();
  const stack = useStack();
  const [appVersion, setAppVersion] = useState<string | null>(null);
  /** Version that was running before this launch, when it changed. */
  const [updatedFrom, setUpdatedFrom] = useState<string | null>(null);
  useEffect(() => {
    getVersion()
      .then(setAppVersion)
      .catch(() => undefined);
  }, []);

  /**
   * Where videos are played from, once the backend has told us.
   *
   * The address is only known after a round trip, so the first paint of the list
   * may have been built with the scheme WebKit cannot play. Storing it in state
   * re-renders the cards, whose players then load from the address that works.
   */
  const [, setVideoBaseReady] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    videoBaseUrl()
      .then((base) => {
        if (cancelled || base === null) return;
        setVideoBase(base);
        setVideoBaseReady(base);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
  }, []);

  // An update restarts the app, so a version change since the last launch is
  // exactly the moment to offer the release notes.
  useEffect(() => {
    if (!appVersion) return;
    try {
      const seen = localStorage.getItem("kept.lastVersion");
      if (seen && seen !== appVersion) setUpdatedFrom(seen);
      localStorage.setItem("kept.lastVersion", appVersion);
    } catch {
      // Storage being unavailable only costs the one-time prompt.
    }
  }, [appVersion]);

  /** Applies a settings change, surfacing failures instead of rejecting silently. */
  const applyPatch = useCallback(
    async (delta: Partial<Settings>) => {
      try {
        return await patch(delta);
      } catch (e) {
        setError(errorMessage(e));
        return null;
      }
    },
    [patch],
  );

  // The wizard is a window of its own now, so the first run opens one rather than
  // painting an overlay over the history. Once per launch: closing it without
  // finishing is an answer, and the next launch is soon enough to ask again.
  const setupOffered = useRef(false);
  useEffect(() => {
    if (setupOffered.current || !settings || settings.setupComplete) return;
    if (standaloneSettings || windowLabel !== "main") return;
    setupOffered.current = true;
    void openWizardWindow().catch(() => undefined);
  }, [settings, standaloneSettings, windowLabel]);

  // Typing stays local; the store query is debounced so a fast typist does not
  // trigger a decrypt-and-score pass on every keystroke.
  //
  // Operators are parsed from the live query so the chips appear as soon as one is
  // typed, while the store query itself waits for the debounce.
  const parsed = useMemo(() => parseSearch(query, collections), [query, collections]);
  const searchText = useDebounced(parsed.text, 70);
  const filter = useMemo(
    () => ({
      ...viewFilter(view),
      ...parsed.filter,
      includeArchived: includeArchived || parsed.filter.includeArchived === true,
    }),
    [view, parsed, includeArchived],
  );
  const {
    items,
    total,
    loading,
    error: historyError,
    reload: reloadHistory,
  } = useHistory(
    filter,
    searchText,
    settings?.sortOrder ?? "updated-desc",
    settings?.maxItems ?? 0,
  );

  /**
   * Archived clips the current view is hiding. The empty state offers to include
   * them, but only once we know there is something to reveal, which one extra
   * query with the archive switch flipped answers.
   */
  const [hiddenArchived, setHiddenArchived] = useState(0);
  const browsingArchive =
    view.kind === "collection" &&
    collections.some((collection) => collection.id === view.id && collection.archived);
  useEffect(() => {
    if (filter.includeArchived || browsingArchive || loading || total > 0) {
      setHiddenArchived(0);
      return;
    }
    let cancelled = false;
    listClips({ filter: { ...filter, includeArchived: true }, query: searchText, limit: 1 })
      .then((page) => {
        if (!cancelled) setHiddenArchived(page.total);
      })
      .catch(() => {
        if (!cancelled) setHiddenArchived(0);
      });
    return () => {
      cancelled = true;
    };
  }, [browsingArchive, filter, loading, searchText, total]);

  const bump = useCallback(() => setDataVersion((version) => version + 1), []);

  // Anything the banner shows goes into the log as well. Failures that happen in
  // the window — a clipboard it could not write, a file it could not open — have no
  // other record, and the log is what a report is answered from.
  useEffect(() => {
    if (!error) return;
    reportError(error).catch(() => undefined);
  }, [error]);

  // The conversion runs in the backend, which reports its way along so the status
  // bar can show a bar rather than a spinner.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    listen<{ id: number; percent: number }>("gif:progress", (event) => {
      if (cancelled || event.payload.id !== gifJobId.current) return;
      setGifJob({ id: event.payload.id, percent: Math.max(0, Math.min(100, event.payload.percent)) });
    })
      .then((stop) => {
        if (cancelled) stop();
        else unlisten = stop;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  // A batch conversion reports once per finished clip, which is what turns the
  // status bar from "something is happening" into "3 of 8".
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    listen<ConvertProgress>("convert:progress", (event) => {
      if (cancelled) return;
      setConvertJob({
        done: event.payload.done,
        total: event.payload.total,
        label: event.payload.label,
        percent: event.payload.percent ?? null,
      });
    })
      .then((stop) => {
        if (cancelled) stop();
        else unlisten = stop;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  // A paste that was scheduled but never landed has no other way to say so: the
  // clipboard write succeeded, so nothing else about the app looks wrong.
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let cancelled = false;
    listen<string>("paste:failed", (event) => {
      if (!cancelled) setError(event.payload);
    })
      .then((stop) => {
        if (cancelled) stop();
        else unlisten = stop;
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  /** Files dropped on the window become history entries — or queue entries. */
  useEffect(() => {    let unlisten: (() => void) | undefined;
    let disposed = false;
    getCurrentWebview()
      .onDragDropEvent((event) => {
        const payload = event.payload;
        if (payload.type === "enter" || payload.type === "over") {
          setDragging(true);
        } else if (payload.type === "leave") {
          setDragging(false);
        } else if (payload.type === "drop") {
          setDragging(false);
          if (payload.paths.length === 0) return;
          // The stack window is a drop target of its own: dropping there queues
          // what was dropped instead of only filing it in the history.
          if (windowLabel === "stack") {
            stackDropFiles(payload.paths)
              .then((outcome) => {
                bump();
                setStackDropStatus(
                  `Queued ${outcome.queued} item${outcome.queued === 1 ? "" : "s"} — ${outcome.total} in the stack.`,
                );
              })
              .catch((e) => setStackDropStatus(errorMessage(e)));
            return;
          }
          importDroppedFiles(payload.paths)
            .then((count) => {
              bump();
              setNotice(
                count === 0
                  ? "Those items are already in history."
                  : `Added ${count} dropped item${count === 1 ? "" : "s"} to history.`,
              );
            })
            .catch((e) => setError(errorMessage(e)));
        }
      })
      .then((stop) => {
        if (disposed) stop();
        else unlisten = stop;
      })
      .catch(() => undefined);
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [bump, windowLabel]);

  /** Archives can be told to keep their clips closed: no preview text and no
   * note marker, configured separately for rows and cards. */
  const archiveDisplay: ArchiveDisplay = useMemo(() => {
    if (view.kind !== "collection") {
      return { archiveId: 0, ...DEFAULT_ARCHIVE_DISPLAY };
    }
    const stored = settings?.archiveDisplay.find((entry) => entry.archiveId === view.id);
    return stored ?? { archiveId: view.id, ...DEFAULT_ARCHIVE_DISPLAY };
  }, [view, settings?.archiveDisplay]);

  const toggleDetailSection = useCallback(
    (id: string) => {
      const current = settings?.detailCollapsed ?? [];
      const next = current.includes(id)
        ? current.filter((entry) => entry !== id)
        : [...current, id];
      void applyPatch({ detailCollapsed: next });
    },
    [settings?.detailCollapsed, applyPatch],
  );

  const toggleSidebarSection = useCallback(
    (name: string) => {
      const current = settings?.sidebarCollapsed ?? [];
      const next = current.includes(name)
        ? current.filter((entry) => entry !== name)
        : [...current, name];
      void applyPatch({ sidebarCollapsed: next });
    },
    [settings?.sidebarCollapsed, applyPatch],
  );

  // ---- auto-update --------------------------------------------------------

  const markUpdateChecked = useCallback(() => {
    void applyPatch({ lastUpdateCheck: Date.now() });
  }, [applyPatch]);

  const updater = useUpdater({
    enabled: settings?.autoUpdate ?? false,
    lastCheck: settings?.lastUpdateCheck ?? 0,
    skippedVersion: settings?.skippedUpdateVersion ?? "",
    onChecked: markUpdateChecked,
    onNotice: setNotice,
    // The launch check offers the release in its own window, which carries the
    // notes and the three answers: update, skip, or be reminded next time.
    onAutoUpdate: () => {
      openWhatsNewWindow().catch((e) => setError(errorMessage(e)));
    },
  });

  // The banner that announces a release says what is in it: the headlines of the
  // pending body, or of the notes bundled with this build when GitHub has none.
  const releaseNotes =
    updater.state.kind === "available" ? (updater.state.notes ?? bundledReleaseNotes) : null;
  const releaseHighlights = useMemo(() => notesHighlights(releaseNotes, 3), [releaseNotes]);
  const releaseHighlightCount = useMemo(
    () => notesHighlights(releaseNotes, 60).length,
    [releaseNotes],
  );

  // ---- derived data -------------------------------------------------------

  useEffect(() => {
    const load = () => {
      listCollections().then(setCollections).catch(() => undefined);
      clipNotes().then(setNotesArchive).catch(() => undefined);
      listTags().then(setTags).catch(() => undefined);
      getStats().then(setStats).catch(() => undefined);
    };
    load();
    // Sidebar counts must track captures, not just edits made in this window.
    const pending = listen(HISTORY_CHANGED, load);
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, [dataVersion]);

  // Keep a selection at all times so the list is immediately usable with arrows.
  useEffect(() => {
    if (items.length === 0) {
      setSelectedId(null);
      return;
    }
    setSelectedId((current) =>
      current !== null && items.some((item) => item.id === current) ? current : items[0].id,
    );
  }, [items]);

  useEffect(() => {
    if (selectedId === null) {
      detailClipId.current = null;
      setDetail(null);
      return;
    }
    // Only a clip the pane has never shown needs the loading state. Filing a
    // clip into a collection bumps `dataVersion`, and blanking the payload for
    // that refresh is what made the properties pane flicker.
    const known = detailClipId.current === selectedId;
    let cancelled = false;
    if (!known) setLoadingDetail(true);
    getClip(selectedId)
      .then((loaded) => {
        if (cancelled) return;
        detailClipId.current = loaded.id;
        setDetail(loaded);
      })
      .catch(() => {
        if (cancelled) return;
        detailClipId.current = null;
        setDetail(null);
      })
      .finally(() => {
        if (!cancelled) setLoadingDetail(false);
      });
    return () => {
      cancelled = true;
    };
  }, [selectedId, dataVersion]);

  const selectedClip = useMemo(
    () => items.find((item) => item.id === selectedId) ?? null,
    [items, selectedId],
  );
  // Tag colours are stored on the tag, not on the clip, so rows and cards look
  // them up by name.
  const tagColors = useMemo(() => tagColorMap(tags), [tags]);
  const previewClip = useMemo(
    () => (previewId === null ? null : (items.find((item) => item.id === previewId) ?? null)),
    [items, previewId],
  );

  /**
   * Arrow keys inside the quick preview step through the list, moving the
   * selection with the preview so the pane and its loaded payload follow. File
   * lists have no quick preview, so they are stepped over.
   */
  const stepPreview = useCallback(
    (delta: -1 | 1) => {
      if (previewId === null) return;
      const from = items.findIndex((item) => item.id === previewId);
      if (from < 0) return;
      for (let i = from + delta; i >= 0 && i < items.length; i += delta) {
        const candidate = items[i];
        if (candidate.kind === "files") continue;
        setSelectedId(candidate.id);
        setPreviewId(candidate.id);
        return;
      }
    },
    [items, previewId],
  );

  /**
   * True while a preview is on screen. Stepping clips with the arrows remounts
   * the overlay per clip, and that must not replay its fade-in over the list:
   * the dimmed backdrop is already there.
   */
  const previewShownRef = useRef(false);
  useEffect(() => {
    previewShownRef.current = previewClip !== null;
  }, [previewClip]);

  // A clip that is filtered out or deleted, or leaving the history route,
  // dismounts the preview with it.
  useEffect(() => {
    if (previewId !== null && (previewClip === null || route !== "history")) {
      setPreviewId(null);
    }
  }, [previewId, previewClip, route]);

  // Reading the scheme is kept here rather than in the pane, so the preview's
  // colour row never shows stale swatches after the eyedropper adds one. The
  // backend caches the extracted list, so switching back to a clip is free.
  const schemeClipId = selectedClip?.kind === "image" ? selectedClip.id : null;
  useEffect(() => {
    setScheme(null);
    setSchemeError(null);
    if (schemeClipId === null) {
      setSchemeBusy(false);
      return;
    }
    let cancelled = false;
    setSchemeBusy(true);
    ensureColorScheme(schemeClipId)
      .then((colors) => {
        if (!cancelled) setScheme({ clipId: schemeClipId, colors });
      })
      .catch((e) => {
        if (!cancelled) setSchemeError(errorMessage(e));
      })
      .finally(() => {
        if (!cancelled) setSchemeBusy(false);
      });
    return () => {
      cancelled = true;
    };
  }, [schemeClipId]);

  /** The loaded scheme, but only while it belongs to the clip on screen. */
  const schemeColors = scheme && scheme.clipId === selectedClip?.id ? scheme.colors : null;

  // ---- window behaviour ---------------------------------------------------

  // A screen sample finishes after the window has been restored, so route the
  // result into the Colors view and keep the sampled clip selected.
  useEffect(() => {
    // A pick that finished belongs to the history window; the settings window
    // showing the Colors view instead of its own page is the same bug as below.
    if (windowLabel !== "main") return;
    const pending = listen<ColorPickPayload>(COLOR_PICKED, (event) => {
      const { hex, id, error } = event.payload;
      // Cancelling a pick is a choice, not a failure: stay quiet.
      if (!hex) {
        if (error) setError(error);
        return;
      }
      setRoute("history");
      setView({ kind: "colors" });
      setQuery("");
      if (typeof id === "number") setSelectedId(id);
      setNotice(`Copied ${displayHex(hex)} and added it to Colors.`);
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  // A screenshot also finishes after the window is restored. Unlike a colour it
  // is an ordinary image clip, so show it in the full history and select it.
  useEffect(() => {
    // Screenshot and colour events are broadcast to every webview, so the guard is
    // what keeps a capture from repainting the settings window as the app.
    if (windowLabel !== "main") return;
    const pending = listen<ScreenshotPayload>(SCREENSHOT_CAPTURED, (event) => {
      const { id, copied, kind, error, qr, qrUrl } = event.payload;
      if (error) {
        setError(error);
        return;
      }
      // No id means the user cancelled.
      if (typeof id !== "number") return;
      if (qrUrl) openUrl(qrUrl).catch((e) => setError(errorMessage(e)));
      setRoute("history");
      setView({ kind: "all" });
      setQuery("");
      setSelectedId(id);
      setNotice(
        qr
          ? qrUrl
            ? "Read the QR code, copied it and opened the link in your browser."
            : "Read the QR code and put it on the clipboard."
          : kind === "text"
            ? copied === false
              ? "Captured the text and added it to history."
              : "Captured the text and put it on the clipboard."
            : copied === false
              ? "Captured a screenshot and added it to history."
              : "Captured a screenshot and put it on the clipboard.",
      );
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    // Only the main window follows the backend's route: the settings and add-clip
    // windows are their own page, and a broadcast would repaint them as the app.
    if (windowLabel !== "main") return;
    const pending = listen<string>(ROUTE_EVENT, (event) => {
      const next: Route = event.payload === "settings" ? "settings" : "history";
      setRoute(next);
      if (next === "history") {
        setQuery("");
        // The window is summoned to be typed into, so put the caret in search.
        window.setTimeout(() => searchRef.current?.focus(), 0);
      }
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  useEffect(() => {
    const appWindow = getCurrentWindow();
    const pending = appWindow.onFocusChanged(({ payload: focused }) => {
      if (focused) {
        // The settings window may have changed the palette or layout while this
        // window was in the background, so re-read them on the way back.
        refreshSettings();
        // Captures and fetched media land while the window is hidden, and a
        // suspended webview can hold that state back; re-reading the list here is
        // what puts a finished download on screen as soon as the window is up.
        void reloadHistory();
      } else if (settings?.hideOnBlur && route !== "add-clip") {
        // The add-clip window holds a draft that has not been saved, so losing
        // focus must not take it off the screen.
        void appWindow.hide();
      }
    });
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, [route, settings?.hideOnBlur, refreshSettings, reloadHistory]);

  useEffect(() => {
    if (selectedId !== null) scrollRowIntoView(selectedId);
  }, [selectedId]);

  // ---- actions ------------------------------------------------------------

  const activate = useCallback(async (clip: ClipSummary) => {
    try {
      const close = settings?.closeOnDoubleClick ?? true;
      // The backend decides whether to also paste, and hides the window unless the
      // user asked to keep it open after activating a clip.
      await copyClip(clip.id, undefined, close);
      if (!close) setNotice(`Copied “${clip.preview.slice(0, 40) || "clip"}”.`);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, [settings?.closeOnDoubleClick]);

  /** Copy from the hover button: the window stays put so browsing continues. */
  const copySilently = useCallback(async (clip: ClipSummary) => {
    try {
      await copyClip(clip.id, false, false);
      setNotice(`Copied “${clip.preview.slice(0, 40) || "clip"}”.`);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Copies what OCR found in an image rather than the bitmap itself. */
  const copyTextFromImage = useCallback(async (clip: ClipSummary) => {
    try {
      await copyOcrText(clip.id, false);
      setNotice("Copied the text recognised in the image.");
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /**
   * Copies a link with its trackers removed and says what went, so a silent
   * rewrite never looks like the app mangled the address.
   */
  const copyCleanLink = useCallback(async (clip: ClipSummary) => {
    try {
      const removed = await copyCleanUrl(clip.id, false, false);
      setNotice(
        removed.length === 0
          ? "Copied the link; it had no tracking parameters."
          : `Copied a clean link · removed ${removed.length} ${
              removed.length === 1 ? "parameter" : "parameters"
            } (${removed.join(", ")}).`,
      );
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Copies a cleaned link back exactly as it was originally copied. */
  const copyUncleanedLink = useCallback(async (clip: ClipSummary) => {
    try {
      await copyUncleanedUrl(clip.id, false, false);
      setNotice("Copied the link as it was originally copied.");
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Copies the video file this app keeps, for a target that wants the media. */
  const copyVideoFileSilently = useCallback(async (clip: ClipSummary) => {
    try {
      await copyVideoFile(clip.id, false);
      setNotice("Copied the video file.");
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Copies the address the video came from, for a chat or a browser. */
  const copyVideoUrlSilently = useCallback(async (clip: ClipSummary) => {
    try {
      await copyVideoUrl(clip.id, false);
      setNotice("Copied the video's address.");
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Copies where the video file is stored, for a terminal or a script. */
  const copyVideoPathSilently = useCallback(async (clip: ClipSummary) => {
    try {
      await copyVideoPath(clip.id, false);
      setNotice("Copied the video's path.");
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Copies the still frame the card shows, rather than the video beside it. */
  const copyThumbnailSilently = useCallback(async (clip: ClipSummary) => {
    try {
      await copyClipThumbnail(clip.id, false);
      setNotice("Copied the thumbnail.");
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Copies a file clip's originals as paths, for a terminal or a script. */
  const copyFilePathsSilently = useCallback(async (clip: ClipSummary) => {
    try {
      await copyFilePaths(clip.id, false);
      setNotice(
        clip.filePaths.length > 1
          ? `Copied ${clip.filePaths.length} file paths.`
          : "Copied the file path.",
      );
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Copies an image clip's stored file path, without filing a second clip. */
  const copyImagePathSilently = useCallback(async (clip: ClipSummary) => {
    try {
      await copyImagePath(clip.id, false);
      setNotice("Copied the image path.");
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Opens the folder holding the clip's own file, with that file selected. */
  const showSaveLocation = useCallback(async (clip: ClipSummary) => {
    try {
      await revealSaveLocation(clip.id);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /**
   * Converts a video clip into a GIF, in the quality picked from the submenu.
   *
   * The work happens in the backend, which reports its way along through
   * `gif:progress`; this only raises the notice and clears the bar. The finished
   * GIF arrives as a new clip, so copying it is the same menu entry every image has.
   */
  const exportGifClip = useCallback(
    async (clip: ClipSummary, quality: GifQuality) => {
      gifJobId.current = clip.id;
      setGifJob({ id: clip.id, percent: 0 });
      try {
        await exportGifClipIpc(clip.id, quality);
        const made =
          quality === "original" ? "full-resolution" : `${quality} quality`;
        setNotice(`Added the ${made} GIF to your history.`);
        bump();
      } catch (e) {
        if (isGifCancelled(e)) setNotice("Stopped the GIF conversion.");
        else setError(errorMessage(e));
      } finally {
        gifJobId.current = null;
        setGifJob(null);
      }
    },
    [bump],
  );

  /**
   * Converts a video clip into a GIF the user names, and leaves the clip alone.
   *
   * The converter's frame rate and width come from Settings, so a chat-sized GIF is
   * one click rather than a command line.
   */
  const exportGifSilently = useCallback(async (clip: ClipSummary) => {
    try {
      const stem =
        (clip.preview || "clip")
          .slice(0, 40)
          .replace(/[<>:"/\\|?*\u0000-\u001f]/g, "")
          .trim() || "clip";
      const path = await save({
        title: "Export as GIF",
        defaultPath: `${stem}.gif`,
        filters: [{ name: "GIF", extensions: ["gif"] }],
      });
      if (typeof path !== "string") return;
      gifJobId.current = clip.id;
      setGifJob({ id: clip.id, percent: 0 });
      try {
        const written = await exportGif(clip.id, path);
        setNotice(`Exported ${written.split(/[\\/]/).pop()}.`);
      } finally {
        gifJobId.current = null;
        setGifJob(null);
      }
    } catch (e) {
      if (isGifCancelled(e)) setNotice("Stopped the GIF conversion.");
      else setError(errorMessage(e));
    }
  }, []);

  /** Stops the conversion the progress bar is showing. */
  const cancelGif = useCallback(() => {
    cancelGifExport().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Stops the conversion the progress bar is showing. */
  const cancelConvert = useCallback(() => {
    cancelConversion().catch((e) => setError(errorMessage(e)));
  }, []);

  /**
   * Converts one clip and writes it where the user points the save dialog.
   *
   * The clip itself is untouched: a conversion is a copy in another format. The
   * folder is remembered exactly as a plain save remembers it, so a run of
   * conversions keeps landing together.
   */
  const convertToFile = useCallback(
    async (clip: ClipSummary, format: ConvertFormat) => {
      try {
        if (!(await confirmSecretSave([clip]))) return;
        const info = CONVERT_INFO[format];
        const name = await suggestConvertName(clip.id, format);
        const chosen = await save({
          title: `Convert to ${info.filterName}`,
          defaultPath: joinPath(settings?.lastSaveDir ?? "", name),
          filters: [{ name: info.filterName, extensions: info.extensions }],
        });
        if (typeof chosen !== "string") return;
        setConvertJob({ done: 0, total: 1, label: info.label, percent: null });
        try {
          const written = await convertClip(clip.id, chosen, format);
          const folder = folderOf(written);
          if (folder && folder !== settings?.lastSaveDir) {
            void applyPatch({ lastSaveDir: folder });
          }
          announce(`Converted to ${fileNameOf(written)}.`, {
            label: "Show folder",
            run: () => void revealPath(folder),
          });
        } finally {
          setConvertJob(null);
        }
      } catch (e) {
        setConvertJob(null);
        // A cancelled encode is not a failure: the user asked it to stop.
        if (/cancelled|canceled/i.test(errorMessage(e))) setNotice("Stopped the conversion.");
        else setError(errorMessage(e));
      }
    },
    [announce, applyPatch, settings?.lastSaveDir],
  );

  /** Converts one clip and files the result as a new clip in history. */
  const convertToClip = useCallback(
    async (clip: ClipSummary, format: ConvertFormat) => {
      const label = CONVERT_INFO[format].label;
      try {
        setConvertJob({ done: 0, total: 1, label, percent: null });
        let filed: number | null;
        try {
          filed = await convertClipToClip(clip.id, format);
        } finally {
          setConvertJob(null);
        }
        // Nothing to add: a lossless target leaves the payload identical, and
        // filing it would only bump the clip it came from.
        if (filed === null) {
          setNotice(`This clip is already what ${label} would produce.`);
          return;
        }
        setNotice(`Added the converted ${label} to your history.`);
        bump();
      } catch (e) {
        setConvertJob(null);
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  


  /** Hands an image clip to the editor chosen in Settings. */
  const editImage = useCallback(async (clip: ClipSummary) => {
    try {
      await editClip(clip.id);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /**
   * Hands a file clip's picture to the editor chosen in Settings.
   *
   * The file is the user's own, so it is opened where it sits rather than copied
   * into the media folder first; the editor saves over it as it would from Explorer.
   */
  const editFileImage = useCallback(async (clip: ClipSummary) => {
    const path = clip.filePaths[0];
    if (!path) return;
    try {
      await openPath(path);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** The Edit action for whichever kind of picture a clip holds. */
  const editPicture = useCallback(
    (clip: ClipSummary) => {
      if (clip.kind === "files") void editFileImage(clip);
      else void editImage(clip);
    },
    [editFileImage, editImage],
  );

  /** Launches the isolated video & animated GIF editor process for a clip. */
  const editMedia = useCallback(async (clip: ClipSummary) => {
    try {
      const style = getComputedStyle(document.documentElement);
      const varNames = [
        "--color-canvas",
        "--color-panel",
        "--color-title-bar",
        "--color-tool-bar",
        "--color-panel-2",
        "--color-panel-3",
        "--color-edge",
        "--color-edge-soft",
        "--color-ink",
        "--color-ink-dim",
        "--color-ink-faint",
        "--color-accent",
        "--color-accent-hi",
        "--color-accent-dim",
        "--color-danger",
        "--color-ok",
        "--color-warn",
      ];
      const themeVars: [string, string][] = varNames
        .map((name): [string, string] => [name, style.getPropertyValue(name).trim()])
        .filter(([, val]) => val.length > 0);
      const bg = style.getPropertyValue("--color-canvas").trim() || "#0b0e14";
      await openMediaEditor(clip.id, themeVars, bg);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /**
   * Hands the selection to a neighbour of the clips that are leaving the list.
   *
   * Used whenever a clip can disappear from the view under the cursor — deleted,
   * filed into an archive — so the list keeps its scroll position instead of
   * falling back to the first row.
   */
  const selectSurvivor = useCallback(
    (removed: Set<number>) => {
      if (selectedId === null || !removed.has(selectedId)) return;
      const last = items.reduce((end, item, index) => (removed.has(item.id) ? index : end), -1);
      const survivor =
        items.slice(last + 1).find((item) => !removed.has(item.id)) ??
        items
          .slice(0, Math.max(last, 0))
          .reverse()
          .find((item) => !removed.has(item.id));
      if (survivor) setSelectedId(survivor.id);
    },
    [items, selectedId],
  );

  const removeClip = useCallback(
    async (clip: ClipSummary) => {
      try {
        const index = items.findIndex((item) => item.id === clip.id);
        await deleteClip(clip.id);
        if (selectedId === clip.id && index >= 0) {
          const next = items[index + 1] ?? items[index - 1];
          if (next) setSelectedId(next.id);
        }
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, items, selectedId],
  );

  const togglePin = useCallback(
    async (clip: ClipSummary) => {
      try {
        await setPinned(clip.id, !clip.pinned);
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  const commitTags = useCallback(
    async (clip: ClipSummary, next: string[]) => {
      try {
        await setClipTags(clip.id, next);
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  /** Marks a text clip as a secret, or clears the mark. */
  /**
   * Whether sealed clips can be read right now. Asked once per load, because a
   * restart always comes back locked and the interface has to look different.
   */
  const [vaultStatus, setVaultStatus] = useState<VaultStatus>("none");
  const [vaultPrompt, setVaultPrompt] = useState<
    { kind: "create" | "unlock" | "change"; reason?: string; then?: () => void } | null
  >(null);

  useEffect(() => {
    vaultStatusCall().then(setVaultStatus).catch(() => setVaultStatus("none"));
  }, []);

  /**
   * Runs `action` if sealed clips can be read, and otherwise asks for the
   * passphrase first and then runs it.
   */
  const withVault = useCallback(
    (action: () => void, reason: string) => {
      if (vaultStatus === "unlocked") {
        action();
        return;
      }
      setVaultPrompt({
        kind: vaultStatus === "none" ? "create" : "unlock",
        reason,
        then: action,
      });
    },
    [vaultStatus],
  );

  const applySecret = useCallback(
    async (clip: ClipSummary, secret: boolean) => {
      try {
        await setClipSecret(clip.id, secret);
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  const toggleSecret = useCallback(
    (clip: ClipSummary) => {
      // Unmarking only needs the key that is already in the database, so it can
      // happen while locked; marking has to encrypt, which needs the vault open.
      if (clip.secretLevel || vaultStatus === "unlocked") {
        void applySecret(clip, !clip.secretLevel);
        return;
      }
      withVault(
        () => void applySecret(clip, true),
        "Marking a clip as secret encrypts it, so the vault has to be open first.",
      );
    },
    [applySecret, vaultStatus, withVault],
  );

  /**
   * Marks clips dropped on Text ▸ Secrets as secret. Only text can be sealed, so
   * an image or file clip in the drop is reported rather than silently skipped.
   */
  const markDroppedSecret = useCallback(
    async (ids: number[]) => {
      const found = ids
        .map((id) => items.find((item) => item.id === id))
        .filter((clip): clip is ClipSummary => clip !== undefined);
      const texts = found.filter((clip) => clip.kind === "text" && !clip.secretLevel);
      if (texts.length === 0) {
        setNotice(
          found.length === 0
            ? "Those clips are no longer in history."
            : "Only text clips can be marked secret.",
        );
        return;
      }
      const skipped = found.length - texts.length;
      const mark = async () => {
        try {
          for (const clip of texts) await setClipSecret(clip.id, true);
          bump();
          const sealed = `${texts.length} clip${texts.length === 1 ? "" : "s"}`;
          const aside =
            skipped === 0
              ? ""
              : ` ${skipped} ${skipped === 1 ? "was not text and was" : "were not text and were"} left alone.`;
          setNotice(`Marked ${sealed} secret.${aside}`);
        } catch (e) {
          setError(errorMessage(e));
        }
      };
      // Sealing encrypts the clip, which needs the vault open.
      if (vaultStatus === "unlocked") {
        void mark();
        return;
      }
      withVault(
        () => void mark(),
        "Marking a clip as secret encrypts it, so the vault has to be open first.",
      );
    },
    [bump, items, vaultStatus, withVault],
  );

  /** The four things the passphrase window can be asked to do. */
  const runVaultPrompt = useCallback(
    async ({ passphrase, next }: { passphrase: string; next?: string }) => {
      const kind = vaultPrompt?.kind ?? "unlock";
      try {
        if (kind === "create") {
          await createVault(passphrase);
        } else if (kind === "change") {
          await changeVaultPassphrase(passphrase, next ?? "");
        } else {
          await unlockVault(passphrase);
        }
      } catch (e) {
        // The window shows this itself; closing it here would lose the message.
        throw e;
      }
      setVaultStatus("unlocked");
      const follow = vaultPrompt?.then;
      setVaultPrompt(null);
      bump();
      follow?.();
    },
    [bump, vaultPrompt],
  );

  const commitNote = useCallback(
    async (clip: ClipSummary, note: string | null) => {
      try {
        await setClipNote(clip.id, note);
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  const commitText = useCallback(
    async (clip: ClipSummary, text: string) => {
      try {
        await setClipText(clip.id, text);
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  const commitCollections = useCallback(
    async (clip: ClipSummary, ids: number[]) => {
      try {
        await setClipCollections(clip.id, ids);
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  /** Files a clip into one archive (or none), which is a single slot. */
  const commitArchive = useCallback(
    async (clip: ClipSummary, archiveId: number | null) => {
      try {
        // An archive hides its clips, so filing the selected one takes it out of
        // the list — hand the selection over first, or the view jumps to the top.
        // Filing into the archive already being browsed leaves it in place.
        const target = collections.find((entry) => entry.id === archiveId);
        const viewingTarget = view.kind === "collection" && view.id === archiveId;
        const leaves =
          target?.archived === true &&
          !includeArchived &&
          !viewingTarget &&
          selectedId === clip.id;
        await setClipArchive(clip.id, archiveId);
        if (leaves) selectSurvivor(new Set([clip.id]));
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, collections, includeArchived, selectSurvivor, selectedId, view],
  );

  /** Files clips dropped from the history onto a collection or archive. */
  const dropClipsOnCollection = useCallback(
    async (ids: number[], collection: Collection) => {
      try {
        const changed = await addToCollection(ids, collection.id);
        // Dropping onto an archive is another way for the clip under the cursor to
        // leave the list — unless the archive is the one being browsed.
        const viewingTarget = view.kind === "collection" && view.id === collection.id;
        if (collection.archived && !includeArchived && !viewingTarget) {
          selectSurvivor(new Set(ids));
        }
        bump();
        setNotice(
          changed === 1
            ? `Filed 1 clip in “${collection.name}”.`
            : `Filed ${changed} clips in “${collection.name}”.`,
        );
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, includeArchived, selectSurvivor, view],
  );

  const addCollection = useCallback(
    async (name: string) => {
      try {
        const created = await createCollection(name);
        bump();
        setView({ kind: "collection", id: created.id, name: created.name });
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  /** Creates a collection and immediately moves it into the archives. */
  const addArchive = useCallback(
    async (name: string) => {
      try {
        const created = await createCollection(name);
        await setCollectionArchived(created.id, true);
        bump();
        setView({ kind: "collection", id: created.id, name: created.name });
        setNotice(`Created the “${created.name}” archive.`);
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  const removeCollection = useCallback(
    async (collection: Collection) => {
      try {
        // Only the grouping goes away; the clips themselves are untouched.
        await deleteCollection(collection.id);
        if (view.kind === "collection" && view.id === collection.id) {
          setView({ kind: "all" });
        }
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, view],
  );

  const archiveCollection = useCallback(
    async (collection: Collection, archived: boolean) => {
      try {
        await setCollectionArchived(collection.id, archived);
        // An archived collection is no longer part of the ordinary history, so the
        // "All clips" view is the honest place to land after archiving the one in
        // front of you.
        if (archived && view.kind === "collection" && view.id === collection.id) {
          setView({ kind: "all" });
        }
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, view],
  );

  // ---- tag management -----------------------------------------------------

  /** Renames a collection or archive in place, and follows it if it is on screen. */
  const renameExistingCollection = useCallback(
    async (collection: Collection, name: string) => {
      try {
        await renameCollection(collection.id, name);
        if (view.kind === "collection" && view.id === collection.id) {
          setView({ kind: "collection", id: collection.id, name });
        }
        bump();
        setNotice(`Renamed to “${name}”.`);
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, view],
  );

  const renameExistingTag = useCallback(
    async (tag: Tag, name: string) => {
      try {
        await renameTag(tag.id, name);
        if (view.kind === "tag" && view.name === tag.name) {
          setView({ kind: "tag", name });
        }
        bump();
        setNotice(`Renamed the tag to “${name}”.`);
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, view],
  );

  const recolorTag = useCallback(
    async (tag: Tag, color: string | null) => {
      try {
        await setTagColor(tag.id, color);
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  const removeTag = useCallback(
    async (tag: Tag) => {
      try {
        await deleteTag(tag.id);
        if (view.kind === "tag" && view.name === tag.name) setView({ kind: "all" });
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, view],
  );

  // ---- saved searches -----------------------------------------------------

  const saveSearch = useCallback(
    async (name: string) => {
      const existing = settings?.savedSearches ?? [];
      const next: SavedSearch[] = [
        ...existing.filter((search) => search.name.toLowerCase() !== name.toLowerCase()),
        { name, query: query.trim() },
      ];
      await applyPatch({ savedSearches: next });
      setNotice(`Saved “${name}” to the sidebar.`);
    },
    [applyPatch, query, settings?.savedSearches],
  );

  const renameSearch = useCallback(
    async (search: SavedSearch, name: string) => {
      const next = (settings?.savedSearches ?? []).map((entry) =>
        entry.name === search.name ? { ...entry, name } : entry,
      );
      await applyPatch({ savedSearches: next });
      if (view.kind === "search" && view.name === search.name) {
        setView({ kind: "search", name, query: search.query });
      }
    },
    [applyPatch, settings?.savedSearches, view],
  );

  const removeSearch = useCallback(
    async (search: SavedSearch) => {
      const next = (settings?.savedSearches ?? []).filter((entry) => entry.name !== search.name);
      await applyPatch({ savedSearches: next });
      if (view.kind === "search" && view.name === search.name) setView({ kind: "all" });
    },
    [applyPatch, settings?.savedSearches, view],
  );

  // ---- payload actions ----------------------------------------------------

  /**
   * Saves one clip to the file the user picks.
   *
   * The suggested name, the extension and the dialog's filter all come from the
   * clip's shape, and the folder is remembered so a run of saves does not start
   * from scratch every time.
   */
  const saveClipTo = useCallback(
    async (clip: ClipSummary, choice: SaveChoice) => {
      try {
        if (!(await confirmSecretSave([clip]))) return;
        const suggested = await suggestSaveName(clip.id, choice.format);
        const chosen = await save({
          title: choice.label.replace(/…$/, ""),
          defaultPath: joinPath(settings?.lastSaveDir ?? "", suggested),
          filters: [{ name: choice.filterName, extensions: choice.extensions }],
        });
        if (typeof chosen !== "string") return;
        const written = await saveClipAs(clip.id, chosen, choice.format);
        const folder = folderOf(written);
        if (folder && folder !== settings?.lastSaveDir) {
          void applyPatch({ lastSaveDir: folder });
        }
        // A secret leaving the vault is worth saying out loud: the file is the
        // plaintext the database was protecting.
        const caveat = clip.secretLevel ? " It is readable outside the vault now." : "";
        announce(`Saved ${fileNameOf(written)}.${caveat}`, {
          label: "Show folder",
          run: () => void revealPath(written),
        });
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [announce, applyPatch, settings?.lastSaveDir],
  );

  /** Copies a file clip's originals into the folder the user picks. */
  const saveFilesTo = useCallback(
    async (clip: ClipSummary, into?: string) => {
      try {
        const chosen =
          into ??
          (await openDialog({
            directory: true,
            multiple: false,
            title: "Copy this clip's files to a folder",
          }));
        if (typeof chosen !== "string") return;
        const report = await saveClip(clip.id, chosen);
        announce(saveReportNotice(report, chosen), {
          label: "Show folder",
          run: () => void revealPath(chosen),
        });
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [announce],
  );

  /**
   * Saves a clip with no questions asked, into the folder the last save used.
   * The backend picks the name, so a second save of the same clip lands beside
   * the first rather than over it.
   */
  const saveClipQuickly = useCallback(
    async (clip: ClipSummary) => {
      const folder = settings?.lastSaveDir;
      if (!folder) return;
      if (clip.kind === "files") {
        await saveFilesTo(clip, folder);
        return;
      }
      try {
        if (!(await confirmSecretSave([clip]))) return;
        const report = await saveClip(clip.id, folder);
        announce(saveReportNotice(report, folder), {
          label: "Show folder",
          run: () => void revealPath(folder),
        });
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [announce, saveFilesTo, settings?.lastSaveDir],
  );

  const openLink = useCallback((url: string) => {
    openUrl(url).catch((e) => setError(errorMessage(e)));
  }, []);

  const openFile = useCallback((path: string) => {
    openPath(path).catch((e) => setError(errorMessage(e)));
  }, []);

  /** Opens an email clip in the user's default mail client. */
  const openEmailClient = useCallback((email: string) => {
    openEmail(email).catch((e) => setError(errorMessage(e)));
  }, []);

  /** Copies a generated scheme colour and files it in history. */
  const copySchemeColor = useCallback(
    (hex: string) => {
      copyColor(hex)
        .then(() => {
          bump();
          setNotice(`Copied ${displayHex(hex)} and added it to Colors.`);
        })
        .catch((e) => setError(errorMessage(e)));
    },
    [bump],
  );

  /**
   * Adds the spot the preview's eyedropper picked to the clip's scheme, and keeps
   * the shared list in step so the properties pane shows it too.
   */
  const addPickedColor = useCallback(async (clipId: number, x: number, y: number) => {
    try {
      const picked = await addSchemeColor(clipId, x, y);
      setScheme({ clipId, colors: picked.colors });
      setNotice(
        picked.added
          ? `Added ${displayHex(picked.hex)} to the color scheme.`
          : `${displayHex(picked.hex)} is already in the color scheme.`,
      );
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** Saves every colour in a generated scheme into a new palette archive. */
  const savePalette = useCallback(
    async (colors: string[]) => {
      try {
        const archive = await saveColorPalette(colors);
        bump();
        setNotice(
          `Saved ${colors.length} color${colors.length === 1 ? "" : "s"} to “${archive.name}”.`,
        );
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  const showPath = useCallback((path: string) => {
    revealPath(path).catch((e) => setError(errorMessage(e)));
  }, []);

  /** Runs a clip type's own action from the list or grid. */
  const runClipAction = useCallback(
    async (action: ClipAction) => {
      let target = action.target;
      try {
        // The list preview truncates long payloads; the detail has the real one.
        const detail = await getClip(action.clipId);
        target = detail.text?.trim() || target;
      } catch (e) {
        setError(errorMessage(e));
        return;
      }
      if (action.kind === "open-url") openLink(target);
      else if (action.kind === "open-email") openEmailClient(target);
      else showPath(target);
    },
    [openLink, openEmailClient, showPath],
  );

  // ---- utilities ----------------------------------------------------------

  /** Picks the WAV played for a copy outcome; cancelling keeps the current file. */
  const chooseSound = useCallback(
    async (kind: "copy" | "fail") => {
      try {
        const chosen = await openDialog({
          multiple: false,
          title: kind === "copy" ? "Choose a copy sound" : "Choose a failure sound",
          filters: [{ name: "WAV audio", extensions: ["wav"] }],
        });
        if (typeof chosen !== "string") return;
        await applyPatch(
          kind === "copy" ? { copySoundFile: chosen } : { copyFailSoundFile: chosen },
        );
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [applyPatch],
  );

  const showError = useCallback((text: string) => setError(text), []);  const showNotice = useCallback((text: string) => setNotice(text), []);

  /** Hides the window and samples the next clicked pixel. */
  const pickColor = useCallback(() => {
    pickScreenColor().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Hides the window and opens the measuring overlay. */
  const startRuler = useCallback(() => {
    openRuler().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Hides the window and captures the rectangle the user drags. */
  const captureRegion = useCallback(() => {
    captureScreenRegion().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Hides the window and captures the window the user clicks. */
  const captureWindow = useCallback(() => {
    captureScreenWindow().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Hides the window and captures every monitor at once. */
  const captureScreen = useCallback(() => {
    captureWholeScreen().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Hides the window and repeats the area the last capture covered. */
  const capturePrevious = useCallback(() => {
    capturePreviousArea().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Picks a window, scrolls it to the end and captures the whole length. */
  const captureScrolling = useCallback(() => {
    captureScrollingWindow().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Hides the window, frames a region and keeps the text found inside it. */
  const captureText = useCallback(() => {
    captureTextRegion().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Hides the window, frames a region and reads the QR code inside it. */
  const captureQr = useCallback(() => {
    captureQrRegion().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Opens the recording toolbar, which is where a recording is chosen and started. */
  const openRecordToolbar = useCallback(() => {
    openRecordBar().catch((e) => setError(errorMessage(e)));
  }, []);

  /** Remembers which capture type the header button should offer next time. */
  const rememberCaptureMode = useCallback(
    (captureMode: CaptureMode) => {
      void applyPatch({ captureMode });
    },
    [applyPatch],
  );

  /** Copies a shelf clip by id; the GIF browser only carries the id. */
  const copyClipById = useCallback(async (id: number) => {
    try {
      await copyClip(id, false, false);
      setNotice("Copied the clip.");
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  const changeGifFavorites = useCallback(
    (favorites: GifFavorite[]) => {
      void applyPatch({ gifFavorites: favorites });
    },
    [applyPatch],
  );

  const commitGifScale = useCallback(
    (next: number) => {
      void applyPatch({ gifScale: next });
    },
    [applyPatch],
  );

  const commitEmojiScale = useCallback(
    (next: number) => {
      void applyPatch({ emojiScale: next });
    },
    [applyPatch],
  );

  const commitGifLoop = useCallback(
    (next: boolean) => {
      void applyPatch({ gifLoop: next });
    },
    [applyPatch],
  );

  /**
   * Adds or removes an image clip on the GIF shelf.
   *
   * Saving also files the clip into the hidden GIF archive, so its media stays
   * readable after it leaves the history; taking it off the shelf releases it.
   */
  const toggleClipGif = useCallback(
    async (clip: ClipSummary) => {
      const current = settings?.gifFavorites ?? [];
      const id = `clip:${clip.id}`;
      const saved = current.some((favorite) => favorite.id === id);
      try {
        await setClipSavedGif(clip.id, !saved);
      } catch (e) {
        setError(errorMessage(e));
        return;
      }
      const next = saved
        ? current.filter((favorite) => favorite.id !== id)
        : [
            {
              id,
              title: (clip.preview || "Image clip").slice(0, 120),
              url: "",
              previewUrl: "",
              stillUrl: "",
              clipId: clip.id,
            },
            ...current,
          ];
      await applyPatch({ gifFavorites: next.slice(0, 100) });
    },
    [applyPatch, settings?.gifFavorites],
  );

  /**
   * Fetches the page's own preview picture for a link clip.
   *
   * The only network call the interface makes on demand, so it says what it is
   * about to do in the notice rather than surprising anyone.
   */
  const loadLinkPreviewImage = useCallback(
    async (clip: ClipSummary) => {
      try {
        await loadLinkPreview(clip.id);
        bump();
        setNotice("Loaded a preview image for this link.");
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  // ---- emoji --------------------------------------------------------------

  const copyEmoji = useCallback((entry: EmojiEntry) => {
    copyText(entry.char, "Emoji")
      .then(() => setNotice(`Copied ${entry.char} ${entry.name}.`))
      .catch((e) => setError(errorMessage(e)));
  }, []);

  /** Puts an error or notice on the clipboard, so it can be pasted into a report. */
  const copyMessage = useCallback((text: string) => {
    copyText(text, "Kept")
      .then(() => setNotice("Copied the message."))
      .catch((e) => setError(errorMessage(e)));
  }, []);

  /** Copies a value exactly as the preview shows it, such as `rgb(…)`. */
  const copyValue = useCallback((text: string) => {
    copyText(text, "Color")
      .then(() => setNotice(`Copied ${text}.`))
      .catch((e) => setError(errorMessage(e)));
  }, []);

  const toggleEmojiFavorite = useCallback(
    (char: string, remove: boolean) => {
      const current = settings?.emojiFavorites ?? [];
      const next = remove
        ? current.filter((existing) => existing !== char)
        : [...current.filter((existing) => existing !== char), char];
      void applyPatch({ emojiFavorites: next });
    },
    [applyPatch, settings?.emojiFavorites],
  );

  // ---- paste stack --------------------------------------------------------

  const addToStack = useCallback(async (ids: number[]): Promise<number> => {
    try {
      const added = await stackPush(ids);
      if (added === 0) {
        setNotice("Stacks is full — remove something first.");
        return 0;
      }
      setNotice(
        added === 1 ? "Queued 1 clip in Stacks." : `Queued ${added} clips in Stacks.`,
      );
      return added;
    } catch (e) {
      setError(errorMessage(e));
      return 0;
    }
  }, []);

  /** Every line of a text clip becomes its own queued item. */
  const splitIntoStack = useCallback(async (clip: ClipSummary) => {
    try {
      const outcome = await stackSplit(clip.id);
      const noun = `item${outcome.total === 1 ? "" : "s"}`;
      setNotice(
        outcome.queued === outcome.total
          ? `Queued ${outcome.total} ${noun} from the clip.`
          : `Queued ${outcome.queued} of ${outcome.total} ${noun} — the stack is full.`,
      );
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  const convertCollectionToStack = useCallback(async (collection: Collection) => {
    try {
      const queued = await stackFromCollection(collection.id);
      setNotice(
        queued === 0
          ? `“${collection.name}” has no clips to queue.`
          : `Queued ${queued} clip${queued === 1 ? "" : "s"} from “${collection.name}”.`,
      );
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** The queue lives in its own window; every entry point asks for that window. */
  const openStack = useCallback(() => {
    openStackWindow().catch((e) => setError(errorMessage(e)));
  }, []);

  const pasteStackNext = useCallback(async () => {
    try {
      await stackPasteNext();
    } catch (e) {
      setError(errorMessage(e));
    }
  }, []);

  /** The panel shows the result itself; a rejection carries the reason. */
  const copyStackAll = useCallback(() => stackCopyAll(), []);

  /** Pastes the whole queue, each item in its own native shape. */
  const pasteStackAll = useCallback(() => stackPasteAll(), []);

  // ---- context menus ------------------------------------------------------

  const [menu, setMenu] = useState<{
    x: number;
    y: number;
    items: ContextMenuItem[];
  } | null>(null);
  const closeMenu = useCallback(() => setMenu(null), []);

  const openTagMenu = useCallback(
    (tag: Tag, event: ReactMouseEvent) => {
      event.preventDefault();
      setMenu({
        x: event.clientX,
        y: event.clientY,
        items: [
          { label: "Rename…", onSelect: () => setPrompt({ kind: "rename-tag", tag }) },
          { label: "Color…", onSelect: () => setPrompt({ kind: "tag-color", tag }) },
          { label: "Delete", onSelect: () => void removeTag(tag) },
        ],
      });
    },
    [removeTag],
  );

  const openSearchMenu = useCallback(
    (search: SavedSearch, event: ReactMouseEvent) => {
      event.preventDefault();
      setMenu({
        x: event.clientX,
        y: event.clientY,
        items: [
          { label: "Rename…", onSelect: () => setPrompt({ kind: "rename-search", search }) },
          { label: "Delete", onSelect: () => void removeSearch(search) },
        ],
      });
    },
    [removeSearch],
  );

  const openEmojiMenu = useCallback(
    (entry: EmojiEntry, event: ReactMouseEvent, favourite: boolean) => {
      event.preventDefault();
      setMenu({
        x: event.clientX,
        y: event.clientY,
        items: [
          { label: "Copy", onSelect: () => copyEmoji(entry) },
          favourite
            ? {
                label: "Remove from favourites",
                onSelect: () => toggleEmojiFavorite(entry.char, true),
              }
            : { label: "Add to favourites", onSelect: () => toggleEmojiFavorite(entry.char, false) },
        ],
      });
    },
    [copyEmoji, toggleEmojiFavorite],
  );

  const openCollectionMenu = useCallback(
    (collection: Collection, event: ReactMouseEvent) => {
      event.preventDefault();
      const items: ContextMenuItem[] = [
        {
          // The count in the label is the confirmation: replacing a queue the user
          // built up should not happen on a mis-click, and it needs no dialog.
          label:
            stack.count > 0
              ? `Replace the stack (${stack.count})…`
              : "Convert to Stacks…",
          icon: <IconStack className="size-3" />,
          onSelect: () => void convertCollectionToStack(collection),
        },
      ];
      if (collection.archived) {
        items.push({
          label: "Show folder in Explorer",
          onSelect: () => {
            revealArchive(collection.id).catch((e) => setError(errorMessage(e)));
          },
        });
      }
      setMenu({ x: event.clientX, y: event.clientY, items });
    },
    [convertCollectionToStack, stack.count],
  );

  const runClear = useCallback(
    async (keepPinned: boolean) => {
      try {
        const removed = await clearHistory(keepPinned);
        bump();
        setNotice(`Removed ${removed} clip${removed === 1 ? "" : "s"}.`);
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  const runPrune = useCallback(async () => {
    try {
      const removed = await pruneHistory();
      bump();
      setNotice(
        removed === 0 ? "Nothing to prune." : `Pruned ${removed} clip${removed === 1 ? "" : "s"}.`,
      );
    } catch (e) {
      setError(errorMessage(e));
    }
  }, [bump]);

  const openDataDir = useCallback(() => {
    revealDataDir().catch((e) => setError(errorMessage(e)));
  }, []);

  // ---- private mode -------------------------------------------------------

  useEffect(() => {
    captureState()
      .then(setPause)
      .catch(() => undefined);
    const pending = listen<PauseState>(CAPTURE_PAUSED, (event) => setPause(event.payload));
    return () => {
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  const applyPauseState = useCallback((next: PauseState) => {
    setPause(next);
  }, []);

  const pauseFor = useCallback(
    (minutes?: number, untilRestart?: boolean) => {
      pauseCapture(minutes, untilRestart)
        .then((next) => {
          applyPauseState(next);
          setNotice(
            untilRestart
              ? "Capture paused until Kept restarts."
              : `Capture paused for ${minutes ?? 15} minute(s).`,
          );
        })
        .catch((e) => setError(errorMessage(e)));
    },
    [applyPauseState],
  );

  const resumeCapturing = useCallback(() => {
    resumeCapture()
      .then((next) => {
        applyPauseState(next);
        setNotice("Capture resumed.");
      })
      .catch((e) => setError(errorMessage(e)));
  }, [applyPauseState]);

  // ---- selection ----------------------------------------------------------

  const selectClip = useCallback(
    (id: number, modifiers: { ctrl: boolean; shift: boolean }) => {
      // A click moves the keyboard into the list, so Space, the arrow keys and
      // Delete act on the selection instead of typing into the search field.
      if (document.activeElement === searchRef.current) searchRef.current?.blur();
      if (modifiers.shift && selectedId !== null) {
        const from = items.findIndex((item) => item.id === selectedId);
        const to = items.findIndex((item) => item.id === id);
        if (from !== -1 && to !== -1) {
          const [start, end] = from < to ? [from, to] : [to, from];
          setSelectedIds(items.slice(start, end + 1).map((item) => item.id));
          setSelectedId(id);
          return;
        }
      }
      if (modifiers.ctrl) {
        // The first Ctrl+click has to carry the clip that is already highlighted
        // into the group, otherwise it silently drops out of the selection.
        setSelectedIds((current) => {
          const anchor =
            current.length === 0 &&
            selectedId !== null &&
            selectedId !== id &&
            items.some((item) => item.id === selectedId)
              ? selectedId
              : null;
          const base = anchor === null ? current : [anchor];
          return base.includes(id)
            ? base.filter((existing) => existing !== id)
            : [...base, id];
        });
        setSelectedId(id);
        return;
      }
      setSelectedIds([]);
      setSelectedId(id);
      // In the Clip notes view, clicking a clip note opens it directly in the
      // Add/Edit Clip Note editor so it can be edited further or deleted.
      if (notesArchive && view.kind === "collection" && view.id === notesArchive.id) {
        const clicked = items.find((item) => item.id === id);
        if (clicked?.kind === "text") {
          openAddClipWindow(id).catch((e) => setError(errorMessage(e)));
        }
      }
    },
    [items, notesArchive, selectedId, view],
  );

  const clearSelection = useCallback(() => setSelectedIds([]), []);

  /** Resolves the Markdown vault, asking for a folder while the setting is empty. */
  const markdownVault = useCallback(async () => {
    const stored = settings?.markdownExportDir.trim();
    if (stored) return stored;
    const chosen = await openDialog({
      directory: true,
      multiple: false,
      title: "Choose a folder for Markdown notes",
    });
    return typeof chosen === "string" ? chosen : null;
  }, [settings?.markdownExportDir]);

  /** Writes the notes and reports the folder; a failure keeps the overlay open. */
  const writeMarkdown = useCallback(
    async (ids: number[], dir: string, hide: boolean) => {
      try {
        const exported = await exportMarkdown(ids, dir);
        if (ids.length > 1) clearSelection();
        setNotice(markdownNotice(exported, dir));
        if (hide) await hideWindow();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [clearSelection],
  );

  /**
   * Exports text clips as Markdown notes. A likely secret ends up as plain text
   * on disk, so those wait for an explicit answer before anything is written.
   */
  const exportNotes = useCallback(
    async (ids: number[], hide = false) => {
      if (ids.length === 0) return;
      let dir: string;
      try {
        const resolved = await markdownVault();
        if (resolved === null) return;
        dir = resolved;
      } catch (e) {
        setError(errorMessage(e));
        return;
      }
      const secrets = ids.filter(
        (id) => items.find((item) => item.id === id)?.secretLevel === "high",
      ).length;
      if (secrets > 0) {
        setPendingMarkdown({ ids, dir, hide, secrets });
        return;
      }
      await writeMarkdown(ids, dir, hide);
    },
    [items, markdownVault, writeMarkdown],
  );

  // The confirmation owns Escape while it is open, so the app underneath does
  // not hide as well.
  useEffect(() => {
    if (!pendingMarkdown) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      setPendingMarkdown(null);
    };
    window.addEventListener("keydown", onKeyDown, true);
    return () => window.removeEventListener("keydown", onKeyDown, true);
  }, [pendingMarkdown]);

  const picked = useMemo(
    () => (selectedIds.length > 1 ? selectedIds : []),
    [selectedIds],
  );

  // ---- color scheme -------------------------------------------------------

  /** The colour clips in the list on screen, in the order it shows them. */
  const colorClips = useMemo(
    () => items.filter((item) => item.color !== null),
    [items],
  );

  /**
   * Whether the Copy Color Scheme bar belongs in this view.
   *
   * Only inside an archive holding more than one colour clip: that is the case the
   * bar was asked for — a palette spread over several clips. Everywhere else (all
   * clips, text, the Colors section, a plain collection) it would be a button that
   * means something different from what the list is for.
   */
  const showColorSchemeBar = useMemo(() => {
    if (view.kind !== "collection" || colorClips.length < 2) return false;
    const collection = collections.find((entry) => entry.id === view.id);
    return collection?.archived === true;
  }, [collections, colorClips.length, view]);

  /**
   * Whether the selection can be written as Markdown notes.
   *
   * Only text clips have anything to write, so offering the action for a pile of
   * screenshots is a button that quietly does nothing.
   */
  const canExportMarkdown = useMemo(
    () => picked.some((id) => items.find((item) => item.id === id)?.kind === "text"),
    [items, picked],
  );

  /** An editor has to be chosen before any Edit affordance makes sense. */
  const canEditImages = Boolean(settings?.imageEditor?.trim());

  /** Copies every colour in the list as a scheme: one uppercase hex per line. */
  const copyColorScheme = useCallback(() => {
    const text = colorSchemeText(colorClips);
    if (!text) return;
    copyText(text, "Color scheme")
      .then(() => {
        const count = text.split("\n").length;
        setNotice(`Copied ${count} color${count === 1 ? "" : "s"} as a scheme.`);
      })
      .catch((e) => setError(errorMessage(e)));
  }, [colorClips]);

  // ---- bulk actions -------------------------------------------------------

  const bulkPin = useCallback(
    async (pinned: boolean) => {
      try {
        await setPinnedMany(picked, pinned);
        clearSelection();
        bump();
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, clearSelection, picked],
  );

  const bulkDelete = useCallback(async () => {
    try {
      const going = new Set(picked);
      const removed = await deleteClips(picked);
      clearSelection();
      selectSurvivor(going);
      bump();
      setNotice(`Removed ${removed} clip${removed === 1 ? "" : "s"}.`);
    } catch (e) {
      setError(errorMessage(e));
    }
  }, [bump, clearSelection, picked, selectSurvivor]);

  const bulkTag = useCallback(
    async (name: string) => {
      try {
        await addTagsMany(picked, [name]);
        clearSelection();
        bump();
        setNotice(`Tagged ${picked.length} clips with #${name}.`);
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, clearSelection, picked],
  );

  const bulkCollect = useCallback(
    async (collectionId: number) => {
      try {
        await addToCollection(picked, collectionId);
        clearSelection();
        bump();
        setNotice(`Filed ${picked.length} clips.`);
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, clearSelection, picked],
  );

  /** Queues the whole selection in Stacks, in the order it was picked. */
  const bulkStack = useCallback(async () => {
    if ((await addToStack(picked)) > 0) clearSelection();
  }, [addToStack, clearSelection, picked]);

  /**
   * Creates a collection or archive and files `ids` into it in one step.
   *
   * The right-click menu offers this so a new collection or archive can be made for
   * the clip under the cursor without leaving the list.
   */
  const collectIntoNew = useCallback(
    async (ids: number[], name: string, archive: boolean) => {
      const typed = name.trim();
      if (!typed) return;
      try {
        const created = await createCollection(typed);
        if (archive) await setCollectionArchived(created.id, true);
        await addToCollection(ids, created.id);
        const what = archive ? "archive" : "collection";
        bump();
        setNotice(
          ids.length === 1
            ? `Created the “${created.name}” ${what} and filed 1 clip in it.`
            : `Created the “${created.name}” ${what} and filed ${ids.length} clips in it.`,
        );
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump],
  );

  /**
   * Files the selection into a collection chosen by name, creating it when the
   * name is new. The bulk bar used to send a NaN collection id for a typed name,
   * which the backend correctly rejected with "invalid type: null".
   */
  const bulkCollectByName = useCallback(
    async (value: string) => {
      const typed = value.trim();
      if (!typed) return;
      try {
        const match = collections.find(
          (collection) => collection.name.toLowerCase() === typed.toLowerCase(),
        );
        let collectionId = match?.id;
        if (collectionId === undefined) {
          const created = await createCollection(typed);
          collectionId = created.id;
        }
        await bulkCollect(collectionId);
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bulkCollect, collections],
  );

  /**
   * Files the selection into an archive chosen by name, creating it when the name
   * is new. An archive hides its clips, so the selection is handed to a survivor
   * unless the archive being browsed is the one that was chosen.
   */
  const bulkArchiveByName = useCallback(
    async (value: string) => {
      const typed = value.trim();
      if (!typed) return;
      const count = picked.length;
      try {
        const match = collections.find(
          (collection) =>
            collection.archived && collection.name.toLowerCase() === typed.toLowerCase(),
        );
        let archiveId = match?.id;
        let archiveName = match?.name;
        if (archiveId === undefined) {
          const created = await createCollection(typed);
          await setCollectionArchived(created.id, true);
          archiveId = created.id;
          archiveName = created.name;
        }
        await addToCollection(picked, archiveId);
        clearSelection();
        const viewingTarget = view.kind === "collection" && view.id === archiveId;
        if (!includeArchived && !viewingTarget) {
          selectSurvivor(new Set(picked));
        }
        bump();
        setNotice(
          count === 1
            ? `Archived 1 clip in “${archiveName}”.`
            : `Archived ${count} clips in “${archiveName}”.`,
        );
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, clearSelection, collections, includeArchived, picked, selectSurvivor, view],
  );

  /**
   * Exports the selection into a folder.
   *
   * `byKind` files them under `Images`, `Text` and `Files`: a screenshot and a
   * paragraph rarely belong in one heap. `into` skips the folder question when
   * the last save already answered it.
   */
  const bulkExport = useCallback(
    async (byKind = false, into?: string) => {
      try {
        const chosen =
          into ??
          (await openDialog({
            directory: true,
            multiple: false,
            title: `Export ${picked.length} clips to a folder`,
          }));
        if (typeof chosen !== "string") return;
        const chosenClips = picked
          .map((id) => items.find((item) => item.id === id))
          .filter((clip): clip is ClipSummary => clip !== undefined);
        if (!(await confirmSecretSave(chosenClips))) return;
        const report = await saveClips(picked, chosen, byKind);
        clearSelection();
        announce(saveReportNotice(report, chosen), {
          label: "Show folder",
          run: () => void revealPath(chosen),
        });
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [announce, clearSelection, items, picked],
  );

  /**
   * Selects a clip and makes sure its properties pane is showing.
   *
   * Reads the stored setting rather than the derived flag, because the menu is
   * built further up the component than that flag exists. The pane can also be
   * collapsed, and expanding it is the most the list can do about that; the user
   * ends up in the one place the command promises.
   */
  const showProperties = useCallback(
    (id: number) => {
      setSelectedId(id);
      setSelectedIds([id]);
      if (settings?.detailPaneOpen === false) {
        void applyPatch({ detailPaneOpen: true });
      }
    },
    [applyPatch, settings?.detailPaneOpen],
  );

  /** Generates a QR code clip from a hyperlink clip and opens it in the properties pane. */
  const generateQrCode = useCallback(
    async (clip: ClipSummary) => {
      try {
        const createdId = await createQrCode(clip.id);
        bump();
        showProperties(createdId);
        setNotice("Created QR code clip.");
      } catch (e) {
        setError(errorMessage(e));
      }
    },
    [bump, showProperties],
  );

/**
   * Converts the whole selection in one background run.
   *
   * Clips the format cannot describe are counted rather than failing the run, so
   * a selection of screenshots and a note still produces every image.
   */
  const convertSelection = useCallback(
    async (format: ConvertFormat, asClips: boolean) => {
      try {
        const chosenClips = picked
          .map((id) => items.find((item) => item.id === id))
          .filter((clip): clip is ClipSummary => clip !== undefined);
        if (chosenClips.length === 0) return;

        let dir: string | undefined;
        if (!asClips) {
          const chosen = await openDialog({
            directory: true,
            multiple: false,
            title: `Convert ${picked.length} clips to a folder`,
          });
          if (typeof chosen !== "string") return;
          dir = chosen;
        }
        if (!(await confirmSecretSave(chosenClips))) return;

        const info = CONVERT_INFO[format];
        setConvertJob({ done: 0, total: picked.length, label: info.label, percent: null });
        let report;
        try {
          report = await convertClips(picked, format, { dir, asClips });
        } finally {
          setConvertJob(null);
        }
        clearSelection();
        bump();

        const made = report.created.length;
        const left =
          report.skipped > 0
            ? ` ${report.skipped} ${report.skipped === 1 ? "clip had" : "clips had"} nothing to convert.`
            : "";
        const failed = report.failed.length > 0 ? ` ${report.failed.length} failed.` : "";
        if (asClips) {
          setNotice(
            `Added ${made} converted ${info.label} clip${made === 1 ? "" : "s"} to your history.${left}${failed}`,
          );
        } else {
          announce(
            `Converted ${report.written.length} clip${report.written.length === 1 ? "" : "s"} to ${info.filterName}.${left}${failed}`,
            { label: "Show folder", run: () => void revealPath(dir ?? "") },
          );
        }
        if (report.failed.length > 0) setError(report.failed.join("\n"));
      } catch (e) {
        setConvertJob(null);
        setError(errorMessage(e));
      }
    },
    [announce, bump, clearSelection, items, openDialog, picked],
  );

  /**
   * The targets every picked clip shares.
   *
   * The intersection rather than the union: a batch should not report half its
   * selection as skipped because one clip was a screenshot.
   */
  const selectionConvertTargets = useMemo(() => {
    const chosen = picked
      .map((id) => items.find((item) => item.id === id))
      .filter((clip): clip is ClipSummary => clip !== undefined);
    if (chosen.length === 0) return [] as ConvertFormat[];
    const shared = chosen
      .map((clip) => new Set(convertChoices(clip)))
      .reduce((left, right) => new Set([...left].filter((format) => right.has(format))));
    return [...shared] as ConvertFormat[];
  }, [items, picked]);

  /**
   * True when any picked clip is a video or animated GIF.
   *
   * Those cannot become a new clip — their targets are animated containers — so
   * the batch never offers "to new clips" for a selection that includes one.
   */
  const selectionHasMotion = useMemo(
    () =>
      picked.some((id) => items.find((item) => item.id === id)?.animated === true),
    [items, picked],
  );

  const openClipMenu = useCallback(
    (clip: ClipSummary, event: ReactMouseEvent) => {
      event.preventDefault();
      const items: ContextMenuItem[] = [];
      // Right-clicking inside the selection acts on all of it; right-clicking
      // elsewhere falls back to the single clip under the cursor.
      const selection = picked.includes(clip.id) ? picked : [];
      const targets = selection.length > 1 ? selection : [clip.id];
      const single = selection.length > 1;

      if (single) {
        const count = selection.length;
        items.push({
          label: `Pin ${count} clips`,
          icon: <IconPin className="size-3" />,
          onSelect: () => void bulkPin(true),
        });
        items.push({
          label: `Unpin ${count} clips`,
          icon: <IconPin className="size-3" />,
          onSelect: () => void bulkPin(false),
        });
        items.push({
          label: `Tag ${count} clips…`,
          icon: <IconTag className="size-3" />,
          onSelect: () => setPrompt({ kind: "bulk-tag" }),
        });
        items.push({
          label: `Archive ${count} clips…`,
          icon: <IconArchive className="size-3" />,
          onSelect: () => setPrompt({ kind: "bulk-archive" }),
        });
        items.push({
          label: `Collect ${count} clips…`,
          icon: <IconFolder className="size-3" />,
          onSelect: () => setPrompt({ kind: "bulk-collect" }),
        });
        items.push({
          label: `Add ${count} clips to Stack`,
          icon: <IconStack className="size-3" />,
          onSelect: () => void addToStack(selection),
        });
        items.push({
          label: `Save ${count} clips to folder…`,
          icon: <IconSave className="size-3" />,
          onSelect: () => void bulkExport(false),
        });
        items.push({
          label: `Save ${count} clips by type…`,
          icon: <IconSave className="size-3" />,
          onSelect: () => void bulkExport(true),
        });
        // Only formats every picked clip shares, so nothing in the batch is
        // quietly skipped.
        if (selectionConvertTargets.length > 0) {
          items.push({
            label: `Convert ${count} clips to folder…`,
            icon: <IconSave className="size-3" />,
            onSelect: () => undefined,
            submenu: selectionConvertTargets.map((format) => ({
              label: CONVERT_INFO[format].label,
              onSelect: () => void convertSelection(format, false),
            })),
          });
          const asClips = selectionConvertTargets.filter((format) =>
            NEW_CLIP_FORMATS.has(format),
          );
          if (asClips.length > 0 && !selectionHasMotion) {
            items.push({
              label: `Convert ${count} clips to new clips`,
              icon: <IconCopy className="size-3" />,
              onSelect: () => undefined,
              submenu: asClips.map((format) => ({
                label: CONVERT_INFO[format].label,
                onSelect: () => void convertSelection(format, true),
              })),
            });
          }
        }
        if (settings?.lastSaveDir) {
          items.push({
            label: `Save ${count} clips to “${fileNameOf(settings.lastSaveDir)}”`,
            icon: <IconSave className="size-3" />,
            onSelect: () => void bulkExport(false, settings.lastSaveDir),
          });
        }
        if (canExportMarkdown) {
          items.push({
            label: `Export ${count} as Markdown`,
            icon: <IconSave className="size-3" />,
            onSelect: () => void exportNotes(selection),
          });
        }
        items.push({
          label: `Delete ${count} clips`,
          icon: <IconTrash className="size-3" />,
          onSelect: () => void bulkDelete(),
        });
      } else {
        // Copy is the most common action, so it leads the single-clip menu. A video
        // copies the file this app keeps, which is what pasting into a chat wants;
        // the submenu is for asking for one part of it.
        items.push({
          label: "Copy",
          icon: <IconCopy className="size-3" />,
          onSelect: () => void copySilently(clip),
        });
        // A video is several separate things — the file, the still the card shows,
        // the address it came from and where it lives. Copy publishes the file;
        // these are for wanting exactly one of the others.
        if (clip.video) {
          items.push({
            label: "Copy…",
            icon: <IconCopy className="size-3" />,
            onSelect: () => undefined,
            submenu: [
              {
                label: "Copy Thumbnail",
                icon: <IconImage className="size-3" />,
                onSelect: () => void copyThumbnailSilently(clip),
              },
              {
                label: "Copy Video File",
                icon: <IconVideo className="size-3" />,
                onSelect: () => void copyVideoFileSilently(clip),
              },
              {
                label: "Copy Video URL",
                icon: <IconExternal className="size-3" />,
                onSelect: () => void copyVideoUrlSilently(clip),
                // The page a video was copied from does not always name its address.
                disabled: !clip.videoUrl,
              },
              {
                label: "Copy Video Path",
                icon: <IconFolder className="size-3" />,
                onSelect: () => void copyVideoPathSilently(clip),
              },
            ],
          });
          items.push({
            label: "Export as GIF",
            icon: <IconGif className="size-3" />,
            onSelect: () => undefined,
            // Quality is a menu of its own: the conversion's size and rate are the
            // whole choice, and a chat-sized copy is often all that is wanted.
            submenu: [
              {
                label: "Low quality · 480 px",
                onSelect: () => void exportGifClip(clip, "low"),
              },
              {
                label: "Medium quality · 720 px",
                onSelect: () => void exportGifClip(clip, "medium"),
              },
              {
                label: "High quality · 1080 px",
                onSelect: () => void exportGifClip(clip, "high"),
              },
              {
                label: "Original resolution · no scaling",
                onSelect: () => void exportGifClip(clip, "original"),
              },
              {
                label: "Save to a file…",
                onSelect: () => void exportGifSilently(clip),
              },
            ],
          });
        }
        items.push({
          label: "Add to Stack",
          icon: <IconStack className="size-3" />,
          onSelect: () => void addToStack([clip.id]),
        });
        items.push({
          label: "Make Sticky",
          icon: <IconPin className="size-3" />,
          onSelect: () =>
            openStickyClipWindow(clip.id).catch((cause) => setError(errorMessage(cause))),
        });
      }

      const group = (item: ContextMenuItem): ContextMenuItem =>
        single ? { ...item, separatorBefore: true } : item;

      const collectionItems: ContextMenuItem[] = collections
        .filter((collection) => !collection.archived)
        .map((collection) => ({
          label: collection.name,
          icon: <IconFolder className="size-3" />,
          onSelect: () => void dropClipsOnCollection(targets, collection),
        }));
      const archiveItems: ContextMenuItem[] = collections
        .filter((collection) => collection.archived)
        .map((collection) => ({
          label: collection.name,
          icon: <IconArchive className="size-3" />,
          onSelect: () => void dropClipsOnCollection(targets, collection),
        }));

      items.push(
        group({
          label: "Add to Collection",
          icon: <IconFolder className="size-3" />,
          onSelect: () => undefined,
          // First, because making a collection for the clip you just right-clicked
          // is the common case when nothing suitable exists yet.
          submenu: [
            {
              label: "New collection…",
              icon: <IconPlus className="size-3" />,
              onSelect: () => {
                setNewTargets(targets);
                setPrompt({ kind: "new-collection" });
              },
            },
            ...collectionItems,
          ],
        }),
        {
          label: "Add to Archive",
          icon: <IconArchive className="size-3" />,
          onSelect: () => undefined,
          // Same lead as the collection submenu: an archive made for this clip is
          // the common case when nothing suitable exists yet.
          submenu: [
            {
              label: "New archive…",
              icon: <IconPlus className="size-3" />,
              onSelect: () => {
                setNewTargets(targets);
                setPrompt({ kind: "new-archive" });
              },
            },
            ...archiveItems,
          ],
        },
      );

      if (clip.contentKind === "url") {
        const url = clip.preview.trim();
        items.push(
          group({
            label: "Open link",
            icon: <IconExternal className="size-3" />,
            onSelect: () => openLink(url),
          }),
        );
        // A cleaned link stores the clean address, so plain Copy already gives
        // that; what is worth offering is the address as it was copied. Any other
        // link is the other way round.
        items.push(
          clip.urlCleaned
            ? {
                label: "Copy uncleaned URL",
                icon: <IconCopy className="size-3" />,
                onSelect: () => void copyUncleanedLink(clip),
              }
            : {
                label: "Copy clean link",
                icon: <IconCopy className="size-3" />,
                onSelect: () => void copyCleanLink(clip),
              },
        );
        if (!single) {
          items.push({
            label: "Create QR Code",
            icon: <IconQrCapture className="size-3" />,
            onSelect: () => void generateQrCode(clip),
          });
        }
      }
      if (clip.contentKind === "email") {
        const email = clip.preview.trim();
        items.push(
          group({
            label: "Send email",
            icon: <IconMail className="size-3" />,
            onSelect: () => openEmailClient(email),
          }),
        );
      }
      if (clip.contentKind === "path") {
        const path = clip.preview.trim();
        items.push(
          group({
            label: "Open",
            icon: <IconExternal className="size-3" />,
            onSelect: () => openFile(path),
          }),
        );
        items.push({
          label: "Show in Explorer",
          icon: <IconFolder className="size-3" />,
          onSelect: () => showPath(path),
        });
      }
      if (clip.kind !== "text") {
        // A video reveals the video, not the still frame stored beside it: the
        // frame is an implementation detail the user never named. A file list
        // reveals its first path, or the folder when that path is gone.
        const saveLocation = clip.video || clip.kind === "files";
        items.push(
          group({
            label: saveLocation ? "Show Save Location" : "Show image in Explorer",
            icon: saveLocation ? <IconFolder className="size-3" /> : <IconImage className="size-3" />,
            onSelect: () => void showSaveLocation(clip),
          }),
        );
      }
      // Every clip that lives in a file can hand that path over as text: a file
      // clip's originals, an image's stored PNG, a video's MP4. Text lives only in
      // the database, so it has no path to copy.
      if (clip.kind === "files") {
        items.push({
          label: clip.filePaths.length > 1 ? "Copy file paths" : "Copy file path",
          icon: <IconCopy className="size-3" />,
          onSelect: () => void copyFilePathsSilently(clip),
        });
      } else if (clip.kind === "image" && (clip.video || clip.imagePath)) {
        items.push({
          label: clip.video ? "Copy video path" : "Copy image path",
          icon: <IconCopy className="size-3" />,
          onSelect: () =>
            void (clip.video
              ? copyVideoPathSilently(clip)
              : copyImagePathSilently(clip)),
        });
      }
      if (clip.kind === "image" && clip.hasOcr) {
        items.push({
          label: "Copy text from image",
          icon: <IconText className="size-3" />,
          onSelect: () => void copyTextFromImage(clip),
        });
      }
      if (clip.video || clip.animated) {
        items.push({
          label: clip.video ? "Edit video…" : "Edit GIF…",
          icon: <IconPencil className="size-3" />,
          onSelect: () => void editMedia(clip),
        });
      }
      if (clip.kind === "image" && canEditImages && !clip.video) {
        items.push({
          label: "Edit in image editor",
          icon: <IconPencil className="size-3" />,
          onSelect: () => void editImage(clip),
        });
      }
      // A file clip whose file is a picture gets the same Edit the image clips
      // have; the editor opens the user's own file where it sits.
      if (clip.kind === "files" && canEditImages && clipHasPreviewImage(clip)) {
        items.push({
          label: "Edit in image editor",
          icon: <IconPencil className="size-3" />,
          onSelect: () => void editFileImage(clip),
        });
      }
      if (clip.kind === "text") {
        const note = group({
          label: "Export as Markdown note…",
          icon: <IconSave className="size-3" />,
          onSelect: () => void exportNotes([clip.id]),
        });
        // Splitting is only offered when there is more than one item to queue; a
        // single line would just be a slower way of adding the clip.
        if (clip.splitItemCount > 1) {
          items.push(note, {
            label: "Split into stack items…",
            icon: <IconStack className="size-3" />,
            onSelect: () => void splitIntoStack(clip),
          });
        } else {
          items.push(note);
        }
      }
      // The two things the preview and the properties pane are for are worth
      // reaching without leaving the list, so they lead the per-clip group.
      items.push(
        group({
          label: "Quick preview",
          icon: <IconImage className="size-3" />,
          onSelect: () => setPreviewId(clip.id),
          // A file list has no single thing to show, which is exactly why Space
          // refuses it too — unless the file it holds is a picture.
          disabled: !clipHasPreviewImage(clip),
        }),
        {
          label: "Show properties",
          icon: <IconList className="size-3" />,
          onSelect: () => showProperties(clip.id),
        },
      );

      // A copied link's page can offer its own picture; asking is a click, and
      // only offered while there is nothing to show yet. Only text carries a
      // payload shape, so a movie clip never gets this.
      if (!single && clip.kind === "text" && clip.contentKind === "url" && !clip.thumbFile) {
        items.push({
          label: "Load link preview",
          icon: <IconImage className="size-3" />,
          onSelect: () => void loadLinkPreviewImage(clip),
        });
      }

      if (!single) {
        // What "save" means depends on what the clip holds, so the menu offers
        // the shapes it actually has rather than one folder picker for all of
        // them.
        const choices = saveChoices(clip);
        if (clip.kind === "files") {
          items.push(
            group({
              label: "Copy files to folder…",
              icon: <IconSave className="size-3" />,
              onSelect: () => void saveFilesTo(clip),
            }),
          );
        } else if (choices.length === 1) {
          items.push(
            group({
              label: choices[0].label,
              icon: <IconSave className="size-3" />,
              onSelect: () => void saveClipTo(clip, choices[0]),
            }),
          );
        } else {
          items.push(
            group({
              label: "Save as…",
              icon: <IconSave className="size-3" />,
              onSelect: () => undefined,
              submenu: choices.map((choice) => ({
                label: choice.label,
                onSelect: () => void saveClipTo(clip, choice),
              })),
            }),
          );
        }
        // One click, using the folder the last save landed in and the name the
        // backend would have suggested.
        if (settings?.lastSaveDir) {
          items.push({
            label: `Save copy to “${fileNameOf(settings.lastSaveDir)}”`,
            icon: <IconSave className="size-3" />,
            onSelect: () => void saveClipQuickly(clip),
          });
        }
        items.push({
          label: clip.pinned ? "Unpin" : "Pin",
          icon: <IconPin className="size-3" filled={clip.pinned} />,
          onSelect: () => void togglePin(clip),
        });
      }

      // Only the conversions the backend says this payload supports, so the menu
      // never offers one that would fail.
      const convertTargets = convertChoices(clip);
      if (convertTargets.length > 0) {
        items.push({
          label: "Convert to file…",
          icon: <IconSave className="size-3" />,
          onSelect: () => undefined,
          submenu: convertTargets.map((format) => ({
            label: CONVERT_INFO[format].label,
            onSelect: () => void convertToFile(clip, format),
          })),
        });
        // A PDF or a Word file has nowhere to live in the history, so those
        // targets are file exports only — and a video clip cannot become a clip at
        // all.
        const asClips = convertTargets.filter((format) => canBecomeClip(clip, format));
        if (asClips.length > 0) {
          items.push({
            label: "Convert to new clip…",
            icon: <IconCopy className="size-3" />,
            onSelect: () => undefined,
            submenu: asClips.map((format) => ({
              label: CONVERT_INFO[format].label,
              onSelect: () => void convertToClip(clip, format),
            })),
          });
        }
      }

      // Only text can be a secret, and only a text clip is worth marking.
      if (clip.kind === "text") {
        items.push(
          group({
            label: clip.secretLevel ? "Remove secret mark" : "Make secret",
            icon: <IconShield className="size-3" />,
            onSelect: () => toggleSecret(clip),
          }),
        );
      }

      items.push({
        label: single ? `Delete ${selection.length} clips` : "Delete",
        icon: <IconTrash className="size-3" />,
        separatorBefore: true,
        onSelect: () => {
          if (single) void bulkDelete();
          else void removeClip(clip);
        },
      });      setMenu({ x: event.clientX, y: event.clientY, items });
    },
    [
      addToStack,
      bulkDelete,
      bulkExport,
      bulkPin,
      collections,
      copySilently,
      copyCleanLink,
      copyUncleanedLink,
      generateQrCode,
      copyTextFromImage,
      copyVideoFileSilently,
      copyVideoUrlSilently,
      copyVideoPathSilently,
      copyFilePathsSilently,
      copyImagePathSilently,
      copyThumbnailSilently,
      showSaveLocation,
      exportGifClip,
      exportGifSilently,
      convertToFile,
      convertToClip,
      convertSelection,
      selectionConvertTargets,
      dropClipsOnCollection,
      editImage,
      editFileImage,
      editMedia,
      canEditImages,
      exportNotes,
      canExportMarkdown,
      openEmailClient,
      openFile,
      openLink,
      openStickyClipWindow,
      picked,
      saveClipQuickly,
      saveClipTo,
      saveFilesTo,
      settings?.lastSaveDir,
      showPath,
      showProperties,
      splitIntoStack,
      togglePin,
      loadLinkPreviewImage,
    ],
  );


  // ---- dragging clips out -------------------------------------------------

  // The payload of a clip lives in the local store, and a drag has to hand its
  // data over synchronously, so hovering a row pre-loads it into this cache.
  const dragCache = useRef(new Map<number, ClipDetail>());
  const prefetch = useCallback((clip: ClipSummary) => {
    if (dragCache.current.has(clip.id)) return;
    getClip(clip.id)
      .then((loaded) => dragCache.current.set(clip.id, loaded))
      .catch(() => undefined);
  }, []);

  const startDrag = useCallback((clip: ClipSummary, event: ReactDragEvent) => {
    const loaded = dragCache.current.get(clip.id);
    event.dataTransfer.effectAllowed = "copy";
    // The sidebar reads this payload to file the drag onto a collection; the
    // standard flavours below keep a drop on another app working as before.
    const ids = picked.includes(clip.id) ? picked : [clip.id];
    event.dataTransfer.setData("application/x-kept-clips", JSON.stringify(ids));
    if (clip.kind === "text") {
      event.dataTransfer.setData("text/plain", loaded?.text ?? clip.preview);
    } else if (clip.kind === "image" && clip.imagePath) {
      event.dataTransfer.setData("text/uri-list", fileUri(clip.imagePath));
    } else if (clip.kind === "files" && loaded) {
      event.dataTransfer.setData("text/uri-list", loaded.filePaths.map(fileUri).join("\r\n"));
    }
  }, [picked]);


  // ---- appearance ---------------------------------------------------------

  const viewModes = settings?.viewModes ?? DEFAULT_VIEW_MODES;
  // Sidebar kinds map onto the stored slots; collections, tags and saved searches
  // share one.
  const viewKey: keyof ViewModes =
    view.kind === "collection" || view.kind === "tag" || view.kind === "search"
      ? "other"
      : view.kind === "content" || view.kind === "secrets"
        ? "text"
        : view.kind === "image" ||
            view.kind === "screenshots" ||
            view.kind === "recordings" ||
            view.kind === "people" ||
            view.kind === "gif" ||
            view.kind === "video"
        ? "images"
        : view.kind === "emoji"
          ? "all"
          : view.kind === "gifs"
            ? "other"
            : view.kind;
  const viewMode: ViewMode = viewModes[viewKey] === "grid" ? "grid" : "list";
  // Card size is remembered per sidebar view, so a collection or saved search can
  // be zoomed without touching the categories around it. The older `gridScale`
  // remains the fallback for views that have never been resized.
  const zoomKey =
    view.kind === "collection"
      ? `collection:${view.id}`
      : view.kind === "tag"
        ? `tag:${view.name}`
        : view.kind === "search"
          ? `search:${view.name}`
          : view.kind === "content"
            ? `content:${view.contentKind}`
            : view.kind;
  const gridScale = settings?.gridScales?.[zoomKey] ?? settings?.gridScale ?? 1;
  const textScale = settings?.textScale ?? 100;
  const detailOpen = settings?.detailPaneOpen ?? true;
  const sortOrder = settings?.sortOrder ?? "updated-desc";

  // While the slider is moving the grid follows a local value, so resizing is
  // instant; the setting catches up once the gesture pauses. The key is captured
  // with the value so a pending write cannot land on a view the user switched to.
  const [liveGridScale, setLiveGridScale] = useState<{ key: string; percent: number } | null>(
    null,
  );
  const gridPercent =
    liveGridScale?.key === zoomKey ? liveGridScale.percent : Math.round(gridScale * 100);

  const changeGridScale = useCallback(
    (percent: number) => setLiveGridScale({ key: zoomKey, percent }),
    [zoomKey],
  );

  useEffect(() => {
    if (liveGridScale === null) return;
    const timer = window.setTimeout(() => {
      void applyPatch({
        gridScales: {
          ...(settings?.gridScales ?? {}),
          [liveGridScale.key]: liveGridScale.percent / 100,
        },
      });
    }, 300);
    return () => window.clearTimeout(timer);
  }, [liveGridScale, applyPatch, settings?.gridScales]);

  // Once the stored value matches the drag, hand control back to the settings.
  useEffect(() => {
    if (liveGridScale === null) return;
    const stored =
      settings?.gridScales?.[liveGridScale.key] ?? settings?.gridScale ?? 1;
    if (Math.round(stored * 100) === liveGridScale.percent) setLiveGridScale(null);
  }, [settings?.gridScales, settings?.gridScale, liveGridScale]);

  const toggleDetail = useCallback(() => {
    void applyPatch({ detailPaneOpen: !detailOpen });
  }, [applyPatch, detailOpen]);


  const changeViewMode = useCallback(
    (mode: ViewMode) => {
      void applyPatch({ viewModes: { ...viewModes, [viewKey]: mode } });
    },
    [applyPatch, viewModes, viewKey],
  );

  // ---- keyboard -----------------------------------------------------------

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      const tag = target?.tagName;
      const inSearch = target === searchRef.current;
      const previewOpen = previewClip !== null;
      // Space is a character everywhere text is typed, including the search
      // field, which otherwise doubles as list navigation.
      const typing =
        tag === "INPUT" ||
        tag === "TEXTAREA" ||
        tag === "SELECT" ||
        target?.isContentEditable === true;

      if (event.key === "Escape") {
        event.preventDefault();
        if (previewOpen) {
          setPreviewId(null);
          return;
        }
        if (selectedIds.length > 0) {
          setSelectedIds([]);
          return;
        }
        if (inSearch && query) {
          setQuery("");
          return;
        }
        if (route === "settings") {
          if (standaloneSettings) void getCurrentWindow().close();
          else setRoute("history");
          return;
        }
        if (route === "add-clip") {
          void getCurrentWindow().close();
          return;
        }
        void hideWindow();
        return;
      }

      // Space opens the preview for a single clip and closes it again. It never
      // reaches this branch while a field has focus, so spaces still type.
      if ((event.key === " " || event.code === "Space") && !event.repeat) {
        if (typing || inSearch || route !== "history") return;
        if (previewOpen) {
          event.preventDefault();
          setPreviewId(null);
          return;
        }
        // A group selection has no single clip to preview.
        if (
          selectedClip &&
          selectedIds.length < 2 &&
          clipHasPreviewImage(selectedClip)
        ) {
          event.preventDefault();
          setPreviewId(selectedClip.id);
        }
        return;
      }
      // While the preview covers the list, no other shortcut reaches it. Escape
      // and Space were handled above, and the field guard below lets text areas
      // inside the preview keep their own keys.
      if (previewOpen) return;

      // Keystrokes in a real form control stay there; only the search field doubles
      // as list navigation.
      if ((tag === "INPUT" || tag === "TEXTAREA") && !inSearch) return;
      // The settings window has no list of its own to act on.
      if (route !== "history") return;

      // Ctrl+N is the keyboard way to the Add Clip Note window, from any view.
      if (
        (event.ctrlKey || event.metaKey) &&
        !event.shiftKey &&
        event.key.toLowerCase() === "n"
      ) {
        event.preventDefault();
        openAddClipWindow().catch((e) => setError(errorMessage(e)));
        return;
      }

      // Ctrl+C copies the clip under the cursor. The overlay is open when the user
      // reaches for the shortcut often enough that the native copy — which would
      // copy nothing and leave the previous entry on the clipboard — reads as
      // "it pasted an older item". The window stays up, as with the hover button.
      if (
        (event.ctrlKey || event.metaKey) &&
        event.key.toLowerCase() === "c" &&
        !inSearch &&
        !typing &&
        selectedClip &&
        picked.length < 2
      ) {
        event.preventDefault();
        void copySilently(selectedClip);
        return;
      }

      // Quick paste: Ctrl+1 … Ctrl+9 activate the clip with that badge.
      if ((event.ctrlKey || event.metaKey) && /^[1-9]$/.test(event.key)) {
        const clipboardClip = items[Number(event.key) - 1];
        if (!clipboardClip) return;
        event.preventDefault();
        setSelectedId(clipboardClip.id);
        void activate(clipboardClip);
        return;
      }

      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "a") {
        // Inside the search box, Ctrl+A selects the text, as it should everywhere.
        if (inSearch || items.length === 0) return;
        event.preventDefault();
        setSelectedIds(items.map((item) => item.id));
        return;
      }

      // Ctrl+Shift+M exports the selection as Markdown notes: it writes, names
      // the folder in the notice, then hides the overlay.
      if (
        (event.ctrlKey || event.metaKey) &&
        event.shiftKey &&
        event.key.toLowerCase() === "m"
      ) {
        const ids =
          picked.length > 1
            ? picked
            : selectedClip?.kind === "text"
              ? [selectedClip.id]
              : [];
        if (ids.length === 0) return;
        event.preventDefault();
        void exportNotes(ids, true);
        return;
      }

      const index = items.findIndex((item) => item.id === selectedId);
      const move = (delta: number) => {
        if (items.length === 0) return;
        const next = index < 0 ? 0 : Math.min(items.length - 1, Math.max(0, index + delta));
        setSelectedId(items[next].id);
      };

      switch (event.key) {
        case "ArrowDown":
          event.preventDefault();
          move(1);
          return;
        case "ArrowUp":
          event.preventDefault();
          move(-1);
          return;
        case "PageDown":
          event.preventDefault();
          move(10);
          return;
        case "PageUp":
          event.preventDefault();
          move(-10);
          return;
        case "Home":
          if (items.length > 0) {
            event.preventDefault();
            setSelectedId(items[0].id);
          }
          return;
        case "End":
          if (items.length > 0) {
            event.preventDefault();
            setSelectedId(items[items.length - 1].id);
          }
          return;
        case "Enter":
          if (!selectedClip) return;
          event.preventDefault();
          void activate(selectedClip);
          return;
        case "Delete":
          // While a query is being edited, Delete belongs to the text field.
          // Removing a clip from under the cursor would be a nasty surprise.
          if (inSearch && query.length > 0) return;
          if (picked.length > 1) {
            event.preventDefault();
            void bulkDelete();
            return;
          }
          if (!selectedClip) return;
          event.preventDefault();
          void removeClip(selectedClip);
          return;
        default:
          break;
      }

      // Ctrl+P toggles the pin, matching the affordance offered on each row.
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "p") {
        if (!selectedClip) return;
        event.preventDefault();
        void togglePin(selectedClip);
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [
    items,
    selectedId,
    selectedClip,
    selectedIds,
    picked,
    previewClip,
    query,
    route,
    activate,
    bulkDelete,
    copySilently,
    exportNotes,
    removeClip,
    togglePin,
  ]);

  // ---- render -------------------------------------------------------------

  const activeFilter = viewLabel(view);
  const emptyMessage = query
    ? `Nothing matches “${query}”.`
    : view.kind === "all"
      ? "Nothing captured yet — copy something and it will appear here."
      : `No clips under ${activeFilter}.`;
  /** An empty list that archived clips would fill says so, and offers the switch. */
  const emptyAction =
    hiddenArchived > 0 ? (
      <button
        type="button"
        onClick={() => setIncludeArchived(true)}
        title="Search the clips kept in archive collections too"
        className="mt-1 flex items-center gap-1 rounded border border-edge bg-panel-2 px-2 py-1 text-[11px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
      >
        <IconArchive className="size-3" />
        Include {hiddenArchived} archived {hiddenArchived === 1 ? "item" : "items"}
      </button>
    ) : null;
  // Failures from any layer surface in one banner; successes share the strip,
  // except on the settings page, which draws its own notice inside the panel, and
  // under the preview overlay, which repeats the notice inside its own frame.
  const banner = error ?? settingsError ?? historyError;
  const info = !banner && route === "history" && previewId === null ? notice : null;
  // Only the notice that raised the button gets to show it, so a later
  // confirmation cannot inherit a "Show folder" pointing somewhere else.
  const infoAction = info && noticeAction?.text === info ? noticeAction : null;

  // The stack window is its own surface, so nothing here has to close a panel
  // when the page changes.

  // Notices are confirmations, not state the user has to dismiss. One that
  // carries a button stays a little longer, because there is something to click.
  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(null), infoAction ? 9_000 : 3_000);
    return () => window.clearTimeout(timer);
  }, [notice, infoAction]);

  // ---- interface scale ----------------------------------------------------
  //
  // Set as a custom property rather than an inline size on the app container:
  // `#root` owns the zoom (see index.css), so nothing else has to compensate for
  // it and the layout keeps filling the window.
  useEffect(() => {
    document.documentElement.style.setProperty("--ui-scale", String(textScale / 100));
  }, [textScale]);

  // The palette is stored with the rest of the settings, so it is applied here
  // rather than once at boot.
  useEffect(() => {
    if (settings?.theme) applyTheme(settings.theme);
  }, [settings?.theme]);

  // The picture behind the two top rows is a stored media file, so it is fetched
  // over the same scheme the thumbnails use rather than from where it was picked.
  // It only counts once it has actually loaded: a name whose file is gone (a theme
  // file from another machine, say) must leave the rows solid rather than let them
  // sit at their see-through tint over nothing.
  const topImageName = settings?.theme.backgroundImage ?? "";
  const [topImageLoaded, setTopImageLoaded] = useState(false);
  useEffect(() => {
    setTopImageLoaded(false);
    if (!topImageName) return;
    const probe = new Image();
    probe.onload = () => setTopImageLoaded(true);
    probe.src = mediaUrl(topImageName);
    return () => {
      probe.onload = null;
    };
  }, [topImageName]);
  const topImage = topImageLoaded ? mediaUrl(topImageName) : null;

  // The add-clip window is a single small form: none of the history chrome, list
  // shortcuts or sidebar belong in it.
  if (route === "add-clip") return <AddClipForm />;

  // The update window is the release notes and three answers. Skipping a version
  // is remembered so the launch check stops offering it.
  if (windowLabel === "whats-new") {
    return (
      <WhatsNewWindow
        onSkip={(version) => void applyPatch({ skippedUpdateVersion: version })}
      />
    );
  }

  // The stack's own window is the queue and nothing else, filling a frameless
  // always-on-top window the backend keeps above other applications.
  if (windowLabel === "stack") {
    return (
      <PasteStackWindow
        items={stack.items}
        shortcut={settings?.stackPasteHotkey ?? ""}
        status={stackDropStatus}
        dropping={dragging}
        onClose={() => {
          closeStackWindow().catch((e) => setError(errorMessage(e)));
        }}
        onPasteFirst={() => void pasteStackNext()}
        onPasteAll={pasteStackAll}
        onCopyAll={copyStackAll}
        onRemove={(id) => {
          stackRemove(id).catch((e) => setError(errorMessage(e)));
        }}
        onClear={() => {
          stackClear().catch((e) => setError(errorMessage(e)));
        }}
      />
    );
  }

  return (
    <VaultGateProvider
      value={{
        locked: vaultStatus !== "unlocked",
        requestUnlock: () =>
          setVaultPrompt({ kind: vaultStatus === "none" ? "create" : "unlock" }),
      }}
    >
    <div className="relative flex h-full flex-col bg-canvas">
      {/* The two top rows share one picture, so they live in one element that
          paints it behind both of them. */}
      <div
        className="relative flex shrink-0 flex-col"
        style={
          topImage
            ? {
                backgroundImage: `url("${topImage}")`,
                backgroundSize: "cover",
                backgroundPosition: "center",
              }
            : undefined
        }
      >
        {!standaloneSettings && (
          <TitleBar
            subtitle={
              route === "settings"
                ? "Settings"
                : `${activeFilter}${
                    notesArchive && view.kind === "collection" && view.id === notesArchive.id
                      ? " · kept forever"
                      : ""
                  }${query ? ` · “${query}”` : ""}`
            }
            settingsOpen={route === "settings"}
            onToggleSettings={() =>
              openSettingsWindow().catch((e) => setError(errorMessage(e)))
            }
            showCaptureIcons={settings?.showTitlebarCaptureIcons ?? true}
            onPickColor={pickColor}
            captureMode={settings?.captureMode ?? "region"}
            onRememberCaptureMode={rememberCaptureMode}
            onCaptureRegion={captureRegion}
            onCaptureWindow={captureWindow}
            onCaptureScreen={captureScreen}
            onCapturePrevious={capturePrevious}
            onCaptureScrolling={captureScrolling}
            onCaptureText={captureText}
            onCaptureQr={captureQr}
            onOpenRuler={startRuler}
            onRecord={openRecordToolbar}
            stackCount={stack.count}
            onOpenStack={openStack}
            onHide={() => void hideWindow()}
            overImage={Boolean(topImage)}
          />
        )}

        {route !== "settings" && view.kind !== "gifs" && view.kind !== "emoji" && (
          <SearchBar
            value={query}
            onChange={setQuery}
            inputRef={searchRef}
            busy={loading}
            resultCount={total}
            activeFilter={activeFilter}
            onClearFilter={() => setView({ kind: "all" })}
            viewMode={viewMode}
            onViewModeChange={changeViewMode}
            onZoomChange={changeGridScale}
            zoomPercent={gridPercent}
            sortOrder={sortOrder}
            onSortChange={(order) => void applyPatch({ sortOrder: order })}
            chips={parsed.chips}
            onRemoveChip={(token) => setQuery((current) => removeToken(current, token))}
            includeArchived={includeArchived}
            onToggleIncludeArchived={() => setIncludeArchived((current) => !current)}
            onSaveSearch={() => setPrompt({ kind: "save-search" })}
            canSaveSearch={query.trim().length > 0}
            onAddClip={() =>
              openAddClipWindow().catch((e) => setError(errorMessage(e)))
            }
            overImage={Boolean(topImage)}
          />
        )}
      </div>

      {(banner || info) && (
        <div className="pointer-events-none absolute inset-x-0 top-11 z-40 flex justify-center px-3">
          <div
            role={banner ? "alert" : "status"}
            className={`pointer-events-auto flex w-full max-w-[680px] items-start gap-2 rounded-panel border px-3 py-1.5 text-[11px] shadow-lg animate-rise ${
              banner
                ? "border-danger/40 bg-[color-mix(in_srgb,var(--color-panel)_92%,var(--color-danger))] text-danger"
                : "border-ok/40 bg-[color-mix(in_srgb,var(--color-panel)_92%,var(--color-ok))] text-ok"
            }`}
          >
            <span data-selectable className="min-w-0 flex-1">
              {banner ?? info}
            </span>
            {infoAction && (
              <button
                type="button"
                onClick={() => {
                  infoAction.run();
                  setNotice(null);
                }}
                className="shrink-0 underline underline-offset-2"
              >
                {infoAction.label}
              </button>
            )}
            {banner && (
              <button
                type="button"
                onClick={() => copyMessage(banner)}
                className="shrink-0 underline underline-offset-2"
              >
                Copy
              </button>
            )}
            <button
              type="button"
              onClick={() => {
                setError(null);
                setNotice(null);
                clearError();
              }}
              className="shrink-0 underline underline-offset-2"
            >
              Dismiss
            </button>
          </div>
        </div>
      )}

      {updater.state.kind === "available" && (
        <div
          role="status"
          className="flex shrink-0 items-center gap-2 border-b border-accent/30 bg-accent/10 px-3 py-1.5 text-[11px] text-accent-hi"
        >
          <span className="min-w-0 flex-1">
            Kept {updater.state.version} is available.
            {releaseHighlights.length > 0 && (
              <span className="block truncate text-[10px] text-accent-hi/80">
                {releaseHighlights.join(" · ")}
                {releaseHighlightCount > releaseHighlights.length
                  ? ` · +${releaseHighlightCount - releaseHighlights.length} more`
                  : ""}
              </span>
            )}
          </span>
          <button
            type="button"
            onClick={() => {
              updater.dismiss();
              openWhatsNewWindow().catch((e) => setError(errorMessage(e)));
            }}
            className="shrink-0 underline underline-offset-2"
          >
            What&apos;s new
          </button>
          <button
            type="button"
            onClick={() => void updater.install()}
            className="shrink-0 rounded bg-accent/25 px-2 py-0.5 font-medium text-accent-hi transition-colors hover:bg-accent/35"
          >
            Install
          </button>
          <button
            type="button"
            onClick={updater.dismiss}
            className="shrink-0 underline underline-offset-2"
          >
            Later
          </button>
        </div>
      )}

      {updater.state.kind === "downloading" && (
        <div
          role="status"
          className="flex shrink-0 items-center gap-2 border-b border-accent/30 bg-accent/10 px-3 py-1.5 text-[11px] text-accent-hi"
        >
          <span className="min-w-0 flex-1">
            Downloading Kept {updater.state.version}
            {updater.state.percent !== null ? `… ${updater.state.percent}%` : "…"}
          </span>
        </div>
      )}

      {updater.state.kind === "error" && (
        <div
          role="alert"
          className="flex shrink-0 items-center gap-2 border-b border-danger/30 bg-danger/10 px-3 py-1.5 text-[11px] text-danger"
        >
          <span className="min-w-0 flex-1">{updater.state.message}</span>
          <button
            type="button"
            onClick={updater.dismiss}
            className="shrink-0 underline underline-offset-2"
          >
            Dismiss
          </button>
        </div>
      )}

      {route === "settings" ? (
        <SettingsPanel
          settings={settings}
          stats={stats}
          error={null}
          notice={notice}
          appVersion={appVersion}
          updateState={updater.state}
          onCheckForUpdates={() => void updater.checkNow()}
          onRunSetup={() => void openWizardWindow().catch((e) => setError(errorMessage(e)))}
          onOpenChangelog={(version) => openLink(releaseUrl(version))}
          onOpenProject={() => openLink(projectUrl())}
          onChooseSound={(kind) => void chooseSound(kind)}
          onPatch={applyPatch}
          onDismissError={() => setError(null)}
          onError={setError}
          vaultStatus={vaultStatus}
          onVaultPrompt={(kind) => setVaultPrompt({ kind })}
          onLockVault={() => {
            void lockVault()
              .then(() => {
                setVaultStatus("locked");
                bump();
              })
              .catch((e) => setError(errorMessage(e)));
          }}
          onRevealDataDir={openDataDir}
          onClearHistory={(keepPinned) => void runClear(keepPinned)}
          onPrune={() => void runPrune()}
          pausedUntil={pause?.paused && !pause.indefinite ? pause.until : null}
          pausedIndefinitely={pause?.indefinite ?? false}
          onPause={pauseFor}
          onResume={resumeCapturing}
          now={now}
        />
      ) : (
        <main className="flex min-h-0 min-w-0 flex-1 flex-col">
          {view.kind !== "gifs" && view.kind !== "emoji" && (
            <>
              {picked.length > 1 && (
                <div className="flex shrink-0 flex-wrap items-center gap-1.5 border-b border-accent/30 bg-accent/10 px-3 py-1.5 text-[11px] text-accent-hi">
                  <span className="shrink-0 whitespace-nowrap font-medium">
                    {picked.length} selected
                  </span>
                  <button
                    type="button"
                    onClick={() => void bulkPin(true)}
                    className="shrink-0 whitespace-nowrap rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
                  >
                    Pin
                  </button>
                  <button
                    type="button"
                    onClick={() => void bulkPin(false)}
                    className="shrink-0 whitespace-nowrap rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
                  >
                    Unpin
                  </button>
                  <button
                    type="button"
                    onClick={() => setPrompt({ kind: "bulk-tag" })}
                    className="shrink-0 whitespace-nowrap rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
                  >
                    Tag…
                  </button>
                  <button
                    type="button"
                    onClick={() => setPrompt({ kind: "bulk-archive" })}
                    className="shrink-0 whitespace-nowrap rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
                  >
                    Archive…
                  </button>
                  <button
                    type="button"
                    onClick={() => setPrompt({ kind: "bulk-collect" })}
                    className="shrink-0 whitespace-nowrap rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
                  >
                    Collect…
                  </button>
                  <button
                    type="button"
                    onClick={() => void bulkStack()}
                    title="Queue the selected clips in Stacks"
                    className="shrink-0 whitespace-nowrap rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
                  >
                    Stack
                  </button>
                  <button
                    type="button"
                    onClick={() => void bulkExport()}
                    className="shrink-0 whitespace-nowrap rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
                  >
                    Save to…
                  </button>
                  {canExportMarkdown && (
                    <button
                      type="button"
                      onClick={() => void exportNotes(picked)}
                      title="Write the selected text clips as Markdown notes"
                      className="shrink-0 whitespace-nowrap rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
                    >
                      Markdown
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => void bulkDelete()}
                    className="shrink-0 whitespace-nowrap rounded border border-danger/50 bg-danger/15 px-1.5 py-0.5 text-[10px] text-danger transition-colors hover:bg-danger/25"
                  >
                    Delete
                  </button>
                  <span className="flex-1" />
                  <button
                    type="button"
                    onClick={clearSelection}
                    title="Clear the selection"
                    aria-label="Clear the selection"
                    className="shrink-0 rounded p-0.5 text-accent-hi transition-colors hover:bg-accent/20"
                  >
                    <IconClose className="size-3" />
                  </button>
                </div>
              )}

            </>
          )}

          <div className="flex min-h-0 flex-1">
            <Sidebar
              view={view}
              onSelect={(next) => {
                setView(next);
                setQuery(viewQuery(next));
                setSelectedIds([]);
              }}
              stats={stats}
              notesArchive={notesArchive}
              collections={collections}
              tags={tags}
              savedSearches={settings?.savedSearches ?? []}
              onCreateCollection={(name) => void addCollection(name)}
              onCreateArchive={(name) => void addArchive(name)}
              onDeleteCollection={(collection) => void removeCollection(collection)}
              onArchiveCollection={(collection, archived) =>
                void archiveCollection(collection, archived)
              }
              onRenameCollection={(collection, name) =>
                void renameExistingCollection(collection, name)
              }
              onRenameTag={(tag, name) => void renameExistingTag(tag, name)}
              onContextMenuCollection={openCollectionMenu}
              onContextMenuTag={openTagMenu}
              onContextMenuSearch={openSearchMenu}
              listLimit={settings?.sidebarListLimit ?? 6}
              onDropClips={(ids, collection) => void dropClipsOnCollection(ids, collection)}
              onDropClipsOnSecrets={(ids) => void markDroppedSecret(ids)}
              textExpanded={settings?.textExpanded ?? false}
              onToggleText={() => void applyPatch({ textExpanded: !(settings?.textExpanded ?? false) })}
              imagesExpanded={settings?.imagesExpanded ?? false}
              onToggleImages={() =>
                void applyPatch({ imagesExpanded: !(settings?.imagesExpanded ?? false) })
              }
              collapsedSections={settings?.sidebarCollapsed ?? []}
              onToggleSection={toggleSidebarSection}
              open={settings?.sidebarOpen ?? true}
              onToggleOpen={() => void applyPatch({ sidebarOpen: !(settings?.sidebarOpen ?? true) })}
              onPickColor={pickColor}
              onCaptureRegion={captureRegion}
              onCaptureWindow={captureWindow}
              onCaptureScreen={captureScreen}
              onCapturePrevious={capturePrevious}
              onCaptureScrolling={captureScrolling}
              onCaptureText={captureText}
              onCaptureQr={captureQr}
              onOpenRuler={startRuler}
              onRecord={openRecordToolbar}
              stackCount={stack.count}
              onOpenStack={openStack}
              captureMode={settings?.captureMode ?? "region"}
              onRememberCaptureMode={rememberCaptureMode}
              sectionOrder={settings?.sidebarSectionOrder ?? []}
              onSectionOrderChange={(order) => void applyPatch({ sidebarSectionOrder: order })}
            />

            <div className="flex min-w-0 flex-1 flex-col">
              {view.kind === "gifs" ? (
                <GifBrowser
                  favorites={settings?.gifFavorites ?? []}
                  hasApiKey={Boolean(settings?.giphyApiKey.trim())}
                  scale={settings?.gifScale ?? 1}
                  onScaleCommit={commitGifScale}
                  loop={settings?.gifLoop ?? true}
                  onLoopChange={commitGifLoop}
                  onFavoritesChange={changeGifFavorites}
                  onCopyClip={(id) => void copyClipById(id)}
                  onNotice={showNotice}
                  onError={showError}
                />
              ) : view.kind === "emoji" ? (
                <EmojiBrowser
                  favorites={settings?.emojiFavorites ?? []}
                  scale={settings?.emojiScale ?? 1}
                  onScaleCommit={commitEmojiScale}
                  onCopy={copyEmoji}
                  onContextMenu={openEmojiMenu}
                />
              ) : (
                <div className="flex min-h-0 flex-1">
                  <div className="flex min-h-0 min-w-0 flex-1 flex-col">
                    {/* Above the clips and inside their column, so this reads as part
                        of the list rather than as a banner over the whole window. */}
                    {showColorSchemeBar && (
                      <div className="flex shrink-0 flex-wrap items-center gap-1.5 border-b border-edge-soft bg-panel-2 px-3 py-1.5 text-[10px] text-ink-faint">
                        <span className="shrink-0 whitespace-nowrap tabular-nums">
                          {colorClips.length} colors in this archive
                        </span>
                        <span className="flex-1" />
                        <button
                          type="button"
                          onClick={copyColorScheme}
                          title="Copy every color in this archive as hex, one per line"
                          className="shrink-0 whitespace-nowrap rounded border border-edge bg-panel px-1.5 py-0.5 text-ink-dim transition-colors hover:border-accent-dim hover:text-ink"
                        >
                          Copy Color Scheme
                        </button>
                      </div>
                    )}

                    {viewMode === "grid" ? (
                      <ClipGrid
                        items={items}
                        selectedId={selectedId}
                        selectedIds={selectedIds}
                        loading={loading}
                        emptyMessage={emptyMessage}
                        emptyAction={emptyAction}
                        now={now}
                        scale={gridPercent / 100}
                        tagColors={tagColors}
                        onSelect={selectClip}
                        onActivate={(clip) => void activate(clip)}
                        onCopy={(clip) => void copySilently(clip)}
                        onAddToStack={(clip) => void addToStack([clip.id])}
                        onCopyText={(clip) => void copyTextFromImage(clip)}
                        onEditImage={canEditImages ? editPicture : null}
                        onContextMenu={openClipMenu}
                        onTogglePin={(clip) => void togglePin(clip)}
                        onDelete={(clip) => void removeClip(clip)}
                        onRunAction={runClipAction}
                        onPrefetch={prefetch}
                        onDragStart={startDrag}
                        showContent={archiveDisplay.cardContent}
                        showNotes={archiveDisplay.cardNotes}
                      />
                    ) : (
                      <ClipList
                        items={items}
                        selectedId={selectedId}
                        selectedIds={selectedIds}
                        loading={loading}
                        emptyMessage={emptyMessage}
                        emptyAction={emptyAction}
                        now={now}
                        tagColors={tagColors}
                        onSelect={selectClip}
                        onActivate={(clip) => void activate(clip)}
                        onCopy={(clip) => void copySilently(clip)}
                        onAddToStack={(clip) => void addToStack([clip.id])}
                        onEditImage={canEditImages ? editPicture : null}
                        onContextMenu={openClipMenu}
                        onTogglePin={(clip) => void togglePin(clip)}
                        onDelete={(clip) => void removeClip(clip)}
                        onRunAction={runClipAction}
                        onPrefetch={prefetch}
                        onDragStart={startDrag}
                        showContent={archiveDisplay.listContent}
                        showNotes={archiveDisplay.listNotes}
                      />
                    )}
                  </div>

                  {/* The pane is useful in both layouts: card view still benefits from
                      tags, collections and the full preview. */}
                  <ClipDetailPane
                    clip={selectedClip}
                    detail={detail}
                    loadingDetail={loadingDetail}
                    collections={collections}
                    listLimit={settings?.sidebarListLimit ?? 6}
                    now={now}
                    tagColors={tagColors}
                    open={detailOpen}
                    sectionOrder={settings?.detailSectionOrder ?? []}
                    onSectionOrderChange={(order) => void applyPatch({ detailSectionOrder: order })}
                    collapsedSections={settings?.detailCollapsed ?? []}
                    onToggleSection={toggleDetailSection}
                    onToggle={toggleDetail}
                    onCopy={(clip) => void activate(clip)}
                    onCopyText={(clip) => void copyTextFromImage(clip)}
                    onCopyColor={copySchemeColor}
                    onSavePalette={(colors) => void savePalette(colors)}
                    schemeColors={schemeColors}
                    schemeBusy={schemeBusy}
                    schemeError={schemeError}
                    onTogglePin={(clip) => void togglePin(clip)}
                    onDelete={(clip) => void removeClip(clip)}
                    onTagsCommit={(clip, next) => void commitTags(clip, next)}
                    onToggleSecret={(clip) => void toggleSecret(clip)}
                    onCollectionsChange={(clip, ids) => void commitCollections(clip, ids)}
                    onSaveAs={(clip) => {
                      const choices = saveChoices(clip);
                      if (clip.kind === "files") void saveFilesTo(clip);
                      else void saveClipTo(clip, choices[0]);
                    }}
                    onExportMarkdown={(clip) => void exportNotes([clip.id])}
                    onOpenUrl={openLink}
                    onOpenEmail={openEmailClient}
                    onOpenPath={openFile}
                    onRevealPath={showPath}
                    onCopyPath={(clip) => {
                      // Copies exactly what the row shows: a video's row is the still
                      // frame beside the MP4, which is what its path names.
                      if (clip.kind === "files") void copyFilePathsSilently(clip);
                      else void copyImagePathSilently(clip);
                    }}
                    archives={collections.filter((collection) => collection.archived)}
                    width={settings?.detailPaneWidth ?? 286}
                    onWidthChange={() => undefined}
                    onWidthCommit={(next) => void applyPatch({ detailPaneWidth: Math.round(next) })}
                    onArchiveChange={(clip, archiveId) => void commitArchive(clip, archiveId)}
                    onToggleGif={(clip) => void toggleClipGif(clip)}
                    onLoadPreview={(clip) => void loadLinkPreviewImage(clip)}
                    gifFavorite={(settings?.gifFavorites ?? []).some(
                      (favorite) => favorite.id === `clip:${selectedClip?.id}`,
                    )}
                    onNoteCommit={(clip, note) => void commitNote(clip, note)}
                    onTextCommit={(clip, text) => void commitText(clip, text)}
                  />
                </div>
              )}
            </div>
          </div>

          {vaultPrompt && (
        <VaultPrompt
          kind={vaultPrompt.kind}
          reason={vaultPrompt.reason}
          onSubmit={runVaultPrompt}
          onClose={() => setVaultPrompt(null)}
        />
      )}

      {previewClip && (
            <ClipPreviewOverlay
              key={previewClip.id}
              clip={previewClip}
              detail={detail?.id === previewClip.id ? detail : null}
              notice={notice}
              schemeColors={schemeColors}
              schemeBusy={schemeBusy}
              onCopyColor={copySchemeColor}
              onCopyValue={copyValue}
              onSavePalette={(colors) => void savePalette(colors)}
              onPickColor={(x, y) => addPickedColor(previewClip.id, x, y)}
              onClose={() => setPreviewId(null)}
              onNavigate={stepPreview}
              animateIn={!previewShownRef.current}
              onTextCommit={(clip, text) => void commitText(clip, text)}
              onEditImage={
                canEditImages && clipHasPreviewImage(previewClip)
                  ? () => editPicture(previewClip)
                  : null
              }
              onEditMedia={
                previewClip.video || previewClip.animated
                  ? () => void editMedia(previewClip)
                  : null
              }
              textScale={settings?.previewTextScale ?? 100}
              onTextScale={(next) => void applyPatch({ previewTextScale: next })}
            />
          )}
        </main>
      )}

      <StatusBar
        stats={stats}
        settings={settings}
        version={appVersion}
        checkingForUpdates={updater.state.kind === "checking"}
        onCheckForUpdates={() => void updater.checkNow()}
        shown={items.length}
        total={total}
        picked={picked.length}
        pausedUntil={pause?.paused && !pause.indefinite ? pause.until : null}
        pausedIndefinitely={pause?.indefinite ?? false}
        onResume={resumeCapturing}
        now={now}
        gifJob={gifJob}
        onCancelGif={cancelGif}
        convertJob={convertJob}
        onCancelConvert={cancelConvert}
      />

      {prompt && (
        <PromptDialog
          title={
            prompt.kind === "rename-tag"
              ? `Rename “${prompt.tag.name}”`
              : prompt.kind === "tag-color"
                ? `Color “${prompt.tag.name}”`
                : prompt.kind === "bulk-tag"
                  ? `Tag ${picked.length} clips`
                  : prompt.kind === "bulk-collect"
                    ? `File ${picked.length} clips`
                    : prompt.kind === "bulk-archive"
                      ? `Archive ${picked.length} clips`
                      : prompt.kind === "save-search"
                      ? "Save this search"
                      : prompt.kind === "new-collection"
                        ? "New collection"
                        : prompt.kind === "new-archive"
                          ? "New archive"
                          : prompt.kind === "rename-search"
                            ? `Rename “${prompt.search.name}”`
                            : "New collection"
          }
          description={
            prompt.kind === "rename-tag"
              ? "Renaming onto a tag that already exists merges the two."
              : prompt.kind === "tag-color"
                ? "The color is used for the tag's dot in the sidebar."
                : prompt.kind === "bulk-tag"
                  ? "The tag is added to every selected clip; existing tags are kept."
                  : prompt.kind === "bulk-collect"
                    ? "Pick a collection, or type a new name to create one."
                    : prompt.kind === "bulk-archive"
                      ? "Pick an archive, or type a new name to create one. Archived clips stay out of history until you browse the archive."
                      : prompt.kind === "new-collection"
                      ? "The collection is created and these clips are filed in it."
                      : prompt.kind === "new-archive"
                        ? "The archive is created and these clips are filed in it, out of the way of Clear history."
                        : prompt.kind === "save-search"
                      ? "Saved searches appear in the sidebar and re-run with one click."
                      : undefined
          }
          label={
            prompt.kind === "bulk-collect"
              ? "Collection"
              : prompt.kind === "bulk-archive"
                ? "Archive"
                : prompt.kind === "tag-color"
                  ? undefined
                  : "Name"
          }
          placeholder={
            prompt.kind === "new-collection"
              ? "Collection name"
              : prompt.kind === "new-archive"
                ? "Archive name"
                : undefined
          }
          initialValue={
            prompt.kind === "rename-tag"
              ? prompt.tag.name
              : prompt.kind === "tag-color"
                ? (prompt.tag.color ?? "#7c9cff")
                : prompt.kind === "rename-search"
                  ? prompt.search.name
                  : ""
          }
          kind={prompt.kind === "tag-color" ? "color" : "text"}
          confirmLabel={prompt.kind === "tag-color" ? "Apply" : "Save"}
          choices={
            prompt.kind === "tag-color"
              ? [{ label: "No color", value: "" }]
              : prompt.kind === "bulk-collect"
                ? collections
                    .filter((collection) => !collection.archived)
                    .map((collection) => ({
                      label: collection.name,
                      value: collection.name,
                    }))
                : prompt.kind === "bulk-archive"
                  ? collections
                      .filter((collection) => collection.archived)
                      .map((collection) => ({
                        label: collection.name,
                        value: collection.name,
                      }))
                  : undefined
          }
          onCancel={() => setPrompt(null)}
          onSubmit={(value) => {
            const current = prompt;
            setPrompt(null);
            if (current.kind === "rename-tag") void renameExistingTag(current.tag, value);
            else if (current.kind === "tag-color")
              void recolorTag(current.tag, value.trim() ? value : null);
            else if (current.kind === "bulk-tag") void bulkTag(value);
            else if (current.kind === "bulk-collect") void bulkCollectByName(value);
            else if (current.kind === "bulk-archive") void bulkArchiveByName(value);
            else if (current.kind === "new-collection")
              void collectIntoNew(newTargets, value, false);
            else if (current.kind === "new-archive")
              void collectIntoNew(newTargets, value, true);
            else if (current.kind === "save-search") void saveSearch(value);
            else if (current.kind === "rename-search") void renameSearch(current.search, value);
          }}
        />
      )}

      {pendingMarkdown && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-canvas/70 p-6 animate-fade-in"
          onMouseDown={() => setPendingMarkdown(null)}
        >
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="markdown-secret-title"
            onMouseDown={(event) => event.stopPropagation()}
            className="w-full max-w-[330px] rounded-panel border border-edge bg-panel p-4 shadow-xl animate-rise"
          >
            <h2 id="markdown-secret-title" className="text-[13px] font-semibold text-ink">
              {pendingMarkdown.secrets === 1
                ? "Write a likely secret to disk?"
                : `Write ${pendingMarkdown.secrets} likely secrets to disk?`}
            </h2>
            <p className="mt-1.5 text-[11px] leading-relaxed text-ink-dim">
              {pendingMarkdown.secrets === 1 ? "This clip is" : "These clips are"} flagged
              as a credential. A Markdown note is plain text, outside Kept's
              history, in {pendingMarkdown.dir}.
            </p>
            <div className="mt-3 flex justify-end gap-2">
              <button
                type="button"
                autoFocus
                onClick={() => setPendingMarkdown(null)}
                className="rounded border border-edge bg-panel-2 px-2.5 py-1 text-[11px] text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink"
              >
                Cancel
              </button>
              <button
                type="button"
                onClick={() => {
                  const job = pendingMarkdown;
                  setPendingMarkdown(null);
                  void writeMarkdown(job.ids, job.dir, job.hide);
                }}
                className="rounded border border-danger bg-danger px-2.5 py-1 text-[11px] text-white transition-colors hover:bg-danger/90"
              >
                Export anyway
              </button>
            </div>
          </div>
        </div>
      )}

      {updatedFrom !== null && appVersion && (
        <WhatsNewDialog
          version={appVersion}
          previous={updatedFrom}
          onOpenChangelog={() => {
            openLink(releaseUrl(appVersion));
            setUpdatedFrom(null);
          }}
          onDismiss={() => setUpdatedFrom(null)}
        />
      )}


      {menu && (
        <ContextMenu
          x={menu.x}
          y={menu.y}
          scale={textScale / 100}
          items={menu.items}
          onClose={closeMenu}
        />
      )}

      {dragging && (
        <div className="pointer-events-none absolute inset-0 z-50 flex items-center justify-center bg-canvas/80">
          <div className="rounded-panel border border-accent bg-panel px-6 py-4 text-center shadow-xl">
            <p className="text-[13px] font-medium text-ink">Drop to add to history</p>
            <p className="mt-1 text-[11px] text-ink-faint">
              Images, text files and file lists become clips.
            </p>
          </div>
        </div>
      )}
    </div>
    </VaultGateProvider>
  );
}

export default function App() {
  const kind = windowKind();
  if (kind === "record-bar") {
    return <RecordBar />;
  }
  if (kind === "record-area") {
    return <RecordArea />;
  }
  if (kind === "countdown") {
    return <CaptureCountdown />;
  }
  if (kind === "ruler") {
    return isMac ? <RulerOverlay /> : <Ruler />;
  }
  if (kind === "ruler-unlock") {
    return <RulerUnlock />;
  }
  if (kind === "wizard") {
    return <WizardWindow />;
  }
  if (kind === "media-editor") {
    return <MediaEditorWindow />;
  }
  if (kind === "sticky") {
    const rawId = new URLSearchParams(window.location.search).get("id");
    const parsedId = rawId === null ? Number.NaN : Number(rawId);
    const id = Number.isSafeInteger(parsedId) && parsedId > 0 ? parsedId : null;
    return <StickyClipWindow id={id} />;
  }
  return <MainApp />;
}
