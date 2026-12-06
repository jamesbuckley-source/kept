## Pictures that arrive as files, and a path for every clip

A PNG copied in Explorer was a file clip, and file clips were the one kind that could not be
previewed. Now a copied picture behaves like a copied picture however it arrived, every clip that
lives in a file can hand that path over as text, and the Details pane shows where the clip actually
sits.

## A copied image file is a picture

Copy a `.png` or `.jpg` in Explorer and the card already had a thumbnail; what it did not have was
the rest of the image treatment. It now gets the same **Quick preview** on `Space`, sized to the
picture with the zoom controls, and the same **Edit in image editor** — in the right-click menu and
as the hover button on the card or row.

The editor opens the file where it sits rather than a copy, so what you save is the original you
copied. Only a single PNG or JPEG qualifies: a list of files has no one picture to show, and anything
else keeps the file-list glyph it always had.

## Copy the path, whatever the clip

**Copy file path** now sits on every clip that has a file behind it:

- a file clip copies its originals as text, one path per line when it holds more than one;
- an image clip copies the path of its stored PNG.

A video clip counts as an image here, so its path is the still frame Kept stored; the MP4 itself is
the video menu's **Copy video path**. Text lives only in the database, so it has no path and is not
offered one.

## The path is in the Details pane

Every clip that lives in a file lists its path in **Details**, beside the type, size and capture
details, with a button to copy it. A file clip with several originals shows the first with a
`(+N more)` count, and the copy button takes all of them, one per line.

## Maximum clips is the number you see

The **Maximum clips** retention setting used to cap what was stored while the history still asked
for a fixed page of 500. Setting it to 2,000 left you looking at 500. The history now asks for the
limit you set — or everything, when it is `0` — so the number in Settings is the number in the list.

Changing a retention setting also prunes straight away instead of waiting for the next start, and the
list refreshes itself when anything was removed.
