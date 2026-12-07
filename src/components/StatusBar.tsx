import { formatBytes, formatCount } from "../lib/format";
import type { ConvertProgress, Settings, Stats } from "../lib/types";
import { IconClock, IconPause, IconPlay } from "./icons";

interface StatusBarProps {
  stats: Stats | null;
  settings: Settings | null;
  /** Running app version; the button checks for a newer release. */
  version: string | null;
  /** True while an update check is in flight. */
  checkingForUpdates: boolean;
  onCheckForUpdates: () => void;
  shown: number;
  total: number;
  /** Clips picked for a bulk action. */
  picked: number;
  /** Unix-millisecond deadline of a timed pause. */
  pausedUntil: number | null;
  pausedIndefinitely: boolean;
  onResume: () => void;
  now: number;
  /** A GIF being made from a video, or null when nothing is converting. */
  gifJob: { id: number; percent: number } | null;
  /** Stops the conversion the bar is showing. */
  onCancelGif: () => void;
  /** A "Convert to…" run, or null when nothing is converting. */
  convertJob: ConvertProgress | null;
  /** Stops that run, between the items of a batch. */
  onCancelConvert: () => void;
}

/**
 * How far through a conversion the bar should be.
 *
 * An encoder reports its own percentage once it has started; before that — and for
 * the formats that finish in one step — it is the place in the batch.
 */
function conversionPercent(job: ConvertProgress): number {
  if (job.percent !== null) return Math.max(0, Math.min(100, job.percent));
  return Math.round((job.done / Math.max(1, job.total)) * 100);
}

export function StatusBar({
  stats,
  settings,
  version,
  checkingForUpdates,
  onCheckForUpdates,
  shown,
  total,
  picked,
  pausedUntil,
  pausedIndefinitely,
  onResume,
  now,
  gifJob,
  onCancelGif,
  convertJob,
  onCancelConvert,
}: StatusBarProps) {
  const truncated = total > shown;
  const remainingMinutes =
    pausedUntil !== null ? Math.max(1, Math.round((pausedUntil - now) / 60_000)) : 0;
  const paused = pausedIndefinitely || remainingMinutes > 0;

  return (
    <footer className="flex shrink-0 items-center gap-3 border-t border-edge bg-panel px-3 py-1.5 text-[10px] text-ink-faint">
      <span className="tabular-nums">
        {picked > 1
          ? `${picked} selected`
          : truncated
            ? `Showing ${shown} of ${formatCount(total, "clip")}`
            : formatCount(total, "clip")}
      </span>

      {stats && stats.pinned > 0 && <span className="tabular-nums">{stats.pinned} pinned</span>}

      {stats && stats.mediaBytes > 0 && (
        <span className="tabular-nums">{formatBytes(stats.mediaBytes)} of images</span>
      )}

      <span className="flex-1" />

      {gifJob && (
        <span className="flex items-center gap-1.5" role="status" aria-live="polite">
          <span className="text-ink-dim">Making a GIF…</span>
          <span
            role="progressbar"
            aria-label="GIF conversion progress"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={gifJob.percent}
            className="h-1.5 w-24 overflow-hidden rounded-full bg-panel-3"
          >
            <span
              className="block h-full rounded-full bg-accent transition-[width] duration-200"
              style={{ width: `${gifJob.percent}%` }}
            />
          </span>
          <span className="w-8 tabular-nums text-ink-faint">{gifJob.percent}%</span>
          <button
            type="button"
            onClick={onCancelGif}
            title="Stop making the GIF"
            className="rounded px-1 py-0.5 text-[10px] text-ink-faint transition-colors hover:bg-panel-3 hover:text-ink"
          >
            Cancel
          </button>
        </span>
      )}

      {convertJob && (
        <span className="flex items-center gap-1.5" role="status" aria-live="polite">
          <span className="text-ink-dim">
            {convertJob.total > 1
              ? `Converting ${convertJob.done}/${convertJob.total}…`
              : `Converting to ${convertJob.label}…`}
          </span>
          <span
            role="progressbar"
            aria-label="Conversion progress"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={conversionPercent(convertJob)}
            className="h-1.5 w-24 overflow-hidden rounded-full bg-panel-3"
          >
            <span
              className="block h-full rounded-full bg-accent transition-[width] duration-200"
              style={{ width: `${conversionPercent(convertJob)}%` }}
            />
          </span>
          <button
            type="button"
            onClick={onCancelConvert}
            title="Stop converting"
            className="rounded px-1 py-0.5 text-[10px] text-ink-faint transition-colors hover:bg-panel-3 hover:text-ink"
          >
            Cancel
          </button>
        </span>
      )}

      {paused && (
        <button
          type="button"
          onClick={onResume}
          title="Capture is paused — click to start recording again"
          className="flex items-center gap-1 rounded bg-warn/15 px-1.5 py-0.5 text-[10px] font-medium text-warn transition-colors hover:bg-warn/25"
        >
          {pausedIndefinitely ? (
            <IconPause className="size-3" />
          ) : (
            <IconClock className="size-3" />
          )}
          {pausedIndefinitely ? "Capture paused" : `Paused ${remainingMinutes}m`}
          <IconPlay className="size-3" />
        </button>
      )}

      <button
        type="button"
        onClick={onCheckForUpdates}
        disabled={checkingForUpdates}
        title="Check for updates"
        aria-label="Check for updates"
        className="rounded px-1.5 py-0.5 tabular-nums text-ink-faint transition-colors hover:bg-panel-3 hover:text-ink disabled:opacity-60"
      >
        {checkingForUpdates ? "Checking…" : version ? `v${version}` : "…"}
      </button>

      {settings && (
        <>
          <span className="text-edge">|</span>
          <span className="tabular-nums">{settings.hotkey}</span>
        </>
      )}
    </footer>
  );
}
