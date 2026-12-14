import React from "react";
import ReactDOM from "react-dom/client";

import { StickyClipWindow } from "./components/StickyClipWindow";
import { stickyBootstrap } from "./lib/stickyBootstrap";
import { applyTheme } from "./lib/theme";
import { installWindowDrag } from "./lib/windowDrag";
import "./index.css";

const params = new URLSearchParams(window.location.search);

// Paint the theme background color synchronously before React mounts so the
// window never flashes white before its first frame.
const bgParam = params.get("bg");
if (bgParam && /^[0-9a-fA-F]{6}$/.test(bgParam)) {
  const hex = `#${bgParam}`;
  document.documentElement.style.backgroundColor = hex;
  document.body.style.backgroundColor = hex;
}

const bootstrap = stickyBootstrap();
if (bootstrap?.settings) {
  // Applied before the first render so the sticky opens in the saved theme
  // without waiting for an IPC round-trip.
  applyTheme(bootstrap.settings.theme);
  document.documentElement.style.setProperty(
    "--ui-scale",
    String(bootstrap.settings.textScale / 100),
  );
}

installWindowDrag();

const rawId = params.get("id");
const parsedId = rawId === null ? Number.NaN : Number(rawId);
const id = Number.isSafeInteger(parsedId) && parsedId > 0 ? parsedId : null;

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <StickyClipWindow id={id} bootstrap={bootstrap} />
  </React.StrictMode>,
);
