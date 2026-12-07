import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { PointerEvent as ReactPointerEvent } from "react";
import { listen } from "@tauri-apps/api/event";
import { save } from "@tauri-apps/plugin-dialog";
import {
  editorBootstrap,
  editorCancelRender,
  editorExportFile,
  editorGrabFrame,
  editorSaveToKept,
  errorMessage,
  type MediaCropRect,
  type MediaEditorBootstrap,
  type MediaEditSpec,
  type MediaOutputFormat,
} from "../lib/ipc";
import {
  IconClose,
  IconImage,
  IconLoop,
  IconPause,
  IconPlay,
  IconSave,
} from "./icons";

const FORMAT_META: Record<
  MediaOutputFormat,
  { label: string; filterName: string; ext: string }
> = {
  mp4: { label: "MP4 (H.264)", filterName: "MP4 video", ext: "mp4" },
  gif: { label: "Animated GIF", filterName: "GIF image", ext: "gif" },
  webm: { label: "WebM (VP9)", filterName: "WebM video", ext: "webm" },
  webp: { label: "Animated WebP", filterName: "WebP image", ext: "webp" },
  mov: { label: "MOV (QuickTime)", filterName: "MOV video", ext: "mov" },
};

const SPEEDS = [0.5, 1, 1.5, 2] as const;
const FPS_OPTIONS = [10, 15, 24, 30] as const;

type CropAspect = "free" | "16:9" | "4:3" | "1:1" | "9:16";
const ASPECT_RATIOS: Record<CropAspect, number | null> = {
  free: null,
  "16:9": 16 / 9,
  "4:3": 4 / 3,
  "1:1": 1,
  "9:16": 9 / 16,
};

interface EditState {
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

function formatTimecode(ms: number): string {
  const clamped = Math.max(0, Math.round(ms));
  const totalSecs = Math.floor(clamped / 1000);
  const mins = Math.floor(totalSecs / 60);
  const secs = totalSecs % 60;
  const tenths = Math.floor((clamped % 1000) / 100);
  return `${String(mins).padStart(2, "0")}:${String(secs).padStart(2, "0")}.${tenths}`;
}

type DragTarget =
  | { kind: "playhead" }
  | { kind: "start" }
  | { kind: "end" };

type CropDragMode =
  | "move"
  | "nw"
  | "ne"
  | "sw"
  | "se"
  | "n"
  | "s"
  | "e"
  | "w";

export function MediaEditorWindow() {
  const [boot, setBoot] = useState<MediaEditorBootstrap | null>(null);
  const [bootError, setBootError] = useState<string | null>(null);

  const [edit, setEdit] = useState<EditState>({
    startMs: 0,
    endMs: 0,
    crop: null,
    rotate: 0,
    flipH: false,
    flipV: false,
    speed: 1,
    reverse: false,
    mute: false,
    resizeWidth: 0,
    fps: 15,
    format: "mp4",
  });
  const [undoStack, setUndoStack] = useState<EditState[]>([]);
  const [redoStack, setRedoStack] = useState<EditState[]>([]);

  const [playing, setPlaying] = useState(false);
  const [loopRange, setLoopRange] = useState(true);
  const [currentMs, setCurrentMs] = useState(0);
  const [volume, setVolume] = useState(1);

  const [cropMode, setCropMode] = useState(false);
  const [cropAspect, setCropAspect] = useState<CropAspect>("free");
  const [stageSize, setStageSize] = useState({ width: 0, height: 0 });

  const [busyLabel, setBusyLabel] = useState<string | null>(null);
  const [progress, setProgress] = useState<number>(0);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saveMenuOpen, setSaveMenuOpen] = useState(false);

  const videoRef = useRef<HTMLVideoElement | null>(null);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const timelineRef = useRef<HTMLDivElement | null>(null);
  const dragRef = useRef<DragTarget | null>(null);
  const cropDragRef = useRef<{
    mode: CropDragMode;
    startX: number;
    startY: number;
    initial: MediaCropRect;
    boxW: number;
    boxH: number;
  } | null>(null);

  const durationMs = boot?.info?.durationMs ?? 0;
  const sourceWidth = boot?.info?.width ?? 0;
  const sourceHeight = boot?.info?.height ?? 0;
  const sourceFps = boot?.info?.fps ?? 30;
  const hasAudio = boot?.info?.hasAudio ?? false;

  // Apply Kept theme tokens as soon as bootstrap returns.
  useEffect(() => {
    let active = true;
    editorBootstrap()
      .then((data) => {
        if (!active) return;
        for (const [k, v] of data.themeVars) {
          document.documentElement.style.setProperty(k, v);
        }
        setBoot(data);
        if (data.info) {
          const dur = data.info.durationMs;
          setEdit({
            startMs: 0,
            endMs: dur,
            crop: null,
            rotate: 0,
            flipH: false,
            flipV: false,
            speed: 1,
            reverse: false,
            mute: false,
            resizeWidth: 0,
            fps: data.isGif ? Math.min(30, Math.max(10, Math.round(data.info.fps || 15))) : 15,
            format: data.isGif ? "gif" : "mp4",
          });
        }
      })
      .catch((e) => {
        if (active) setBootError(errorMessage(e));
      });
    return () => {
      active = false;
    };
  }, []);

  // Track the free space in the stage so the preview can be fitted to it.
  useEffect(() => {
    const stage = stageRef.current;
    if (!stage) return;
    const observer = new ResizeObserver(([entry]) => {
      const { width, height } = entry.contentRect;
      setStageSize({ width, height });
    });
    observer.observe(stage);
    return () => observer.disconnect();
  }, [boot]);

  // Listen for FFmpeg progress events from the editor backend.
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    listen<{ percent: number }>("editor:progress", (event) => {
      setProgress(event.payload.percent);
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
    };
  }, []);

  const commitEdit = useCallback((updater: (prev: EditState) => EditState) => {
    setEdit((prev) => {
      const next = updater(prev);
      if (next === prev) return prev;
      setUndoStack((stack) => [...stack.slice(-39), prev]);
      setRedoStack([]);
      return next;
    });
  }, []);

  const undo = useCallback(() => {
    setUndoStack((stack) => {
      if (stack.length === 0) return stack;
      const previous = stack[stack.length - 1];
      setEdit((current) => {
        setRedoStack((r) => [...r, current]);
        return previous;
      });
      return stack.slice(0, -1);
    });
  }, []);

  const redo = useCallback(() => {
    setRedoStack((stack) => {
      if (stack.length === 0) return stack;
      const next = stack[stack.length - 1];
      setEdit((current) => {
        setUndoStack((u) => [...u, current]);
        return next;
      });
      return stack.slice(0, -1);
    });
  }, []);

  const resetAll = useCallback(() => {
    if (!boot?.info) return;
    commitEdit((prev) => ({
      ...prev,
      startMs: 0,
      endMs: boot.info!.durationMs,
      crop: null,
      rotate: 0,
      flipH: false,
      flipV: false,
      speed: 1,
      reverse: false,
      mute: false,
      resizeWidth: 0,
    }));
    setCropMode(false);
    setNotice("Reset all edits.");
  }, [boot, commitEdit]);

  // Keep `<video>` playbackRate and mute synced with edit state.
  useEffect(() => {
    const video = videoRef.current;
    if (!video) return;
    video.playbackRate = edit.speed;
    video.muted = edit.mute || !hasAudio;
    video.volume = volume;
  }, [edit.speed, edit.mute, hasAudio, volume]);

  const seekTo = useCallback(
    (ms: number) => {
      const clamped = Math.max(0, Math.min(durationMs, ms));
      setCurrentMs(clamped);
      const video = videoRef.current;
      if (video && Number.isFinite(clamped)) {
        video.currentTime = clamped / 1000;
      }
    },
    [durationMs],
  );

  const togglePlay = useCallback(() => {
    const video = videoRef.current;
    if (!video) return;
    if (video.paused) {
      const startSec = edit.startMs / 1000;
      const endSec = (edit.endMs || durationMs) / 1000;
      if (video.currentTime < startSec || video.currentTime >= endSec - 0.04) {
        video.currentTime = startSec;
      }
      void video.play();
    } else {
      video.pause();
    }
  }, [edit.startMs, edit.endMs, durationMs]);

  const stepFrames = useCallback(
    (delta: number) => {
      const video = videoRef.current;
      if (video && !video.paused) video.pause();
      const frameMs = Math.max(16, Math.round(1000 / Math.max(1, sourceFps)));
      seekTo(currentMs + delta * frameMs);
    },
    [currentMs, seekTo, sourceFps],
  );

  // Keyboard shortcuts: Space (play/pause), Left/Right (step frame), [ / ] (set in/out), Ctrl+Z/Y.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      const tag = (event.target as HTMLElement | null)?.tagName;
      if (tag === "INPUT" || tag === "SELECT" || tag === "TEXTAREA") return;
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "z") {
        event.preventDefault();
        if (event.shiftKey) redo();
        else undo();
        return;
      }
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "y") {
        event.preventDefault();
        redo();
        return;
      }
      if (event.code === "Space") {
        event.preventDefault();
        togglePlay();
      } else if (event.key === "ArrowLeft") {
        event.preventDefault();
        stepFrames(event.shiftKey ? -10 : -1);
      } else if (event.key === "ArrowRight") {
        event.preventDefault();
        stepFrames(event.shiftKey ? 10 : 1);
      } else if (event.key === "[") {
        event.preventDefault();
        const nextStart = Math.min(currentMs, Math.max(0, edit.endMs - 100));
        commitEdit((p) => ({ ...p, startMs: Math.round(nextStart) }));
      } else if (event.key === "]") {
        event.preventDefault();
        const nextEnd = Math.max(currentMs, Math.min(durationMs, edit.startMs + 100));
        commitEdit((p) => ({ ...p, endMs: Math.round(nextEnd) }));
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [commitEdit, currentMs, durationMs, edit.endMs, edit.startMs, redo, stepFrames, togglePlay, undo]);

  // Enforce trimmed range during playback.
  const handleTimeUpdate = useCallback(() => {
    const video = videoRef.current;
    if (!video) return;
    const ms = video.currentTime * 1000;
    const end = edit.endMs > 0 ? edit.endMs : durationMs;
    if (end > 0 && ms >= end) {
      if (loopRange && !video.paused) {
        video.currentTime = edit.startMs / 1000;
        setCurrentMs(edit.startMs);
      } else {
        video.pause();
        video.currentTime = end / 1000;
        setCurrentMs(end);
      }
      return;
    }
    setCurrentMs(ms);
  }, [durationMs, edit.endMs, edit.startMs, loopRange]);

  // Timeline pointer dragging for playhead & start/end trim handles.
  const msFromPointer = useCallback(
    (clientX: number) => {
      const el = timelineRef.current;
      if (!el || durationMs <= 0) return 0;
      const rect = el.getBoundingClientRect();
      const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / Math.max(1, rect.width)));
      return Math.round(ratio * durationMs);
    },
    [durationMs],
  );

  const onTimelinePointerDown = (
    event: ReactPointerEvent<HTMLDivElement>,
    target: DragTarget,
  ) => {
    event.stopPropagation();
    event.currentTarget.setPointerCapture(event.pointerId);
    dragRef.current = target;
    const ms = msFromPointer(event.clientX);
    if (target.kind === "playhead") {
      seekTo(ms);
    } else if (target.kind === "start") {
      const clamped = Math.min(ms, Math.max(0, edit.endMs - 100));
      setEdit((p) => ({ ...p, startMs: clamped }));
      seekTo(clamped);
    } else if (target.kind === "end") {
      const clamped = Math.max(ms, Math.min(durationMs, edit.startMs + 100));
      setEdit((p) => ({ ...p, endMs: clamped }));
      seekTo(clamped);
    }
  };

  const onTimelinePointerMove = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag) return;
    const ms = msFromPointer(event.clientX);
    if (drag.kind === "playhead") {
      seekTo(ms);
    } else if (drag.kind === "start") {
      const clamped = Math.min(ms, Math.max(0, edit.endMs - 100));
      setEdit((p) => ({ ...p, startMs: clamped }));
      seekTo(clamped);
    } else if (drag.kind === "end") {
      const clamped = Math.max(ms, Math.min(durationMs, edit.startMs + 100));
      setEdit((p) => ({ ...p, endMs: clamped }));
      seekTo(clamped);
    }
  };

  const onTimelinePointerUp = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (dragRef.current) {
      dragRef.current = null;
      if (event.currentTarget.hasPointerCapture(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
    }
  };

  // Spatial crop toggling & dragging.
  const toggleCropMode = () => {
    if (!cropMode) {
      if (!edit.crop && sourceWidth > 0 && sourceHeight > 0) {
        const marginX = Math.round(sourceWidth * 0.1);
        const marginY = Math.round(sourceHeight * 0.1);
        commitEdit((p) => ({
          ...p,
          crop: {
            x: marginX,
            y: marginY,
            width: Math.max(16, sourceWidth - marginX * 2),
            height: Math.max(16, sourceHeight - marginY * 2),
          },
        }));
      }
      setCropMode(true);
    } else {
      setCropMode(false);
    }
  };

  const applyCropAspect = (aspect: CropAspect) => {
    setCropAspect(aspect);
    const ratio = ASPECT_RATIOS[aspect];
    if (!ratio || sourceWidth === 0 || sourceHeight === 0) return;
    commitEdit((p) => {
      const cur = p.crop ?? { x: 0, y: 0, width: sourceWidth, height: sourceHeight };
      let w = cur.width;
      let h = Math.round(w / ratio);
      if (h > sourceHeight) {
        h = sourceHeight;
        w = Math.round(h * ratio);
      }
      const x = Math.max(0, Math.min(sourceWidth - w, Math.round(cur.x + (cur.width - w) / 2)));
      const y = Math.max(0, Math.min(sourceHeight - h, Math.round(cur.y + (cur.height - h) / 2)));
      return { ...p, crop: { x, y, width: Math.max(16, w), height: Math.max(16, h) } };
    });
  };

  const startCropDrag = (event: ReactPointerEvent<HTMLDivElement>, mode: CropDragMode) => {
    if (!edit.crop || !videoRef.current) return;
    event.stopPropagation();
    event.currentTarget.setPointerCapture(event.pointerId);
    const rect = videoRef.current.getBoundingClientRect();
    cropDragRef.current = {
      mode,
      startX: event.clientX,
      startY: event.clientY,
      initial: { ...edit.crop },
      boxW: Math.max(1, rect.width),
      boxH: Math.max(1, rect.height),
    };
  };

  const moveCropDrag = (event: ReactPointerEvent<HTMLDivElement>) => {
    const drag = cropDragRef.current;
    if (!drag || sourceWidth === 0 || sourceHeight === 0) return;
    const dx = Math.round(((event.clientX - drag.startX) / drag.boxW) * sourceWidth);
    const dy = Math.round(((event.clientY - drag.startY) / drag.boxH) * sourceHeight);
    const init = drag.initial;
    const ratio = ASPECT_RATIOS[cropAspect];
    const minSize = 24;

    let { x, y, width, height } = init;
    if (drag.mode === "move") {
      x = Math.max(0, Math.min(sourceWidth - width, init.x + dx));
      y = Math.max(0, Math.min(sourceHeight - height, init.y + dy));
    } else {
      if (drag.mode.includes("w")) {
        const nextX = Math.max(0, Math.min(init.x + init.width - minSize, init.x + dx));
        width = init.width + (init.x - nextX);
        x = nextX;
      }
      if (drag.mode.includes("e")) {
        width = Math.max(minSize, Math.min(sourceWidth - init.x, init.width + dx));
      }
      if (drag.mode.includes("n")) {
        const nextY = Math.max(0, Math.min(init.y + init.height - minSize, init.y + dy));
        height = init.height + (init.y - nextY);
        y = nextY;
      }
      if (drag.mode.includes("s")) {
        height = Math.max(minSize, Math.min(sourceHeight - init.y, init.height + dy));
      }
      if (ratio) {
        height = Math.max(minSize, Math.round(width / ratio));
        if (y + height > sourceHeight) {
          height = sourceHeight - y;
          width = Math.max(minSize, Math.round(height * ratio));
        }
      }
    }
    setEdit((p) => ({ ...p, crop: { x, y, width, height } }));
  };

  const endCropDrag = (event: ReactPointerEvent<HTMLDivElement>) => {
    if (cropDragRef.current) {
      cropDragRef.current = null;
      if (event.currentTarget.hasPointerCapture(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
    }
  };

  const toEditSpec = useCallback(
    (overrideFormat?: MediaOutputFormat): MediaEditSpec => ({
      startMs: edit.startMs,
      endMs: edit.endMs,
      crop: edit.crop,
      rotate: edit.rotate,
      flipH: edit.flipH,
      flipV: edit.flipV,
      speed: edit.speed,
      reverse: edit.reverse,
      mute: edit.mute,
      resizeWidth: edit.resizeWidth,
      fps: edit.fps,
      format: overrideFormat ?? edit.format,
    }),
    [edit],
  );

  const handleSaveAs = async () => {
    const meta = FORMAT_META[edit.format];
    const baseName = (boot?.clipTitle ?? "edited")
      .replace(/[\\/:*?"<>|]/g, "_")
      .trim() || "edited";
    const defaultName = `${baseName}.${meta.ext}`;
    const defaultPath = boot?.lastSaveDir
      ? `${boot.lastSaveDir.replace(/[\\/]$/, "")}\\${defaultName}`
      : defaultName;

    try {
      const chosen = await save({
        title: `Save as ${meta.label}`,
        defaultPath,
        filters: [{ name: meta.filterName, extensions: [meta.ext] }],
      });
      if (typeof chosen !== "string") return;
      setError(null);
      setNotice(null);
      setProgress(0);
      setBusyLabel(`Exporting ${meta.label}…`);
      const written = await editorExportFile(chosen, toEditSpec());
      setNotice(`Saved to ${written}`);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusyLabel(null);
    }
  };

  const handleSaveToKept = async (mode: "new_clip" | "replace_clip") => {
    setSaveMenuOpen(false);
    const keptFormat: MediaOutputFormat = edit.format === "gif" ? "gif" : "mp4";
    try {
      setError(null);
      setNotice(null);
      setProgress(0);
      setBusyLabel(
        mode === "replace_clip" ? "Replacing clip in Kept…" : "Saving new clip to Kept…",
      );
      const message = await editorSaveToKept(mode, toEditSpec(keptFormat));
      setNotice(message);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusyLabel(null);
    }
  };

  const handleGrabFrame = async () => {
    try {
      setError(null);
      setNotice(null);
      setBusyLabel("Grabbing frame…");
      const message = await editorGrabFrame(
        Math.round(currentMs),
        edit.crop,
        edit.rotate,
        edit.flipH,
        edit.flipV,
      );
      setNotice(message);
    } catch (e) {
      setError(errorMessage(e));
    } finally {
      setBusyLabel(null);
    }
  };

  const trimmedMs = Math.max(0, (edit.endMs || durationMs) - edit.startMs);
  const outputDurationMs = Math.round(trimmedMs / Math.max(0.25, edit.speed));
  const startPct = durationMs > 0 ? (edit.startMs / durationMs) * 100 : 0;
  const endPct = durationMs > 0 ? ((edit.endMs || durationMs) / durationMs) * 100 : 100;
  const playheadPct = durationMs > 0 ? (currentMs / durationMs) * 100 : 0;

  const previewTransform = useMemo(() => {
    const parts: string[] = [];
    if (edit.rotate % 360 !== 0) parts.push(`rotate(${edit.rotate}deg)`);
    if (edit.flipH) parts.push("scaleX(-1)");
    if (edit.flipV) parts.push("scaleY(-1)");
    return parts.length > 0 ? parts.join(" ") : undefined;
  }, [edit.rotate, edit.flipH, edit.flipV]);

  // The stage shows the region the export keeps: the preview viewport takes the
  // crop's size and the video slides inside it. While the crop handles are open
  // the whole source stays visible so the rectangle can be dragged anywhere.
  const showCropPreview = !cropMode && edit.crop !== null;
  const shownCrop = showCropPreview ? edit.crop : null;
  const frame = {
    x: shownCrop?.x ?? 0,
    y: shownCrop?.y ?? 0,
    width: shownCrop?.width ?? sourceWidth,
    height: shownCrop?.height ?? sourceHeight,
  };
  // Rotation happens after the crop, so a quarter turn swaps the fitted frame.
  const rotated = edit.rotate % 180 !== 0;
  const frameOutWidth = rotated ? frame.height : frame.width;
  const frameOutHeight = rotated ? frame.width : frame.height;
  const stageWidth =
    stageSize.width > 0 ? stageSize.width : Math.max(1, window.innerWidth - 32);
  // Keep the old `max-h-[calc(100vh-310px)]` cap now that sizing is computed.
  const stageHeight =
    stageSize.height > 0
      ? Math.min(stageSize.height, Math.max(1, window.innerHeight - 310))
      : Math.max(1, window.innerHeight - 310);
  const previewScale =
    frameOutWidth > 0 && frameOutHeight > 0 && sourceWidth > 0 && sourceHeight > 0
      ? Math.min(stageWidth / frameOutWidth, stageHeight / frameOutHeight)
      : 0;

  const showFpsControl = edit.format === "gif" || edit.format === "webp";
  const showMuteControl =
    hasAudio && (edit.format === "mp4" || edit.format === "webm" || edit.format === "mov");

  if (bootError) {
    return (
      <div className="flex h-screen items-center justify-center bg-canvas p-6 text-ink">
        <div className="max-w-md rounded-panel border border-danger/40 bg-panel p-4 text-xs">
          <p className="font-medium text-danger">Could not open Media Editor</p>
          <p className="mt-1 text-ink-dim">{bootError}</p>
        </div>
      </div>
    );
  }

  if (!boot) {
    return (
      <div className="flex h-screen items-center justify-center bg-canvas text-xs text-ink-dim">
        Loading media editor…
      </div>
    );
  }

  if (!boot.ffmpegAvailable || boot.probeError || !boot.previewUrl) {
    return (
      <div className="flex h-screen items-center justify-center bg-canvas p-6 text-ink">
        <div className="max-w-md rounded-panel border border-edge bg-panel p-5 text-xs">
          <p className="text-sm font-medium text-ink">Media Editor unavailable</p>
          <p className="mt-2 leading-relaxed text-ink-dim">
            {boot.probeError ?? "FFmpeg is required to edit videos and animated GIFs."}
          </p>
        </div>
      </div>
    );
  }

  return (
    <div
      className="flex h-screen select-none flex-col bg-canvas text-ink"
      onClick={() => saveMenuOpen && setSaveMenuOpen(false)}
    >
      {/* Top toolbar */}
      <header className="flex shrink-0 items-center gap-2 border-b border-edge bg-title-bar px-3 py-2">
        <div className="min-w-0 flex-1">
          <div className="flex items-center gap-2">
            <span className="rounded bg-accent/20 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wider text-accent-hi">
              {boot.isGif ? "GIF" : "Video"}
            </span>
            <h1 className="truncate text-xs font-medium text-ink">{boot.clipTitle}</h1>
            <span className="text-[10px] text-ink-faint">
              {edit.crop
                ? `${sourceWidth}×${sourceHeight} → ${edit.crop.width}×${edit.crop.height}`
                : `${sourceWidth}×${sourceHeight}`}{" "}
              · {Math.round(sourceFps)} fps
            </span>
          </div>
        </div>

        <button
          type="button"
          onClick={undo}
          disabled={undoStack.length === 0 || Boolean(busyLabel)}
          title="Undo (Ctrl+Z)"
          className="rounded border border-edge bg-panel px-2 py-1 text-[11px] text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink disabled:opacity-40"
        >
          Undo
        </button>
        <button
          type="button"
          onClick={redo}
          disabled={redoStack.length === 0 || Boolean(busyLabel)}
          title="Redo (Ctrl+Y)"
          className="rounded border border-edge bg-panel px-2 py-1 text-[11px] text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink disabled:opacity-40"
        >
          Redo
        </button>
        <button
          type="button"
          onClick={resetAll}
          disabled={Boolean(busyLabel)}
          className="rounded border border-edge bg-panel px-2 py-1 text-[11px] text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink disabled:opacity-40"
        >
          Reset
        </button>

        <div className="mx-1 h-4 w-px bg-edge" />

        <button
          type="button"
          onClick={() => void handleGrabFrame()}
          disabled={Boolean(busyLabel)}
          title="Save the current frame as a new image clip in Kept"
          className="flex items-center gap-1 rounded border border-edge bg-panel px-2.5 py-1 text-[11px] text-ink-dim transition-colors hover:border-accent-dim hover:text-ink disabled:opacity-40"
        >
          <IconImage className="size-3.5" />
          Grab frame
        </button>

        <div className="relative">
          <button
            type="button"
            disabled={Boolean(busyLabel)}
            onClick={(e) => {
              e.stopPropagation();
              setSaveMenuOpen((o) => !o);
            }}
            className="flex items-center gap-1 rounded border border-edge bg-panel px-2.5 py-1 text-[11px] text-ink transition-colors hover:border-accent-dim hover:bg-panel-3 disabled:opacity-40"
          >
            Save to Kept ▾
          </button>
          {saveMenuOpen && (
            <div
              onClick={(e) => e.stopPropagation()}
              className="absolute right-0 top-full z-30 mt-1 w-48 rounded-panel border border-edge bg-panel py-1 shadow-xl"
            >
              <button
                type="button"
                onClick={() => void handleSaveToKept("new_clip")}
                className="flex w-full items-center justify-between px-3 py-1.5 text-left text-[11px] text-ink hover:bg-panel-3"
              >
                <span>Save as new clip</span>
                <span className="text-[10px] text-ink-faint">Keep original</span>
              </button>
              <button
                type="button"
                onClick={() => void handleSaveToKept("replace_clip")}
                className="flex w-full items-center justify-between px-3 py-1.5 text-left text-[11px] text-ink hover:bg-panel-3"
              >
                <span>Replace clip</span>
                <span className="text-[10px] text-ink-faint">Overwrite</span>
              </button>
            </div>
          )}
        </div>

        <button
          type="button"
          disabled={Boolean(busyLabel)}
          onClick={() => void handleSaveAs()}
          className="flex items-center gap-1 rounded border border-accent bg-accent px-3 py-1 text-[11px] font-medium text-white transition-opacity hover:opacity-90 disabled:opacity-40"
        >
          <IconSave className="size-3.5" />
          Save As…
        </button>
      </header>

      {/* Status / notice / error banner */}
      {(notice || error || busyLabel) && (
        <div
          className={`flex shrink-0 items-center gap-3 border-b px-3 py-1.5 text-[11px] ${
            error
              ? "border-danger/40 bg-danger/10 text-danger"
              : busyLabel
                ? "border-accent/40 bg-accent/10 text-accent-hi"
                : "border-ok/40 bg-ok/10 text-ok"
          }`}
        >
          <span className="min-w-0 flex-1 truncate">{error ?? busyLabel ?? notice}</span>
          {busyLabel && (
            <>
              <div className="h-1.5 w-40 overflow-hidden rounded-full bg-panel-3">
                <div
                  className="h-full bg-accent transition-all"
                  style={{ width: `${Math.max(4, progress)}%` }}
                />
              </div>
              <span className="w-8 text-right font-mono text-[10px]">{progress}%</span>
              <button
                type="button"
                onClick={() => void editorCancelRender()}
                className="rounded border border-edge bg-panel px-2 py-0.5 text-[10px] text-ink hover:bg-panel-3"
              >
                Cancel
              </button>
            </>
          )}
          {!busyLabel && (
            <button
              type="button"
              onClick={() => {
                setNotice(null);
                setError(null);
              }}
              aria-label="Dismiss"
              className="rounded p-0.5 opacity-70 hover:opacity-100"
            >
              <IconClose className="size-3" />
            </button>
          )}
        </div>
      )}

      {/* Center video stage */}
      <main
        ref={stageRef}
        className="relative flex min-h-0 flex-1 items-center justify-center overflow-hidden bg-black/85 p-4"
      >
        <div
          className="relative shrink-0 rounded bg-black transition-transform"
          style={{
            width: Math.max(1, frame.width * previewScale),
            height: Math.max(1, frame.height * previewScale),
            transform: cropMode ? undefined : previewTransform,
          }}
        >
          <div className="absolute inset-0 overflow-hidden rounded bg-black">
            <video
              ref={videoRef}
              src={boot.previewUrl}
              playsInline
              onPlay={() => setPlaying(true)}
              onPause={() => setPlaying(false)}
              onTimeUpdate={handleTimeUpdate}
              onClick={togglePlay}
              className="absolute max-w-none bg-black object-contain"
              style={{
                left: -frame.x * previewScale,
                top: -frame.y * previewScale,
                width: Math.max(1, sourceWidth * previewScale),
                height: Math.max(1, sourceHeight * previewScale),
              }}
            />
          </div>

          {/* Interactive spatial crop overlay */}
          {cropMode && edit.crop && sourceWidth > 0 && sourceHeight > 0 && (
            <div
              className="pointer-events-auto absolute inset-0"
              onPointerMove={moveCropDrag}
              onPointerUp={endCropDrag}
              onPointerCancel={endCropDrag}
            >
              <div
                onPointerDown={(e) => startCropDrag(e, "move")}
                style={{
                  left: `${(edit.crop.x / sourceWidth) * 100}%`,
                  top: `${(edit.crop.y / sourceHeight) * 100}%`,
                  width: `${(edit.crop.width / sourceWidth) * 100}%`,
                  height: `${(edit.crop.height / sourceHeight) * 100}%`,
                  boxShadow: "0 0 0 9999px rgba(0, 0, 0, 0.55)",
                }}
                className="absolute cursor-move border-2 border-accent"
              >
                <div className="pointer-events-none absolute -top-5 left-0 rounded bg-accent px-1.5 py-0.5 font-mono text-[10px] text-white">
                  {edit.crop.width}×{edit.crop.height}
                </div>
                {(["nw", "ne", "sw", "se", "n", "s", "e", "w"] as const).map((handle) => {
                  const posClass =
                    handle === "nw"
                      ? "-left-1.5 -top-1.5 cursor-nwse-resize"
                      : handle === "ne"
                        ? "-right-1.5 -top-1.5 cursor-nesw-resize"
                        : handle === "sw"
                          ? "-left-1.5 -bottom-1.5 cursor-nesw-resize"
                          : handle === "se"
                            ? "-right-1.5 -bottom-1.5 cursor-nwse-resize"
                            : handle === "n"
                              ? "left-1/2 -top-1.5 -translate-x-1/2 cursor-ns-resize"
                              : handle === "s"
                                ? "left-1/2 -bottom-1.5 -translate-x-1/2 cursor-ns-resize"
                                : handle === "w"
                                  ? "-left-1.5 top-1/2 -translate-y-1/2 cursor-ew-resize"
                                  : "-right-1.5 top-1/2 -translate-y-1/2 cursor-ew-resize";
                  return (
                    <div
                      key={handle}
                      onPointerDown={(e) => startCropDrag(e, handle)}
                      className={`absolute size-3 rounded-sm border border-white bg-accent ${posClass}`}
                    />
                  );
                })}
              </div>
            </div>
          )}
        </div>
      </main>

      {/* Transport + quick transform bar */}
      <section className="flex shrink-0 flex-wrap items-center gap-2 border-t border-edge bg-panel px-3 py-2 text-[11px]">
        <button
          type="button"
          onClick={togglePlay}
          title="Play / Pause (Space)"
          className="flex items-center gap-1 rounded border border-edge bg-panel-2 px-2.5 py-1 text-ink hover:bg-panel-3"
        >
          {playing ? <IconPause className="size-3.5" /> : <IconPlay className="size-3.5" />}
          {playing ? "Pause" : "Play"}
        </button>
        <button
          type="button"
          onClick={() => stepFrames(-1)}
          title="Previous frame (←)"
          className="rounded border border-edge bg-panel-2 px-2 py-1 text-ink-dim hover:bg-panel-3 hover:text-ink"
        >
          ◀|
        </button>
        <button
          type="button"
          onClick={() => stepFrames(1)}
          title="Next frame (→)"
          className="rounded border border-edge bg-panel-2 px-2 py-1 text-ink-dim hover:bg-panel-3 hover:text-ink"
        >
          |▶
        </button>
        <button
          type="button"
          onClick={() => setLoopRange((v) => !v)}
          title="Loop trimmed selection"
          className={`flex items-center gap-1 rounded border px-2 py-1 ${
            loopRange
              ? "border-accent/60 bg-accent/20 text-accent-hi"
              : "border-edge bg-panel-2 text-ink-dim hover:text-ink"
          }`}
        >
          <IconLoop className="size-3.5" />
          Loop
        </button>

        <span className="font-mono text-[11px] text-ink-dim">
          {formatTimecode(currentMs)} / {formatTimecode(durationMs)}
        </span>

        {hasAudio && (
          <div className="flex items-center gap-1.5 pl-1">
            <button
              type="button"
              onClick={() => commitEdit((p) => ({ ...p, mute: !p.mute }))}
              className="rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim hover:text-ink"
            >
              {edit.mute ? "Muted" : "Audio"}
            </button>
            {!edit.mute && (
              <input
                type="range"
                min={0}
                max={1}
                step={0.05}
                value={volume}
                onChange={(e) => setVolume(Number(e.target.value))}
                aria-label="Volume"
                className="w-16 accent-accent"
              />
            )}
          </div>
        )}

        <div className="flex-1" />

        {/* Spatial crop toggle + aspect presets */}
        <button
          type="button"
          onClick={toggleCropMode}
          className={`rounded border px-2 py-1 ${
            cropMode || edit.crop
              ? "border-accent/60 bg-accent/20 text-accent-hi"
              : "border-edge bg-panel-2 text-ink-dim hover:text-ink"
          }`}
        >
          {cropMode ? "Done Crop" : edit.crop ? "Crop ✓" : "Crop"}
        </button>
        {cropMode && (
          <div className="flex items-center gap-1">
            {(["free", "16:9", "4:3", "1:1", "9:16"] as const).map((aspect) => (
              <button
                key={aspect}
                type="button"
                onClick={() => applyCropAspect(aspect)}
                className={`rounded border px-1.5 py-0.5 text-[10px] ${
                  cropAspect === aspect
                    ? "border-accent bg-accent/20 text-accent-hi"
                    : "border-edge bg-panel-2 text-ink-dim hover:text-ink"
                }`}
              >
                {aspect}
              </button>
            ))}
            <button
              type="button"
              onClick={() => {
                commitEdit((p) => ({ ...p, crop: null }));
                setCropMode(false);
              }}
              className="rounded border border-edge bg-panel-2 px-1.5 py-0.5 text-[10px] text-ink-dim hover:text-danger"
            >
              Clear
            </button>
          </div>
        )}

        <div className="h-4 w-px bg-edge" />

        {/* Rotate & flip */}
        <button
          type="button"
          title="Rotate 90° counter-clockwise"
          onClick={() => commitEdit((p) => ({ ...p, rotate: (p.rotate + 270) % 360 }))}
          className="rounded border border-edge bg-panel-2 px-2 py-1 text-ink-dim hover:bg-panel-3 hover:text-ink"
        >
          ↺ 90°
        </button>
        <button
          type="button"
          title="Rotate 90° clockwise"
          onClick={() => commitEdit((p) => ({ ...p, rotate: (p.rotate + 90) % 360 }))}
          className="rounded border border-edge bg-panel-2 px-2 py-1 text-ink-dim hover:bg-panel-3 hover:text-ink"
        >
          ↻ 90°
        </button>
        <button
          type="button"
          title="Flip horizontally"
          onClick={() => commitEdit((p) => ({ ...p, flipH: !p.flipH }))}
          className={`rounded border px-2 py-1 ${
            edit.flipH
              ? "border-accent/60 bg-accent/20 text-accent-hi"
              : "border-edge bg-panel-2 text-ink-dim hover:text-ink"
          }`}
        >
          Flip H
        </button>
        <button
          type="button"
          title="Flip vertically"
          onClick={() => commitEdit((p) => ({ ...p, flipV: !p.flipV }))}
          className={`rounded border px-2 py-1 ${
            edit.flipV
              ? "border-accent/60 bg-accent/20 text-accent-hi"
              : "border-edge bg-panel-2 text-ink-dim hover:text-ink"
          }`}
        >
          Flip V
        </button>

        <div className="h-4 w-px bg-edge" />

        {/* Speed & Reverse */}
        <div className="flex items-center gap-1">
          <span className="text-[10px] text-ink-faint">Speed</span>
          {SPEEDS.map((spd) => (
            <button
              key={spd}
              type="button"
              onClick={() => commitEdit((p) => ({ ...p, speed: spd }))}
              className={`rounded border px-1.5 py-0.5 text-[10px] ${
                edit.speed === spd
                  ? "border-accent bg-accent/20 text-accent-hi"
                  : "border-edge bg-panel-2 text-ink-dim hover:text-ink"
              }`}
            >
              {spd}×
            </button>
          ))}
        </div>
        <button
          type="button"
          onClick={() => commitEdit((p) => ({ ...p, reverse: !p.reverse }))}
          title="Reverse playback on export"
          className={`rounded border px-2 py-1 ${
            edit.reverse
              ? "border-accent/60 bg-accent/20 text-accent-hi"
              : "border-edge bg-panel-2 text-ink-dim hover:text-ink"
          }`}
        >
          Reverse
        </button>
      </section>

      {/* Scrubbable filmstrip timeline with draggable Start/End handles */}
      <section className="shrink-0 border-t border-edge-soft bg-panel-2 px-4 py-3">
        <div className="mb-1.5 flex items-center justify-between text-[10px] text-ink-faint">
          <div className="flex items-center gap-3">
            <span>
              In: <strong className="font-mono text-ink">{formatTimecode(edit.startMs)}</strong>
            </span>
            <span>
              Out:{" "}
              <strong className="font-mono text-ink">
                {formatTimecode(edit.endMs || durationMs)}
              </strong>
            </span>
            <span>
              Output:{" "}
              <strong className="font-mono text-accent-hi">
                {formatTimecode(outputDurationMs)}
              </strong>
            </span>
          </div>
          <span>Drag handles to trim · [ / ] sets In / Out · ← / → steps frames</span>
        </div>

        <div
          ref={timelineRef}
          onPointerDown={(e) => onTimelinePointerDown(e, { kind: "playhead" })}
          onPointerMove={onTimelinePointerMove}
          onPointerUp={onTimelinePointerUp}
          onPointerCancel={onTimelinePointerUp}
          className="relative h-14 w-full cursor-pointer overflow-hidden rounded border border-edge bg-canvas"
        >
          {/* Filmstrip thumbnails */}
          <div className="pointer-events-none flex h-full w-full">
            {boot.filmstripUrls.length > 0 ? (
              boot.filmstripUrls.map((url) => (
                <img
                  key={url}
                  src={url}
                  alt=""
                  draggable={false}
                  className="h-full min-w-0 flex-1 object-cover opacity-85"
                />
              ))
            ) : (
              <div className="h-full w-full bg-panel-3/40" />
            )}
          </div>

          {/* Dimmed trimmed-out regions */}
          <div
            className="pointer-events-none absolute inset-y-0 left-0 bg-black/65"
            style={{ width: `${startPct}%` }}
          />
          <div
            className="pointer-events-none absolute inset-y-0 right-0 bg-black/65"
            style={{ width: `${Math.max(0, 100 - endPct)}%` }}
          />

          {/* Selected range border */}
          <div
            className="pointer-events-none absolute inset-y-0 border-y-2 border-accent"
            style={{ left: `${startPct}%`, width: `${Math.max(0, endPct - startPct)}%` }}
          />

          {/* Start handle */}
          <div
            role="slider"
            aria-label="Trim start"
            aria-valuemin={0}
            aria-valuemax={durationMs}
            aria-valuenow={edit.startMs}
            onPointerDown={(e) => onTimelinePointerDown(e, { kind: "start" })}
            onPointerMove={onTimelinePointerMove}
            onPointerUp={onTimelinePointerUp}
            style={{ left: `calc(${startPct}% - 6px)` }}
            className="absolute inset-y-0 z-20 flex w-3 cursor-ew-resize items-center justify-center rounded-l bg-accent text-[9px] font-bold text-white shadow"
          >
            ‹
          </div>

          {/* End handle */}
          <div
            role="slider"
            aria-label="Trim end"
            aria-valuemin={0}
            aria-valuemax={durationMs}
            aria-valuenow={edit.endMs}
            onPointerDown={(e) => onTimelinePointerDown(e, { kind: "end" })}
            onPointerMove={onTimelinePointerMove}
            onPointerUp={onTimelinePointerUp}
            style={{ left: `calc(${endPct}% - 6px)` }}
            className="absolute inset-y-0 z-20 flex w-3 cursor-ew-resize items-center justify-center rounded-r bg-accent text-[9px] font-bold text-white shadow"
          >
            ›
          </div>

          {/* Playhead */}
          <div
            className="pointer-events-none absolute inset-y-0 z-10 w-0.5 bg-white shadow"
            style={{ left: `${playheadPct}%` }}
          >
            <div className="absolute -left-1.5 -top-0.5 size-3.5 rounded-full border border-black/40 bg-white" />
          </div>
        </div>
      </section>

      {/* Export settings footer */}
      <footer className="flex shrink-0 flex-wrap items-center gap-4 border-t border-edge bg-panel px-4 py-2 text-[11px]">
        <label className="flex items-center gap-1.5">
          <span className="text-ink-faint">Format</span>
          <select
            value={edit.format}
            onChange={(e) =>
              commitEdit((p) => ({ ...p, format: e.target.value as MediaOutputFormat }))
            }
            className="rounded border border-edge bg-panel-2 px-2 py-1 text-[11px] text-ink focus:border-accent focus:outline-none"
          >
            {(Object.keys(FORMAT_META) as MediaOutputFormat[]).map((fmt) => (
              <option key={fmt} value={fmt}>
                {FORMAT_META[fmt].label}
              </option>
            ))}
          </select>
        </label>

        <label className="flex items-center gap-1.5">
          <span className="text-ink-faint">Resize width</span>
          <input
            type="number"
            min={0}
            max={3840}
            step={16}
            value={edit.resizeWidth || ""}
            placeholder={`${sourceWidth} (orig)`}
            onChange={(e) => {
              const val = Math.max(0, Math.min(3840, Number(e.target.value) || 0));
              commitEdit((p) => ({ ...p, resizeWidth: val }));
            }}
            className="w-24 rounded border border-edge bg-panel-2 px-2 py-1 font-mono text-[11px] text-ink focus:border-accent focus:outline-none"
          />
          <span className="text-[10px] text-ink-faint">px</span>
        </label>

        {showFpsControl && (
          <label className="flex items-center gap-1.5">
            <span className="text-ink-faint">FPS</span>
            <select
              value={edit.fps}
              onChange={(e) => commitEdit((p) => ({ ...p, fps: Number(e.target.value) }))}
              className="rounded border border-edge bg-panel-2 px-2 py-1 text-[11px] text-ink focus:border-accent focus:outline-none"
            >
              {FPS_OPTIONS.map((fps) => (
                <option key={fps} value={fps}>
                  {fps} fps
                </option>
              ))}
            </select>
          </label>
        )}

        {showMuteControl && (
          <label className="flex cursor-pointer items-center gap-1.5 text-ink-dim">
            <input
              type="checkbox"
              checked={edit.mute}
              onChange={(e) => commitEdit((p) => ({ ...p, mute: e.target.checked }))}
              className="accent-accent"
            />
            Strip audio
          </label>
        )}

        <span className="flex-1" />
        <span className="text-[10px] text-ink-faint">
          Isolated process · edits do not affect Kept until saved
        </span>
      </footer>
    </div>
  );
}
