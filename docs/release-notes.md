## Themes, finished

1.3.1 turned the light/dark switch into a theme system. This release finishes the
two rows at the top of the window: they can be coloured on their own, a picture can
run behind them, every palette ships with one, and a theme you built can be saved
under a name of its own.

## The title bar and the toolbar have their own colours

The header and the search-and-tools row under it both painted the surface colour, so
a theme could not tell them apart. They are now two tokens of their own — **Title
bar** and **Toolbar** — in every palette and in **Customize**, so the header can sit
a shade deeper than the toolbar or match it exactly. A palette written before they
existed keeps painting both with the surface colour, so an older theme, or a theme
file shared from one, looks exactly as it did.

## A picture behind both rows

**Top background image** puts one PNG or JPEG behind the title bar and the toolbar,
cropped to fill, with each row painting its colour as a tint over it rather than
covering it. Kept stores its own copy — re-encoded into the media folder, longest
edge capped at 2560 pixels — so the file you picked can be moved or deleted
afterwards. A picture that cannot be found leaves the rows solid rather than
see-through over nothing, which is what a theme file from another machine gets when
its image is missing.

## Every palette ships with a backdrop

Choose any of the eight palettes and it arrives with a geometric picture drawn from
its own colours: rings and a diagonal band for **Dark**, a dotted field with
overlapping discs for **Light**, stars between two bands for **Midnight**, chevrons
for **Slate**, sun arcs for **Sandstone**, overlapping leaves for **Forest**,
pinstripes for **Mono**, and bold yellow rings for **High contrast**. They are built
into the application — not a download and not a packaging step — and land in the
media folder on start, so a release build, a dev run and a portable copy all have
them. Nothing changes about the look you already have until you pick a palette.

## Keep the theme you built

**Customize** now shows the picture the theme is wearing as a thumbnail, with
**Remove** beside it, so what the two rows are painted with is visible before it is
cleared.

**Save theme…** files the fourteen colours, the capture outline and the picture under
a name you type, and switches to it as a theme of its own, sitting in the row beside
the bundled ones. The picture is copied under that theme's name, so choosing a
different one later does not change what was saved. A name a bundled palette already
uses is kept clear of it — "Midnight" becomes a theme of its own beside the built-in
one rather than replacing it — and the same name twice makes two themes.

Every theme that is not bundled, saved or imported, carries a × on its chip. It
removes the theme and the copy of the picture it owns; removing the one in use leaves
you in Custom with the same colours. Themes are still one small file each under the
app data folder, so one can be shared by copying a single file.
