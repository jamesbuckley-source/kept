import { useEffect, useRef, useState } from "react";
import type { KeyboardEvent as ReactKeyboardEvent } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";

import type { CaptureMode } from "../lib/types";
import { CaptureDelayDialog, CaptureDelayMenuItem } from "./CaptureDelayMenu";
import { KeptMark } from "./KeptMark";
import {
  IconCheck,
  IconChevronDown,
  IconClose,
  IconEyedropper,
  IconFullScreenCapture,
  IconMaximize,
  IconMinimize,
  IconPreviousArea,
  IconQrCapture,
  IconRecord,
  IconRegionCapture,
  IconRestore,
  IconRuler,
  IconScrollCapture,
  IconSettings,
  IconStack,
  IconTextCapture,
  IconWindowCapture,
} from "./icons";

interface TitleBarProps {
  subtitle: string;
  settingsOpen: boolean;
  onToggleSettings: () => void;
  /** Show the eyedropper and capture group beside the settings button. */
  showCaptureIcons: boolean;
  onPickColor: () => void;
  /** Screenshot mode the header button offers and the menu remembers. */
  captureMode: CaptureMode;
  onRememberCaptureMode: (mode: CaptureMode) => void;
  onCaptureRegion: () => void;
  onCaptureWindow: () => void;
  onCaptureScreen: () => void;
  /** Hides the window and repeats the area the last capture covered. */
  onCapturePrevious: () => void;
  onCaptureScrolling: () => void;
  /** Hides the window, frames a region and keeps the text found inside it. */
  onCaptureText: () => void;
  /** Hides the window, frames a region and reads the QR code inside it. */
  onCaptureQr: () => void;
  /** Hides the window and opens the onscreen ruler. */
  onOpenRuler: () => void;
  /** Opens the recording toolbar, beside the capture group. */
  onRecord: () => void;
  /** How many items are queued in the paste stack; 0 hides the header button. */
  stackCount: number;
  /** Opens the paste stack in its own window. */
  onOpenStack: () => void;
  onHide: () => void;
  /**
   * True when a picture spans both top rows, so this row lets it show through
   * its colour instead of covering it.
   */
  overImage?: boolean;
}

/**
 * Frameless-window header with window controls.
 *
 * `data-drag-window` is what makes a decorations-free window movable (see
 * `lib/windowDrag`, which waits for a few pixels of travel first), and it applies
 * only to the element carrying it — so every non-interactive child gets the
 * attribute too. Otherwise dragging the title text or the subtitle would do nothing
 * because the pointer lands on a child element.
 */
export function TitleBar({
  subtitle,
  settingsOpen,
  onToggleSettings,
  showCaptureIcons,
  onPickColor,
  captureMode,
  onRememberCaptureMode,
  onCaptureRegion,
  onCaptureWindow,
  onCaptureScreen,
  onCapturePrevious,
  onCaptureScrolling,
  onCaptureText,
  onCaptureQr,
  onOpenRuler,
  onRecord,
  stackCount,
  onOpenStack,
  onHide,
  overImage = false,
}: TitleBarProps) {
  const [maximized, setMaximized] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  /** The "Capture Delay Settings" dialog, which outlives the menu that opens it. */
  const [delayOpen, setDelayOpen] = useState(false);
  const groupRef = useRef<HTMLDivElement>(null);
  const triggerRef = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);

  const captureModes = [
    { id: "region", label: "Capture a region", Icon: IconRegionCapture, run: onCaptureRegion },
    { id: "window", label: "Capture a window", Icon: IconWindowCapture, run: onCaptureWindow },
    {
      id: "screen",
      label: "Capture the whole screen",
      Icon: IconFullScreenCapture,
      run: onCaptureScreen,
    },
    {
      id: "scrolling",
      label: "Scroll and capture a window",
      Icon: IconScrollCapture,
      run: onCaptureScrolling,
    },
    {
      id: "text",
      label: "Capture text from a region",
      Icon: IconTextCapture,
      run: onCaptureText,
    },
    {
      id: "qr",
      label: "Capture a QR code from a region",
      Icon: IconQrCapture,
      run: onCaptureQr,
    },
  ] satisfies { id: CaptureMode; label: string; Icon: typeof IconRegionCapture; run: () => void }[];

  const activeMode = captureModes.find((mode) => mode.id === captureMode) ?? captureModes[0];

  // The popup has no backdrop, so an outside click and Escape both have to be
  // heard by the window. Escape returns focus to the trigger, which is where a
  // keyboard user left off.
  useEffect(() => {
    if (!menuOpen) return;

    const onPointerDown = (event: MouseEvent) => {
      if (!groupRef.current?.contains(event.target as Node)) setMenuOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      setMenuOpen(false);
      triggerRef.current?.focus();
    };
    const onResize = () => setMenuOpen(false);

    window.addEventListener("mousedown", onPointerDown);
    window.addEventListener("keydown", onKeyDown, true);
    window.addEventListener("resize", onResize);
    return () => {
      window.removeEventListener("mousedown", onPointerDown);
      window.removeEventListener("keydown", onKeyDown, true);
      window.removeEventListener("resize", onResize);
    };
  }, [menuOpen]);

  useEffect(() => {
    if (!menuOpen) return;
    const items = menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]');
    const current = menuRef.current?.querySelector<HTMLButtonElement>('[aria-current="true"]');
    (current ?? items?.[0])?.focus();
  }, [menuOpen]);

  // Hiding the group unmounts the menu; without this it would spring back open as
  // soon as the icons return.
  useEffect(() => {
    if (!showCaptureIcons) setMenuOpen(false);
  }, [showCaptureIcons]);

  const onMenuKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const items = Array.from(
      menuRef.current?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? [],
    );
    if (items.length === 0) return;
    event.preventDefault();
    const index = items.indexOf(document.activeElement as HTMLButtonElement);
    const step = event.key === "ArrowDown" ? 1 : -1;
    const next =
      index < 0 ? (step > 0 ? 0 : items.length - 1) : (index + step + items.length) % items.length;
    items[next].focus();
  };

  const chooseMode = (mode: (typeof captureModes)[number]) => {
    setMenuOpen(false);
    // Remember first, so a capture that hides the window records the choice.
    onRememberCaptureMode(mode.id);
    mode.run();
  };

  useEffect(() => {
    const appWindow = getCurrentWindow();
    let cancelled = false;

    const sync = () => {
      appWindow
        .isMaximized()
        .then((value) => {
          if (!cancelled) setMaximized(value);
        })
        .catch(() => undefined);
    };

    sync();
    // Dragging to the screen edge maximises too, so the icon has to follow the
    // real window state rather than only our own button clicks.
    const pending = appWindow.onResized(sync);
    return () => {
      cancelled = true;
      void pending.then((unlisten) => unlisten());
    };
  }, []);

  return (
    <header
      data-drag-window
      className={`flex shrink-0 items-center gap-2.5 border-b border-edge py-2 pl-3 pr-1.5 ${
        overImage
          ? "bg-[color-mix(in_srgb,var(--color-title-bar)_55%,transparent)]"
          : "bg-title-bar"
      }`}
    >
      <span data-drag-window className="flex shrink-0 items-center">
        <KeptMark className="h-[18px] w-auto text-ink" />
      </span>

      <h1 data-drag-window className="text-[12px] font-semibold tracking-wide text-ink">
        Kept
      </h1>

      <span
        data-drag-window
        className="min-w-0 flex-1 truncate text-[11px] text-ink-faint"
      >
        {subtitle}
      </span>

      {/* The group and both of its dividers leave together, so the header never
          shows a stray hairline when the icons are hidden. */}
      {showCaptureIcons && (
        <>
          <button
            type="button"
            onClick={onPickColor}
            title="Pick a color from the screen"
            aria-label="Pick a color from the screen"
            className="flex size-6 items-center justify-center rounded text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink"
          >
            <IconEyedropper className="size-3.5" />
          </button>

          <button
            type="button"
            onClick={onOpenRuler}
            title="Measure on screen"
            aria-label="Measure on screen"
            className="flex size-6 items-center justify-center rounded text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink"
          >
            <IconRuler className="size-3.5" />
          </button>

          <span className="h-4 w-px shrink-0 bg-edge" aria-hidden="true" />

          <div ref={groupRef} className="relative flex items-center" onKeyDown={onMenuKeyDown}>
            <button
              type="button"
              onClick={() => {
                setMenuOpen(false);
                activeMode.run();
              }}
              title={activeMode.label}
              aria-label={activeMode.label}
              className="flex size-6 items-center justify-center rounded text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink"
            >
              <activeMode.Icon className="size-3.5" />
            </button>

            <button
              ref={triggerRef}
              type="button"
              onClick={() => setMenuOpen((open) => !open)}
              title="Choose a capture type"
              aria-label="Choose a capture type"
              aria-haspopup="menu"
              aria-expanded={menuOpen}
              className="flex h-6 w-4 items-center justify-center rounded text-ink-faint transition-colors hover:bg-panel-3 hover:text-ink"
            >
              <IconChevronDown className="size-2.5" />
            </button>

            {menuOpen && (
              <div
                ref={menuRef}
                role="menu"
                aria-label="Capture types"
                className="absolute right-0 top-full z-50 mt-1 w-60 rounded border border-edge bg-panel py-1 shadow-xl animate-fade-in"
              >
                {captureModes.map((mode) => {
                  const ModeIcon = mode.Icon;
                  return (
                    <button
                      key={mode.id}
                      type="button"
                      role="menuitem"
                      aria-current={mode.id === activeMode.id ? "true" : undefined}
                      onClick={() => chooseMode(mode)}
                      className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[11px] leading-snug text-ink-dim transition-colors hover:bg-panel-2 hover:text-ink focus:outline-none focus-visible:bg-panel-2 focus-visible:text-ink"
                    >
                      <span className="flex size-3.5 shrink-0 items-center justify-center text-ink-faint">
                        <ModeIcon className="size-3.5" />
                      </span>
                      <span className="min-w-0 flex-1">{mode.label}</span>
                      {mode.id === activeMode.id && (
                        <IconCheck className="size-3 shrink-0 text-accent" />
                      )}
                    </button>
                  );
                })}
                <div className="my-1 h-px bg-edge" aria-hidden="true" />
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setMenuOpen(false);
                    onCapturePrevious();
                  }}
                  className="flex w-full items-center gap-2 px-3 py-1.5 text-left text-[11px] leading-snug text-ink-dim transition-colors hover:bg-panel-2 hover:text-ink focus:outline-none focus-visible:bg-panel-2 focus-visible:text-ink"
                >
                  <span className="flex size-3.5 shrink-0 items-center justify-center text-ink-faint">
                    <IconPreviousArea className="size-3.5" />
                  </span>
                  <span className="min-w-0 flex-1">Capture the previous area</span>
                </button>
                <div className="my-1 h-px bg-edge" aria-hidden="true" />
                <CaptureDelayMenuItem
                  onOpen={() => {
                    setMenuOpen(false);
                    setDelayOpen(true);
                  }}
                />
              </div>
            )}
          </div>

          <button
            type="button"
            onClick={onRecord}
            title="Record the screen"
            aria-label="Record the screen"
            className="flex size-6 items-center justify-center rounded text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink"
          >
            <IconRecord className="size-3.5" />
          </button>

          <span className="h-4 w-px shrink-0 bg-edge" aria-hidden="true" />
        </>
      )}

      {stackCount > 0 && (
        <button
          type="button"
          onClick={onOpenStack}
          title={`Stacks (${stackCount})`}
          aria-label={`Stacks, ${stackCount} queued`}
          className="relative flex size-6 items-center justify-center rounded text-accent transition-colors hover:bg-panel-3 hover:text-accent-hi"
        >
          <IconStack className="size-3.5" />
          <span className="absolute -right-1.5 -top-1 min-w-3 rounded-full bg-accent px-1 text-[9px] font-semibold leading-3 text-white">
            {stackCount > 99 ? "99+" : stackCount}
          </span>
        </button>
      )}

      <button
        type="button"
        onClick={onToggleSettings}
        title={settingsOpen ? "Back to history" : "Settings"}
        aria-label={settingsOpen ? "Back to history" : "Settings"}
        aria-pressed={settingsOpen}
        className={`flex size-6 items-center justify-center rounded transition-colors ${
          settingsOpen
            ? "bg-accent/20 text-accent-hi"
            : "text-ink-dim hover:bg-panel-3 hover:text-ink"
        }`}
      >
        <IconSettings className="size-3.5" />
      </button>

      <span className="mx-0.5 h-4 w-px shrink-0 bg-edge" aria-hidden="true" />

      <button
        type="button"
        onClick={() => void getCurrentWindow().minimize()}
        title="Minimize"
        aria-label="Minimize"
        className="flex size-6 items-center justify-center rounded text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink"
      >
        <IconMinimize className="size-3.5" />
      </button>

      <button
        type="button"
        onClick={() => void getCurrentWindow().toggleMaximize()}
        title={maximized ? "Restore" : "Maximize"}
        aria-label={maximized ? "Restore" : "Maximize"}
        className="flex size-6 items-center justify-center rounded text-ink-dim transition-colors hover:bg-panel-3 hover:text-ink"
      >
        {maximized ? (
          <IconRestore className="size-3.5" />
        ) : (
          <IconMaximize className="size-3.5" />
        )}
      </button>

      <button
        type="button"
        onClick={onHide}
        title="Close to tray (Esc)"
        aria-label="Close to tray"
        className="flex size-6 items-center justify-center rounded text-ink-dim transition-colors hover:bg-danger/20 hover:text-danger"
      >
        <IconClose className="size-3.5" />
      </button>

      {delayOpen && <CaptureDelayDialog onClose={() => setDelayOpen(false)} />}
    </header>
  );
}
