import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

import { createTextClip, deleteClip, errorMessage, getClip, setClipText } from "../lib/ipc";
import { isMac } from "../lib/platform";
import { IconCopy, IconPlus, IconTrash } from "./icons";
import { MarkdownToolbar } from "./MarkdownToolbar";

/** How long typing has to pause before the draft is written to the history. */
const AUTO_SAVE_DELAY_MS = 500;

type SaveStatus = "idle" | "saving" | "saved" | "seeded";

function initialClipId(): number | null {
  const raw = new URLSearchParams(window.location.search).get("id");
  if (!raw) return null;
  const parsed = Number(raw);
  return Number.isInteger(parsed) && parsed > 0 ? parsed : null;
}

/**
 * The body of the standalone "Add / Edit Clip Note" window.
 *
 * It saves as it goes: the first pause after typing becomes a clip, and later
 * pauses rewrite that same clip, so closing the window is never a way to lose a
 * draft. When opened with an existing clip id (from the Clip notes view), it loads
 * that note in edit mode so it can be edited further or deleted. "New" starts
 * another clip in the same window, and "Copy as new" branches: the clip already
 * written stays as it is and the next edit becomes a separate clip seeded with
 * the same text.
 *
 * A clip whose text already exists is never rewritten. Auto-save notices the
 * de-duplicated insert and stops, rather than editing a row the user did not
 * open here.
 */
export function AddClipForm() {
  const areaRef = useRef<HTMLTextAreaElement | null>(null);
  const [text, setText] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<SaveStatus>("idle");
  const [editingId, setEditingId] = useState<number | null>(initialClipId);
  const [loading, setLoading] = useState(editingId !== null);

  /** The clip this editing session writes to, once one has been created. */
  const savedId = useRef<number | null>(editingId);
  /** What that clip holds right now, so unchanged text costs no write. */
  const lastSaved = useRef("");
  /** Text a "Copy as new" branch starts from; a no-op until it is edited. */
  const seedText = useRef<string | null>(null);
  /** The newest keystroke, read by the save loop after every write. */
  const latest = useRef("");
  /** Serialises saves so an older write can never land after a newer one. */
  const queued = useRef<Promise<void>>(Promise.resolve());
  /** Set when the user deletes this draft so blur/timers cannot recreate it. */
  const deleting = useRef(false);
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  const loadExisting = useCallback(async (id: number | null) => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    deleting.current = false;
    seedText.current = null;
    setError(null);
    if (id === null) {
      savedId.current = null;
      lastSaved.current = "";
      latest.current = "";
      setEditingId(null);
      setText("");
      setStatus("idle");
      setLoading(false);
      areaRef.current?.focus();
      return;
    }
    setLoading(true);
    setEditingId(id);
    try {
      const detail = await getClip(id);
      const body = detail.text ?? detail.preview ?? "";
      savedId.current = id;
      lastSaved.current = body;
      latest.current = body;
      setText(body);
      setStatus("saved");
    } catch (e) {
      savedId.current = null;
      setEditingId(null);
      setError(errorMessage(e));
    } finally {
      setLoading(false);
      areaRef.current?.focus();
    }
  }, []);

  useEffect(() => {
    const startId = initialClipId();
    if (startId !== null) {
      void loadExisting(startId);
    }
  }, [loadExisting]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    listen<number | null>("add-clip:load", (event) => {
      if (!active) return;
      void loadExisting(event.payload ?? null);
    })
      .then((stop) => {
        if (active) unlisten = stop;
        else stop();
      })
      .catch(() => undefined);
    return () => {
      active = false;
      unlisten?.();
    };
  }, [loadExisting]);

  const writeDraft = useCallback(async () => {
    while (true) {
      if (deleting.current) return;
      const value = latest.current;
      if (!value.trim()) return;
      if (seedText.current !== null) {
        // The branch has not been edited yet: there is nothing distinct to save.
        if (value === seedText.current) return;
        seedText.current = null;
      }
      if (value === lastSaved.current) return;
      setStatus("saving");
      if (savedId.current === null) {
        const saved = await createTextClip(value);
        if (!saved.created) {
          // Same text as an existing clip. Rewriting it would silently edit a
          // row this window never opened, so the draft stops here.
          lastSaved.current = value;
          setStatus("idle");
          setError(
            "That text is already in your history, so no new clip was made. Keep typing to save a different clip.",
          );
          return;
        }
        savedId.current = saved.id;
      } else {
        await setClipText(savedId.current, value);
      }
      lastSaved.current = value;
      setStatus("saved");
    }
  }, []);

  /** Waits for any write already in flight, then saves the newest text. */
  const flush = useCallback(() => {
    const run = queued.current.then(writeDraft, writeDraft);
    queued.current = run.catch(() => undefined);
    return run;
  }, [writeDraft]);

  useEffect(() => {
    latest.current = text;
    if (deleting.current) return;
    if (!text.trim() || text === lastSaved.current) return;
    if (seedText.current !== null && text === seedText.current) return;
    const timer = setTimeout(() => {
      timerRef.current = null;
      flush().catch((e: unknown) => {
        setStatus("idle");
        setError(errorMessage(e));
      });
    }, AUTO_SAVE_DELAY_MS);
    timerRef.current = timer;
    return () => {
      clearTimeout(timer);
      if (timerRef.current === timer) timerRef.current = null;
    };
  }, [text, flush]);

  const startNew = async () => {
    try {
      await flush();
    } catch (e) {
      setError(errorMessage(e));
      return;
    }
    savedId.current = null;
    lastSaved.current = "";
    seedText.current = null;
    latest.current = "";
    setEditingId(null);
    setText("");
    setStatus("idle");
    setError(null);
    areaRef.current?.focus();
  };

  const copyAsNew = async () => {
    if (!latest.current.trim()) {
      setError("Type something first.");
      return;
    }
    try {
      await flush();
    } catch (e) {
      setError(errorMessage(e));
      return;
    }
    // The clip just written keeps its text. This session continues from the same
    // words; the first edit is what becomes the separate clip.
    seedText.current = latest.current;
    savedId.current = null;
    lastSaved.current = "";
    setEditingId(null);
    setStatus("seeded");
    setError(null);
    areaRef.current?.focus();
  };

  const finish = async () => {
    try {
      await flush();
      await getCurrentWindow().close();
    } catch (e) {
      setError(errorMessage(e));
    }
  };

  const remove = async () => {
    deleting.current = true;
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current);
      timerRef.current = null;
    }
    try {
      await queued.current;
      if (savedId.current !== null) {
        await deleteClip(savedId.current);
        savedId.current = null;
      }
      await getCurrentWindow().close();
    } catch (e) {
      deleting.current = false;
      setError(errorMessage(e));
    }
  };

  const statusText =
    status === "saving"
      ? "Saving…"
      : status === "saved"
        ? "Saved"
        : status === "seeded"
          ? "Copied as a new draft — the next edit saves a separate clip"
          : "Auto-saves as you type";

  const isEditMode = editingId !== null;

  return (
    <div className="flex h-full flex-col bg-panel">
      <header className="shrink-0 border-b border-edge px-3 py-2">
        <h1 className="text-[13px] font-semibold text-ink">
          {isEditMode ? "Edit Clip Note" : "Add Clip Note"}
        </h1>
        <p className="mt-0.5 text-[11px] text-ink-faint">
          When markdown detected, saves as markdown, plain text otherwise
        </p>
      </header>

      <MarkdownToolbar
        areaRef={areaRef}
        onChange={setText}
        className="shrink-0 border-b border-edge bg-panel-2/50 px-3 py-1.5"
      />

      <textarea
        ref={areaRef}
        autoFocus
        disabled={loading}
        value={text}
        onChange={(event) => {
          setText(event.target.value);
          setError(null);
        }}
        onBlur={() => {
          flush().catch((e: unknown) => {
            setStatus("idle");
            setError(errorMessage(e));
          });
        }}
        onKeyDown={(event) => {
          if ((event.ctrlKey || event.metaKey) && event.key === "Enter") {
            event.preventDefault();
            void finish();
          }
        }}
        spellCheck={false}
        placeholder="Write or paste the note…"
        aria-label="Clip text"
        className="min-h-0 flex-1 resize-none border-0 bg-transparent px-3 py-2 text-[12px] leading-relaxed text-ink placeholder:text-ink-faint focus:outline-none"
      />

      {error && (
        <p role="alert" className="shrink-0 border-t border-danger/30 bg-danger/10 px-3 py-1.5 text-[11px] text-danger">
          {error}
        </p>
      )}

      <footer className="@container flex shrink-0 flex-nowrap items-center gap-1.5 border-t border-edge px-3 py-2">
        <span className="min-w-0 flex-1 truncate text-[10px] text-ink-faint @max-[340px]:hidden">
          {statusText}
          <span className="ml-1.5">{isMac ? "⌘⏎ to finish" : "Ctrl+Enter to finish"}</span>
        </span>
        <span className="hidden flex-1 @max-[340px]:block" />
        <button
          type="button"
          onClick={() => void remove()}
          title="Delete note"
          aria-label="Delete note"
          disabled={!text.trim() && savedId.current === null}
          className="flex shrink-0 items-center justify-center rounded border border-edge bg-panel-2 p-1.5 text-ink-dim transition-colors hover:border-danger/40 hover:bg-danger/15 hover:text-danger disabled:opacity-50"
        >
          <IconTrash className="size-3.5" />
        </button>
        <button
          type="button"
          onClick={() => void startNew()}
          title="New note — keep this note and start another"
          aria-label="New note"
          className="flex shrink-0 items-center justify-center rounded border border-edge bg-panel-2 p-1.5 text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink"
        >
          <IconPlus className="size-3.5" />
        </button>
        <button
          type="button"
          onClick={() => void copyAsNew()}
          title="Copy as new — keep this clip and start a separate one from the same text"
          aria-label="Copy as new"
          disabled={!text.trim()}
          className="flex shrink-0 items-center justify-center rounded border border-edge bg-panel-2 p-1.5 text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink disabled:opacity-50"
        >
          <IconCopy className="size-3.5" />
        </button>
        <button
          type="button"
          onClick={() => void finish()}
          className="shrink-0 rounded border border-accent bg-accent px-2.5 py-1 text-[11px] font-medium text-white transition-colors hover:bg-accent/90"
        >
          Done
        </button>
      </footer>
    </div>
  );
}
