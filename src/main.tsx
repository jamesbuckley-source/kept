import React from "react";
import ReactDOM from "react-dom/client";
import App from "./App";
import { QuickPicker } from "./components/QuickPicker";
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

// The `::` popup is a small, self-contained surface with none of the history
// chrome, so it mounts directly rather than paying for the main application's
// state. Sticky clip windows use their own `sticky.html` entry.
const kind = windowKind();

function rootElement() {
  if (kind === "quick") return <QuickPicker />;
  return <App />;
}

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>{rootElement()}</React.StrictMode>,
);
