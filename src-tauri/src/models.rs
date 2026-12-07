//! Domain types shared by storage, capture and the IPC layer.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClipKind {
    Text,
    Image,
    Files,
}

impl ClipKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            ClipKind::Text => "text",
            ClipKind::Image => "image",
            ClipKind::Files => "files",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "text" => Some(ClipKind::Text),
            "image" => Some(ClipKind::Image),
            "files" => Some(ClipKind::Files),
            _ => None,
        }
    }
}

/// A decoded clipboard payload, before it is hashed and persisted.
#[derive(Debug, Clone)]
pub enum ClipContent {
    Text(String),
    Image {
        width: u32,
        height: u32,
        /// Tightly packed RGBA8, `width * height * 4` bytes.
        rgba: Vec<u8>,
    },
    Files(Vec<String>),
}

impl ClipContent {
    pub const fn kind(&self) -> ClipKind {
        match self {
            ClipContent::Text(_) => ClipKind::Text,
            ClipContent::Image { .. } => ClipKind::Image,
            ClipContent::Files(_) => ClipKind::Files,
        }
    }
}

/// A row of `clips` exactly as stored. The `*_nonce` columns are legacy: they are
/// NULL for plain-text rows and only set on rows an older build encrypted.
#[derive(Debug, Clone)]
pub struct ClipRow {
    pub id: i64,
    pub kind: ClipKind,
    pub byte_size: i64,
    pub char_count: i64,
    pub file_count: i64,
    pub preview: Option<Vec<u8>>,
    pub preview_nonce: Option<Vec<u8>>,
    pub body: Option<Vec<u8>>,
    pub body_nonce: Option<Vec<u8>>,
    pub files: Option<Vec<u8>>,
    pub files_nonce: Option<Vec<u8>>,
    pub image_path: Option<String>,
    pub thumb_path: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub source_app: Option<String>,
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub copy_count: i64,
    /// Recognised text, stored as plain UTF-8.
    pub ocr_text: Option<Vec<u8>>,
    pub ocr_nonce: Option<Vec<u8>>,
    /// Rich flavours captured alongside the plain body.
    pub html: Option<Vec<u8>>,
    pub html_nonce: Option<Vec<u8>>,
    pub rtf: Option<Vec<u8>>,
    pub rtf_nonce: Option<Vec<u8>>,
    /// A user-authored note.
    pub note: Option<Vec<u8>>,
    pub note_nonce: Option<Vec<u8>>,
    /// Credential confidence from capture time.
    pub secret_level: Option<String>,
    /// How many faces the detector found, once it has run.
    pub face_count: i64,
    /// 1 once the detector has looked at this image, 0 while it is pending.
    pub face_state: i64,
    /// True when this clip's image, thumbnail and animation are ciphertext.
    pub media_sealed: bool,
    /// The address a recovered video was fetched from, when the page named one.
    /// Never written for a secret clip: this column is plaintext.
    pub motion_url: Option<String>,
    /// The link exactly as it was copied, when tracking parameters were stripped
    /// before the row was written. Plaintext like `motion_url`, and cleared when a
    /// clip is sealed for the same reason.
    pub original_url: Option<String>,
}

/// What the history list needs. Deliberately excludes the full body so that
/// rendering a few hundred rows never ships megabytes of text over IPC.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipSummary {
    pub id: i64,
    pub kind: ClipKind,
    pub preview: String,
    pub byte_size: i64,
    pub source_app: Option<String>,
    pub pinned: bool,
    pub created_at: i64,
    pub updated_at: i64,
    pub copy_count: i64,
    pub width: Option<i64>,
    pub height: Option<i64>,
    /// Media file names served by the `media` URI scheme; the frontend turns these
    /// into real URLs with `convertFileSrc`. `None` for non-image clips.
    pub thumb_file: Option<String>,
    pub image_file: Option<String>,
    /// True when the clip's media is encrypted *and* the vault is locked, so the
    /// image cannot be shown. The frontend draws a lock instead of a broken frame.
    pub media_locked: bool,
    pub file_count: i64,
    pub char_count: i64,
    /// How many paste-stack items splitting this text clip would produce. Zero for
    /// clips that are not text, are sealed, or have a single line, so the menu can
    /// leave the action out rather than offering one that fails.
    pub split_item_count: i64,
    /// True when an image clip has recognised, non-empty text.
    pub has_ocr: bool,
    /// True when the user attached a note to the clip.
    pub has_note: bool,
    /// For text clips whose whole payload is a color code: the normalised
    /// `#rrggbb` value. Purely derived, never stored.
    pub color: Option<String>,
    /// Derived shape of the payload: "color", "url", "email", "path" or "json".
    pub content_kind: Option<String>,
    /// Absolute path of the stored image, so the UI can hand it to Explorer or a
    /// drag-and-drop target without knowing where the data folder lives.
    pub image_path: Option<String>,
    /// The originals a file clip was copied from, so the list can offer their
    /// paths and preview a file that is a picture without reading the payload.
    pub file_paths: Vec<String>,
    /// True when an animated GIF or a video was recovered for this image clip, so
    /// copying it publishes the file rather than the rasterised first frame.
    pub animated: bool,
    /// True when that recovered asset is a video, so the interface renders a
    /// player instead of an animated image.
    pub video: bool,
    /// True while a GIF or video is still being fetched for this clip. Lets the
    /// interface say "downloading" instead of looking like a plain link.
    pub motion_pending: bool,
    /// The address the video was served from, so the context menu can offer it.
    /// `None` for a clip with no video, or one whose source was never recorded.
    pub video_url: Option<String>,
    pub collection_ids: Vec<i64>,
    pub tags: Vec<String>,
    /// Confidence that the payload holds a credential: "low", "medium" or "high".
    /// Stored in plaintext so the list can warn without decrypting the clip.
    pub secret_level: Option<String>,
    /// Faces the detector found in an image clip; 0 for everything else.
    pub face_count: i64,
    /// True when this link was stored after tracking parameters were stripped, so
    /// the menu can offer "Copy uncleaned URL".
    pub url_cleaned: bool,
    /// True when a text clip carries HTML/RTF captured next to its plain text, so
    /// "Save styled copy…" is worth offering.
    pub has_rich: bool,
    /// The formats this clip can be rewritten as, in menu order. Decided here so
    /// the interface never offers a conversion that would fail; empty for a clip
    /// whose payload no writer understands, such as a folder of mixed files.
    pub convert_targets: Vec<String>,
}

/// A summary plus the payload needed to actually use the clip.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipDetail {
    #[serde(flatten)]
    pub summary: ClipSummary,
    /// Present for text clips.
    pub text: Option<String>,
    /// Present for file clips.
    pub file_paths: Vec<String>,
    /// Text recognised in an image clip, when there is any.
    pub ocr_text: Option<String>,
    /// A free-form note the user attached to the clip.
    pub note: Option<String>,
    /// The link exactly as it was copied, when tracking parameters were stripped
    /// from it. This is what "Copy uncleaned URL" hands back.
    pub uncleaned_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RichText {
    pub html: Option<String>,
    pub rtf: Option<String>,
}

/// One row of the `::` auto-complete popup.
///
/// Deliberately small: the popup is ten single-line rows, so shipping whole clip
/// bodies over IPC for it would cost far more than it shows.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuickItem {
    /// The clip to paste. Emoji rows are built in the interface, where the emoji
    /// names live, and carry `0`.
    pub id: i64,
    pub kind: ClipKind,
    /// The one line the row shows.
    pub label: String,
    /// Where it came from, shown small at the end of the row.
    pub detail: Option<String>,
    /// True when the clip is sealed and shows a placeholder instead of its text.
    pub secret: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipPage {
    pub items: Vec<ClipSummary>,
    /// Number of clips matching the filter irrespective of paging.
    pub total: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Collection {
    pub id: i64,
    pub name: String,
    pub color: Option<String>,
    /// Archive collections keep their clips out of the ordinary history views and
    /// out of every bulk delete.
    pub archived: bool,
    pub clip_count: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tag {
    pub id: i64,
    pub name: String,
    pub color: Option<String>,
    pub clip_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub total: i64,
    pub pinned: i64,
    pub images: i64,
    pub files: i64,
    /// File-list clips that begin with a picture, which the Images view also lists.
    pub image_files: i64,
    /// Clips that only live in an archive collection, so the history counts above
    /// can stay a picture of the active window.
    pub archived: i64,
    /// Text clips whose payload is a single color code.
    pub colors: i64,
    pub media_bytes: i64,
    pub database_bytes: i64,
}

/// Which clips a query should consider. Mirrors the sidebar selection in the UI.
///
/// `default` matters here: the frontend sends partial filters such as `{}` or
/// `{ "kind": "text" }`, and without it serde would demand every field, making
/// every list request fail.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ClipFilter {
    /// Restrict to a single kind.
    pub kind: Option<ClipKind>,
    /// Restrict to clips filed under this collection.
    pub collection_id: Option<i64>,
    /// Restrict to clips carrying this tag.
    pub tag: Option<String>,
    /// Restrict to pinned clips.
    pub pinned_only: bool,
    /// Restrict to text clips that are a single color code.
    pub colors_only: bool,
    /// Reach clips filed in archive collections, which are hidden by default.
    pub include_archived: bool,
    /// Case-insensitive substring match against the source application.
    pub app: Option<String>,
    /// Only clips captured before this Unix-millisecond timestamp.
    pub before: Option<i64>,
    /// Only clips captured on or after this Unix-millisecond timestamp, which is
    /// the start of the day the `day:` picker chose.
    pub day_start: Option<i64>,
    /// Only clips captured before this Unix-millisecond timestamp: the next
    /// midnight after `day_start`.
    pub day_end: Option<i64>,
    /// Exact color match, for the `color:` search operator.
    pub color: Option<String>,
    /// Derived payload shape ("url", "email", "path", "json"), for `type:`.
    pub content_kind: Option<String>,
    /// Restrict to clips flagged as credential-like.
    pub secrets_only: bool,
    /// Restrict to image clips the detector found a face in.
    pub faces_only: bool,
    /// Restrict to image clips backed by a recovered animation.
    pub animated_only: bool,
    /// Restrict to clips whose recovered asset is a GIF (and not a video).
    pub gif_only: bool,
    /// Restrict to clips whose recovered asset is a video.
    pub video_only: bool,
    /// Order by recency alone, ignoring the pinned-first rule.
    ///
    /// The `::` popup needs this: its first row has to be the clip copied a moment
    /// ago, not a clip the user pinned weeks earlier.
    pub recency_first: bool,
}

/// One item in the paste stack.
///
/// An item is either a stored clip or a literal line split out of a text clip, so
/// exactly one of the two payload fields is filled. The interface renders both as
/// one numbered queue.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackEntry {
    /// Row id, unique for the life of the item. Removing uses this rather than an
    /// ordinal, so a removal cannot renumber anything else.
    pub id: i64,
    /// Present for a queued clip.
    pub clip: Option<ClipSummary>,
    /// Present for a line split out of a text clip.
    pub text: Option<String>,
}

/// What a text clip's split produced.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitOutcome {
    /// How many items the split found in the clip.
    pub total: usize,
    /// How many of them were queued, which is fewer when the stack fills up.
    pub queued: usize,
}

/// What "Copy all" put into one clipboard record.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackCopyOutcome {
    /// Stack items that made it into the record.
    pub items: usize,
    /// Images carried inside the rich-text flavours.
    pub images: usize,
    /// Images that only contributed their path (too large, or no file on disk).
    pub skipped: usize,
}

/// What a drop onto the Stacks window took: the clips queued, and the queue size
/// afterwards.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StackDropOutcome {
    /// Clips this drop pushed onto the queue.
    pub queued: usize,
    /// The whole queue after the push.
    pub total: usize,
}

/// The row a typed clip was stored as, and whether it was new.
///
/// Auto-save needs the distinction: typing text that is already in the history
/// must not start rewriting that older clip.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TypedClipOutcome {
    pub id: i64,
    pub created: bool,
}

/// Insert payload produced by capture.
#[derive(Debug, Clone)]
pub struct NewClip {
    pub content: ClipContent,
    pub content_hash: String,
    pub source_app: Option<String>,
    /// Lowercased text used only by the in-memory search index.
    pub search_text: String,
    pub preview: String,
    /// Rich flavours offered by the source application alongside plain text.
    pub html: Option<String>,
    pub rtf: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The UI sends partial filters (`{}` for "All clips", `{"kind":"text"}` for a
    /// sidebar entry). If `ClipFilter` ever loses `#[serde(default)]` every list
    /// request fails at runtime with "missing field", which no compiler catches.
    #[test]
    fn partial_filters_deserialize() {
        let empty: ClipFilter = serde_json::from_str("{}").expect("an empty filter must be valid");
        assert!(empty.kind.is_none());
        assert!(!empty.pinned_only);

        let by_kind: ClipFilter =
            serde_json::from_str(r#"{"kind":"image"}"#).expect("kind-only filter");
        assert_eq!(by_kind.kind, Some(ClipKind::Image));
        assert!(!by_kind.pinned_only);

        let pinned: ClipFilter =
            serde_json::from_str(r#"{"pinnedOnly":true}"#).expect("pinned-only filter");
        assert!(pinned.pinned_only);

        let in_collection: ClipFilter =
            serde_json::from_str(r#"{"collectionId":7}"#).expect("collection filter");
        assert_eq!(in_collection.collection_id, Some(7));

        let tagged: ClipFilter = serde_json::from_str(r#"{"tag":"ops"}"#).expect("tag filter");
        assert_eq!(tagged.tag.as_deref(), Some("ops"));
    }

    #[test]
    fn filters_serialize_with_camel_case_keys() {
        let json = serde_json::to_string(&ClipFilter {
            pinned_only: true,
            collection_id: Some(3),
            ..Default::default()
        })
        .unwrap();
        assert!(json.contains("\"pinnedOnly\""), "got {json}");
        assert!(json.contains("\"collectionId\""), "got {json}");
    }

    #[test]
    fn clip_kind_round_trips_through_serde() {
        for kind in [ClipKind::Text, ClipKind::Image, ClipKind::Files] {
            let json = serde_json::to_string(&kind).unwrap();
            assert_eq!(serde_json::from_str::<ClipKind>(&json).unwrap(), kind);
        }
        assert_eq!(serde_json::to_string(&ClipKind::Files).unwrap(), "\"files\"");
    }
}
