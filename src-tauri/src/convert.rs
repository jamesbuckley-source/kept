//! "Convert to…": re-writes a clip's payload as another format.
//!
//! A conversion is a copy, never a replacement: the clip keeps its own payload
//! and the converted file lands wherever the user pointed the save dialog, or
//! comes back as a brand new clip.
//!
//! Documents go through one pipeline: the clipboard's rich HTML (when there is
//! any) becomes Markdown, the Markdown becomes a small block model, and each
//! writer — PDF, Word, HTML, plain text, RTF — renders that model. One parse
//! means every format keeps the same headings, lists, links and code.
//!
//! Everything here is pure Rust, so the installer stays a single exe: no Pandoc,
//! no LibreOffice, no LaTeX to find on the machine.

use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use image::{DynamicImage, ExtendedColorType, ImageEncoder};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::models::ClipKind;

/// The bundled faces. Noto Sans is under the SIL Open Font License, which allows
/// redistribution inside a GPL program; the licence travels beside the files.
const FONT_REGULAR: &[u8] = include_bytes!("../assets/fonts/NotoSans-Regular.ttf");
const FONT_BOLD: &[u8] = include_bytes!("../assets/fonts/NotoSans-Bold.ttf");
const FONT_ITALIC: &[u8] = include_bytes!("../assets/fonts/NotoSans-Italic.ttf");
const FONT_BOLD_ITALIC: &[u8] = include_bytes!("../assets/fonts/NotoSans-BoldItalic.ttf");
const FONT_MONO: &[u8] = include_bytes!("../assets/fonts/NotoSansMono-Regular.ttf");

/// Extensions the text pipeline understands when a file clip is converted.
const TEXT_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "json", "csv", "xml", "log", "html", "htm", "rtf", "yaml", "yml",
    "toml", "ini",
];

/// Extensions the image pipeline understands when a file clip is converted.
const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico", "tif", "tiff"];

/// One conversion target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConvertFormat {
    // Documents.
    Pdf,
    Docx,
    Markdown,
    Html,
    Text,
    Rtf,
    // Images.
    Png,
    Jpeg,
    Webp,
    Gif,
    Bmp,
    Ico,
    Tiff,
    // Video. These are only offered for a clip backed by a moving picture, and are
    // file exports only: re-encoding needs FFmpeg.
    Mp4,
    Webm,
    Mov,
}

impl ConvertFormat {
    pub fn parse(raw: &str) -> Result<Self> {
        Ok(match raw {
            "pdf" => Self::Pdf,
            "docx" => Self::Docx,
            "markdown" => Self::Markdown,
            "html" => Self::Html,
            "text" => Self::Text,
            "rtf" => Self::Rtf,
            "png" => Self::Png,
            "jpeg" => Self::Jpeg,
            "webp" => Self::Webp,
            "gif" => Self::Gif,
            "bmp" => Self::Bmp,
            "ico" => Self::Ico,
            "tiff" => Self::Tiff,
            "mp4" => Self::Mp4,
            "webm" => Self::Webm,
            "mov" => Self::Mov,
            other => return Err(AppError::msg(format!("unknown convert format `{other}`"))),
        })
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Markdown => "markdown",
            Self::Html => "html",
            Self::Text => "text",
            Self::Rtf => "rtf",
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
            Self::Ico => "ico",
            Self::Tiff => "tiff",
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
            Self::Mov => "mov",
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Docx => "docx",
            Self::Markdown => "md",
            Self::Html => "html",
            Self::Text => "txt",
            Self::Rtf => "rtf",
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Webp => "webp",
            Self::Gif => "gif",
            Self::Bmp => "bmp",
            Self::Ico => "ico",
            Self::Tiff => "tiff",
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
            Self::Mov => "mov",
        }
    }

    /// What the save dialog calls the filter.
    pub const fn filter_name(self) -> &'static str {
        match self {
            Self::Pdf => "PDF document",
            Self::Docx => "Word document",
            Self::Markdown => "Markdown",
            Self::Html => "HTML page",
            Self::Text => "Plain text",
            Self::Rtf => "Rich text",
            Self::Png => "PNG image",
            Self::Jpeg => "JPEG image",
            Self::Webp => "WebP image",
            Self::Gif => "GIF image",
            Self::Bmp => "BMP image",
            Self::Ico => "Icon",
            Self::Tiff => "TIFF image",
            Self::Mp4 => "MP4 video",
            Self::Webm => "WebM video",
            Self::Mov => "MOV video",
        }
    }

    pub const fn is_image(self) -> bool {
        matches!(
            self,
            Self::Png | Self::Jpeg | Self::Webp | Self::Gif | Self::Bmp | Self::Ico | Self::Tiff
        )
    }

    pub const fn is_video(self) -> bool {
        matches!(self, Self::Mp4 | Self::Webm | Self::Mov)
    }

    /// The re-encoder behind a video target.
    const fn video_target(self) -> Option<crate::recorder::VideoTarget> {
        Some(match self {
            Self::Mp4 => crate::recorder::VideoTarget::Mp4,
            Self::Webm => crate::recorder::VideoTarget::Webm,
            Self::Mov => crate::recorder::VideoTarget::Mov,
            // Animated WebP and GIF are written by the same encoder when the clip is
            // a moving picture rather than a still.
            Self::Webp => crate::recorder::VideoTarget::Webp,
            Self::Gif => crate::recorder::VideoTarget::Gif,
            _ => return None,
        })
    }
}

/// The formats a clip can leave as, in the order the menu lists them.
///
/// Derived from the payload's shape rather than chosen at the last moment, so the
/// interface never offers a conversion that would fail. A file clip is only
/// convertible when it holds exactly one file and that file is one of the shapes
/// the pipelines understand — a folder of mixed files has no single target.
///
/// A clip backed by a moving picture is its own case: rewriting it as a document or
/// a still would convert the poster frame, so it gets the video containers instead,
/// which re-encode the real thing through FFmpeg.
pub fn targets(kind: ClipKind, files: &[String], motion: bool) -> Vec<&'static str> {
    if motion {
        return vec!["mp4", "webm", "mov", "webp", "gif"];
    }
    match kind {
        ClipKind::Text => vec!["pdf", "docx", "markdown", "html", "text", "rtf"],
        ClipKind::Image => vec!["png", "jpeg", "webp", "gif", "bmp", "ico", "tiff", "pdf"],
        ClipKind::Files => {
            let only = match files {
                [one] => one,
                _ => return Vec::new(),
            };
            match extension_of(only).as_deref() {
                Some(ext) if TEXT_EXTENSIONS.contains(&ext) => {
                    vec!["pdf", "docx", "markdown", "html", "text", "rtf"]
                }
                Some(ext) if IMAGE_EXTENSIONS.contains(&ext) => {
                    vec!["png", "jpeg", "webp", "gif", "bmp", "ico", "tiff", "pdf"]
                }
                _ => Vec::new(),
            }
        }
    }
}

/// A lower-case extension without the dot.
pub fn extension_of(path: &str) -> Option<String> {
    Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
}

/// Everything a conversion needs from a clip, decrypted once when it is read.
#[derive(Debug, Clone)]
pub struct ClipSource {
    pub kind: ClipKind,
    /// The plain body of a text clip.
    pub text: Option<String>,
    /// The rich HTML captured beside it, when the source application offered one.
    pub html: Option<String>,
    pub rtf: Option<String>,
    /// Width, height and tightly packed RGBA for an image clip.
    pub image: Option<(u32, u32, Vec<u8>)>,
    /// The originals a file clip was copied from.
    pub files: Vec<String>,
    /// The moving asset a video or animated GIF clip is backed by, when there is
    /// one. Its presence is what makes the clip a video rather than a still.
    pub motion: Option<std::path::PathBuf>,
}

impl ClipSource {
    /// The rich HTML worth converting, from the clipboard or from an HTML file.
    fn rich_html(&self) -> Option<String> {
        if let Some(html) = self.html.as_deref() {
            return Some(html.to_string());
        }
        let path = self.files.first()?;
        matches!(extension_of(path).as_deref(), Some("html" | "htm"))
            .then(|| std::fs::read_to_string(path).ok())
            .flatten()
    }

    /// The plain body, reading it from disk for a single-file clip.
    fn text_body(&self) -> Result<String> {
        if let Some(text) = self.text.as_deref() {
            return Ok(text.to_string());
        }
        match self.files.first() {
            Some(path) if self.rich_html().is_none() => std::fs::read_to_string(path)
                .map(|body| normalize_newlines(&body))
                .map_err(|e| AppError::msg(format!("could not read {path}: {e}"))),
            _ => Ok(String::new()),
        }
    }

    /// The document a text-shaped source turns into, before any writer sees it.
    ///
    /// The captured HTML is the best description of what the user copied, so it
    /// wins; a clip with no rich flavour is read as the Markdown it already is,
    /// which also covers plain text (a paragraph with no markers parses to itself).
    fn document(&self) -> Result<Doc> {
        let markdown = match self.rich_html() {
            Some(html) => match htmd::convert(&html) {
                Ok(markdown) => markdown,
                Err(e) => {
                    // Losing the HTML is better than refusing the conversion: the
                    // plain body is still the text the user copied.
                    log::warn!("could not turn the captured HTML into Markdown: {e}");
                    self.text_body()?
                }
            },
            None => self.text_body()?,
        };
        Ok(parse_markdown(&markdown))
    }
}

// ---------------------------------------------------------------------------
// Document model
// ---------------------------------------------------------------------------

/// A parsed document, small enough to render into any target.
#[derive(Debug, Clone, Default)]
struct Doc {
    blocks: Vec<Block>,
}

#[derive(Debug, Clone)]
enum Block {
    Heading {
        level: u8,
        inlines: Vec<Inline>,
    },
    Paragraph(Vec<Inline>),
    Code(String),
    List {
        ordered: bool,
        items: Vec<Vec<Block>>,
    },
    Quote(Vec<Block>),
    Rule,
    Table {
        head: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
}

#[derive(Debug, Clone)]
enum Inline {
    Text(String),
    Code(String),
    Bold(Vec<Inline>),
    Italic(Vec<Inline>),
    Strike(Vec<Inline>),
    Link {
        href: String,
        text: Vec<Inline>,
    },
    Break,
}

/// Turns Markdown events into the block model.
///
/// The parser reports tags and text as one flat stream, so the block being built
/// and the inline style in force are both kept on a stack. Nesting is one level
/// deep in practice (a list inside a quote, a bold word in a list item), which is
/// what a clipboard payload ever holds.
fn parse_markdown(markdown: &str) -> Doc {
    let mut blocks: Vec<Block> = Vec::new();
    // A list is collected before it is pushed, so its items can be grouped.
    let mut list: Option<(bool, Vec<Vec<Block>>)> = None;
    let mut quote: Option<Vec<Block>> = None;
    let mut inlines: Vec<Inline> = Vec::new();
    let mut heading: Option<(u8, Vec<Inline>)> = None;
    let mut code: Option<String> = None;
    let mut cell: Vec<Inline> = Vec::new();
    let mut row: Vec<Vec<Inline>> = Vec::new();
    let mut table: Option<(Vec<Vec<Inline>>, Vec<Vec<Vec<Inline>>>)> = None;
    // Each open inline style remembers where its content starts, so closing it
    // wraps only what it produced: `Some **bold**` must not turn "Some" bold too.
    let mut styles: Vec<(Style, usize)> = Vec::new();

    let push_block = |block: Block, blocks: &mut Vec<Block>, quote: &mut Option<Vec<Block>>| {
        match quote {
            Some(nested) => nested.push(block),
            None => blocks.push(block),
        }
    };

    for event in Parser::new_ext(markdown, pulldown_cmark::Options::all()) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {}
                Tag::Heading { level, .. } => heading = Some((level as u8, Vec::new())),
                Tag::BlockQuote(_) => quote = Some(Vec::new()),
                Tag::CodeBlock(_) => code = Some(String::new()),
                Tag::List(start) => list = Some((start.is_some(), Vec::new())),
                Tag::Item => inlines.clear(),
                Tag::Emphasis => {
                    let at = current(&mut inlines, &mut heading).len();
                    styles.push((Style::Italic, at));
                }
                Tag::Strong => {
                    let at = current(&mut inlines, &mut heading).len();
                    styles.push((Style::Bold, at));
                }
                Tag::Strikethrough => {
                    let at = current(&mut inlines, &mut heading).len();
                    styles.push((Style::Strike, at));
                }
                Tag::Link { dest_url, .. } => {
                    let at = current(&mut inlines, &mut heading).len();
                    styles.push((Style::Link(dest_url.to_string()), at));
                }
                Tag::Table(_) => table = Some((Vec::new(), Vec::new())),
                Tag::TableRow => row.clear(),
                Tag::TableCell => cell.clear(),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph => {
                    let done = normalize_inlines(std::mem::take(&mut inlines));
                    if !done.is_empty() {
                        push_block(Block::Paragraph(done), &mut blocks, &mut quote);
                    }
                }
                TagEnd::Heading(_) => {
                    if let Some((level, done)) = heading.take() {
                        let done = normalize_inlines(done);
                        push_block(Block::Heading { level, inlines: done }, &mut blocks, &mut quote);
                    }
                }
                TagEnd::BlockQuote(_) => {
                    if let Some(nested) = quote.take() {
                        blocks.push(Block::Quote(nested));
                    }
                }
                TagEnd::CodeBlock => {
                    if let Some(text) = code.take() {
                        push_block(Block::Code(text.trim_end().to_string()), &mut blocks, &mut quote);
                    }
                }
                TagEnd::List(_) => {
                    if let Some((ordered, items)) = list.take() {
                        push_block(Block::List { ordered, items }, &mut blocks, &mut quote);
                    }
                }
                TagEnd::Item => {
                    let done = normalize_inlines(std::mem::take(&mut inlines));
                    let mut item = Vec::new();
                    if !done.is_empty() {
                        item.push(Block::Paragraph(done));
                    }
                    if let Some((_, items)) = list.as_mut() {
                        items.push(item);
                    }
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough | TagEnd::Link => {
                    if let Some((style, at)) = styles.pop() {
                        let target = current(&mut inlines, &mut heading);
                        let text = normalize_inlines(target.split_off(at.min(target.len())));
                        let wrapped = match style {
                            Style::Bold => Inline::Bold(text),
                            Style::Italic => Inline::Italic(text),
                            Style::Strike => Inline::Strike(text),
                            Style::Link(href) => Inline::Link { href, text },
                        };
                        target.push(wrapped);
                    }
                }
                TagEnd::TableCell => {
                    let done = normalize_inlines(std::mem::take(&mut cell));
                    row.push(done);
                }
                TagEnd::TableHead => {
                    if let Some((head, _)) = table.as_mut() {
                        // The header row arrives as bare cells: pulldown-cmark has no
                        // `TableRow` inside `TableHead`.
                        *head = std::mem::take(&mut row);
                    }
                }
                TagEnd::TableRow => {
                    let done = std::mem::take(&mut row);
                    if let Some((head, rows)) = table.as_mut() {
                        // A parser that does not use `TableHead` still gets a header
                        // from the first row.
                        if head.is_empty() {
                            *head = done;
                        } else {
                            rows.push(done);
                        }
                    }
                }
                TagEnd::Table => {
                    if let Some((head, rows)) = table.take() {
                        push_block(Block::Table { head, rows }, &mut blocks, &mut quote);
                    }
                }
                _ => {}
            },
            Event::Text(text) => {
                if let Some(buffer) = code.as_mut() {
                    buffer.push_str(&text);
                } else if table.is_some() {
                    cell.push(Inline::Text(text.to_string()));
                } else {
                    current(&mut inlines, &mut heading).push(Inline::Text(text.to_string()));
                }
            }
            Event::Code(text) => {
                current(&mut inlines, &mut heading).push(Inline::Code(text.to_string()));
            }
            Event::SoftBreak => {
                if code.is_none() {
                    current(&mut inlines, &mut heading).push(Inline::Text(" ".to_string()));
                }
            }
            Event::HardBreak => {
                if code.is_none() {
                    current(&mut inlines, &mut heading).push(Inline::Break);
                }
            }
            Event::Rule => push_block(Block::Rule, &mut blocks, &mut quote),
            _ => {}
        }
    }

    Doc { blocks }
}

/// Whichever inline list is being filled: a heading's own, or the paragraph's.
fn current<'a>(
    inlines: &'a mut Vec<Inline>,
    heading: &'a mut Option<(u8, Vec<Inline>)>,
) -> &'a mut Vec<Inline> {
    match heading.as_mut() {
        Some((_, list)) => list,
        None => inlines,
    }
}

/// The inline style an open tag is building.
enum Style {
    Bold,
    Italic,
    Strike,
    Link(String),
}

/// Merges the runs a parser splits and drops the empty text between them.
fn normalize_inlines(inlines: Vec<Inline>) -> Vec<Inline> {
    let mut out: Vec<Inline> = Vec::with_capacity(inlines.len());
    for inline in inlines {
        match (out.last_mut(), inline) {
            (Some(Inline::Text(previous)), Inline::Text(next)) => previous.push_str(&next),
            (_, empty @ Inline::Text(_)) if matches!(&empty, Inline::Text(t) if t.is_empty()) => {}
            (_, inline) => out.push(inline),
        }
    }
    out
}

/// The text an inline holds, with every style flattened away.
fn plain(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for inline in inlines {
        match inline {
            Inline::Text(text) | Inline::Code(text) => out.push_str(text),
            Inline::Bold(nested) | Inline::Italic(nested) | Inline::Strike(nested) => {
                out.push_str(&plain(nested))
            }
            Inline::Link { href, text } => {
                let label = plain(text);
                out.push_str(&label);
                // A bare address reads better once; a labelled link keeps both.
                if !label.trim().eq_ignore_ascii_case(href) {
                    out.push_str(&format!(" ({href})"));
                }
            }
            Inline::Break => out.push('\n'),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Document writers
// ---------------------------------------------------------------------------

/// Plain text: the words, with list markers and nothing else.
fn render_text(doc: &Doc) -> String {
    fn blocks_text(blocks: &[Block], indent: &str) -> String {
        let mut out = String::new();
        for block in blocks {
            let piece = match block {
                Block::Heading { inlines, .. } => plain(inlines),
                Block::Paragraph(inlines) => plain(inlines),
                Block::Code(code) => code.clone(),
                Block::List { ordered, items } => {
                    let mut list = String::new();
                    for (index, item) in items.iter().enumerate() {
                        let marker = if *ordered {
                            format!("{}. ", index + 1)
                        } else {
                            "- ".to_string()
                        };
                        let body = blocks_text(item, &format!("{indent}  "));
                        list.push_str(indent);
                        list.push_str(&marker);
                        list.push_str(body.trim_start());
                        list.push('\n');
                    }
                    list.trim_end().to_string()
                }
                Block::Quote(nested) => blocks_text(nested, &format!("{indent}> ")),
                Block::Rule => "─".repeat(40),
                Block::Table { head, rows } => {
                    let mut table = String::new();
                    if !head.is_empty() {
                        table.push_str(&head.iter().map(|cell| plain(cell)).collect::<Vec<_>>().join(" | "));
                        table.push('\n');
                    }
                    for row in rows {
                        table.push_str(
                            &row.iter()
                                .map(|cell| plain(cell))
                                .collect::<Vec<_>>()
                                .join(" | "),
                        );
                        table.push('\n');
                    }
                    table.trim_end().to_string()
                }
            };
            if !piece.trim().is_empty() {
                out.push_str(&piece);
                out.push_str("\n\n");
            }
        }
        out
    }
    blocks_text(&doc.blocks, "").trim_end().to_string() + "\n"
}

/// A standalone HTML page, so the file opens in a browser with its styling.
fn render_html(doc: &Doc, title: &str) -> String {
    fn inlines_html(inlines: &[Inline]) -> String {
        let mut out = String::new();
        for inline in inlines {
            match inline {
                Inline::Text(text) => out.push_str(&escape_html(text)),
                Inline::Code(code) => out.push_str(&format!("<code>{}</code>", escape_html(code))),
                Inline::Bold(nested) => out.push_str(&format!("<strong>{}</strong>", inlines_html(nested))),
                Inline::Italic(nested) => out.push_str(&format!("<em>{}</em>", inlines_html(nested))),
                Inline::Strike(nested) => out.push_str(&format!("<del>{}</del>", inlines_html(nested))),
                Inline::Link { href, text } => out.push_str(&format!(
                    "<a href=\"{}\">{}</a>",
                    escape_html(href),
                    inlines_html(text)
                )),
                Inline::Break => out.push_str("<br />\n"),
            }
        }
        out
    }

    fn blocks_html(blocks: &[Block]) -> String {
        let mut out = String::new();
        for block in blocks {
            match block {
                Block::Heading { level, inlines } => out.push_str(&format!(
                    "<h{level}>{}</h{level}>\n",
                    inlines_html(inlines)
                )),
                Block::Paragraph(inlines) => {
                    out.push_str(&format!("<p>{}</p>\n", inlines_html(inlines)))
                }
                Block::Code(code) => {
                    out.push_str(&format!("<pre><code>{}</code></pre>\n", escape_html(code)))
                }
                Block::List { ordered, items } => {
                    let tag = if *ordered { "ol" } else { "ul" };
                    out.push_str(&format!("<{tag}>\n"));
                    for item in items {
                        // A tight list item is one paragraph, and an item holding a
                        // `<p>` reads as spaced-out in every browser.
                        let body = match item.as_slice() {
                            [Block::Paragraph(inlines)] => inlines_html(inlines),
                            other => blocks_html(other).trim_end().to_string(),
                        };
                        out.push_str(&format!("<li>{body}</li>\n"));
                    }
                    out.push_str(&format!("</{tag}>\n"));
                }
                Block::Quote(nested) => {
                    out.push_str(&format!("<blockquote>\n{}</blockquote>\n", blocks_html(nested)))
                }
                Block::Rule => out.push_str("<hr />\n"),
                Block::Table { head, rows } => {
                    out.push_str("<table>\n");
                    if !head.is_empty() {
                        out.push_str("<thead><tr>");
                        for cell in head {
                            out.push_str(&format!("<th>{}</th>", inlines_html(cell)));
                        }
                        out.push_str("</tr></thead>\n");
                    }
                    out.push_str("<tbody>\n");
                    for row in rows {
                        out.push_str("<tr>");
                        for cell in row {
                            out.push_str(&format!("<td>{}</td>", inlines_html(cell)));
                        }
                        out.push_str("</tr>\n");
                    }
                    out.push_str("</tbody>\n</table>\n");
                }
            }
        }
        out
    }

    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\" />\n<title>{}</title>\n\
         <style>\n body {{ font-family: -apple-system, Segoe UI, Roboto, sans-serif; \
         max-width: 46rem; margin: 2rem auto; padding: 0 1rem; line-height: 1.55; color: #1a1a1a; }}\n\
         pre {{ background: #f4f4f5; padding: .75rem; overflow-x: auto; border-radius: .375rem; }}\n\
         code {{ font-family: ui-monospace, Consolas, monospace; font-size: .9em; }}\n\
         blockquote {{ margin-left: 0; padding-left: 1rem; border-left: 3px solid #d4d4d8; color: #52525b; }}\n\
         table {{ border-collapse: collapse; }} td, th {{ border: 1px solid #d4d4d8; padding: .25rem .5rem; }}\n\
         </style>\n</head>\n<body>\n{}</body>\n</html>\n",
        escape_html(title),
        blocks_html(&doc.blocks)
    )
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

/// RTF. Enough for text, bold, italic and strike to survive; anything RTF has no
/// plain code for is written as its text.
fn render_rtf(doc: &Doc) -> String {
    fn inlines_rtf(inlines: &[Inline]) -> String {
        let mut out = String::new();
        for inline in inlines {
            match inline {
                Inline::Text(text) => out.push_str(&escape_rtf(text)),
                Inline::Code(code) => out.push_str(&escape_rtf(code)),
                Inline::Bold(nested) => out.push_str(&format!("{{\\b {}}}", inlines_rtf(nested))),
                Inline::Italic(nested) => out.push_str(&format!("{{\\i {}}}", inlines_rtf(nested))),
                Inline::Strike(nested) => out.push_str(&format!("{{\\strike {}}}", inlines_rtf(nested))),
                Inline::Link { href, text } => {
                    let label = inlines_rtf(text);
                    let shown = plain(text);
                    if shown.trim().eq_ignore_ascii_case(href) {
                        out.push_str(&label);
                    } else {
                        out.push_str(&format!("{label} ({})", escape_rtf(href)));
                    }
                }
                Inline::Break => out.push_str("\\line "),
            }
        }
        out
    }

    fn blocks_rtf(blocks: &[Block]) -> String {
        let mut out = String::new();
        for block in blocks {
            match block {
                Block::Heading { level, inlines } => {
                    let size = match level {
                        1 => 40,
                        2 => 32,
                        3 => 28,
                        _ => 24,
                    };
                    out.push_str(&format!("\\pard\\sa180{{\\b\\fs{size} {}}}\\par\n", inlines_rtf(inlines)));
                }
                Block::Paragraph(inlines) => {
                    out.push_str(&format!("\\pard\\sa120 {}\\par\n", inlines_rtf(inlines)));
                }
                Block::Code(code) => {
                    for line in code.lines() {
                        out.push_str(&format!(
                            "\\pard\\li360\\sa0{{\\f1 {}}}\\par\n",
                            escape_rtf(line)
                        ));
                    }
                    out.push_str("\\pard\\sa120\\par\n");
                }
                Block::List { ordered, items } => {
                    for (index, item) in items.iter().enumerate() {
                        let marker = if *ordered {
                            format!("{}.", index + 1)
                        } else {
                            "\\bullet".to_string()
                        };
                        out.push_str(&format!(
                            "\\pard\\li720\\fi-360 {marker} {}\\par\n",
                            blocks_rtf(item).trim()
                        ));
                    }
                    out.push_str("\\pard\\sa120\\par\n");
                }
                Block::Quote(nested) => {
                    out.push_str(&format!("\\pard\\li720 {}\\par\n", blocks_rtf(nested).trim()));
                }
                Block::Rule => out.push_str("\\pard\\brdrb\\brdrs\\brdrw10\\sa120\\par\n"),
                Block::Table { head, rows } => {
                    for row in std::iter::once(head).chain(rows.iter()) {
                        let cells: Vec<String> = row.iter().map(|cell| inlines_rtf(cell)).collect();
                        out.push_str(&format!("\\pard\\sa60 {}\\par\n", cells.join(" \\tab ")));
                    }
                    out.push_str("\\pard\\sa120\\par\n");
                }
            }
        }
        out
    }

    format!(
        "{{\\rtf1\\ansi\\ansicpg1252\\deff0{{\\fonttbl{{\\f0\\fswiss Noto Sans;}}{{\\f1\\fmodern Noto Sans Mono;}}}}\
         \\viewkind4\\uc1\\pard\\sa120\\fs22\n{}}}\n",
        blocks_rtf(&doc.blocks)
    )
}

/// RTF's own escapes: braces and backslashes start a control word, and anything
/// outside ASCII needs the unicode escape with a fallback character.
fn escape_rtf(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\n' => out.push_str("\\line "),
            '\t' => out.push_str("\\tab "),
            c if c.is_ascii() => out.push(c),
            c => out.push_str(&format!("\\u{}?", c as i32)),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Word
// ---------------------------------------------------------------------------

/// Writes a real OpenXML document.
///
/// Formatting is carried by run properties rather than named styles: a `.docx`
/// written this way opens correctly in Word, LibreOffice and Google Docs without
/// depending on a `styles.xml` that has to stay in step with what is written.
fn render_docx(doc: &Doc, path: &Path) -> Result<()> {
    use docx_rs::{Docx, Paragraph, Run, SpecialIndentType};

    fn run(text: &str, bold: bool, italic: bool, size: usize) -> Run {
        let mut built = Run::new().size(size).add_text(text);
        if bold {
            built = built.bold();
        }
        if italic {
            built = built.italic();
        }
        built
    }

    /// Flattens inlines into runs, so bold and italic become run properties.
    fn runs(inlines: &[Inline], bold: bool, italic: bool, size: usize, out: &mut Vec<Run>) {
        for inline in inlines {
            match inline {
                Inline::Text(text) => {
                    for (index, piece) in text.split('\n').enumerate() {
                        if index > 0 {
                            out.push(Run::new().add_break(docx_rs::BreakType::TextWrapping));
                        }
                        if !piece.is_empty() {
                            out.push(run(piece, bold, italic, size));
                        }
                    }
                }
                Inline::Code(code) => out.push(run(code, bold, italic, size)),
                Inline::Bold(nested) => runs(nested, true, italic, size, out),
                Inline::Italic(nested) => runs(nested, bold, true, size, out),
                Inline::Strike(nested) => {
                    let mut built = Vec::new();
                    runs(nested, bold, italic, size, &mut built);
                    out.extend(built.into_iter().map(|item| item.strike()));
                }
                Inline::Link { href, text } => {
                    let label = plain(text);
                    if label.trim().eq_ignore_ascii_case(href) {
                        runs(text, bold, italic, size, out);
                    } else {
                        runs(text, bold, italic, size, out);
                        out.push(run(&format!(" ({href})"), false, true, size));
                    }
                }
                Inline::Break => out.push(Run::new().add_break(docx_rs::BreakType::TextWrapping)),
            }
        }
    }

    fn paragraph(inlines: &[Inline], bold: bool, size: usize, indent: Option<i32>) -> Paragraph {
        let mut built = Paragraph::new();
        let mut collected = Vec::new();
        runs(inlines, bold, false, size, &mut collected);
        for piece in collected {
            built = built.add_run(piece);
        }
        if let Some(left) = indent {
            built = built.indent(Some(left), None, None, None);
        }
        built
    }

    fn render_blocks(doc: &mut Docx, blocks: &[Block], indent: Option<i32>) {
        for block in blocks {
            *doc = match block {
                Block::Heading { level, inlines } => {
                    let size = match level {
                        1 => 40,
                        2 => 32,
                        3 => 26,
                        _ => 24,
                    };
                    doc.clone().add_paragraph(paragraph(inlines, true, size, indent))
                }
                Block::Paragraph(inlines) => {
                    doc.clone().add_paragraph(paragraph(inlines, false, 22, indent))
                }
                Block::Code(code) => {
                    let mut next = doc.clone();
                    for line in code.lines() {
                        next = next.add_paragraph(
                            Paragraph::new()
                                .add_run(run(line, false, false, 19))
                                .indent(Some(indent.unwrap_or(0) + 360), None, None, None),
                        );
                    }
                    next
                }
                Block::List { ordered, items } => {
                    let mut next = doc.clone();
                    let step = indent.unwrap_or(0) + 360;
                    for (index, item) in items.iter().enumerate() {
                        let marker = if *ordered {
                            format!("{}. ", index + 1)
                        } else {
                            "• ".to_string()
                        };
                        // The marker rides in the first paragraph: a numbered list
                        // needs a numbering part, and this reads the same in every
                        // viewer without one.
                        let mut first = true;
                        for inner in item {
                            match inner {
                                Block::Paragraph(inlines) if first => {
                                    let mut with_marker = vec![Inline::Text(marker.clone())];
                                    with_marker.extend(inlines.iter().cloned());
                                    next = next.add_paragraph(
                                        paragraph(&with_marker, false, 22, Some(step)).indent(
                                            Some(step),
                                            Some(SpecialIndentType::Hanging(step)),
                                            None,
                                            None,
                                        ),
                                    );
                                    first = false;
                                }
                                Block::Paragraph(inlines) => {
                                    next = next.add_paragraph(paragraph(inlines, false, 22, Some(step)));
                                }
                                other => {
                                    let mut nested = next.clone();
                                    render_blocks(&mut nested, std::slice::from_ref(other), Some(step));
                                    next = nested;
                                }
                            }
                        }
                    }
                    next
                }
                Block::Quote(nested) => {
                    let mut next = doc.clone();
                    render_blocks(&mut next, nested, Some(indent.unwrap_or(0) + 360));
                    next
                }
                Block::Rule => doc.clone().add_paragraph(Paragraph::new().add_run(run("─".repeat(40).as_str(), false, false, 20))),
                Block::Table { head, rows } => {
                    let mut next = doc.clone();
                    for (is_head, row) in std::iter::once((true, head))
                        .chain(rows.iter().map(|row| (false, row)))
                    {
                        let cells: Vec<String> = row.iter().map(|cell| plain(cell)).collect();
                        next = next.add_paragraph(paragraph(
                            &[Inline::Text(cells.join("   |   "))],
                            is_head,
                            20,
                            indent,
                        ));
                    }
                    next
                }
            };
        }
    }

    let mut built = Docx::new();
    render_blocks(&mut built, &doc.blocks, None);
    // Create the file first so a failure to write is reported as an I/O error
    // rather than an opaque archive one.
    let handle = std::fs::File::create(path)?;
    built
        .pack(handle)
        .map_err(|e| AppError::msg(format!("could not write the Word document: {e}")))
}

// ---------------------------------------------------------------------------
// PDF
// ---------------------------------------------------------------------------

mod pdf {
    use super::*;
    use printpdf::{
        Color, Mm, Op, ParsedFont, PdfDocument, PdfFontHandle, PdfPage, PdfSaveOptions, Point, Pt,
        Rect, Rgb, TextItem,
    };

    /// A4, with the margins a document wants rather than a screenshot's.
    const PAGE_W: f32 = 210.0;
    const PAGE_H: f32 = 297.0;
    const MARGIN: f32 = 20.0;
    const CONTENT_W: f32 = PAGE_W - MARGIN * 2.0;

    /// Points to millimetres. Layout is done in millimetres because the page is.
    fn mm_from_pt(pt: f32) -> f32 {
        pt * 25.4 / 72.0
    }

    fn pt_from_mm(mm: f32) -> Pt {
        Pt(mm * 72.0 / 25.4)
    }

    /// The five faces, registered once per document.
    struct Faces {
        regular: ParsedFont,
        bold: ParsedFont,
        italic: ParsedFont,
        bold_italic: ParsedFont,
        mono: ParsedFont,
    }

    impl Faces {
        fn load() -> Result<Self> {
            let parse = |bytes: &[u8], name: &str| {
                ParsedFont::from_bytes(bytes, 0, &mut Vec::new())
                    .ok_or_else(|| AppError::msg(format!("the bundled {name} font could not be read")))
            };
            Ok(Self {
                regular: parse(FONT_REGULAR, "regular")?,
                bold: parse(FONT_BOLD, "bold")?,
                italic: parse(FONT_ITALIC, "italic")?,
                bold_italic: parse(FONT_BOLD_ITALIC, "bold italic")?,
                mono: parse(FONT_MONO, "mono")?,
            })
        }

        fn pick(&self, bold: bool, italic: bool, mono: bool) -> &ParsedFont {
            match (bold, italic, mono) {
                (_, _, true) => &self.mono,
                (true, true, _) => &self.bold_italic,
                (true, false, _) => &self.bold,
                (false, true, _) => &self.italic,
                (false, false, _) => &self.regular,
            }
        }
    }

    /// One piece of a line with the style it is drawn in.
    #[derive(Clone)]
    struct Piece {
        text: String,
        bold: bool,
        italic: bool,
        mono: bool,
        link: bool,
    }

    /// Width of a string at a size, in points.
    ///
    /// Reads the same advance widths printpdf writes into `/W`, so a line measures
    /// exactly as far as the viewer will draw it.
    fn measure(text: &str, face: &ParsedFont, size: f32) -> f32 {
        text.chars()
            .map(|c| match face.lookup_glyph_index(c as u32) {
                Some(gid) => printpdf::glyph_pdf_width(face, gid) as f32 / 1000.0 * size,
                // A glyph the font does not have comes out as .notdef; a half-em is
                // the closest guess for how wide it will look.
                None => size * 0.5,
            })
            .sum()
    }

    /// Flattens inlines into styled pieces.
    fn pieces(inlines: &[Inline], bold: bool, italic: bool, out: &mut Vec<Piece>) {
        for inline in inlines {
            match inline {
                Inline::Text(text) => out.push(Piece {
                    text: text.clone(),
                    bold,
                    italic,
                    mono: false,
                    link: false,
                }),
                Inline::Code(code) => out.push(Piece {
                    text: code.clone(),
                    bold,
                    italic,
                    mono: true,
                    link: false,
                }),
                Inline::Bold(nested) => pieces(nested, true, italic, out),
                Inline::Italic(nested) => pieces(nested, bold, true, out),
                Inline::Strike(nested) => pieces(nested, bold, italic, out),
                Inline::Link { href, text } => {
                    let label = plain(text);
                    let mut linked = Vec::new();
                    pieces(text, bold, italic, &mut linked);
                    for mut piece in linked {
                        piece.link = true;
                        out.push(piece);
                    }
                    if !label.trim().eq_ignore_ascii_case(href) {
                        out.push(Piece {
                            text: format!(" ({href})"),
                            bold: false,
                            italic: true,
                            mono: false,
                            link: true,
                        });
                    }
                }
                Inline::Break => out.push(Piece {
                    text: "\n".to_string(),
                    bold,
                    italic,
                    mono: false,
                    link: false,
                }),
            }
        }
    }

    /// Splits pieces into lines that fit `width` points, breaking between words.
    ///
    /// A word longer than the line is broken by character, which is what keeps a
    /// long URL or hash from running off the page.
    fn wrap(pieces: &[Piece], faces: &Faces, size: f32, width: f32) -> Vec<Vec<Piece>> {
        let mut lines: Vec<Vec<Piece>> = Vec::new();
        let mut line: Vec<Piece> = Vec::new();
        let mut used = 0.0f32;

        let flush = |line: &mut Vec<Piece>, used: &mut f32, lines: &mut Vec<Vec<Piece>>| {
            lines.push(std::mem::take(line));
            *used = 0.0;
        };

        for piece in pieces {
            if piece.text == "\n" {
                flush(&mut line, &mut used, &mut lines);
                continue;
            }
            let face = faces.pick(piece.bold, piece.italic, piece.mono);
            // `split_inclusive` keeps the trailing space with the word, so a line
            // break simply drops it.
            for chunk in piece.text.split_inclusive(' ') {
                let chunk_width = measure(chunk, face, size);
                if used + chunk_width > width && !line.is_empty() {
                    flush(&mut line, &mut used, &mut lines);
                    let trimmed = chunk.trim_start();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let mut piece = piece.clone();
                    piece.text = trimmed.to_string();
                    used = measure(trimmed, face, size);
                    line.push(piece);
                    continue;
                }
                if chunk_width > width {
                    // One word, wider than the page: break it by character.
                    let mut buffer = String::new();
                    for c in chunk.chars() {
                        let mut candidate = buffer.clone();
                        candidate.push(c);
                        if used + measure(&candidate, face, size) > width && !buffer.is_empty() {
                            let mut piece = piece.clone();
                            piece.text = std::mem::take(&mut buffer);
                            line.push(piece);
                            flush(&mut line, &mut used, &mut lines);
                        }
                        buffer.push(c);
                    }
                    let mut piece = piece.clone();
                    piece.text = buffer;
                    used += measure(&piece.text, face, size);
                    line.push(piece);
                    continue;
                }
                let mut piece = piece.clone();
                piece.text = chunk.to_string();
                used += chunk_width;
                line.push(piece);
            }
        }
        if !line.is_empty() {
            lines.push(line);
        }
        lines
    }

    pub fn render(doc: &Doc, path: &Path) -> Result<()> {
        let faces = Faces::load()?;
        let mut document = PdfDocument::new("Kept clip");

        let regular_id = document.add_font(&faces.regular);
        let bold_id = document.add_font(&faces.bold);
        let italic_id = document.add_font(&faces.italic);
        let bold_italic_id = document.add_font(&faces.bold_italic);
        let mono_id = document.add_font(&faces.mono);

        let handle = |bold: bool, italic: bool, mono: bool| {
            let id = match (bold, italic, mono) {
                (_, _, true) => mono_id.clone(),
                (true, true, _) => bold_italic_id.clone(),
                (true, false, _) => bold_id.clone(),
                (false, true, _) => italic_id.clone(),
                (false, false, _) => regular_id.clone(),
            };
            PdfFontHandle::External(id)
        };

        let mut pages: Vec<PdfPage> = Vec::new();
        let mut ops: Vec<Op> = Vec::new();
        let mut y = PAGE_H - MARGIN;

        macro_rules! new_page {
            () => {{
                pages.push(PdfPage::new(Mm(PAGE_W), Mm(PAGE_H), std::mem::take(&mut ops)));
                y = PAGE_H - MARGIN;
            }};
        }

        /// Draws one line of pieces, each part in its own face and colour.
        fn draw_line(
            ops: &mut Vec<Op>,
            handle: &dyn Fn(bool, bool, bool) -> PdfFontHandle,
            pieces: Vec<Piece>,
            x: f32,
            y: f32,
            size: f32,
        ) {
            let height = mm_from_pt(size * 1.45);
            ops.push(Op::StartTextSection);
            ops.push(Op::SetTextCursor {
                pos: Point::new(Mm(x), Mm(y - height * 0.72)),
            });
            for piece in pieces {
                if piece.text.is_empty() {
                    continue;
                }
                ops.push(Op::SetFont {
                    font: handle(piece.bold, piece.italic, piece.mono),
                    size: Pt(size),
                });
                let color = if piece.link {
                    Color::Rgb(Rgb::new(0.09, 0.36, 0.72, None))
                } else {
                    Color::Rgb(Rgb::new(0.0, 0.0, 0.0, None))
                };
                ops.push(Op::SetFillColor { col: color });
                ops.push(Op::ShowText {
                    items: vec![TextItem::Text(piece.text)],
                });
            }
            ops.push(Op::EndTextSection);
        }

        fn emit(
            ops: &mut Vec<Op>,
            pages: &mut Vec<PdfPage>,
            y: &mut f32,
            faces: &Faces,
            handle: &dyn Fn(bool, bool, bool) -> PdfFontHandle,
            pieces: &[Piece],
            size: f32,
            x: f32,
            width: f32,
        ) {
            let height = mm_from_pt(size * 1.45);
            // `measure` works in points, so the millimetre width the layout uses is
            // converted once, here, rather than at every call site.
            let limit = width * 72.0 / 25.4;
            for line in wrap(pieces, faces, size, limit) {
                if *y - height < MARGIN {
                    pages.push(PdfPage::new(Mm(PAGE_W), Mm(PAGE_H), std::mem::take(ops)));
                    *y = PAGE_H - MARGIN;
                }
                draw_line(ops, handle, line, x, *y, size);
                *y -= height;
            }
        }

        for block in &doc.blocks {
            match block {
                Block::Heading { level, inlines } => {
                    let size = match level {
                        1 => 20.0,
                        2 => 16.0,
                        3 => 13.5,
                        4 => 12.0,
                        _ => 11.0,
                    };
                    if y - mm_from_pt(size * 2.2) < MARGIN {
                        new_page!();
                    } else {
                        y -= mm_from_pt(size * 0.8);
                    }
                    let mut built = Vec::new();
                    pieces(inlines, true, false, &mut built);
                    emit(&mut ops, &mut pages, &mut y, &faces, &handle, &built, size, MARGIN, CONTENT_W);
                    y -= mm_from_pt(size * 0.5);
                }
                Block::Paragraph(inlines) => {
                    let mut built = Vec::new();
                    pieces(inlines, false, false, &mut built);
                    emit(&mut ops, &mut pages, &mut y, &faces, &handle, &built, 11.0, MARGIN, CONTENT_W);
                    y -= mm_from_pt(5.0);
                }
                Block::Code(code) => {
                    let size = 9.0;
                    let height = mm_from_pt(size * 1.45);
                    // The block is drawn on a light panel, so its height is measured
                    // first: every line, plus a little padding on each side.
                    let mut lines: Vec<Vec<Piece>> = Vec::new();
                    for line in code.lines() {
                        lines.push(vec![Piece {
                            text: line.to_string(),
                            bold: false,
                            italic: false,
                            mono: true,
                            link: false,
                        }]);
                    }
                    if lines.is_empty() {
                        lines.push(Vec::new());
                    }
                    let panel = height * lines.len() as f32 + mm_from_pt(8.0);
                    if y - panel < MARGIN {
                        new_page!();
                    }
                    let top = y;
                    ops.push(Op::SetFillColor {
                        col: Color::Rgb(Rgb::new(0.96, 0.96, 0.97, None)),
                    });
                    ops.push(Op::DrawRectangle {
                        rectangle: Rect {
                            x: pt_from_mm(MARGIN),
                            y: pt_from_mm(y - panel),
                            width: pt_from_mm(CONTENT_W),
                            height: pt_from_mm(panel),
                            mode: Some(printpdf::PaintMode::Fill),
                            winding_order: Some(printpdf::WindingOrder::NonZero),
                        },
                    });
                    y -= mm_from_pt(4.0);
                    for line in lines {
                        draw_line(&mut ops, &handle, line, MARGIN + 3.0, y, size);
                        y -= height;
                    }
                    y = top - panel - mm_from_pt(5.0);
                }
                Block::List { ordered, items } => {
                    let step = 6.0;
                    for (index, item) in items.iter().enumerate() {
                        let marker = if *ordered {
                            format!("{}.", index + 1)
                        } else {
                            "•".to_string()
                        };
                        let mut first = true;
                        for inner in item {
                            match inner {
                                Block::Paragraph(inlines) => {
                                    let mut built = Vec::new();
                                    if first {
                                        built.push(Piece {
                                            text: format!("{marker} "),
                                            bold: false,
                                            italic: false,
                                            mono: false,
                                            link: false,
                                        });
                                        first = false;
                                    }
                                    pieces(inlines, false, false, &mut built);
                                    emit(
                                        &mut ops,
                                        &mut pages,
                                        &mut y,
                                        &faces,
                                        &handle,
                                        &built,
                                        11.0,
                                        MARGIN + step,
                                        CONTENT_W - step,
                                    );
                                }
                                other => {
                                    let mut label = String::new();
                                    if let Block::Heading { inlines, .. } = other {
                                        label = plain(inlines);
                                    }
                                    emit(
                                        &mut ops,
                                        &mut pages,
                                        &mut y,
                                        &faces,
                                        &handle,
                                        &[Piece {
                                            text: label,
                                            bold: true,
                                            italic: false,
                                            mono: false,
                                            link: false,
                                        }],
                                        11.0,
                                        MARGIN + step,
                                        CONTENT_W - step,
                                    );
                                }
                            }
                        }
                    }
                    y -= mm_from_pt(3.0);
                }
                Block::Quote(nested) => {
                    let step = 6.0;
                    for inner in nested {
                        let inlines = match inner {
                            Block::Paragraph(inlines) | Block::Heading { inlines, .. } => inlines.clone(),
                            other => vec![Inline::Text(if let Block::Code(code) = other {
                                code.clone()
                            } else {
                                String::new()
                            })],
                        };
                        let mut built = Vec::new();
                        pieces(&inlines, false, true, &mut built);
                        emit(
                            &mut ops,
                            &mut pages,
                            &mut y,
                            &faces,
                            &handle,
                            &built,
                            11.0,
                            MARGIN + step,
                            CONTENT_W - step,
                        );
                    }
                    y -= mm_from_pt(3.0);
                }
                Block::Rule => {
                    if y - mm_from_pt(6.0) < MARGIN {
                        new_page!();
                    }
                    ops.push(Op::SetFillColor {
                        col: Color::Rgb(Rgb::new(0.8, 0.8, 0.83, None)),
                    });
                    ops.push(Op::DrawRectangle {
                        rectangle: Rect {
                            x: pt_from_mm(MARGIN),
                            y: pt_from_mm(y - mm_from_pt(1.0)),
                            width: pt_from_mm(CONTENT_W),
                            height: pt_from_mm(0.3),
                            mode: Some(printpdf::PaintMode::Fill),
                            winding_order: Some(printpdf::WindingOrder::NonZero),
                        },
                    });
                    y -= mm_from_pt(6.0);
                }
                Block::Table { head, rows } => {
                    for (is_head, row) in std::iter::once((true, head))
                        .chain(rows.iter().map(|row| (false, row)))
                    {
                        let cells: Vec<String> = row.iter().map(|cell| plain(cell)).collect();
                        emit(
                            &mut ops,
                            &mut pages,
                            &mut y,
                            &faces,
                            &handle,
                            &[Piece {
                                text: cells.join("   |   "),
                                bold: is_head,
                                italic: false,
                                mono: false,
                                link: false,
                            }],
                            9.5,
                            MARGIN,
                            CONTENT_W,
                        );
                    }
                    y -= mm_from_pt(4.0);
                }
            }
        }

        if !ops.is_empty() || pages.is_empty() {
            pages.push(PdfPage::new(Mm(PAGE_W), Mm(PAGE_H), ops));
        }
        document.with_pages(pages);

        let mut warnings = Vec::new();
        let bytes = document.save(&PdfSaveOptions::default(), &mut warnings);
        for warning in warnings {
            log::debug!("PDF writer: {warning:?}");
        }
        write_atomic(path, &bytes)
    }

    /// A screenshot as a page: the image is fitted inside the margins and centred.
    pub fn render_image_page(width: u32, height: u32, rgba: &[u8], path: &Path) -> Result<()> {
        use printpdf::{RawImage, RawImageData, RawImageFormat, XObjectTransform};

        let mut document = PdfDocument::new("Kept image");
        let image = RawImage {
            pixels: RawImageData::U8(rgba.to_vec()),
            width: width as usize,
            height: height as usize,
            data_format: RawImageFormat::RGBA8,
            tag: Vec::new(),
        };
        let id = document.add_image(&image);

        // The page takes the picture's shape, so a tall screenshot does not sit in
        // a sea of white. Very long captures are capped so the page stays printable.
        let ratio = height as f32 / width.max(1) as f32;
        let page_w = PAGE_W - MARGIN * 2.0;
        let page_h = (page_w * ratio).min(1200.0).max(40.0);
        let draw_w = page_w;
        let draw_h = draw_w * ratio;
        let (draw_w, draw_h) = if draw_h > page_h {
            (page_h / ratio, page_h)
        } else {
            (draw_w, draw_h)
        };
        let x = MARGIN + (page_w - draw_w) / 2.0;
        let y = page_h - (page_h - draw_h) / 2.0;

        // 72 dpi means one pixel is one point before scaling, which keeps the
        // arithmetic readable: the transform below scales to the drawn size.
        let natural_w = width as f32;
        let scale = (draw_w * 72.0 / 25.4) / natural_w;
        let ops = vec![Op::UseXobject {
            id,
            transform: XObjectTransform {
                translate_x: Some(pt_from_mm(x)),
                translate_y: Some(pt_from_mm(y - draw_h)),
                dpi: Some(72.0),
                scale_x: Some(scale),
                scale_y: Some(scale),
                ..Default::default()
            },
        }];
        document.pages.push(PdfPage::new(Mm(PAGE_W), Mm(page_h + MARGIN * 2.0), ops));

        let mut warnings = Vec::new();
        let bytes = document.save(&PdfSaveOptions::default(), &mut warnings);
        for warning in warnings {
            log::debug!("PDF writer: {warning:?}");
        }
        write_atomic(path, &bytes)
    }
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

/// Decodes whatever the clip holds into a `DynamicImage`.
fn decode_image(source: &ClipSource) -> Result<DynamicImage> {
    let Some((width, height, rgba)) = source.image.clone() else {
        // A file clip: the payload is the file the user copied.
        let path = source
            .files
            .first()
            .ok_or_else(|| AppError::msg("this clip has no image to convert"))?;
        let bytes = std::fs::read(path)
            .map_err(|e| AppError::msg(format!("could not read {path}: {e}")))?;
        return image::load_from_memory(&bytes)
            .map_err(|e| AppError::msg(format!("that file is not an image Kept can read: {e}")));
    };
    image::RgbaImage::from_raw(width, height, rgba)
        .map(DynamicImage::ImageRgba8)
        .ok_or_else(|| AppError::msg("the stored image is not the size its metadata claims"))
}

/// Encodes an image as the target format.
fn encode_image(image: &DynamicImage, format: ConvertFormat) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    match format {
        ConvertFormat::Png => image.write_to(&mut out, image::ImageFormat::Png)?,
        ConvertFormat::Jpeg => {
            // JPEG has no transparency: a transparent PNG would otherwise turn
            // black where it was clear, which looks like a broken conversion.
            let flattened = flatten_on_white(image);
            let (width, height) = (flattened.width(), flattened.height());
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
                .write_image(flattened.as_raw(), width, height, ExtendedColorType::Rgb8)?;
        }
        ConvertFormat::Webp => {
            // Lossless keeps the conversion honest: nothing is lost that the user
            // did not agree to lose.
            image::codecs::webp::WebPEncoder::new_lossless(&mut out).write_image(
                image.to_rgba8().as_raw(),
                image.width(),
                image.height(),
                ExtendedColorType::Rgba8,
            )?;
        }
        ConvertFormat::Gif => image.write_to(&mut out, image::ImageFormat::Gif)?,
        ConvertFormat::Bmp => image.write_to(&mut out, image::ImageFormat::Bmp)?,
        ConvertFormat::Ico => {
            // An icon is capped at 256 px on its longest edge, and Windows expects
            // square art, so a screenshot is fitted before it is written.
            let side = 256u32.min(image.width().max(image.height()));
            let fitted = image.resize_exact(side, side, image::imageops::FilterType::Lanczos3);
            fitted.write_to(&mut out, image::ImageFormat::Ico)?;
        }
        ConvertFormat::Tiff => image.write_to(&mut out, image::ImageFormat::Tiff)?,
        _ => return Err(AppError::msg("that is a document format, not an image one")),
    }
    Ok(out.into_inner())
}

/// Composites an image onto white, which is what JPEG needs in place of alpha.
fn flatten_on_white(image: &DynamicImage) -> image::RgbImage {
    let rgba = image.to_rgba8();
    let (width, height) = (rgba.width(), rgba.height());
    let mut out = image::RgbImage::new(width, height);
    for (x, y, pixel) in rgba.enumerate_pixels() {
        let alpha = pixel[3] as u32;
        // Round-half-up blend against white, so a half-transparent pixel does not
        // drift darker by one step on every conversion.
        let blend = |channel: u8| -> u8 {
            (((channel as u32 * alpha) + 255 * (255 - alpha) + 127) / 255 & 0xFF) as u8
        };
        out.put_pixel(x, y, image::Rgb([blend(pixel[0]), blend(pixel[1]), blend(pixel[2])]));
    }
    out
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

/// What a conversion needs from the app around it: where FFmpeg is, how a GIF
/// should be sampled, and how to report progress and hear a cancel.
///
/// Bundled so the conversion code never reaches for the settings or an event sink
/// itself, which keeps it testable without either.
pub struct ConvertContext<'a> {
    pub cancel: &'a AtomicBool,
    pub progress: &'a dyn Fn(u8),
    /// Discovered by the caller; without one, a video target reports that FFmpeg is
    /// missing rather than failing deep inside the encoder.
    pub ffmpeg: Option<&'a Path>,
    pub gif_fps: u32,
    pub gif_width: u32,
}

#[cfg(test)]
fn no_progress(_: u8) {}

impl<'a> ConvertContext<'a> {
    /// A context for tests and for targets that never need FFmpeg.
    #[cfg(test)]
    pub fn quiet(cancel: &'a AtomicBool) -> Self {
        Self {
            cancel,
            progress: &no_progress,
            ffmpeg: None,
            gif_fps: 12,
            gif_width: 0,
        }
    }
}

/// Converts a clip's payload into `format`, writing the result to `path`.
///
/// The cancel flag is checked before each expensive step, so a long batch stops
/// between items instead of after the whole run.
pub fn convert_to_file(
    source: &ClipSource,
    format: ConvertFormat,
    path: &Path,
    ctx: &ConvertContext<'_>,
) -> Result<()> {
    if !is_supported(source, format) {
        return Err(AppError::msg(format!(
            "this clip cannot be converted to {}",
            format.filter_name()
        )));
    }
    if ctx.cancel.load(Ordering::Relaxed) {
        return Err(cancelled());
    }

    // A moving picture is re-encoded by FFmpeg into whatever container was chosen;
    // nothing below applies, because a video is not a document and its poster frame
    // is not what the user asked to convert.
    if let Some(motion) = source.motion.as_deref() {
        let target = format.video_target().ok_or_else(|| {
            AppError::msg(format!(
                "a video can only be converted to a video format, not {}",
                format.filter_name()
            ))
        })?;
        let ffmpeg = ctx.ffmpeg.ok_or_else(|| {
            AppError::msg(
                "converting a video needs FFmpeg, which was not found. Install it from Settings → Screen Recording.",
            )
        })?;
        let temp = temp_beside(path);
        let encoded = crate::recorder::reencode_with_cancel(
            ffmpeg,
            motion,
            &temp,
            target,
            ctx.gif_fps,
            ctx.gif_width,
            ctx.progress,
            Some(ctx.cancel),
        );
        return match encoded {
            Ok(()) => place_file(&temp, path),
            Err(e) => {
                let _ = std::fs::remove_file(&temp);
                Err(e)
            }
        };
    }

    if format.is_image() {
        if format == ConvertFormat::Pdf {
            unreachable!("Pdf is not an image format");
        }
        let image = decode_image(source)?;
        let bytes = encode_image(&image, format)?;
        return write_atomic(path, &bytes);
    }

    match format {
        ConvertFormat::Pdf => {
            if is_image_source(source) {
                let image = decode_image(source)?;
                let rgba = image.to_rgba8();
                let (width, height) = (rgba.width(), rgba.height());
                pdf::render_image_page(width, height, &rgba.into_raw(), path)
            } else {
                pdf::render(&document_of(source)?, path)
            }
        }
        ConvertFormat::Docx => {
            if ctx.cancel.load(Ordering::Relaxed) {
                return Err(cancelled());
            }
            render_docx(&document_of(source)?, path)
        }
        ConvertFormat::Markdown => write_atomic(path, markdown_of(source)?.as_bytes()),
        ConvertFormat::Html => {
            let doc = document_of(source)?;
            write_atomic(path, render_html(&doc, "Kept clip").as_bytes())
        }
        ConvertFormat::Text => write_atomic(path, render_text(&document_of(source)?).as_bytes()),
        ConvertFormat::Rtf => write_atomic(path, render_rtf(&document_of(source)?).as_bytes()),
        // Video formats were handled above, where the moving asset was read.
        ConvertFormat::Mp4 | ConvertFormat::Webm | ConvertFormat::Mov => Err(AppError::msg(
            "this clip has no video to convert",
        )),
        _ => unreachable!("image formats return above"),
    }
}

/// The converted payload as bytes, for a conversion that becomes a new clip.
///
/// Images come back as pixels rather than as a file, because that is what a clip
/// stores; documents come back as their bytes.
pub fn convert_for_clip(
    source: &ClipSource,
    format: ConvertFormat,
) -> Result<ClipConversion> {
    if !is_supported(source, format) {
        return Err(AppError::msg(format!(
            "this clip cannot be converted to {}",
            format.filter_name()
        )));
    }
    match format {
        ConvertFormat::Markdown => Ok(ClipConversion::Text(markdown_of(source)?)),
        ConvertFormat::Html => Ok(ClipConversion::Text(render_html(&document_of(source)?, "Kept clip"))),
        ConvertFormat::Text => Ok(ClipConversion::Text(
            // A file wants its trailing newline; a clip that is only text does not,
            // and dropping it is what lets an unchanged conversion be recognised as
            // one.
            render_text(&document_of(source)?)
                .trim_end()
                .to_string(),
        )),
        // A new clip has nowhere to keep a PDF, a Word file or a re-encoded video:
        // those are file exports only, and the interface does not offer them here.
        ConvertFormat::Pdf
        | ConvertFormat::Docx
        | ConvertFormat::Rtf
        | ConvertFormat::Mp4
        | ConvertFormat::Webm
        | ConvertFormat::Mov => Err(AppError::msg(
            "this format is saved to a file rather than added as a clip",
        )),
        image => {
            let decoded = decode_image(source)?;
            let bytes = encode_image(&decoded, image)?;
            // Re-decoding the result is what makes the new clip hold exactly what
            // the target format produced, not a copy of the original pixels.
            let converted = image::load_from_memory(&bytes)
                .map_err(|e| AppError::msg(format!("the converted image could not be read back: {e}")))?;
            let rgba = converted.to_rgba8();
            Ok(ClipConversion::Image {
                width: rgba.width(),
                height: rgba.height(),
                rgba: rgba.into_raw(),
            })
        }
    }
}

/// What a "convert to a new clip" produced.
pub enum ClipConversion {
    Text(String),
    Image {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
}

/// True when this clip has a payload the target format can describe.
fn is_supported(source: &ClipSource, format: ConvertFormat) -> bool {
    targets(source.kind, &source.files, source.motion.is_some())
        .into_iter()
        .any(|key| key == format.key())
}

fn document_of(source: &ClipSource) -> Result<Doc> {
    if source.kind == ClipKind::Image {
        return Err(AppError::msg("this clip holds an image, not a document"));
    }
    source.document()
}

/// True when the payload is pixels: an image clip, or a file clip holding one
/// picture. A PDF of such a clip is a page showing the picture, not a document.
fn is_image_source(source: &ClipSource) -> bool {
    if source.image.is_some() {
        return true;
    }
    matches!(source.files.as_slice(), [one] if extension_of(one).is_some_and(|ext| IMAGE_EXTENSIONS.contains(&ext.as_str())))
}

/// The Markdown the clip would become.
///
/// The captured HTML is the richer description, so it is converted; without one
/// the body is already Markdown (or plain text, which is Markdown without any
/// markers) and is written unchanged.
fn markdown_of(source: &ClipSource) -> Result<String> {
    if source.kind == ClipKind::Image {
        return Err(AppError::msg("this clip holds an image, not text"));
    }
    Ok(match source.rich_html() {
        Some(html) => htmd::convert(&html).unwrap_or_else(|_| source.text_body().unwrap_or_default()),
        None => source.text_body()?,
    })
}

fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

fn cancelled() -> AppError {
    AppError::msg("the conversion was cancelled")
}

/// The temporary file a conversion writes before it is moved into place.
///
/// It sits beside the destination so the final copy stays on one volume, and it is
/// hidden from the folder listing by its leading dot.
fn temp_beside(path: &Path) -> std::path::PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".to_string());
    path.with_file_name(format!(".{name}.kept-tmp"))
}

/// Writes the finished bytes beside the destination, then moves them into place.
///
/// A conversion that fails half-way therefore never leaves a truncated file where
/// the user's document used to be.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let temp = temp_beside(path);
    std::fs::write(&temp, bytes)?;
    place_file(&temp, path)
}

/// Copies a finished temporary file over the destination and clears the temporary.
fn place_file(temp: &Path, path: &Path) -> Result<()> {
    match std::fs::copy(temp, path) {
        Ok(_) => {
            let _ = std::fs::remove_file(temp);
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(temp);
            Err(e.into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_source(markdown: &str) -> ClipSource {
        ClipSource {
            kind: ClipKind::Text,
            text: Some(markdown.to_string()),
            html: None,
            rtf: None,
            image: None,
            files: Vec::new(),
            motion: None,
        }
    }

    #[test]
    fn a_moving_picture_gets_video_targets_not_document_ones() {
        // A video-backed clip must never be offered a still or a document: that
        // would quietly convert its poster frame.
        let motion = targets(ClipKind::Image, &[], true);
        for expected in ["mp4", "webm", "mov", "webp", "gif"] {
            assert!(motion.contains(&expected), "missing {expected}");
        }
        assert!(!motion.contains(&"png"));
        assert!(!motion.contains(&"pdf"));

        // A text clip that recovered a video is the same case.
        assert!(targets(ClipKind::Text, &[], true).contains(&"mp4"));
    }

    #[test]
    #[ignore = "needs FFmpeg on the machine"]
    fn a_video_re_encodes_into_another_container() {
        let Some(ffmpeg) = crate::recorder::ffmpeg_path(&crate::settings::Settings::default())
        else {
            panic!("FFmpeg is required for this test");
        };
        let dir = tempfile::tempdir().unwrap();
        let source_path = dir.path().join("source.mp4");
        // One second of colour bars is enough to exercise the encoder.
        let status = std::process::Command::new(&ffmpeg)
            .args(["-hide_banner", "-loglevel", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc=size=160x120:rate=15:duration=1")
            .args(["-pix_fmt", "yuv420p", "-c:v", "libx264"])
            .arg(&source_path)
            .status()
            .expect("ffmpeg runs");
        assert!(status.success());

        let source = ClipSource {
            kind: ClipKind::Image,
            text: None,
            html: None,
            rtf: None,
            image: None,
            files: Vec::new(),
            motion: Some(source_path.clone()),
        };

        let cancel = AtomicBool::new(false);
        let ctx = ConvertContext {
            cancel: &cancel,
            progress: &no_progress,
            ffmpeg: Some(ffmpeg.as_path()),
            gif_fps: 12,
            gif_width: 320,
        };

        for format in [ConvertFormat::Webm, ConvertFormat::Gif] {
            let target = dir.path().join(format!("out.{}", format.extension()));
            convert_to_file(&source, format, &target, &ctx)
                .unwrap_or_else(|e| panic!("{}: {e}", format.key()));
            let written = std::fs::read(&target).unwrap();
            assert!(written.len() > 1_000, "{} is too small", format.key());
            // A container names itself in its first bytes, so this proves FFmpeg
            // wrote the format that was asked for.
            let magic = &written[..4];
            match format {
                ConvertFormat::Webm => assert_eq!(magic, [0x1a, 0x45, 0xdf, 0xa3]),
                ConvertFormat::Gif => assert_eq!(magic, *b"GIF8"),
                _ => {}
            }
        }

        // And a document target is refused rather than converting the poster frame.
        let refused = convert_to_file(
            &source,
            ConvertFormat::Png,
            &dir.path().join("out.png"),
            &ctx,
        );
        assert!(refused.is_err());
    }

    #[test]
    fn targets_follow_the_payload_shape() {
        assert!(targets(ClipKind::Text, &[], false).contains(&"pdf"));
        assert!(!targets(ClipKind::Text, &[], false).contains(&"webp"));
        assert!(targets(ClipKind::Image, &[], false).contains(&"pdf"));

        // Only a single file of a known shape is convertible.
        assert!(targets(ClipKind::Files, &["C:\\a\\note.md".into()], false).contains(&"docx"));
        assert!(targets(ClipKind::Files, &["C:\\a\\shot.PNG".into()], false).contains(&"webp"));
        assert!(targets(ClipKind::Files, &["C:\\a\\x.zip".into()], false).is_empty());
        assert!(targets(ClipKind::Files, &["C:\\a.md".into(), "C:\\b.md".into()], false).is_empty());
    }

    #[test]
    fn markdown_keeps_structure_in_every_writer() {
        let source = text_source("# Title\n\nSome **bold** and `code`.\n\n- one\n- two\n");
        let doc = source.document().unwrap();

        let text = render_text(&doc);
        assert!(text.contains("Title"));
        assert!(text.contains("- one"));

        let html = render_html(&doc, "t");
        assert!(html.contains("<h1>Title</h1>"));
        assert!(html.contains("<strong>bold</strong>"));
        assert!(html.contains("<li>one</li>"));

        let rtf = render_rtf(&doc);
        assert!(rtf.starts_with("{\\rtf1"));
        assert!(rtf.contains("{\\b Title}") || rtf.contains("\\b\\fs40 Title"));
    }

    #[test]
    fn html_from_the_clipboard_becomes_rich_markdown() {
        let source = ClipSource {
            kind: ClipKind::Text,
            text: Some("Title\n\nBody".into()),
            html: Some("<h2>Heading</h2><p>A <b>bold</b> word.</p>".into()),
            rtf: None,
            image: None,
            files: Vec::new(),
            motion: None,
        };
        let markdown = markdown_of(&source).unwrap();
        assert!(markdown.contains("## Heading"), "got {markdown:?}");
        assert!(markdown.contains("**bold**"), "got {markdown:?}");

        // And the document writers see the same structure.
        let html = render_html(&source.document().unwrap(), "t");
        assert!(html.contains("<h2>Heading</h2>"));
    }

    #[test]
    fn transparent_png_becomes_a_white_jpeg() {
        let mut rgba = vec![0u8; 4 * 4 * 4];
        // A quarter of the image is a red square; the rest is fully transparent.
        for y in 0..2usize {
            for x in 0..2usize {
                let at = (y * 4 + x) * 4;
                rgba[at..at + 4].copy_from_slice(&[255, 0, 0, 255]);
            }
        }
        let source = ClipSource {
            kind: ClipKind::Image,
            text: None,
            html: None,
            rtf: None,
            image: Some((4, 4, rgba)),
            files: Vec::new(),
            motion: None,
        };
        let bytes = encode_image(&decode_image(&source).unwrap(), ConvertFormat::Jpeg).unwrap();
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgb8();
        // The transparent corner must be white, not black.
        let corner = decoded.get_pixel(3, 3);
        assert!(corner[0] > 240 && corner[1] > 240 && corner[2] > 240, "got {corner:?}");
    }

    #[test]
    fn every_image_target_round_trips() {
        let mut rgba = Vec::new();
        for y in 0..8u8 {
            for x in 0..8u8 {
                rgba.extend_from_slice(&[x * 32, y * 32, 128, 255]);
            }
        }
        let source = ClipSource {
            kind: ClipKind::Image,
            text: None,
            html: None,
            rtf: None,
            image: Some((8, 8, rgba)),
            files: Vec::new(),
            motion: None,
        };
        for format in [
            ConvertFormat::Png,
            ConvertFormat::Jpeg,
            ConvertFormat::Webp,
            ConvertFormat::Gif,
            ConvertFormat::Bmp,
            ConvertFormat::Ico,
            ConvertFormat::Tiff,
        ] {
            let bytes = encode_image(&decode_image(&source).unwrap(), format).unwrap();
            assert!(!bytes.is_empty(), "{} wrote nothing", format.key());
            let decoded = image::load_from_memory(&bytes)
                .unwrap_or_else(|e| panic!("{} is not readable: {e}", format.key()));
            assert!(decoded.width() > 0 && decoded.height() > 0, "{}", format.key());
        }
    }

    #[test]
    fn text_and_image_never_cross_over() {
        let doc = text_source("hello");
        assert!(convert_for_clip(&doc, ConvertFormat::Png).is_err());
        assert!(convert_to_file(&doc, ConvertFormat::Gif, Path::new("ignored.gif"), &ConvertContext::quiet(&AtomicBool::new(false))).is_err());
    }

    #[test]
    fn a_single_file_clip_reads_from_disk() {
        let dir = tempfile::tempdir().unwrap();
        let note = dir.path().join("note.md");
        std::fs::write(&note, "# From a file\r\n\r\nBody.\r\n").unwrap();
        let source = ClipSource {
            kind: ClipKind::Files,
            text: None,
            html: None,
            rtf: None,
            image: None,
            files: vec![note.to_string_lossy().into_owned()],
            motion: None,
        };
        let markdown = markdown_of(&source).unwrap();
        // Line endings are normalised so a Windows file does not carry CRLF into
        // a vault that may sync elsewhere.
        assert!(!markdown.contains('\r'), "CRLF survived: {markdown:?}");
        assert!(markdown.contains("# From a file"));

        let html = render_html(&source.document().unwrap(), "t");
        assert!(html.contains("<h1>From a file</h1>"));
    }

    #[test]
    fn an_html_file_is_read_as_html_not_as_text() {
        let dir = tempfile::tempdir().unwrap();
        let page = dir.path().join("page.html");
        std::fs::write(&page, "<h3>Title</h3><p>A <b>bold</b> word.</p>").unwrap();
        let source = ClipSource {
            kind: ClipKind::Files,
            text: None,
            html: None,
            rtf: None,
            image: None,
            files: vec![page.to_string_lossy().into_owned()],
            motion: None,
        };
        let markdown = markdown_of(&source).unwrap();
        assert!(markdown.contains("### Title"), "got {markdown:?}");
        assert!(markdown.contains("**bold**"), "got {markdown:?}");
    }

    #[test]
    fn pdf_is_a_real_document_with_every_face() {
        let source = text_source(
            "# Report\n\nA paragraph with **bold**, *italic* and `code` in it.\n\n\
             - first item\n- second item\n\n> a quote\n\n```\nfn main() {}\n```\n\n\
             | a | b |\n|---|---|\n| 1 | 2 |\n",
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.pdf");
        convert_to_file(&source, ConvertFormat::Pdf, &path, &ConvertContext::quiet(&AtomicBool::new(false))).unwrap();

        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"%PDF"), "not a PDF");
        // The embedded faces carry their own names; a subset keeps the prefix form
        // `ABCDEF+NotoSans`, so only the family has to appear.
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("NotoSans"), "the font was not embedded");
        assert!(bytes.len() > 5_000, "the PDF is suspiciously empty");
    }

    #[test]
    fn docx_is_a_zip_with_a_document_body() {
        let source = text_source("# Title\n\nBody text with **bold**.\n");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("out.docx");
        convert_to_file(&source, ConvertFormat::Docx, &path, &ConvertContext::quiet(&AtomicBool::new(false))).unwrap();

        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[..2], b"PK", "not a zip archive");
        // `word/document.xml` is where the paragraphs land; the name is stored in
        // the archive's central directory as well, so a plain search finds it.
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut document = String::new();
        use std::io::Read as _;
        archive
            .by_name("word/document.xml")
            .expect("word/document.xml")
            .read_to_string(&mut document)
            .unwrap();
        assert!(document.contains("Title"));
        assert!(document.contains("<w:b/>") || document.contains("<w:b "), "bold was lost");
    }

    #[test]
    fn an_image_becomes_a_pdf_page() {
        let source = ClipSource {
            kind: ClipKind::Image,
            text: None,
            html: None,
            rtf: None,
            image: Some((16, 25, vec![200u8; 16 * 25 * 4])),
            files: Vec::new(),
            motion: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shot.pdf");
        convert_to_file(&source, ConvertFormat::Pdf, &path, &ConvertContext::quiet(&AtomicBool::new(false))).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"%PDF"));
    }

    #[test]
    fn an_image_file_clip_becomes_a_pdf_page_not_an_empty_document() {
        // A picture the user copied in Explorer is a Files clip, and its PDF has to
        // be the picture rather than a blank page from the document writer.
        let png = {
            let image = image::RgbaImage::from_pixel(12, 30, image::Rgba([10, 20, 30, 255]));
            let mut out = Cursor::new(Vec::new());
            DynamicImage::ImageRgba8(image)
                .write_to(&mut out, image::ImageFormat::Png)
                .unwrap();
            out.into_inner()
        };
        let dir = tempfile::tempdir().unwrap();
        let source_path = dir.path().join("shot.png");
        std::fs::write(&source_path, &png).unwrap();
        let source = ClipSource {
            kind: ClipKind::Files,
            text: None,
            html: None,
            rtf: None,
            image: None,
            files: vec![source_path.to_string_lossy().into_owned()],
            motion: None,
        };
        assert!(is_image_source(&source));

        let path = dir.path().join("shot.pdf");
        convert_to_file(&source, ConvertFormat::Pdf, &path, &ConvertContext::quiet(&AtomicBool::new(false))).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"%PDF"));
        // A page holding an image carries an XObject; a text page does not.
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("/XObject") || text.contains("/Image"), "no image in the PDF");
    }
}
