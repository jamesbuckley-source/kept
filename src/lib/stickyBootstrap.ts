import type { ClipDetail, Settings } from "./types";

/** Initial clip and settings injected by the KeptSticky host before any script runs. */
export interface StickyBootstrap {
  clip: ClipDetail | null;
  settings: Settings | null;
}

declare global {
  interface Window {
    __KEPT_STICKY_BOOTSTRAP__?: StickyBootstrap;
  }
}

export function stickyBootstrap(): StickyBootstrap | null {
  const value = window.__KEPT_STICKY_BOOTSTRAP__;
  if (!value || typeof value !== "object") return null;
  return {
    clip: value.clip ?? null,
    settings: value.settings ?? null,
  };
}
