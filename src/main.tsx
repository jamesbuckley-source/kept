import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { QuickPicker } from "./components/QuickPicker";
import { StickyClipWindow } from "./components/StickyClipWindow";
import { windowKind } from "./lib/windowKind";
import "./index.css";
import { installWindowDrag } from "./lib/windowDrag";

// Paint the theme background color synchronously before React mounts when the
// backend passed `?bg=<hex>`, so lightweight windows never flash white.
const bgParam = new URLSearchParams(window.location.search).get("bg");
if (bgParam && /^[0-9a-fA-F]{6}$/.test(bgParam)) {
  const hex = `#${bgParam}`;
  document.documentElement.style.backgroundColor = hex;
  document.body.style.backgroundColor = hex;
}

installWindowDrag();

// The `::` popup and sticky clip windows are small, self-contained surfaces with
// none of the history chrome, so they mount directly rather than paying for the
// main application's state.
const kind = windowKind();

function rootElement() {
  if (kind === "quick") return <QuickPicker />;
  if (kind === "sticky") {
    const rawId = new URLSearchParams(window.location.search).get("id");
    const parsedId = rawId === null ? Number.NaN : Number(rawId);
    const id = Number.isSafeInteger(parsedId) && parsedId > 0 ? parsedId : null;
    return <StickyClipWindow id={id} />;
  }
  return <App />;
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>{rootElement()}</React.StrictMode>,
);
