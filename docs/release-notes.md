## Sticky notes get their own icon and their own taskbar button

Sticky windows now look like sticky notes everywhere Windows lists them: the taskbar, Alt+Tab and Task
Manager show an orange sticky-note icon, and the taskbar gives stickies their own **Kept Sticky** button
instead of merging them into Kept's.

That needed more than a window icon. The taskbar draws an app's icon from its executable and its
Start-menu shortcut, so **`KeptSticky`** now carries the sticky-note icon in the executable itself and
registers a matching Start-menu shortcut; the copy is only rebuilt when Kept itself changes, so opening
a sticky stays instant.

Windows keeps its own icon cache, so a sticky that was already open with the old icon can keep showing
it until the cache refreshes — closing all sticky windows, restarting Explorer (or your shell), or
signing out and back in settles it.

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
windows stay hidden until their theme background and content are drawn — no white flash while a clip
loads. The unused default window inside `KeptSticky` is gone as well, so the process exits as soon as
its last sticky window is closed.

## Quick Note footer and header tweaks

The Clip Note header now says *"When markdown detected, saves as markdown, plain text otherwise"*,
the autosave hint steps out of the way when the footer is too narrow for one line of controls, and
**New** and **Copy as new** are now icon buttons with tooltips.
