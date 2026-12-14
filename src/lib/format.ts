/** Presentation helpers shared by the list, detail pane and settings. */

import { mediaUrl } from "./ipc";
import type { ClipKind, ClipSummary } from "./types";

export function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

/** "just now" / "12m ago" / "3h ago" / "5d ago" / a date beyond a week. */
export function formatRelative(timestampMs: number, now = Date.now()): string {
  const seconds = Math.max(0, Math.round((now - timestampMs) / 1000));
  if (seconds < 45) return "just now";
  if (seconds < 3_600) return `${Math.round(seconds / 60)}m ago`;
  if (seconds < 86_400) return `${Math.round(seconds / 3_600)}h ago`;
  if (seconds < 7 * 86_400) return `${Math.round(seconds / 86_400)}d ago`;
  return new Date(timestampMs).toLocaleDateString();
}

export function formatCount(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

export const KIND_LABEL: Record<ClipKind, string> = {
  text: "Text",
  image: "Image",
  files: "Files",
};

const CONTENT_LABEL: Record<string, string> = {
  color: "Color",
  url: "Link",
  email: "Email",
  path: "Path",
  json: "JSON",
  markdown: "Markdown",
};

/** Badge text for a clip: its recognised payload shape, or its kind. */
export function clipLabel(clip: ClipSummary): string {
  if (clip.color) return CONTENT_LABEL.color;
  if (clip.kind === "text" && clip.secretLevel) return "Secret";
  if (clip.video) return "Video";
  if (clip.animated) return "GIF";
  if (clip.contentKind) return CONTENT_LABEL[clip.contentKind] ?? KIND_LABEL[clip.kind];
  return KIND_LABEL[clip.kind];
}

/**
 * The name a clip is listed under.
 *
 * An image clip is known by its shape — "1920 × 1080 image" — because there is
 * nothing else to call it. A screen recording is kept as an image clip with its MP4
 * beside the poster frame, so its dimensions alone would read like a screenshot;
 * it says what it is instead.
 */
export function clipName(clip: ClipSummary): string {
  const dimensions = clip.width && clip.height ? `${clip.width} × ${clip.height}` : null;
  if (clip.sourceApp === "Screen recording") {
    return dimensions ? `${dimensions} - Screen Recording` : "Screen Recording";
  }
  if (!dimensions) return "Image";
  return `${dimensions} image`;
}

/** "0:07" or "1:02:03", for a video's playing time in milliseconds. */
export function formatDuration(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000));
  const hours = Math.floor(total / 3600);
  const minutes = Math.floor((total % 3600) / 60);
  const seconds = total % 60;
  const pad = (value: number) => String(value).padStart(2, "0");
  return hours > 0 ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${minutes}:${pad(seconds)}`;
}

/**
 * Colour tone for a clip's type badge, mirroring the clipboard demo's palette.
 * Secrets keep their own tone; the Reveal affordance marks them.
 */
export function clipBadgeTone(clip: ClipSummary): string {
  if (clip.color) return "color";
  if (clip.kind === "text" && clip.secretLevel) return "secret";
  if (clip.video || clip.animated) return "image";
  if (clip.contentKind) return clip.contentKind;
  return clip.kind;
}

export function clipBadgeClass(clip: ClipSummary): string {
  return `clip-badge clip-badge-${clipBadgeTone(clip)}`;
}

/**
 * Image URL for a clip preview. A recovered GIF or video is shown instead of the
 * still frame, so it looks like what it is inside the app as well as on paste.
 */
export function clipImageUrl(clip: ClipSummary): string | null {
  // Encrypted media with the vault locked has no URL to offer: the file is
  // ciphertext, so asking for it would only produce a broken frame.
  if (clip.mediaLocked) return null;
  if (clip.video) return mediaUrl(`${clip.id}.mp4`);
  if (clip.animated) return mediaUrl(`${clip.id}.gif`);
  return clip.thumbFile ? mediaUrl(clip.thumbFile) : null;
}

/** Full-size counterpart of {@link clipImageUrl}, for the preview pane. */
export function clipFullImageUrl(clip: ClipSummary): string | null {
  if (clip.mediaLocked) return null;
  if (clip.video) return mediaUrl(`${clip.id}.mp4`);
  if (clip.animated) return mediaUrl(`${clip.id}.gif`);
  return clip.imageFile ? mediaUrl(clip.imageFile) : null;
}

/** The recovered moving asset, for the player/animator to draw. */
export function clipMotionUrl(clip: ClipSummary): string | null {
  if (clip.mediaLocked) return null;
  if (clip.video) return mediaUrl(`${clip.id}.mp4`);
  if (clip.animated) return mediaUrl(`${clip.id}.gif`);
  return null;
}

/** Extensions the backend can decode, so a file clip holding one can be previewed. */
const PREVIEWABLE_IMAGE = /\.(png|jpe?g|jfif)$/i;

/**
 * The picture a file clip holds, when the file it was copied from is one.
 *
 * A copied image file keeps its own file on disk and only its thumbnail in the
 * media folder, so the card and the preview draw that thumbnail. A list of files
 * has no single picture to show.
 */
export function clipFileImageUrl(clip: ClipSummary): string | null {
  if (clip.kind !== "files" || clip.filePaths.length !== 1) return null;
  if (!PREVIEWABLE_IMAGE.test(clip.filePaths[0])) return null;
  return clip.thumbFile ? mediaUrl(clip.thumbFile) : null;
}

/** The picture a clip shows in a preview: its own image, or a file clip's file. */
export function clipPreviewImageUrl(clip: ClipSummary): string | null {
  return clip.kind === "files" ? clipFileImageUrl(clip) : clipFullImageUrl(clip);
}

/** True when a clip has a picture worth opening the quick preview for. */
export function clipHasPreviewImage(clip: ClipSummary): boolean {
  return clip.kind === "files" ? clipFileImageUrl(clip) !== null : clipFullImageUrl(clip) !== null;
}

/** True when a clip can open in the quick preview: text and image clips, plus a file clip holding a picture. */
export function clipCanQuickPreview(clip: ClipSummary): boolean {
  return clip.kind !== "files" || clipFileImageUrl(clip) !== null;
}

/** True when the quick preview draws the picture panel: image clips, plus a file clip holding a picture. */
export function clipShowsPicture(clip: ClipSummary): boolean {
  return clip.kind === "image" || clipFileImageUrl(clip) !== null;
}

/** Rows in the list can be dragged out; images and files carry their real paths. */
export function fileUri(path: string): string {
  return `file:///${path.replace(/\\/g, "/")}`;
}

/** One-line description of a clip's shape, shown under the preview. */
export function describeClip(clip: ClipSummary): string {
  switch (clip.kind) {
    case "text":
      return `${formatCount(clip.charCount, "character")} · ${formatBytes(clip.byteSize)}`;
    case "image": {
      const dimensions =
        clip.width && clip.height ? `${clip.width} × ${clip.height}` : "image";
      return `${dimensions} · ${formatBytes(clip.byteSize)}`;
    }
    case "files":
      return `${formatCount(clip.fileCount, "file")} · ${formatBytes(clip.byteSize)}`;
  }
}

/** Strips the directory from a Windows or POSIX path. */
export function leafName(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

/** Truncates from the middle so both ends of a long path stay readable. */
export function shortenMiddle(value: string, maxLength = 64): string {
  if (value.length <= maxLength) return value;
  const half = Math.floor((maxLength - 1) / 2);
  return `${value.slice(0, half)}…${value.slice(value.length - half)}`;
}
