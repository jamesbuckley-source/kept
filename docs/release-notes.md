## The sticky-note icon is in the sticky executable itself

The taskbar, Alt+Tab and Task Manager draw the icon of the *executable* (and of the app's Start-menu
shortcut), not the window's own icon, so KeptSticky now gives its copy of Kept the orange sticky-note
icon at every size and registers a **Kept Sticky** Start-menu shortcut that carries it. The copy is a
real file rather than a hard link to Kept, so the icon can be replaced without touching Kept itself,
and it is only rebuilt when Kept changes. Sticky windows no longer claim a custom app identity that
Windows cannot resolve, and Kept's own Start-menu shortcut now points at its real icon, so both show
proper taskbar buttons.

Windows keeps its own icon cache, so a sticky window that was already cached with the old icon can keep
showing it until the cache is rebuilt. Closing all sticky windows, restarting Explorer (or the shell),
or signing out and back in clears it.

## The colour picker's magnifier keeps up with the pointer

Dragging the colour picker's magnifier across the screen no longer lags behind the mouse. The
magnifier used to read the screen twice per frame while sharing its thread with the mouse hook, so
every pointer move waited on a screen read. The hook now has its own thread, the pointer is polled
every 2 ms, and each frame reads the screen once into reusable buffers — the pointer stays smooth and
the zoom trails by about one frame. Clicking still picks the exact pixel under the pointer.

## One sticky window per clip, and no white flash

Clicking **Make Sticky** twice quickly can no longer open a second sticky window or start a second
`KeptSticky` process: the request is serialised and joins the running process. The clip is handed to
the sticky window up front, so it paints immediately instead of waiting for a round-trip, and sticky
windows now stay hidden until their theme background and content are drawn — no white flash while a
clip loads. The unused default window inside `KeptSticky` is gone as well, so the process exits as
soon as its last sticky window is closed.

## A sticky-note icon for sticky windows

Sticky windows now show their own orange sticky-note icon in the taskbar and in Alt+Tab, instead of
the main Kept clipboard icon.

## Quick Note footer and header tweaks

The Clip Note header now says *"When markdown detected, saves as markdown, plain text otherwise"*,
the autosave hint steps out of the way when the footer is too narrow for one line of controls, and
**New** and **Copy as new** are now icon buttons with tooltips.

## Fix sticky clip loading error (`duplicate field 'filePaths'`)

Fixed a bug introduced in v1.7.0 where opening any clip as a sticky window in `KeptSticky` failed
with `could not load clip: invalid json: duplicate field 'filePaths'`.

## Sticky clips now run in their own `KeptSticky` process

All sticky clip windows now share a single isolated **`KeptSticky`** process separate from the main
Kept application. Opening more sticky clips reuses that one process, closing the last sticky window
exits it cleanly, and quitting Kept leaves your stickied notes right on screen until you close them.
When Kept starts back up, it automatically reconnects to the running `KeptSticky` process so new
stickies join the same process and live edits stay in sync.

## Create a QR code from any hyperlink clip

Right-click any link clip and choose **Create QR Code** to generate a crisp, scannable QR code PNG
and add it straight to your clip list. Kept selects the new clip and opens it in the right-hand
properties panel with the decoded link and the image's file path directly below it for one-click
copy/paste.

## Edit and delete clip notes from the note editor

Clicking a clip note in *Utilities → Clip notes* now opens it in the standalone **Edit Clip Note**
window so you can keep editing with the Markdown toolbar and auto-save. A new icon-only **Delete**
button in the bottom row removes the note and closes the window cleanly.

## Back to Top button in clip lists and grids

When scrolling past the first half-page of clips in either list or card view, a small circular
**Back to Top** button with an up arrow appears at the bottom-right of the clip viewport so you can
jump back to the top in one click.

## Pin a sticky clip on top, or let it go

A sticky clip's title bar now carries a pin. It starts filled, because a sticky opens on top of
everything else; click it and the window behaves like any other, so a note can sit behind the page you
are working in without being closed. Click it again to bring the note back to the front of the stack.

The pin belongs to the window rather than to the app: each sticky remembers its own state, and
changing *Settings → Window → Always on top* for the main window no longer drags the stickies along
with it.

## A video and GIF editor of its own

Video and animated GIF clips now open in an editor that runs as a separate process — **Edit video…**
or **Edit GIF…** in the right-click menu, and the same action as a hover button on the clip. Because it
is its own window and its own process, a long FFmpeg render, a heavy webview or a crash cannot take the
clipboard history down with it, and the main window stays usable while it works.

Trimming happens on a filmstrip timeline: drag the ends of the selection, or set the In and Out points
from the transport bar, which reports the output length as you go. Beyond trimming there is **Crop**
(free or a fixed aspect), 90° rotation, flips on either axis, speed from 0.5× to 2× and **Reverse**,
plus a resize width for the output.

The result can be MP4 (H.264), animated GIF, WebM (VP9), animated WebP or MOV. **Grab frame** files the
frame under the playhead as an image clip, **Save to Kept** adds a new clip or replaces the one being
edited, and **Save As…** writes it anywhere. FFmpeg is still the only external program Kept uses, and
*Settings → Screen Recording* installs it when it is missing.

## Convert a clip to another format

Any clip can now leave as a different kind of file, from the right-click menu. A text clip becomes a
**PDF**, a **Word** document, **Markdown**, an **HTML** page, plain text or RTF; an image becomes PNG,
JPEG, WebP, GIF, BMP, ICO, TIFF — or a one-page PDF; a video or animated GIF becomes **MP4**, **WebM**,
**MOV**, animated **WebP** or **GIF**, re-encoded by FFmpeg with its own progress in the status bar.

*Convert to file…* writes the result where you point the save dialog; *Convert to new clip…* files it
back into the history. A whole selection converts in one run, with a progress bar and a **Cancel**
button, and only the formats every picked clip supports are offered.

A conversion that would produce exactly what the clip already holds says so instead of adding a
duplicate — history stores screenshots as PNG, so *Convert to new clip → PNG* is a no-op it reports.
Video and animated GIF clips get the video containers instead, which re-encode the moving picture
rather than a poster frame.

What you copied keeps its shape: rich text taken from a browser arrives as real headings, lists, links,
code blocks and tables rather than flattening to plain lines, a transparent PNG converted to JPEG is
composited onto white, and an image becomes a square 256 px icon.

The documents need no extra programs: they are written in Rust, with the Noto Sans font embedded so a
PDF looks the same on a machine with no fonts installed.
