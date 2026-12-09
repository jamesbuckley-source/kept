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
