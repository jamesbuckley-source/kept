//! SQLite-backed clip storage.
//!
//! Layout notes:
//!
//! * Clip columns (`preview`, `body`, `files`, `ocr_text`, `html`, `rtf`, `note`)
//!   hold plain text. Encryption was removed; rows written by older builds are
//!   migrated to plain text once at startup using the legacy key file.
//! * Reads never touch SQLite on the hot path. Startup materialises a compact
//!   in-memory projection of every clip (metadata + normalised search text), and
//!   list/search/filter all run against that. Writes go to SQLite first, then the
//!   projection is refreshed. At clipboard-history scale this trades a few MB of
//!   RAM for search that responds within a keystroke.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use parking_lot::{Mutex, RwLock};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::crypto::{Cipher, load_master_key};
use crate::error::{AppError, Result};
use crate::hashing;
use crate::markdown::{self, MarkdownExport};
use crate::media::{self, ImageFiles};
use crate::models::{
    ClipContent, ClipDetail, ClipFilter, ClipKind, ClipPage, ClipRow, ClipSummary, Collection,
    NewClip, RichText, StackEntry, Stats, Tag,
};
use crate::search::{self, Query};
use crate::settings::{self, Settings};

const SCHEMA_VERSION: &str = "8";

/// Marks the one-time reset of `hideOnBlur` to its new default.
const FOCUS_HIDE_RESET_KEY: &str = "focus_hide_reset_v2";

/// Marks the one-time backfill of `setupComplete` for installations that predate
/// the first-run wizard.
const SETUP_BACKFILL_KEY: &str = "setup_backfill_v1";

/// Name of the hidden archive that holds clips saved to the GIF shelf.
const SAVED_GIFS_COLLECTION: &str = "Saved GIFs";

/// Remembers the id of [`SAVED_GIFS_COLLECTION`] so it is created exactly once,
/// independently of its name.
const SAVED_GIFS_KEY: &str = "saved_gifs_collection";

/// The permanent archive holding notes written with Add Clip Note.
///
/// It is an archive rather than a flag on the clip, so retention, bulk deletes and
/// the archive-hiding rules all keep notes without a rule of their own.
const CLIP_NOTES_COLLECTION: &str = "Clip notes";

/// Remembers the id of [`CLIP_NOTES_COLLECTION`], so a rename cannot orphan it.
const CLIP_NOTES_KEY: &str = "clip_notes_collection";

/// Clips larger than this are indexed by preview only, so that startup does not
/// have to decrypt an unbounded amount of text.
const SEARCH_BODY_LIMIT: i64 = 256 * 1024;

/// Upper bound for a clip note. Notes are annotations, not payloads.
pub const MAX_NOTE_CHARS: usize = 4_000;

/// Said whenever a save needs pixels or text the locked vault cannot decrypt.
const UNLOCK_TO_SAVE: &str = "this clip is encrypted; unlock the vault to save it";

/// What a saved clip is written as.
///
/// The format follows the clip's shape rather than being guessed at the last
/// moment: a link becomes a shortcut, a colour a CSS custom property, a moving
/// clip its own GIF or video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveFormat {
    Text,
    Markdown,
    Html,
    Css,
    Url,
    Json,
    Image,
    Motion,
}

impl SaveFormat {
    pub fn parse(raw: &str) -> Result<Self> {
        Ok(match raw {
            "text" => Self::Text,
            "markdown" => Self::Markdown,
            "html" => Self::Html,
            "css" => Self::Css,
            "url" => Self::Url,
            "json" => Self::Json,
            "image" => Self::Image,
            "motion" => Self::Motion,
            other => return Err(AppError::msg(format!("unknown save format `{other}`"))),
        })
    }
}

/// The files a save wrote, and the file-clip originals that were no longer there.
#[derive(Debug, Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveReport {
    pub written: Vec<String>,
    pub missing: Vec<String>,
}

impl SaveReport {
    fn push_written(&mut self, path: &Path) {
        self.written.push(path.to_string_lossy().into_owned());
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS clips (
  id             INTEGER PRIMARY KEY AUTOINCREMENT,
  kind           TEXT    NOT NULL,
  content_hash   TEXT    NOT NULL,
  byte_size      INTEGER NOT NULL DEFAULT 0,
  char_count     INTEGER NOT NULL DEFAULT 0,
  file_count     INTEGER NOT NULL DEFAULT 0,
  preview        BLOB,
  preview_nonce  BLOB,
  body           BLOB,
  body_nonce     BLOB,
  files          BLOB,
  files_nonce    BLOB,
  image_path     TEXT,
  thumb_path     TEXT,
  width          INTEGER,
  height         INTEGER,
  source_app     TEXT,
  pinned         INTEGER NOT NULL DEFAULT 0,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL,
  copy_count     INTEGER NOT NULL DEFAULT 1,
  ocr_text       BLOB,
  ocr_nonce      BLOB,
  ocr_state      INTEGER NOT NULL DEFAULT 0,
  html           BLOB,
  html_nonce     BLOB,
  rtf            BLOB,
  rtf_nonce      BLOB,
  note           BLOB,
  note_nonce     BLOB,
  secret_level   TEXT,
  face_count     INTEGER NOT NULL DEFAULT 0,
  face_state     INTEGER NOT NULL DEFAULT 0,
  motion_url     TEXT,
  duration_ms    INTEGER,
  -- The address a link was copied from, when its tracking parameters were
  -- stripped before the row was written. NULL for everything else.
  original_url   TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_clips_hash  ON clips(content_hash);
CREATE INDEX        IF NOT EXISTS idx_clips_order ON clips(pinned, updated_at DESC);
CREATE INDEX        IF NOT EXISTS idx_clips_kind  ON clips(kind);

CREATE TABLE IF NOT EXISTS collections (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  name       TEXT    NOT NULL,
  color      TEXT,
  archived   INTEGER NOT NULL DEFAULT 0,
  created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_collections_name ON collections(name COLLATE NOCASE);

CREATE TABLE IF NOT EXISTS clip_collections (
  clip_id       INTEGER NOT NULL REFERENCES clips(id)       ON DELETE CASCADE,
  collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
  PRIMARY KEY (clip_id, collection_id)
);
CREATE INDEX IF NOT EXISTS idx_clip_collections_col ON clip_collections(collection_id, clip_id);

CREATE TABLE IF NOT EXISTS tags (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  name       TEXT    NOT NULL,
  color      TEXT,
  created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_tags_name ON tags(name COLLATE NOCASE);

CREATE TABLE IF NOT EXISTS clip_tags (
  clip_id INTEGER NOT NULL REFERENCES clips(id) ON DELETE CASCADE,
  tag_id  INTEGER NOT NULL REFERENCES tags(id)  ON DELETE CASCADE,
  PRIMARY KEY (clip_id, tag_id)
);
CREATE INDEX IF NOT EXISTS idx_clip_tags_tag ON clip_tags(tag_id, clip_id);

-- The extracted colour scheme, kept beside the clip so it is computed once and
-- not carried in every list query.
CREATE TABLE IF NOT EXISTS clip_palettes (
  clip_id INTEGER PRIMARY KEY REFERENCES clips(id) ON DELETE CASCADE,
  colors  TEXT    NOT NULL
);

CREATE TABLE IF NOT EXISTS settings (
  key   TEXT PRIMARY KEY,
  value TEXT NOT NULL
);

-- The paste stack: an ordered queue of items pasted one at a time. An item is
-- either a clip or a literal line split out of a text clip, never both, which is
-- what the CHECK enforces.
CREATE TABLE IF NOT EXISTS paste_stack (
  id       INTEGER PRIMARY KEY AUTOINCREMENT,
  clip_id  INTEGER REFERENCES clips(id) ON DELETE CASCADE,
  text     TEXT,
  added_at INTEGER NOT NULL,
  CHECK ((clip_id IS NULL) <> (text IS NULL))
);
"#;

/// Most items the paste stack will hold. A stack is a short run of things to
/// paste, not a second history; the cap exists so a mis-click on a large
/// collection cannot queue thousands.
pub const STACK_LIMIT: usize = 500;

// The hash column is intentionally absent: nothing that builds a `ClipRow` needs
// it, and de-duplication is resolved by its own targeted query.
/// Clips filed in an archive collection are invisible to every bulk operation.
const NOT_ARCHIVED: &str = "id NOT IN (SELECT clip_id FROM clip_collections \
     WHERE collection_id IN (SELECT id FROM collections WHERE archived = 1))";

const CLIP_COLUMNS: &str = "id, kind, byte_size, char_count, file_count, \
     preview, preview_nonce, body, body_nonce, files, files_nonce, \
     image_path, thumb_path, width, height, source_app, pinned, created_at, updated_at, copy_count, \
     ocr_text, ocr_nonce, html, html_nonce, rtf, rtf_nonce, note, note_nonce, secret_level, \
     face_count, face_state, media_sealed, motion_url, original_url";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertOutcome {
    Inserted(i64),
    /// Identical content was already stored; the existing row was promoted.
    Duplicate(i64),
}

/// The in-memory projection of one clip.
#[derive(Debug, Clone)]
struct IndexedClip {
    summary: ClipSummary,
    search: String,
    /// Whether this clip's media is ciphertext on disk. Kept here because every
    /// media request asks, and answering it from SQLite meant taking the database
    /// mutex once per thumbnail.
    media_sealed: bool,
}

#[derive(Debug, Default)]
struct State {
    settings: Settings,
    clips: HashMap<i64, IndexedClip>,
    /// Collections marked as archives. Their clips are hidden from the ordinary
    /// history views, cleared only through the collection itself.
    archived: HashSet<i64>,
    /// The system-owned archive behind the GIF shelf, when it exists.
    saved_gifs: Option<i64>,
    /// The system-owned archive holding Add Clip Note notes, when it exists.
    notes: Option<i64>,
}

pub struct Store {
    conn: Mutex<Connection>,
    state: RwLock<State>,
    /// Ids whose moving asset is being fetched right now. In memory only: a fetch
    /// does not survive a restart, so neither does the flag.
    motion_pending: RwLock<HashSet<i64>>,
    /// The unwrapped data key while the vault is open; `None` when it is locked
    /// or when no vault has been made, in which case sealed rows cannot be read.
    vault: RwLock<Option<crate::vault::VaultKey>>,
    media_dir: PathBuf,
    db_path: PathBuf,
    /// Holds the throwaway directory alive when the store is a test fixture.
    #[cfg(test)]
    fixture: Option<tempfile::TempDir>,
}

impl Store {
    pub fn open(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        let media_dir = data_dir.join("media");
        std::fs::create_dir_all(&media_dir)?;

        let db_path = data_dir.join("copypaste.db");
        let key_path = data_dir.join("key.bin");
        // Encryption has been removed. A key file only exists on installations
        // created by an older build, where it is used once to rewrite the history
        // as plain text below.
        let legacy_cipher = if key_path.exists() {
            match load_master_key(&key_path) {
                Ok(key) => Some(Cipher::new(&key)),
                Err(e) => {
                    log::warn!("legacy key could not be read: {e}");
                    None
                }
            }
        } else {
            None
        };

        let conn = Connection::open(&db_path)?;
        // A synced or otherwise busy data folder refuses a lock for a moment while
        // the sync client uploads, and SQLite reports that as "database is locked",
        // or — when the lock file moves underneath it — as "locking protocol", which
        // used to surface in the window as an error banner. Waiting is the fix: a
        // query that arrives during that moment now takes a little longer instead.
        conn.execute_batch("PRAGMA busy_timeout = 8000;")?;
        // The write-ahead log is only safe where a memory-mapped shared file behaves,
        // which a streamed cloud drive and a FAT volume do not promise. There WAL is
        // what produced "locking protocol" under load, so those folders keep the
        // rollback journal instead.
        let wal = folder_supports_wal(&db_path);
        let mode: String = if wal {
            conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?
        } else {
            log::info!(
                "the history folder is on a streamed or FAT volume; keeping a rollback journal"
            );
            conn.query_row("PRAGMA journal_mode = TRUNCATE", [], |row| row.get(0))?
        };
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        // NORMAL is only safe once the log is a WAL: a rollback journal leaves the
        // database half-written if the machine dies mid-commit.
        if mode.eq_ignore_ascii_case("wal") {
            conn.execute_batch("PRAGMA synchronous = NORMAL;")?;
        } else {
            conn.execute_batch("PRAGMA synchronous = FULL;")?;
        }
        migrate(&conn)?;
        migrate_encrypted_rows(&conn, legacy_cipher.as_ref(), &key_path)?;

        let loaded = settings::load(&conn)?;
        let store = Store {
            conn: Mutex::new(conn),
            state: RwLock::new(State {
                settings: loaded,
                clips: HashMap::new(),
                archived: HashSet::new(),
                saved_gifs: None,
                notes: None,
            }),
            vault: RwLock::new(None),
            motion_pending: RwLock::new(HashSet::new()),
            media_dir,
            db_path,
            #[cfg(test)]
            fixture: None,
        };
        store.rebuild_index()?;
        Ok(store)
    }

    pub fn media_dir(&self) -> &Path {
        &self.media_dir
    }

    /// The moving asset kept for an image clip: a recovered GIF or a video.
    ///
    /// A video is preferred when both exist, because a page that offered both was
    /// offering one asset and the MP4 is the one that keeps its quality.
    pub fn motion(&self, id: i64) -> Option<(crate::animated::MotionKind, PathBuf)> {
        use crate::animated::MotionKind;
        for kind in [MotionKind::Video, MotionKind::Gif] {
            let path = self.media_dir.join(format!("{id}.{}", kind.extension()));
            if path.is_file() {
                return Some((kind, path));
            }
        }
        None
    }

    /// Path of the moving asset, for the copy path that publishes it as a file.
    /// Returns the cached summary of one clip, if it exists.
    pub fn summary(&self, id: i64) -> Option<ClipSummary> {
        self.state
            .read()
            .clips
            .get(&id)
            .map(|clip| clip.summary.clone())
    }

    pub fn motion_path(&self, id: i64) -> Option<PathBuf> {
        self.motion(id).map(|(_, path)| path)
    }

    /// Path of the moving asset when it is a video, which is what the context
    /// menu's "Copy Video File" publishes on its own.
    pub fn video_path(&self, id: i64) -> Option<PathBuf> {
        self.motion(id)
            .filter(|(kind, _)| kind.is_video())
            .map(|(_, path)| path)
    }

    /// Remembers the address a video was fetched from, so copying its link later
    /// does not depend on the page still being open.
    ///
    /// A secret clip is skipped: this column is plaintext, and a secret's payload
    /// must not sit readable beside its ciphertext.
    pub fn set_motion_url(&self, id: i64, url: &str) -> Result<()> {
        {
            let conn = self.conn.lock();
            conn.execute(
                "UPDATE clips SET motion_url = ?2 \
                 WHERE id = ?1 AND secret_level IS NULL AND media_sealed = 0",
                params![id, url],
            )?;
        }
        self.refresh_entry(id)
    }

    /// The address a clip's video came from, when one was recorded.
    pub fn video_url(&self, id: i64) -> Option<String> {
        self.state
            .read()
            .clips
            .get(&id)
            .and_then(|clip| clip.summary.video_url.clone())
    }

    /// Playing time of a clip's video, in milliseconds.
    ///
    /// Measured from the file the first time it is asked for and remembered
    /// afterwards, so the properties pane costs one read per video rather than one
    /// per selection. `None` for a clip with no video, a sealed one, or a file whose
    /// header cannot be read.
    pub fn video_duration_ms(&self, id: i64) -> Result<Option<i64>> {
        let known: Option<i64> = {
            let conn = self.conn.lock();
            conn.query_row(
                "SELECT duration_ms FROM clips WHERE id = ?1",
                params![id],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten()
        };
        if known.is_some() {
            return Ok(known);
        }

        let Some((kind, path)) = self.motion(id) else {
            return Ok(None);
        };
        if !kind.is_video() {
            return Ok(None);
        }
        let name = format!("{id}.{}", kind.extension());
        // A sealed file is ciphertext; measuring it would only produce nonsense.
        if self.media_is_sealed(&name) {
            return Ok(None);
        }
        let Some(measured) = crate::media::video_duration_ms(&path) else {
            return Ok(None);
        };
        let measured = measured.min(i64::MAX as u64) as i64;
        {
            let conn = self.conn.lock();
            conn.execute(
                "UPDATE clips SET duration_ms = ?2 WHERE id = ?1",
                params![id, measured],
            )?;
        }
        self.refresh_entry(id)?;
        Ok(Some(measured))
    }

    /// True when that asset is a video rather than a GIF, which decides whether a
    /// copy also publishes the link the movie came from.
    pub fn is_video_clip(&self, id: i64) -> bool {
        matches!(
            self.motion(id),
            Some((crate::animated::MotionKind::Video, _))
        )
    }

    /// Marks a clip as waiting for its movie, so the interface can say so.
    pub fn set_motion_pending(&self, id: i64, pending: bool) {
        let mut ids = self.motion_pending.write();
        if pending {
            ids.insert(id);
        } else {
            ids.remove(&id);
        }
    }

    fn motion_is_pending(&self, id: i64) -> bool {
        self.motion_pending.read().contains(&id)
    }

    /// Rebuilds one clip's projection after a flag outside SQLite changed.
    pub fn refresh(&self, id: i64) -> Result<()> {
        self.refresh_entry(id)
    }

    /// Stores the picture fetched for a link clip, replacing any earlier one.
    ///
    /// It lives in `thumb_path` — the column an image clip's thumbnail uses — so
    /// every path that already shows or deletes a clip's media picks it up with no
    /// further changes. A secret clip's preview joins the rest of its media sealed.
    pub fn attach_link_preview(&self, id: i64, png: &[u8]) -> Result<String> {
        let sealed = {
            let conn = self.conn.lock();
            conn.query_row(
                "SELECT media_sealed FROM clips WHERE id = ?1 AND kind = 'text'",
                params![id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("link clip {id}")))?
                != 0
        };
        let name = format!("{}.thumb.png", uuid::Uuid::new_v4().simple());
        let path = self.media_dir.join(&name);
        std::fs::create_dir_all(&self.media_dir)?;
        if sealed {
            let key = self
                .vault_key()
                .ok_or_else(|| AppError::msg("unlock the vault to store a preview on a secret clip"))?;
            std::fs::write(&path, key.seal(png)?)?;
        } else {
            std::fs::write(&path, png)?;
        }
        let previous = match self.set_link_preview_path(id, &name) {
            Ok(previous) => previous,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        };
        if let Some(previous) = previous.filter(|old| old != &name) {
            let _ = std::fs::remove_file(self.media_dir.join(previous));
        }
        self.refresh_entry(id)?;
        Ok(name)
    }

    /// Points a link clip at a preview file (or clears it), returning the previous
    /// name so the caller can delete the file it replaced.
    fn set_link_preview_path(&self, id: i64, name: &str) -> Result<Option<String>> {
        let conn = self.conn.lock();
        let previous = conn
            .query_row(
                "SELECT thumb_path FROM clips WHERE id = ?1 AND kind = 'text'",
                params![id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .ok_or_else(|| AppError::NotFound(format!("link clip {id}")))?;
        conn.execute(
            "UPDATE clips SET thumb_path = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(previous)
    }

    /// Stores the recovered asset next to the clip's still frame and folds the
    /// new state into the projection so the next copy publishes it as a file.
    pub fn attach_motion(
        &self,
        id: i64,
        kind: crate::animated::MotionKind,
        bytes: &[u8],
    ) -> Result<()> {
        let path = self
            .media_dir
            .join(format!("{id}.{}", kind.extension()));
        // A secret clip's media is ciphertext, so a new asset joins it sealed
        // rather than being the one readable file left in the folder.
        let sealed = {
            let conn = self.conn.lock();
            conn.query_row(
                "SELECT media_sealed FROM clips WHERE id = ?1",
                params![id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(0)
                != 0
        };
        if sealed {
            let key = self
                .vault_key()
                .ok_or_else(|| AppError::msg("unlock the vault to attach media to a secret clip"))?;
            std::fs::write(&path, key.seal(bytes)?)?;
        } else {
            std::fs::write(&path, bytes)?;
        }
        if let Err(e) = self.refresh_entry(id) {
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        Ok(())
    }

    pub fn data_dir(&self) -> &Path {
        self.db_path.parent().unwrap_or(Path::new("."))
    }

    /// Writes a consistent copy of the database to `target`.
    ///
    /// Used when the user moves the data folder: copying the file directly could
    /// catch a half-written WAL, while `VACUUM INTO` produces a single compact
    /// snapshot without interrupting reads.
    pub fn vacuum_into(&self, target: &Path) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("VACUUM INTO ?1", params![target.to_string_lossy()])?;
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.state.read().clips.is_empty()
    }

    /// Number of clips in history, irrespective of filters.
    pub fn total(&self) -> usize {
        self.state.read().clips.len()
    }

    /// Rebuilds the whole projection from SQLite. Called once at startup.
    fn rebuild_index(&self) -> Result<()> {
        let (rows, collections, tags, archived, saved_gifs, notes) = {
            let conn = self.conn.lock();
            let rows = query_clips(&conn, None)?;
            let (collections, tags) = load_all_links(&conn)?;
            let archived = load_archived_collections(&conn)?;
            let saved_gifs = load_archive_id(&conn, SAVED_GIFS_KEY)?;
            let notes = load_archive_id(&conn, CLIP_NOTES_KEY)?;
            (rows, collections, tags, archived, saved_gifs, notes)
        };

        let mut index = HashMap::with_capacity(rows.len());
        let mut failures = 0usize;
        for row in rows {
            let collections = collections.get(&row.id).cloned().unwrap_or_default();
            let tags = tags.get(&row.id).cloned().unwrap_or_default();
            match self.build_entry(row.clone(), collections, tags) {
                Ok(entry) => {
                    index.insert(row.id, entry);
                }
                Err(e) => {
                    // A clip sealed with a different key must not take down startup.
                    failures += 1;
                    log::warn!("skipping clip {} while indexing: {e}", row.id);
                }
            }
        }
        if failures > 0 {
            log::warn!("{failures} clip(s) could not be decrypted and were not indexed");
        }

        self.state.write().clips = index;
        self.state.write().archived = archived;
        self.state.write().saved_gifs = saved_gifs;
        self.state.write().notes = notes;
        Ok(())
    }

    /// Re-reads one clip from SQLite into the projection.
    fn refresh_entry(&self, id: i64) -> Result<()> {
        let (row, collections, tags) = {
            let conn = self.conn.lock();
            let row = load_clip_row(&conn, id)?;
            let collections = load_collection_ids(&conn, id)?;
            let tags = load_tag_names(&conn, id)?;
            (row, collections, tags)
        };

        let mut state = self.state.write();
        match row {
            Some(row) => {
                let entry = self.build_entry(row, collections, tags)?;
                state.clips.insert(id, entry);
            }
            None => {
                state.clips.remove(&id);
            }
        }
        Ok(())
    }

    fn build_entry(
        &self,
        row: ClipRow,
        collection_ids: Vec<i64>,
        tags: Vec<String>,
    ) -> Result<IndexedClip> {
        let vault = self.vault_key();
        let preview =
            vault_text(vault.as_ref(), &row.preview, &row.preview_nonce).unwrap_or_default();
        // Markdown is recognised from line structure, which the preview has already
        // collapsed, so the body is read once here and shared with the search mirror.
        // Above the body limit the projection keeps the old preview-only behaviour.
        let body = if row.kind == ClipKind::Text && row.byte_size <= SEARCH_BODY_LIMIT {
            vault_text(vault.as_ref(), &row.body, &row.body_nonce)
        } else {
            None
        };
        let ocr = vault_text(vault.as_ref(), &row.ocr_text, &row.ocr_nonce);
        let note = vault_text(vault.as_ref(), &row.note, &row.note_nonce);
        let search = self.compute_search_text(
            &row,
            &preview,
            body.as_deref(),
            &tags,
            ocr.as_deref(),
            note.as_deref(),
        )?;
        let color = if row.kind == ClipKind::Text {
            crate::color::parse(&preview)
        } else {
            None
        };
        let content_kind = if row.kind == ClipKind::Text {
            crate::color::classify(body.as_deref().unwrap_or(&preview))
                .map(|kind| kind.as_str().to_string())
        } else {
            None
        };
        // The frontend needs an absolute path to hand a clip to Explorer or to a
        // drag-and-drop target, but only knows the media-relative file name.
        let image_path = row
            .image_path
            .as_ref()
            .map(|name| self.media_dir.join(name).to_string_lossy().into_owned());
        // A file clip's originals are what its menu copies and opens, and a picture
        // among them is what the preview shows, so the list carries them too.
        let file_paths = if row.kind == ClipKind::Files {
            self.files_for_row(&row).unwrap_or_default()
        } else {
            Vec::new()
        };
        // The recovered asset lives beside the still frame under the row id, so
        // presence on disk is the flag; no extra column can drift out of sync.
        // A text clip only gets one when its whole payload was a movie address,
        // so the shape is checked before touching the disk.
        let motion = match row.kind {
            ClipKind::Image => self.motion(row.id),
            ClipKind::Text => {
                let payload = body.as_deref().unwrap_or(&preview);
                crate::animated::from_url(payload).and_then(|_| self.motion(row.id))
            }
            ClipKind::Files => None,
        };
        // Decided once, here, so the right-click menu can offer exactly the
        // conversions that will work without asking the backend first. A clip
        // backed by a video or an animated GIF gets the video containers instead of
        // the document or image ones, which would convert its poster frame.
        let convert_targets: Vec<String> = crate::convert::targets(
            row.kind,
            &file_paths,
            motion.is_some(),
        )
        .into_iter()
        .map(str::to_string)
        .collect();
        // Where the video came from, so the menu can offer its address. A pasted
        // movie address is its own source and never needed a column.
        let video_url = if motion.as_ref().is_some_and(|(kind, _)| kind.is_video()) {
            row.motion_url.clone().or_else(|| match row.kind {
                ClipKind::Text => {
                    let payload = body.clone().unwrap_or_else(|| preview.clone());
                    (!payload.trim().is_empty()).then_some(payload)
                }
                _ => None,
            })
        } else {
            None
        };

        // Splitting is a text-only action, and one list item is nothing to split.
        // A sealed clip is left out too: the backend refuses to copy its lines into
        // the open, so the menu should not offer it.
        let split_item_count = if row.kind == ClipKind::Text && row.secret_level.is_none() {
            split_lines(body.as_deref().unwrap_or(&preview)).len() as i64
        } else {
            0
        };

        let summary = ClipSummary {
            id: row.id,
            kind: row.kind,
            preview,
            byte_size: row.byte_size,
            source_app: row.source_app,
            pinned: row.pinned,
            created_at: row.created_at,
            updated_at: row.updated_at,
            copy_count: row.copy_count,
            width: row.width,
            height: row.height,
            thumb_file: row.thumb_path,
            image_file: row.image_path,
            // Sealed media with no key in hand: there is nothing to show, and the
            // interface says so instead of asking for a file it cannot have.
            media_locked: row.media_sealed && self.vault_key().is_none(),
            file_count: row.file_count,
            char_count: row.char_count,
            split_item_count,
            has_ocr: ocr.as_deref().is_some_and(|text| !text.trim().is_empty()),
            has_note: note.as_deref().is_some_and(|text| !text.trim().is_empty()),
            color,
            content_kind,
            image_path,
            file_paths,
            animated: motion.is_some(),
            video: motion.as_ref().is_some_and(|(kind, _)| kind.is_video()),
            motion_pending: motion.is_none() && self.motion_is_pending(row.id),
            video_url,
            collection_ids,
            tags,
            secret_level: row.secret_level.clone(),
            face_count: row.face_count,
            url_cleaned: row.original_url.is_some(),
            has_rich: row.html.is_some() || row.rtf.is_some(),
            convert_targets,
        };

        Ok(IndexedClip {
            summary,
            search,
            media_sealed: row.media_sealed,
        })
    }

    fn compute_search_text(
        &self,
        row: &ClipRow,
        preview: &str,
        body: Option<&str>,
        row_tags: &[String],
        ocr: Option<&str>,
        note: Option<&str>,
    ) -> Result<String> {
        let raw = match row.kind {
            ClipKind::Text => body
                .map(str::to_string)
                .unwrap_or_else(|| preview.to_string()),
            ClipKind::Files => {
                let paths = self.files_for_row(row).unwrap_or_default();
                if paths.is_empty() {
                    preview.to_string()
                } else {
                    paths.join(" ")
                }
            }
            ClipKind::Image => preview.to_string(),
        };
        let mut search = search::normalize(&raw);
        // Recognised text from screenshots is searchable like any other body.
        if let Some(ocr) = ocr {
            search.push(' ');
            search.push_str(&search::normalize(ocr));
        }
        // Notes are part of what the clip means to the user, so they are searchable.
        if let Some(note) = note {
            search.push(' ');
            search.push_str(&search::normalize(note));
        }
        // Tags are searchable too: a clip filed under `#invoice` should turn up for
        // "invoice" even when the body never says the word.
        for tag in row_tags {
            search.push(' ');
            search.push_str(&search::normalize(tag));
        }
        Ok(search)
    }
    // -----------------------------------------------------------------------
    // Reads
    // -----------------------------------------------------------------------

    pub fn settings(&self) -> Settings {
        self.state.read().settings.clone()
    }

    pub fn update_settings(&self, patch: &serde_json::Value) -> Result<Settings> {
        let updated = {
            let conn = self.conn.lock();
            settings::apply_patch(&conn, patch)?
        };
        self.state.write().settings = updated.clone();
        Ok(updated)
    }

    pub fn list(&self, filter: &ClipFilter, query: &str, limit: usize, offset: usize) -> ClipPage {
        let state = self.state.read();
        let parsed = Query::parse(query);
        let tag = filter.tag.as_deref();

        let mut matched: Vec<(&IndexedClip, i32)> = state
            .clips
            .values()
            .filter(|entry| {
                !is_saved_gif(entry, state.saved_gifs)
                    && matches_filter(&entry.summary, filter, tag, &state.archived)
            })
            .filter_map(|entry| {
                if parsed.is_empty() {
                    Some((entry, 0))
                } else {
                    search::score(&parsed, &entry.search).map(|score| (entry, score))
                }
            })
            .collect();

        // Pinned first, then relevance while searching, then the order the user
        // picked. The final id comparison makes the ordering total, so paging is
        // stable in both directions.
        let order = state.settings.sort_order.as_str();
        matched.sort_by(|a, b| {
            let pinned = if filter.recency_first {
                std::cmp::Ordering::Equal
            } else {
                b.0.summary.pinned.cmp(&a.0.summary.pinned)
            };
            if pinned != std::cmp::Ordering::Equal {
                return pinned;
            }
            if !parsed.is_empty() {
                let relevance = b.1.cmp(&a.1);
                if relevance != std::cmp::Ordering::Equal {
                    return relevance;
                }
            }
            let timestamp = |summary: &ClipSummary| match order {
                "created-asc" | "created-desc" => summary.created_at,
                _ => summary.updated_at,
            };
            let ascending = order.ends_with("-asc");
            let by_time = timestamp(&a.0.summary).cmp(&timestamp(&b.0.summary));
            let by_time = if ascending { by_time } else { by_time.reverse() };
            if by_time != std::cmp::Ordering::Equal {
                return by_time;
            }
            if ascending {
                a.0.summary.id.cmp(&b.0.summary.id)
            } else {
                b.0.summary.id.cmp(&a.0.summary.id)
            }
        });

        let total = matched.len();
        let items = matched
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(entry, _)| entry.summary.clone())
            .collect();

        ClipPage { items, total }
    }

    pub fn detail(&self, id: i64) -> Result<ClipDetail> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        }
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;

        let summary = self
            .state
            .read()
            .clips
            .get(&id)
            .map(|entry| entry.summary.clone());

        let summary = match summary {
            Some(summary) => summary,
            None => {
                let (collections, tags) = {
                    let conn = self.conn.lock();
                    (load_collection_ids(&conn, id)?, load_tag_names(&conn, id)?)
                };
                self.build_entry(row.clone(), collections, tags)?.summary
            }
        };

        let text = match row.kind {
            ClipKind::Text => self.body_text(&row),
            _ => None,
        };
        let file_paths = if row.kind == ClipKind::Files {
            self.files_for_row(&row)?
        } else {
            Vec::new()
        };
        let vault = self.vault_key();
        let ocr_text = vault_text(vault.as_ref(), &row.ocr_text, &row.ocr_nonce);
        let note = vault_text(vault.as_ref(), &row.note, &row.note_nonce);

        Ok(ClipDetail {
            summary,
            text,
            file_paths,
            ocr_text,
            note,
            uncleaned_url: row.original_url,
        })
    }

    /// The link exactly as it was copied, when tracking parameters were stripped.
    pub fn original_url(&self, id: i64) -> Result<Option<String>> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        }
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;
        Ok(row.original_url)
    }

    /// Full plaintext of a text clip, used when writing it back to the clipboard.
    pub fn text_content(&self, id: i64) -> Result<Option<String>> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        }
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;
        if row.kind != ClipKind::Text {
            return Ok(None);
        }
        Ok(self.body_text(&row))
    }

    /// Rich flavours captured with a text clip, when the source offered any.
    pub fn rich_text(&self, id: i64) -> Result<RichText> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        }
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;
        let vault = self.vault_key();
        let open = |ct: &Option<Vec<u8>>, nonce: &Option<Vec<u8>>| -> Option<String> {
            vault_text(vault.as_ref(), ct, nonce)
        };
        Ok(RichText {
            html: open(&row.html, &row.html_nonce),
            rtf: open(&row.rtf, &row.rtf_nonce),
        })
    }

    pub fn file_paths(&self, id: i64) -> Result<Vec<String>> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        }
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;
        self.files_for_row(&row)
    }

    /// The payload of a text clip, read through the vault when it is sealed.
    fn body_text(&self, row: &ClipRow) -> Option<String> {
        let vault = self.vault_key();
        vault_text(vault.as_ref(), &row.body, &row.body_nonce)
    }

    fn files_for_row(&self, row: &ClipRow) -> Result<Vec<String>> {
        let vault = self.vault_key();
        match vault_text(vault.as_ref(), &row.files, &row.files_nonce) {
            Some(json) => Ok(serde_json::from_str(&json).unwrap_or_default()),
            None => Ok(Vec::new()),
        }
    }

    /// Media file name for the full image of a clip, if it is an image clip.
    pub fn image_file(&self, id: i64) -> Result<Option<String>> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        };
        Ok(row.and_then(|row| row.image_path))
    }

    /// Content hash of a stored clip, used to suppress capturing our own writes.
    pub fn content_hash(&self, id: i64) -> Result<String> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT content_hash FROM clips WHERE id = ?1",
            params![id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))
    }

    // -----------------------------------------------------------------------
    // Writes
    // -----------------------------------------------------------------------

    pub fn insert_clip(&self, mut new: NewClip) -> Result<InsertOutcome> {
        let settings = self.settings();
        // A copied link usually arrives decorated with parameters that identify
        // whoever shared it. Cleaned here rather than in capture, so every way a
        // clip can be created — watcher, dropped file, manual add, in-app copy —
        // follows one rule, and so the hash, preview and search text all describe
        // the body that is actually stored.
        let original_url = if settings.strip_url_trackers {
            crate::url_clean::clean_clip(&mut new)
        } else {
            None
        };

        // Duplicate content is promoted rather than stored twice. Checked before
        // any media is materialised so a repeat screenshot costs nothing on disk.
        let existing = {
            let conn = self.conn.lock();
            find_by_hash(&conn, &new.content_hash)?
        };
        if let Some(id) = existing {
            {
                let conn = self.conn.lock();
                let now = next_stamp(&conn)?;
                conn.execute(
                    "UPDATE clips
                        SET updated_at = ?2,
                            copy_count = copy_count + 1,
                            source_app = COALESCE(?3, source_app),
                            -- The same video shared twice carries a different share
                            -- id, so re-copying it lands on this row: keep the
                            -- address the first copy had, but fill it in if the row
                            -- predates this feature.
                            original_url = COALESCE(original_url, ?4)
                      WHERE id = ?1",
                    params![id, now, new.source_app.as_deref(), original_url],
                )?;
            }
            self.refresh_entry(id)?;
            return Ok(InsertOutcome::Duplicate(id));
        }

        let media = match &new.content {
            ClipContent::Image {
                width,
                height,
                rgba,
            } => {
                let max_bytes = settings.max_image_bytes;
                let files =
                    media::write_image_files(&self.media_dir, *width, *height, rgba, max_bytes)?;
                Some(files)
            }
            _ => None,
        };

        // A copied image file keeps its own file on disk; only the card's preview is
        // generated here. That is what lets the Files view show what the file is,
        // and the Images view list it beside the screenshots.
        let files_thumb = match &new.content {
            ClipContent::Files(paths) => paths.iter().find_map(|path| {
                match media::write_file_thumbnail(&self.media_dir, Path::new(path)) {
                    Ok(found) => found,
                    Err(e) => {
                        log::debug!("could not preview {path}: {e}");
                        None
                    }
                }
            }),
            _ => None,
        };

        let secret_level = match &new.content {
            ClipContent::Text(text) => {
                if settings.flag_secrets {
                    crate::secrets::detect(text, settings.secret_heuristics)
                        .map(|level| level.as_str().to_string())
                } else {
                    None
                }
            }
            _ => None,
        };

        let inserted = {
            let conn = self.conn.lock();
            let now = next_stamp(&conn)?;
            insert_row(
                &conn,
                &new,
                now,
                media.as_ref(),
                files_thumb.as_deref(),
                secret_level.as_deref(),
                original_url.as_deref(),
            )
        };

        let id = match inserted {
            Ok(id) => id,
            Err(e) => {
                if let Some(files) = &media {
                    files.cleanup(&self.media_dir);
                }
                if let Some(thumb) = &files_thumb {
                    let _ = std::fs::remove_file(self.media_dir.join(thumb));
                }
                return Err(e);
            }
        };

        self.refresh_entry(id)?;
        Ok(InsertOutcome::Inserted(id))
    }

    /// Recognises the text in one stored image and folds it into the search index.
    ///
    /// Runs on a worker thread so a large screenshot never delays capture. The
    /// attempt is recorded either way, so startup does not keep retrying images
    /// that simply contain no text.
    pub fn run_ocr(&self, id: i64) -> Result<()> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        };
        let Some(row) = row else {
            return Ok(());
        };
        if row.kind != ClipKind::Image {
            return Ok(());
        }

        let text = match row.image_path.as_deref() {
            Some(name) => match media::load_rgba(&self.media_dir, name) {
                Ok((width, height, rgba)) => {
                    crate::ocr::extract_text(&rgba, width, height).unwrap_or_else(|e| {
                        log::warn!("text recognition is unavailable: {e}");
                        String::new()
                    })
                }
                Err(e) => {
                    log::warn!("could not read image {name} for text recognition: {e}");
                    String::new()
                }
            },
            None => String::new(),
        };

        let trimmed = text.trim();
        let (ocr_text, ocr_nonce): (Option<Vec<u8>>, Option<Vec<u8>>) = if trimmed.is_empty() {
            (None, None)
        } else {
            (Some(trimmed.as_bytes().to_vec()), None)
        };
        {
            let conn = self.conn.lock();
            conn.execute(
                "UPDATE clips SET ocr_text = ?2, ocr_nonce = ?3, ocr_state = 1 WHERE id = ?1",
                params![id, ocr_text, ocr_nonce],
            )?;
        }
        self.refresh_entry(id)?;
        Ok(())
    }

    /// Runs recognition over images captured before OCR existed. Returns how many
    /// clips were processed.
    pub fn ocr_pending(&self) -> usize {
        let ids: Vec<i64> = {
            let conn = self.conn.lock();
            let Ok(mut stmt) = conn.prepare(
                "SELECT id FROM clips WHERE kind = 'image' AND ocr_state = 0 ORDER BY updated_at",
            ) else {
                return 0;
            };
            let Ok(rows) = stmt.query_map([], |row| row.get::<_, i64>(0)) else {
                return 0;
            };
            rows.filter_map(std::result::Result::ok).collect()
        };

        let mut processed = 0;
        for id in ids {
            if let Err(e) = self.run_ocr(id) {
                log::warn!("text recognition failed for clip {id}: {e}");
            } else {
                processed += 1;
            }
        }
        processed
    }

    /// Looks for faces in one image clip and records how many it found.
    ///
    /// Detection is advisory: it never fails a capture. The attempt is marked
    /// either way, so a startup pass does not keep retrying the same image, and an
    /// image the detector could not read simply has no faces.
    pub fn run_faces(&self, id: i64) -> Result<()> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        };
        let Some(row) = row else {
            return Ok(());
        };
        if row.kind != ClipKind::Image {
            return Ok(());
        }
        // Already looked at: a second pass would only cost time.
        if row.face_state != 0 {
            return Ok(());
        }

        let count = match row.image_path.as_deref() {
            Some(name) => match media::load_rgba(&self.media_dir, name) {
                Ok((width, height, rgba)) => crate::faces::detect(&rgba, width, height)
                    .map(|faces| faces.len() as i64)
                    .unwrap_or_else(|e| {
                        log::warn!("face detection is unavailable: {e}");
                        0
                    }),
                Err(e) => {
                    log::warn!("could not read image {name} for face detection: {e}");
                    0
                }
            },
            None => 0,
        };

        {
            let conn = self.conn.lock();
            conn.execute(
                "UPDATE clips SET face_count = ?2, face_state = 1 WHERE id = ?1",
                params![id, count],
            )?;
        }
        self.refresh_entry(id)?;
        Ok(())
    }

    /// Detects faces in images captured before the detector existed. Returns how
    /// many clips were processed.
    pub fn faces_pending(&self) -> usize {
        let ids: Vec<i64> = {
            let conn = self.conn.lock();
            let Ok(mut stmt) =
                conn.prepare("SELECT id FROM clips WHERE kind = 'image' AND face_state = 0 ORDER BY updated_at")
            else {
                return 0;
            };
            let Ok(rows) = stmt.query_map([], |row| row.get::<_, i64>(0)) else {
                return 0;
            };
            rows.filter_map(std::result::Result::ok).collect()
        };

        let mut processed = 0;
        for id in ids {
            if let Err(e) = self.run_faces(id) {
                log::warn!("face detection failed for clip {id}: {e}");
            } else {
                processed += 1;
            }
        }
        processed
    }

    /// Gives file clips captured before the Files view drew previews their
    /// thumbnail. Returns how many clips gained one.
    ///
    /// Only the first path that decodes as a picture is previewed, and a clip whose
    /// files are all gone is left without one rather than retried for ever.
    pub fn file_thumbnails_pending(&self) -> usize {
        let rows: Vec<(i64, Vec<String>)> = {
            let conn = self.conn.lock();
            let Ok(mut stmt) = conn.prepare(
                "SELECT id, files FROM clips WHERE kind = 'files' AND thumb_path IS NULL",
            ) else {
                return 0;
            };
            let Ok(mapped) = stmt.query_map([], |row| {
                let files: Option<Vec<u8>> = row.get(1)?;
                Ok((row.get::<_, i64>(0)?, files))
            }) else {
                return 0;
            };
            mapped
                .filter_map(std::result::Result::ok)
                .map(|(id, files)| {
                    let paths = files
                        .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
                        .unwrap_or_default();
                    (id, paths)
                })
                .collect()
        };

        let mut processed = 0;
        for (id, paths) in rows {
            let thumb = paths.iter().find_map(|path| {
                media::write_file_thumbnail(&self.media_dir, Path::new(path))
                    .ok()
                    .flatten()
            });
            let Some(thumb) = thumb else {
                continue;
            };
            {
                let conn = self.conn.lock();
                if let Err(e) = conn.execute(
                    "UPDATE clips SET thumb_path = ?2 WHERE id = ?1",
                    params![id, thumb],
                ) {
                    log::warn!("could not record the preview for clip {id}: {e}");
                    let _ = std::fs::remove_file(self.media_dir.join(&thumb));
                    continue;
                }
            }
            if let Err(e) = self.refresh_entry(id) {
                log::warn!("could not refresh clip {id}: {e}");
            }
            processed += 1;
        }
        processed
    }

    /// Returns the recognised text of an image clip, if there is any.
    pub fn ocr_text(&self, id: i64) -> Result<Option<String>> {        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        }
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;
        if row.kind != ClipKind::Image {
            return Ok(None);
        }
        let vault = self.vault_key();
        Ok(vault_text(vault.as_ref(), &row.ocr_text, &row.ocr_nonce))
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<()> {
        {
            let conn = self.conn.lock();
            let changed = conn.execute(
                "UPDATE clips SET pinned = ?2 WHERE id = ?1",
                params![id, pinned as i64],
            )?;
            if changed == 0 {
                return Err(AppError::NotFound(format!("clip {id}")));
            }
        }
        if let Some(entry) = self.state.write().clips.get_mut(&id) {
            entry.summary.pinned = pinned;
        }
        Ok(())
    }

    /// Replaces the body of a text clip.
    ///
    /// The hash is recomputed so de-duplication keeps working, and the rich
    /// flavours are dropped: they described the old text, and pasting stale
    /// formatting over an edited body is worse than pasting plain text.
    pub fn set_text(&self, id: i64, text: &str) -> Result<()> {
        if text.trim().is_empty() {
            return Err(AppError::msg("a text clip cannot be empty"));
        }
        let new_hash = hashing::of_str(text);
        let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let preview: String = collapsed.chars().take(320).collect();

        {
            let conn = self.conn.lock();
            let row = load_clip_row(&conn, id)?
                .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;
            if row.kind != ClipKind::Text {
                return Err(AppError::msg("only text clips can be edited"));
            }
            if let Some(existing) = find_by_hash(&conn, &new_hash)?
                && existing != id
            {
                return Err(AppError::msg(
                    "another clip already holds that exact text; edit or delete it instead",
                ));
            }
            let now = next_stamp(&conn)?;
            conn.execute(
                "UPDATE clips
                    SET content_hash = ?2,
                        byte_size = ?3,
                        char_count = ?4,
                        preview = ?5,
                        preview_nonce = NULL,
                        body = ?6,
                        body_nonce = NULL,
                        html = NULL,
                        html_nonce = NULL,
                        rtf = NULL,
                        rtf_nonce = NULL,
                        -- The edit replaced whatever link was cleaned, so the
                        -- remembered original no longer describes this row.
                        original_url = NULL,
                        updated_at = ?7
                  WHERE id = ?1",
                params![
                    id,
                    new_hash,
                    text.len() as i64,
                    text.chars().count() as i64,
                    preview.as_bytes(),
                    text.as_bytes(),
                    now,
                ],
            )?;
        }
        self.refresh_entry(id)?;
        Ok(())
    }

    /// Replaces the note on a clip; an empty note removes it.
    ///
    /// The search projection is rebuilt so the next query sees the new text.
    pub fn set_note(&self, id: i64, note: Option<&str>) -> Result<Option<String>> {
        let cleaned = note
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(ToOwned::to_owned);
        if let Some(text) = &cleaned
            && text.chars().count() > MAX_NOTE_CHARS
        {
            return Err(AppError::msg(format!(
                "a note can be at most {MAX_NOTE_CHARS} characters"
            )));
        }

        let (note, note_nonce): (Option<Vec<u8>>, Option<Vec<u8>>) = match &cleaned {
            Some(text) => (Some(text.as_bytes().to_vec()), None),
            None => (None, None),
        };
        {
            let conn = self.conn.lock();
            let changed = conn.execute(
                "UPDATE clips SET note = ?2, note_nonce = ?3 WHERE id = ?1",
                params![id, note, note_nonce],
            )?;
            if changed == 0 {
                return Err(AppError::NotFound(format!("clip {id}")));
            }
        }
        self.refresh_entry(id)?;
        Ok(cleaned)
    }

    /// Marks a clip as a secret, or clears the flag.
    ///
    /// Encrypts a clip's image, thumbnail and animation in place.
    ///
    /// In place, under the same names, so every path that already refers to them
    /// keeps working and nothing has to be rewritten. Returns how many files were
    /// sealed; the caller marks the row only when that is what it expected.
    fn seal_media_files(&self, key: &crate::vault::VaultKey, row: &ClipRow) -> Result<usize> {
        let mut sealed = 0usize;
        for name in media_names(&self.media_dir, row) {
            let Some(path) = crate::media::resolve(&self.media_dir, &name) else {
                continue;
            };
            let Ok(plain) = std::fs::read(&path) else {
                continue;
            };
            // Already ciphertext (a second pass, or an interrupted earlier one).
            if key.open(&plain).is_ok() {
                continue;
            }
            let blob = key.seal(&plain)?;
            // Written beside the original and renamed, so a crash mid-write cannot
            // leave a half-sealed image that opens as neither form.
            let staging = path.with_extension("sealing");
            std::fs::write(&staging, &blob)?;
            std::fs::rename(&staging, &path)?;
            sealed += 1;
        }
        Ok(sealed)
    }

    /// The inverse: back to the original bytes under the same names.
    fn unseal_media_files(&self, key: &crate::vault::VaultKey, row: &ClipRow) -> Result<usize> {
        let mut restored = 0usize;
        for name in media_names(&self.media_dir, row) {
            let Some(path) = crate::media::resolve(&self.media_dir, &name) else {
                continue;
            };
            let Ok(blob) = std::fs::read(&path) else {
                continue;
            };
            // Already plain: opening it as ciphertext fails, so nothing to do.
            let Ok(plain) = key.open(&blob) else {
                continue;
            };
            let staging = path.with_extension("unsealing");
            std::fs::write(&staging, &plain)?;
            std::fs::rename(&staging, &path)?;
            restored += 1;
        }
        Ok(restored)
    }

    /// The bytes of a media file, decrypting it when its clip's media is sealed.
    ///
    /// `Ok(None)` means "serve nothing": the file is sealed and the vault is
    /// locked, so there is nothing legitimate to hand out. A file that cannot be
    /// read is an error rather than `None`, because the storage may be a cloud
    /// drive that is temporarily busy and the caller can try again.
    pub fn media_bytes(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(path) = crate::media::resolve(&self.media_dir, name) else {
            return Ok(None);
        };
        if self.sealed_media_owner(name).is_none() {
            return Ok(Some(std::fs::read(&path)?));
        }
        let Some(key) = self.vault_key() else {
            return Ok(None);
        };
        let blob = std::fs::read(&path)?;
        Ok(key.open(&blob).ok())
    }

    /// Whether a media file belongs to a clip whose media is sealed.
    ///
    /// A sealed file is ciphertext on disk, so nothing that serves media may hand
    /// out a cached copy of one.
    pub fn media_is_sealed(&self, name: &str) -> bool {
        self.sealed_media_owner(name).is_some()
    }

    /// The clip that owns a sealed media file, if the file belongs to one.
    ///
    /// Answered from the in-memory projection, never from SQLite: this runs for
    /// every image, thumbnail and animation the window asks for, and taking the
    /// database mutex once per file put the whole grid behind whatever write
    /// happened to be running — which is what made loading a page of GIFs stall the
    /// window for seconds at a time.
    fn sealed_media_owner(&self, name: &str) -> Option<i64> {
        let state = self.state.read();
        // The recovered asset is stored as `<id>.gif` or `<id>.mp4` rather than in
        // a column, so its name already says which clip it belongs to.
        if let Some(id) = name
            .strip_suffix(".gif")
            .or_else(|| name.strip_suffix(".mp4"))
            .and_then(|stem| stem.parse::<i64>().ok())
        {
            return state
                .clips
                .get(&id)
                .filter(|entry| entry.media_sealed)
                .map(|_| id);
        }
        state
            .clips
            .iter()
            .find(|(_, entry)| {
                entry.media_sealed
                    && (entry.summary.image_file.as_deref() == Some(name)
                        || entry.summary.thumb_file.as_deref() == Some(name))
            })
            .map(|(id, _)| *id)
    }

    /// The unwrapped data key, cloned out so the lock is not held across a decrypt.
    fn vault_key(&self) -> Option<crate::vault::VaultKey> {
        self.vault.read().as_ref().and_then(|key| key.sealed_copy())
    }

    /// Whether a vault exists and whether it is open.
    pub fn vault_status(&self) -> &'static str {
        if self.vault_key().is_some() {
            "unlocked"
        } else if self.vault_meta().ok().flatten().is_some() {
            "locked"
        } else {
            "none"
        }
    }

    /// The stored vault metadata, if a vault has been made.
    pub fn vault_meta(&self) -> Result<Option<crate::vault::VaultMeta>> {
        let stored: Option<String> = {
            let conn = self.conn.lock();
            conn.query_row(
                "SELECT value FROM meta WHERE key = 'vault'",
                [],
                |row| row.get(0),
            )
            .optional()?
        };
        Ok(stored.and_then(|json| serde_json::from_str(&json).ok()))
    }

    fn store_vault_meta(&self, meta: &crate::vault::VaultMeta) -> Result<()> {
        let json = serde_json::to_string(meta)
            .map_err(|e| AppError::msg(format!("could not store the vault: {e}")))?;
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('vault', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![json],
        )?;
        Ok(())
    }

    /// Seals every clip that is marked secret but still stored in the clear.
    ///
    /// Clips flagged before the vault existed are plaintext with a secret level, and
    /// leaving them that way would make the interface lie about what it protects.
    /// Runs whenever the vault is opened, because the key is only in hand then; it
    /// skips anything already sealed, so running it again is free.
    pub fn seal_pending_secrets(&self) -> Result<usize> {
        let Some(key) = self.vault_key() else {
            // Locked: nothing can be encrypted, and nothing is lost by waiting.
            return Ok(0);
        };
        let mut conn = self.conn.lock();
        let pending: Vec<ClipRow> = {
            let sql = format!("SELECT {CLIP_COLUMNS} FROM clips WHERE secret_level IS NOT NULL");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_clip)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
                .into_iter()
                .filter(|row| !is_sealed(row))
                .collect()
        };
        if pending.is_empty() {
            return Ok(0);
        }

        // One transaction, so a failure part-way cannot leave a clip whose body was
        // sealed but whose preview was not.
        let tx = conn.transaction()?;
        for row in &pending {
            seal_row(&tx, &key, row)?;
        }
        tx.commit()?;
        for row in &pending {
            if row.media_sealed || row.kind != ClipKind::Image {
                continue;
            }
            if self.seal_media_files(&key, row).is_ok() {
                let conn = self.conn.lock();
                conn.execute(
                    "UPDATE clips SET media_sealed = 1 WHERE id = ?1",
                    params![row.id],
                )?;
            }
        }
        log::info!(
            "sealed {} clip(s) that were marked secret before the vault existed",
            pending.len()
        );
        Ok(pending.len())
    }

    /// Creates the vault and leaves it open. Refused when one already exists, so a
    /// second call cannot orphan secrets encrypted under the first.
    ///
    /// Returns how many previously-flagged clips it sealed on the way, so the
    /// interface can say what happened instead of changing the database silently.
    pub fn create_vault(&self, passphrase: &str) -> Result<usize> {
        if self.vault_meta()?.is_some() {
            return Err(AppError::msg(
                "there is already a vault; unlock it, or change its passphrase instead",
            ));
        }
        let (meta, key) = crate::vault::create(passphrase)?;
        self.store_vault_meta(&meta)?;
        *self.vault.write() = Some(key);
        log::info!("vault created");
        let sealed = self.seal_pending_secrets()?;
        self.rebuild_index()?;
        Ok(sealed)
    }

    /// Opens the vault, leaving it open until it is locked again.
    pub fn unlock_vault(&self, passphrase: &str) -> Result<usize> {
        let meta = self
            .vault_meta()?
            .ok_or_else(|| AppError::msg("there is no vault to unlock"))?;
        let key = crate::vault::unlock(passphrase, &meta)?;
        *self.vault.write() = Some(key);
        log::info!("vault unlocked");
        let sealed = self.seal_pending_secrets()?;
        // Even with nothing newly sealed, every sealed clip can now be read again.
        self.rebuild_index()?;
        Ok(sealed)
    }

    /// Drops the key from memory. Sealed clips stay sealed; they simply cannot be
    /// read until the vault is opened again.
    pub fn lock_vault(&self) -> Result<()> {
        *self.vault.write() = None;
        // Every sealed clip changes what the list can say about it, so the
        // projection is rebuilt rather than left describing the unlocked state.
        self.rebuild_index()?;
        log::info!("vault locked");
        Ok(())
    }

    /// Rewraps the data key under a new passphrase. The clips are not touched.
    pub fn change_vault_passphrase(&self, current: &str, next: &str) -> Result<usize> {
        let meta = self
            .vault_meta()?
            .ok_or_else(|| AppError::msg("there is no vault to change"))?;
        let key = crate::vault::unlock(current, &meta)?;
        let rewrapped = crate::vault::rewrap(next, &key)?;
        self.store_vault_meta(&rewrapped)?;
        *self.vault.write() = Some(key);
        // The phrase change is a natural moment to catch anything still plaintext.
        Ok(self.seal_pending_secrets()?)
    }

    /// Marking by hand stores the highest confidence, since the user has said so
    /// rather than the detector guessing, and clearing it removes the level
    /// entirely so the clip reads as ordinary text again.
    pub fn set_secret(&self, id: i64, secret: bool) -> Result<()> {
        let vault = self.vault_key();
        {
            let conn = self.conn.lock();
            if secret {
                // Sealing is the promise the interface makes, so it cannot happen
                // without the key. Saying so is better than storing the secret in
                // the clear and hoping nobody looks.
                let key = vault.as_ref().ok_or_else(|| {
                    AppError::msg(
                        "create or unlock the vault before marking a clip secret: it has to be \
                         encrypted, and there is no key to encrypt it with",
                    )
                })?;
                let row = load_clip_row(&conn, id)?
                    .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;
                if row.secret_level.is_none() || !is_sealed(&row) {
                    seal_row(&conn, key, &row)?;
                }
                // The pixels are part of the secret: a screenshot of a password is
                // as readable as the password.
                if !row.media_sealed {
                    self.seal_media_files(key, &row)?;
                    conn.execute(
                        "UPDATE clips SET media_sealed = 1 WHERE id = ?1",
                        params![id],
                    )?;
                }
                conn.execute(
                    "UPDATE clips SET secret_level = 'high' WHERE id = ?1",
                    params![id],
                )?;
            } else {
                let row = load_clip_row(&conn, id)?
                    .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;
                if is_sealed(&row) || row.media_sealed {
                    let key = vault.as_ref().ok_or_else(|| {
                        AppError::msg("unlock the vault to turn this clip back into an ordinary one")
                    })?;
                    if is_sealed(&row) {
                        unseal_row(&conn, key, &row)?;
                    }
                    if row.media_sealed {
                        self.unseal_media_files(key, &row)?;
                        conn.execute(
                            "UPDATE clips SET media_sealed = 0 WHERE id = ?1",
                            params![id],
                        )?;
                    }
                }
                conn.execute(
                    "UPDATE clips SET secret_level = NULL WHERE id = ?1",
                    params![id],
                )?;
            }
        }
        self.refresh_entry(id)?;
        Ok(())
    }

    /// The stored colour scheme for a clip, if one has been extracted yet.
    pub fn palette(&self, id: i64) -> Result<Option<Vec<String>>> {
        let stored: Option<String> = {
            let conn = self.conn.lock();
            conn.query_row(
                "SELECT colors FROM clip_palettes WHERE clip_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
        };
        Ok(stored.and_then(|json| serde_json::from_str(&json).ok()))
    }

    /// Remembers an extracted scheme, so opening the clip again costs nothing.
    pub fn set_palette(&self, id: i64, colors: &[String]) -> Result<()> {
        let json = serde_json::to_string(colors)?;
        {
            let conn = self.conn.lock();
            conn.execute(
                "INSERT INTO clip_palettes (clip_id, colors) VALUES (?1, ?2)
                 ON CONFLICT(clip_id) DO UPDATE SET colors = excluded.colors",
                params![id, json],
            )?;
        }
        Ok(())
    }

    /// Adds one colour to a clip's scheme, or leaves it untouched when that
    /// colour is already there.
    ///
    /// The preview's eyedropper is the only caller: a colour picked twice must not
    /// turn into two swatches, so the add reports whether it changed anything and
    /// returns the scheme either way.
    pub fn add_palette_color(&self, id: i64, hex: &str) -> Result<(Vec<String>, bool)> {
        let normalized = crate::color::parse(hex)
            .ok_or_else(|| AppError::msg(format!("\"{hex}\" is not a color")))?;
        let mut colors = self.palette(id)?.unwrap_or_default();
        if colors
            .iter()
            .any(|seen| seen.eq_ignore_ascii_case(&normalized))
        {
            return Ok((colors, false));
        }
        colors.push(normalized);
        self.set_palette(id, &colors)?;
        Ok((colors, true))
    }

    /// Pins or unpins several clips at once, for the multi-select toolbar.
    pub fn set_pinned_many(&self, ids: &[i64], pinned: bool) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let placeholders = vec!["?"; ids.len()].join(",");
        let pinned_value: i64 = i64::from(pinned);
        // The named parameter comes first so the anonymous ones continue from 2.
        let mut bindings: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(ids.len() + 1);
        bindings.push(&pinned_value);
        bindings.extend(ids.iter().map(|id| id as &dyn rusqlite::ToSql));
        let sql = format!("UPDATE clips SET pinned = ?1 WHERE id IN ({placeholders})");
        let changed = {
            let conn = self.conn.lock();
            conn.execute(&sql, bindings.as_slice())?
        };
        {
            let mut state = self.state.write();
            for id in ids {
                if let Some(entry) = state.clips.get_mut(id) {
                    entry.summary.pinned = pinned;
                }
            }
        }
        Ok(changed)
    }

    /// Adds tags to several clips without disturbing the tags they already have.
    pub fn add_tags_many(&self, ids: &[i64], names: &[String]) -> Result<usize> {
        let mut cleaned: Vec<&str> = Vec::new();
        for name in names {
            let name = name.trim();
            if !name.is_empty() && !cleaned.iter().any(|seen| seen.eq_ignore_ascii_case(name)) {
                cleaned.push(name);
            }
        }
        if cleaned.is_empty() || ids.is_empty() {
            return Ok(0);
        }
        {
            let mut conn = self.conn.lock();
            let tx = conn.transaction()?;
            let created_at = now_ms();
            let mut tag_ids: Vec<i64> = Vec::new();
            for name in &cleaned {
                tx.execute(
                    "INSERT OR IGNORE INTO tags (name, created_at) VALUES (?1, ?2)",
                    params![name, created_at],
                )?;
                let tag_id: i64 = tx.query_row(
                    "SELECT id FROM tags WHERE name = ?1 COLLATE NOCASE",
                    params![name],
                    |row| row.get(0),
                )?;
                tag_ids.push(tag_id);
            }
            for clip_id in ids {
                for tag_id in &tag_ids {
                    tx.execute(
                        "INSERT OR IGNORE INTO clip_tags (clip_id, tag_id) VALUES (?1, ?2)",
                        params![clip_id, tag_id],
                    )?;
                }
            }
            tx.commit()?;
        }
        self.refresh_many(ids)?;
        Ok(ids.len())
    }

    /// Files several clips into one collection, leaving their other collections alone.
    pub fn add_to_collection_many(&self, ids: &[i64], collection_id: i64) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let archived = self.state.read().archived.contains(&collection_id);
        let saved = { self.state.read().saved_gifs };
        {
            let mut conn = self.conn.lock();
            let exists: bool = conn
                .query_row(
                    "SELECT 1 FROM collections WHERE id = ?1",
                    params![collection_id],
                    |_| Ok(true),
                )
                .optional()?
                .unwrap_or(false);
            if !exists {
                return Err(AppError::NotFound(format!("collection {collection_id}")));
            }
            let tx = conn.transaction()?;
            for clip_id in ids {
                // An archive is a single slot, so bulk-archiving replaces whatever
                // archive the clip was in rather than adding a second one.
                if archived {
                    // The hidden saved-GIF archive is not a slot: filing a clip
                    // elsewhere must not take it off the GIF shelf.
                    tx.execute(
                        "DELETE FROM clip_collections
                          WHERE clip_id = ?1
                            AND collection_id IN (SELECT id FROM collections WHERE archived = 1)
                            AND collection_id IS NOT ?2",
                        params![clip_id, saved],
                    )?;
                }
                tx.execute(
                    "INSERT OR IGNORE INTO clip_collections (clip_id, collection_id)
                     VALUES (?1, ?2)",
                    params![clip_id, collection_id],
                )?;
            }
            tx.commit()?;
        }
        // A bulk move into an archive has to drop the clips from the list at once.
        self.refresh_many(ids)?;
        Ok(ids.len())
    }

    /// Exports several clips into one folder.
    ///
    /// `by_kind` sorts them into `Images`, `Text` and `Files` subfolders, which is
    /// what a mixed selection wants: a screenshot and a paragraph rarely belong
    /// side by side.
    pub fn save_clips(&self, ids: &[i64], dir: &Path, by_kind: bool) -> Result<SaveReport> {
        std::fs::create_dir_all(dir)?;
        let mut report = SaveReport::default();
        for id in ids {
            let target = if by_kind {
                let sub = dir.join(kind_folder(self.clip_kind(*id)));
                std::fs::create_dir_all(&sub)?;
                sub
            } else {
                dir.to_path_buf()
            };
            match self.save_clip(*id, &target) {
                Ok(part) => {
                    report.written.extend(part.written);
                    report.missing.extend(part.missing);
                }
                // One unreadable clip should not abort the rest of the export.
                Err(e) => log::warn!("could not export clip {id}: {e}"),
            }
        }
        if report.written.is_empty() && !ids.is_empty() {
            return Err(AppError::msg("nothing could be exported from that selection"));
        }
        Ok(report)
    }

    /// The kind of a clip, for choosing the folder a sorted export puts it in.
    fn clip_kind(&self, id: i64) -> ClipKind {
        self.state
            .read()
            .clips
            .get(&id)
            .map(|entry| entry.summary.kind)
            .unwrap_or(ClipKind::Files)
    }

    /// Writes one Markdown note per text clip, counting the clips that have no
    /// body to export.
    ///
    /// The folder has to exist already: create_dir_all here would turn a vault
    /// that was moved or unmounted into a fresh, empty folder that looks like a
    /// successful export.
    pub fn export_markdown(
        &self,
        ids: &[i64],
        dir: &Path,
        front_matter: bool,
        date_prefix: bool,
    ) -> Result<MarkdownExport> {
        if !dir.is_dir() {
            return Err(AppError::msg(
                "that Markdown folder no longer exists; pick it again in Settings",
            ));
        }

        let mut written: Vec<String> = Vec::new();
        let mut skipped = 0usize;
        for id in ids {
            let detail = match self.detail(*id) {
                Ok(detail) => detail,
                // One unreadable clip should not abort the rest of the export.
                Err(e) => {
                    log::warn!("could not export clip {id}: {e}");
                    skipped += 1;
                    continue;
                }
            };
            if detail.summary.kind != ClipKind::Text {
                skipped += 1;
                continue;
            }
            let Some(text) = detail.text else {
                skipped += 1;
                continue;
            };
            let note = markdown::render_note(
                &text,
                detail.summary.id,
                detail.summary.source_app.as_deref(),
                &detail.summary.tags,
                detail.summary.created_at,
                front_matter,
            );
            let name = markdown::note_file_name(&text, detail.summary.created_at, date_prefix);
            let target = unique_path(dir, &name);
            std::fs::write(&target, note)?;
            written.push(target.to_string_lossy().into_owned());
        }
        Ok(MarkdownExport { written, skipped })
    }

    /// Marks a clip as used: bumps the counter and promotes it to the top.
    pub fn record_copy(&self, id: i64) -> Result<()> {
        let now = {
            let conn = self.conn.lock();
            let now = next_stamp(&conn)?;
            let changed = conn.execute(
                "UPDATE clips SET copy_count = copy_count + 1, updated_at = ?2 WHERE id = ?1",
                params![id, now],
            )?;
            if changed == 0 {
                return Err(AppError::NotFound(format!("clip {id}")));
            }
            now
        };
        if let Some(entry) = self.state.write().clips.get_mut(&id) {
            entry.summary.copy_count += 1;
            entry.summary.updated_at = now;
        }
        Ok(())
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        self.delete_many(&[id])?;
        Ok(())
    }

    pub fn delete_many(&self, ids: &[i64]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        // A saved GIF is held by the hidden archive, which is exactly what keeps
        // it out of every delete path; releasing it from the shelf is the only
        // way to put it back into the history.
        let ids = {
            let saved = { self.state.read().saved_gifs };
            let conn = self.conn.lock();
            match saved {
                Some(archive) => without_saved_gifs(&conn, archive, ids)?,
                None => ids.to_vec(),
            }
        };
        if ids.is_empty() {
            return Ok(0);
        }
        let removed = {
            let conn = self.conn.lock();
            delete_rows(&conn, &self.media_dir, &ids)?
        };
        self.forget(&ids);
        Ok(removed)
    }

    /// Clears history. Pinned clips survive unless `keep_pinned` is false, and
    /// clips kept in an archive collection always survive.
    pub fn clear(&self, keep_pinned: bool) -> Result<usize> {
        let ids: Vec<i64> = {
            let conn = self.conn.lock();
            let sql = if keep_pinned {
                format!("SELECT id FROM clips WHERE pinned = 0 AND {NOT_ARCHIVED}")
            } else {
                format!("SELECT id FROM clips WHERE {NOT_ARCHIVED}")
            };
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
            rows.collect::<rusqlite::Result<Vec<i64>>>()?
        };
        self.delete_many(&ids)
    }

    /// Enforces the retention policy. Returns how many clips were dropped.
    pub fn prune(&self) -> Result<usize> {
        let settings = self.settings();
        let now = now_ms();
        let mut victims: Vec<i64> = Vec::new();

        {
            let conn = self.conn.lock();

            if settings.max_age_days > 0 {
                let cutoff = now - (i64::from(settings.max_age_days) * 86_400_000);
                let sql = format!(
                    "SELECT id FROM clips WHERE pinned = 0 AND {NOT_ARCHIVED} AND updated_at < ?1"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![cutoff], |row| row.get::<_, i64>(0))?;
                for row in rows {
                    victims.push(row?);
                }
            }

            if settings.max_age_hours > 0 {
                let cutoff = now - (i64::from(settings.max_age_hours) * 3_600_000);
                let sql = format!(
                    "SELECT id FROM clips WHERE pinned = 0 AND {NOT_ARCHIVED} AND updated_at < ?1"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![cutoff], |row| row.get::<_, i64>(0))?;
                for row in rows {
                    victims.push(row?);
                }
            }

            // Secret expiry is deliberately blind to pinning and to the archive
            // that hides a clip from the history: either one would otherwise keep a
            // secret alive past the limit the user set for secrets alone.
            if settings.secret_max_age_mins > 0 {
                let cutoff = now - (i64::from(settings.secret_max_age_mins) * 60_000);
                let mut stmt = conn
                    .prepare("SELECT id FROM clips WHERE secret_level IS NOT NULL AND updated_at < ?1")?;
                let rows = stmt.query_map(params![cutoff], |row| row.get::<_, i64>(0))?;
                for row in rows {
                    victims.push(row?);
                }
            }

            if settings.max_items > 0 {
                // Pinned clips are exempt from, and do not count against, the cap.
                let sql = format!(
                    "SELECT id FROM clips WHERE pinned = 0 AND {NOT_ARCHIVED}
                      ORDER BY updated_at DESC, id DESC
                      LIMIT -1 OFFSET ?1"
                );
                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(params![i64::from(settings.max_items)], |row| {
                    row.get::<_, i64>(0)
                })?;
                for row in rows {
                    victims.push(row?);
                }
            }

            victims.sort_unstable();
            victims.dedup();
            if victims.is_empty() {
                return Ok(0);
            }
            delete_rows(&conn, &self.media_dir, &victims)?;
        }

        self.forget(&victims);
        Ok(victims.len())
    }

    fn forget(&self, ids: &[i64]) {
        let mut state = self.state.write();
        for id in ids {
            state.clips.remove(id);
        }
    }

    // -----------------------------------------------------------------------
    // Collections
    // -----------------------------------------------------------------------

    /// Every user-facing collection.
    ///
    /// The saved-GIF archive is system-owned and deliberately absent: nothing in
    /// the interface can list, pick, rename, unarchive or delete it.
    pub fn collections(&self) -> Result<Vec<Collection>> {
        let (saved_gifs, notes) = {
            let state = self.state.read();
            (state.saved_gifs, state.notes)
        };
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT c.id, c.name, c.color, c.archived, c.created_at,
                    (SELECT COUNT(*) FROM clip_collections cc WHERE cc.collection_id = c.id)
               FROM collections c
              ORDER BY c.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Collection {
                id: row.get(0)?,
                name: row.get(1)?,
                color: row.get(2)?,
                archived: row.get::<_, i64>(3)? != 0,
                created_at: row.get(4)?,
                clip_count: row.get(5)?,
            })
        })?;
        Ok(rows
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|collection| Some(collection.id) != saved_gifs && Some(collection.id) != notes)
            .collect())
    }

    /// The hidden archive that keeps GIF-shelf clips out of the history.
    ///
    /// Created on first use and remembered in `meta`, so a second call — or a
    /// restart — finds the same row instead of adding another archive.
    fn saved_gifs_archive(&self) -> Result<i64> {
        if let Some(id) = self.state.read().saved_gifs {
            return Ok(id);
        }
        let id = self.ensure_system_archive(SAVED_GIFS_KEY, SAVED_GIFS_COLLECTION)?;
        self.state.write().saved_gifs = Some(id);
        Ok(id)
    }

    /// Creates an archive the app owns, or finds the one it made earlier.
    ///
    /// The id lives in `meta`, so a rename cannot orphan the archive and a restart
    /// does not add a second one.
    fn ensure_system_archive(&self, key: &str, wanted: &str) -> Result<i64> {
        let id = {
            let conn = self.conn.lock();
            match load_archive_id(&conn, key)? {
                Some(id) => {
                    // It is a system archive in spirit as well as in the schema.
                    conn.execute(
                        "UPDATE collections SET archived = 1 WHERE id = ?1",
                        params![id],
                    )?;
                    id
                }
                None => {
                    // An older build let the user pick any name, so a collection
                    // may already own the reserved one. The system archive then
                    // takes a suffixed name rather than hiding user content.
                    let taken = conn
                        .query_row(
                            "SELECT 1 FROM collections WHERE name = ?1 COLLATE NOCASE",
                            params![wanted],
                            |_| Ok(true),
                        )
                        .optional()?
                        .unwrap_or(false);
                    let name = if taken {
                        format!("{wanted} (system)")
                    } else {
                        wanted.to_string()
                    };
                    conn.execute(
                        "INSERT INTO collections (name, color, archived, created_at)
                         VALUES (?1, NULL, 1, ?2)",
                        params![name, now_ms()],
                    )?;
                    let id = conn.last_insert_rowid();
                    conn.execute(
                        "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
                        params![key, id.to_string()],
                    )?;
                    id
                }
            }
        };
        self.state.write().archived.insert(id);
        Ok(id)
    }

    /// The archive that holds notes written with Add Clip Note.
    ///
    /// It is an archive, so retention and bulk deletes leave those clips alone.
    pub fn clip_notes_archive(&self) -> Result<i64> {
        if let Some(id) = self.state.read().notes {
            return Ok(id);
        }
        let id = self.ensure_system_archive(CLIP_NOTES_KEY, CLIP_NOTES_COLLECTION)?;
        self.state.write().notes = Some(id);
        Ok(id)
    }

    /// The notes archive as the sidebar shows it, with its clip count.
    pub fn clip_notes(&self) -> Result<Collection> {
        let id = self.clip_notes_archive()?;
        let conn = self.conn.lock();
        let collection = conn.query_row(
            "SELECT c.id, c.name, c.color, c.archived, c.created_at,
                    (SELECT COUNT(*) FROM clip_collections cc WHERE cc.collection_id = c.id)
               FROM collections c WHERE c.id = ?1",
            params![id],
            |row| {
                Ok(Collection {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    color: row.get(2)?,
                    archived: row.get::<_, i64>(3)? != 0,
                    created_at: row.get(4)?,
                    clip_count: row.get(5)?,
                })
            },
        )?;
        Ok(collection)
    }

    /// Files a clip in the notes archive, which keeps it out of every delete path.
    pub fn add_clip_note(&self, clip_id: i64) -> Result<()> {
        let archive = self.clip_notes_archive()?;
        {
            let conn = self.conn.lock();
            conn.execute(
                "INSERT OR IGNORE INTO clip_collections (clip_id, collection_id) VALUES (?1, ?2)",
                params![clip_id, archive],
            )?;
        }
        self.refresh_entry(clip_id)?;
        Ok(())
    }

    /// Adds a clip to the hidden saved-GIF archive, or releases it again.
    ///
    /// The link is what keeps the shelf entry alive: archived clips leave the
    /// history and every delete path, so the stored media stays readable.
    pub fn set_saved_gif(&self, clip_id: i64, saved: bool) -> Result<Vec<i64>> {
        let archive = self.saved_gifs_archive()?;
        {
            let conn = self.conn.lock();
            if saved {
                let exists = conn
                    .query_row("SELECT 1 FROM clips WHERE id = ?1", params![clip_id], |_| {
                        Ok(true)
                    })
                    .optional()?
                    .unwrap_or(false);
                if !exists {
                    return Err(AppError::NotFound(format!("clip {clip_id}")));
                }
                conn.execute(
                    "INSERT OR IGNORE INTO clip_collections (clip_id, collection_id)
                     VALUES (?1, ?2)",
                    params![clip_id, archive],
                )?;
            } else {
                conn.execute(
                    "DELETE FROM clip_collections WHERE clip_id = ?1 AND collection_id = ?2",
                    params![clip_id, archive],
                )?;
            }
        }
        let applied = {
            let conn = self.conn.lock();
            load_collection_ids(&conn, clip_id)?
        };
        self.refresh_entry(clip_id)?;
        Ok(applied)
    }

    pub fn create_collection(&self, name: &str, color: Option<String>) -> Result<Collection> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::msg("collection name cannot be empty"));
        }
        if name.eq_ignore_ascii_case(SAVED_GIFS_COLLECTION)
            || name.eq_ignore_ascii_case(CLIP_NOTES_COLLECTION)
        {
            return Err(AppError::msg(format!(
                "the name \"{name}\" is reserved"
            )));
        }
        let conn = self.conn.lock();
        let duplicate = conn
            .query_row(
                "SELECT id FROM collections WHERE name = ?1 COLLATE NOCASE",
                params![name],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some();
        if duplicate {
            return Err(AppError::msg(format!(
                "a collection or archive named \"{name}\" already exists"
            )));
        }
        let created_at = now_ms();
        conn.execute(
            "INSERT INTO collections (name, color, archived, created_at) VALUES (?1, ?2, 0, ?3)",
            params![name, color, created_at],
        )?;
        Ok(Collection {
            id: conn.last_insert_rowid(),
            name: name.to_string(),
            color,
            archived: false,
            clip_count: 0,
            created_at,
        })
    }

    /// Moves a collection in or out of the archive set.
    ///
    /// Archiving is a property of the collection rather than of each clip, so the
    /// clips keep their history entry and become visible again the moment the
    /// collection is unarchived.
    pub fn set_collection_archived(&self, id: i64, archived: bool) -> Result<()> {
        if !archived {
            let state = self.state.read();
            if state.saved_gifs == Some(id) {
                return Err(AppError::msg("the saved GIFs collection is always an archive"));
            }
            if state.notes == Some(id) {
                return Err(AppError::msg("clip notes are always kept, so their archive stays"));
            }
        }
        let name = self.collection_name(id)?;
        {
            let conn = self.conn.lock();
            let changed = conn.execute(
                "UPDATE collections SET archived = ?2 WHERE id = ?1",
                params![id, archived as i64],
            )?;
            if changed == 0 {
                return Err(AppError::NotFound(format!("collection {id}")));
            }
        }
        {
            let mut state = self.state.write();
            if archived {
                state.archived.insert(id);
            } else {
                state.archived.remove(&id);
            }
        }
        // Each archive owns a folder so it can be found in Explorer.
        if archived {
            crate::storage::ensure_archive_dir(self.data_dir(), &name)?;
        } else {
            crate::storage::remove_archive_dir(self.data_dir(), &name);
        }
        Ok(())
    }

    /// Files a set of colours into a fresh archive named "Color Palette N".
    ///
    /// Palettes are numbered in creation order, and each becomes an archive so
    /// its swatches stay out of the ordinary history views.
    pub fn create_palette_archive(&self, colors: &[String]) -> Result<Collection> {
        let existing = self.collections()?;
        let mut next = 1u32;
        let mut used: HashSet<String> = HashSet::new();
        for collection in &existing {
            used.insert(collection.name.to_ascii_lowercase());
            if !collection.archived {
                continue;
            }
            let Some(rest) = collection.name.strip_prefix("Color Palette ") else {
                continue;
            };
            if let Ok(number) = rest.trim().parse::<u32>() {
                next = next.max(number.saturating_add(1));
            }
        }
        // A hand-made collection could already hold the next name.
        let name = loop {
            let candidate = format!("Color Palette {next}");
            if !used.contains(&candidate.to_ascii_lowercase()) {
                break candidate;
            }
            next = next.saturating_add(1);
        };

        let created = self.create_collection(&name, None)?;
        self.set_collection_archived(created.id, true)?;

        for hex in colors {
            let new = NewClip {
                content: ClipContent::Text(hex.clone()),
                content_hash: hashing::of_str(hex),
                source_app: Some("Color palette".into()),
                search_text: search::normalize(hex),
                preview: hex.clone(),
                html: None,
                rtf: None,
            };
            let id = match self.insert_clip(new)? {
                InsertOutcome::Inserted(id) | InsertOutcome::Duplicate(id) => id,
            };
            self.set_clip_archive(id, Some(created.id))?;
        }

        Ok(self
            .collections()?
            .into_iter()
            .find(|collection| collection.id == created.id)
            .unwrap_or(created))
    }

    /// Returns a collection's name and whether it is an archive.
    pub fn collection_name(&self, id: i64) -> Result<String> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT name FROM collections WHERE id = ?1",
            params![id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .ok_or_else(|| AppError::NotFound(format!("collection {id}")))
    }

    /// Whether a collection is currently an archive.
    pub fn is_archived(&self, id: i64) -> bool {
        self.state.read().archived.contains(&id)
    }

    /// The path to reveal when the user asks Explorer for a clip.
    ///
    /// File clips point at the first copied path (or its folder when the original
    /// has gone), images at the stored PNG. Text lives only in the encrypted
    /// database, so there is nothing on disk to show.
    pub fn reveal_path(&self, id: i64) -> Result<std::path::PathBuf> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        }
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;

        match row.kind {
            ClipKind::Image => {
                let name = row
                    .image_path
                    .ok_or_else(|| AppError::msg("this image has no stored file"))?;
                Ok(self.media_dir.join(name))
            }
            ClipKind::Files => {
                let paths = self.file_paths(id)?;
                let first = paths
                    .first()
                    .ok_or_else(|| AppError::msg("this clip has no stored paths"))?;
                let path = std::path::PathBuf::from(first);
                if path.exists() {
                    Ok(path)
                } else {
                    path.parent()
                        .map(std::path::Path::to_path_buf)
                        .ok_or_else(|| AppError::msg("the original location no longer exists"))
                }
            }
            ClipKind::Text => Err(AppError::msg(
                "text clips live in the encrypted database, not in a file",
            )),
        }
    }

    /// The image file an external editor should open for a clip.
    ///
    /// Refused for encrypted media: on disk that file is ciphertext, so an editor
    /// would show garbage and then save plaintext over the seal.
    pub fn image_file_to_edit(&self, id: i64) -> Result<std::path::PathBuf> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        }
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;

        if row.media_sealed {
            return Err(AppError::msg(
                "this image is encrypted, so it cannot be opened in an editor",
            ));
        }
        if row.kind != ClipKind::Image {
            return Err(AppError::msg("only image clips open in an editor"));
        }
        let name = row
            .image_path
            .ok_or_else(|| AppError::msg("this image has no stored file"))?;
        Ok(self.media_dir.join(name))
    }

    /// Rebuilds an image clip's files and metadata from the file an external editor
    /// has just saved over.
    ///
    /// `source` is the file the editor was handed, and it stays the file the editor
    /// writes after earlier saves have moved the row onto a fresh pair. `before` is
    /// that file's stamp from when it was last rebuilt from, or from when the editor
    /// was launched: an editor that was opened and closed without saving leaves it
    /// identical, and there is nothing to rebuild. The new pair gets fresh names, so
    /// the row points at files the webview has never cached, while `source` is left
    /// where the editor can keep saving into it. Returns whether anything was
    /// rebuilt.
    pub fn refresh_image_files(
        &self,
        id: i64,
        source: &Path,
        before: Option<media::FileStamp>,
    ) -> Result<bool> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        };
        let Some(row) = row else {
            return Ok(false);
        };
        if row.kind != ClipKind::Image || row.media_sealed {
            return Ok(false);
        }
        let Some(name) = row.image_path.clone() else {
            return Ok(false);
        };
        if media::FileStamp::of(source) == before {
            return Ok(false);
        }

        let decoded = match image::open(source) {
            Ok(image) => image.to_rgba8(),
            Err(e) => {
                // Half a file, or something that is not an image any more: leave the
                // clip as it was rather than replacing it with nothing.
                log::warn!("could not read the edited image {}: {e}", source.display());
                return Ok(false);
            }
        };
        let (width, height) = (decoded.width(), decoded.height());

        let files = media::write_image_files(
            &self.media_dir,
            width,
            height,
            decoded.as_raw(),
            self.settings().max_image_bytes,
        )?;
        let updated = {
            let conn = self.conn.lock();
            conn.execute(
                "UPDATE clips
                    SET image_path = ?2, thumb_path = ?3, byte_size = ?4, width = ?5, height = ?6
                  WHERE id = ?1",
                params![
                    id,
                    files.image,
                    files.thumb,
                    files.byte_size,
                    i64::from(width),
                    i64::from(height)
                ],
            )?
        };
        if updated == 0 {
            files.cleanup(&self.media_dir);
            return Ok(false);
        }

        // Only after the row points at the new pair, so a crash cannot leave a clip
        // whose image has been deleted.
        for old in [Some(name), row.thumb_path].into_iter().flatten() {
            // The file the editor was handed is kept even when it was the row's
            // image a moment ago: it may still be open there, and a later save in
            // the same session lands in it.
            if old == files.image || old == files.thumb || self.media_dir.join(&old) == source {
                continue;
            }
            let _ = std::fs::remove_file(self.media_dir.join(old));
        }
        self.refresh_entry(id)?;
        Ok(true)
    }

    /// Replaces a clip's moving asset (MP4 or GIF) and its poster/thumbnail in place.
    ///
    /// Used by the isolated media editor's "Replace clip" action so the clip keeps its
    /// id, tags, collections, pin state, and notes while updating its pixels and media.
    pub fn replace_motion_clip(
        &self,
        id: i64,
        kind: crate::animated::MotionKind,
        media_bytes: &[u8],
        poster_width: u32,
        poster_height: u32,
        poster_rgba: &[u8],
    ) -> Result<()> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        }
        .ok_or_else(|| AppError::NotFound(format!("clip {id}")))?;
        if row.media_sealed {
            return Err(AppError::msg(
                "unlock the vault before replacing a sealed clip",
            ));
        }

        let files = media::write_image_files(
            &self.media_dir,
            poster_width,
            poster_height,
            poster_rgba,
            self.settings().max_image_bytes,
        )?;
        let now = now_ms();
        let byte_size = media_bytes.len() as i64;
        let updated = {
            let conn = self.conn.lock();
            conn.execute(
                "UPDATE clips
                    SET image_path = ?2, thumb_path = ?3, byte_size = ?4,
                        width = ?5, height = ?6, updated_at = ?7
                  WHERE id = ?1",
                params![
                    id,
                    files.image,
                    files.thumb,
                    byte_size,
                    i64::from(poster_width),
                    i64::from(poster_height),
                    now
                ],
            )?
        };
        if updated == 0 {
            files.cleanup(&self.media_dir);
            return Err(AppError::NotFound(format!("clip {id}")));
        }

        // Remove any previous motion file of the opposite kind (e.g. MP4 -> GIF or vice versa).
        for ext in ["mp4", "gif"] {
            if ext != kind.extension() {
                let _ = std::fs::remove_file(self.media_dir.join(format!("{id}.{ext}")));
            }
        }
        let motion_path = self.media_dir.join(format!("{id}.{}", kind.extension()));
        std::fs::write(&motion_path, media_bytes)?;

        for old in [row.image_path, row.thumb_path].into_iter().flatten() {
            if old != files.image && old != files.thumb {
                let _ = std::fs::remove_file(self.media_dir.join(old));
            }
        }
        self.refresh_entry(id)?;
        Ok(())
    }

    /// Copies a clip's payload into a folder the user picked, so it stops living
    /// only inside the encrypted database.
    ///
    /// What lands there follows what the clip is: a picture keeps its moving
    /// asset rather than the still frame, and a file clip reports the originals
    /// that have gone instead of failing the whole export.
    pub fn save_clip(&self, id: i64, dir: &Path) -> Result<SaveReport> {
        std::fs::create_dir_all(dir)?;
        let row = self.clip_row(id)?;
        let mut report = SaveReport::default();

        match row.kind {
            ClipKind::Image => {
                // The moving asset is what a GIF or video clip actually is; the
                // still frame is only what the card draws.
                let (name, bytes) = match self.motion_source(id) {
                    Some((kind, asset)) => (
                        self.save_name(&row, Some(kind))?,
                        self.media_bytes(&asset),
                    ),
                    None => {
                        let stored = row
                            .image_path
                            .clone()
                            .ok_or_else(|| AppError::msg("this image has no stored file"))?;
                        (self.save_name(&row, None)?, self.media_bytes(&stored))
                    }
                };
                let bytes = bytes?.ok_or_else(|| AppError::msg(UNLOCK_TO_SAVE))?;
                let target = unique_path(dir, &name);
                std::fs::write(&target, bytes)?;
                report.push_written(&target);
            }
            ClipKind::Files => {
                for path in self.files_for_row(&row)? {
                    let source = PathBuf::from(&path);
                    if !source.is_file() {
                        report.missing.push(path);
                        continue;
                    }
                    let name = source
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "file".to_string());
                    let target = unique_path(dir, &name);
                    std::fs::copy(&source, &target)?;
                    report.push_written(&target);
                }
                if report.written.is_empty() {
                    return Err(AppError::msg("the original files no longer exist"));
                }
            }
            ClipKind::Text => {
                // The extension follows the payload, so a link lands as a
                // shortcut a double-click opens rather than a stray text file.
                let body = self.readable_body(&row)?;
                let payload = self.text_payload(&row, &body, text_format(&body))?;
                let target = unique_path(dir, &self.save_name(&row, None)?);
                std::fs::write(&target, payload)?;
                report.push_written(&target);
            }
        }
        Ok(report)
    }

    /// Writes one clip to the exact file a "Save as…" dialog returned.
    ///
    /// The format comes from the clip's shape, which the interface chose before
    /// the dialog: a link becomes a shortcut, a colour a CSS custom property, a
    /// moving clip its own GIF or video.
    pub fn save_clip_as(&self, id: i64, path: &Path, format: SaveFormat) -> Result<String> {
        let row = self.clip_row(id)?;
        match row.kind {
            ClipKind::Files => {
                return Err(AppError::msg(
                    "a file clip is saved by copying its files into a folder",
                ));
            }
            ClipKind::Image => {
                let mut name = row
                    .image_path
                    .clone()
                    .ok_or_else(|| AppError::msg("this image has no stored file"))?;
                if format == SaveFormat::Motion {
                    let (_, asset) = self
                        .motion_source(id)
                        .ok_or_else(|| AppError::msg("this clip has no moving image"))?;
                    name = asset;
                }
                let bytes = self
                    .media_bytes(&name)?
                    .ok_or_else(|| AppError::msg(UNLOCK_TO_SAVE))?;
                std::fs::write(path, bytes)?;
            }
            ClipKind::Text => {
                let body = self.readable_body(&row)?;
                let text = self.text_payload(&row, &body, format)?;
                std::fs::write(path, text)?;
            }
        }
        Ok(path.to_string_lossy().into_owned())
    }

    /// The bytes a text clip becomes in a given format.
    fn text_payload(&self, row: &ClipRow, body: &str, format: SaveFormat) -> Result<String> {
        Ok(match format {
            SaveFormat::Text | SaveFormat::Markdown | SaveFormat::Json => body.to_string(),
            SaveFormat::Url => internet_shortcut(body),
            SaveFormat::Css => css_snippet(body),
            SaveFormat::Html => self.rich_html(row).unwrap_or_else(|| html_document(body)),
            SaveFormat::Image | SaveFormat::Motion => {
                return Err(AppError::msg("this clip holds text, not an image"));
            }
        })
    }

    /// The name a "Save as…" dialog should offer, extension included.
    pub fn suggest_save_name(&self, id: i64, format: SaveFormat) -> Result<String> {
        let row = self.clip_row(id)?;
        let moving = (format == SaveFormat::Motion)
            .then(|| self.motion_source(id))
            .flatten()
            .map(|(kind, _)| kind);
        self.save_name(&row, moving)
    }

    /// The name a "Convert to…" dialog should offer, with the target extension.
    ///
    /// Built from the same name a save would use, so a converted copy of a clip
    /// lands next to its sibling rather than inventing an unrelated name.
    pub fn convert_name(&self, id: i64, format: crate::convert::ConvertFormat) -> Result<String> {
        let row = self.clip_row(id)?;
        let base = self.save_name(&row, None)?;
        let stem = Path::new(&base)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| "clip".to_string());
        // A Markdown clip's first line is often a marker (`# Heading`), and a
        // converted file reads better without it in its name.
        let trimmed = stem.trim_start_matches(|c: char| !c.is_alphanumeric()).trim();
        let stem = if trimmed.is_empty() { "clip" } else { trimmed };
        Ok(format!("{stem}.{}", format.extension()))
    }

    /// Everything "Convert to…" needs from a clip, decrypted once.
    ///
    /// Reading it here rather than in the converter keeps the vault key, the
    /// sealed-media rule and the media lookup inside the store, where every other
    /// read already lives.
    pub fn clip_source(&self, id: i64) -> Result<crate::convert::ClipSource> {
        let row = self.clip_row(id)?;
        let files = if row.kind == ClipKind::Files {
            self.files_for_row(&row)?
        } else {
            Vec::new()
        };
        let image = match (row.kind, row.image_path.as_ref()) {
            (ClipKind::Image, Some(name)) => {
                let bytes = self
                    .media_bytes(name)?
                    .ok_or_else(|| AppError::msg(UNLOCK_TO_SAVE))?;
                let decoded = image::load_from_memory(&bytes)?;
                let rgba = decoded.to_rgba8();
                Some((rgba.width(), rgba.height(), rgba.into_raw()))
            }
            _ => None,
        };
        let text = if row.kind == ClipKind::Text {
            Some(self.readable_body(&row)?)
        } else {
            None
        };
        Ok(crate::convert::ClipSource {
            kind: row.kind,
            text,
            html: self.rich_html(&row),
            rtf: vault_text(self.vault_key().as_ref(), &row.rtf, &row.rtf_nonce),
            image,
            files,
            // The recovered video or GIF is what makes this clip a moving picture,
            // and what a video conversion re-encodes.
            motion: self.motion(id).map(|(_, path)| path),
        })
    }

    /// File name for a clip. `moving` names the recovered asset's format when a
    /// GIF or video is what is being written, because its extension is the
    /// asset's, not the still frame's.
    fn save_name(
        &self,
        row: &ClipRow,
        moving: Option<crate::animated::MotionKind>,
    ) -> Result<String> {
        if row.kind == ClipKind::Image {
            let extension = moving
                .map(crate::animated::MotionKind::extension)
                .unwrap_or("png");
            return Ok(format!("capture-{}.{extension}", file_stamp(row.created_at)));
        }
        if row.kind == ClipKind::Files {
            let first = self
                .files_for_row(row)?
                .into_iter()
                .next()
                .unwrap_or_else(|| "files".to_string());
            let name = Path::new(&first)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "files".to_string());
            return Ok(name);
        }

        let text = self.readable_body(row)?;
        let kind = crate::color::classify(&text);
        let (stem, extension) = match kind {
            Some(crate::color::ContentKind::Color) => {
                let hex = crate::color::parse(&text).unwrap_or(text.clone());
                (hex.trim_start_matches('#').to_string(), "txt")
            }
            Some(crate::color::ContentKind::Url) => (url_stem(&text), "url"),
            Some(crate::color::ContentKind::Json) => {
                (format!("json-{}", file_stamp(row.created_at)), "json")
            }
            Some(crate::color::ContentKind::Markdown) => (file_stem_suggestion(&text), "md"),
            _ => (file_stem_suggestion(&text), "txt"),
        };
        Ok(format!("{stem}.{extension}"))
    }

    /// A clip's row, or the not-found error every save path starts with.
    fn clip_row(&self, id: i64) -> Result<ClipRow> {
        let row = {
            let conn = self.conn.lock();
            load_clip_row(&conn, id)?
        };
        row.ok_or_else(|| AppError::NotFound(format!("clip {id}")))
    }

    /// The clip's text, refusing a sealed one the open vault cannot decrypt.
    ///
    /// Writing an empty file for a locked secret would look like a successful
    /// save, so this says what actually happened.
    fn readable_body(&self, row: &ClipRow) -> Result<String> {
        match self.body_text(row) {
            Some(text) => Ok(text),
            None if is_sealed(row) => Err(AppError::msg(UNLOCK_TO_SAVE)),
            None => Ok(String::new()),
        }
    }

    /// The HTML/RTF styling captured with a text clip, when there is any.
    fn rich_html(&self, row: &ClipRow) -> Option<String> {
        let vault = self.vault_key();
        vault_text(vault.as_ref(), &row.html, &row.html_nonce)
            .filter(|html| !html.trim().is_empty())
    }

    /// The moving asset's file name on disk, with the kind it is.
    fn motion_source(&self, id: i64) -> Option<(crate::animated::MotionKind, String)> {
        self.motion(id).and_then(|(kind, path)| {
            path.file_name()
                .map(|name| (kind, name.to_string_lossy().into_owned()))
        })
    }

    pub fn rename_collection(&self, id: i64, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::msg("collection name cannot be empty"));
        }
        {
            let state = self.state.read();
            if state.saved_gifs == Some(id) {
                return Err(AppError::msg("the saved GIFs collection cannot be renamed"));
            }
            if state.notes == Some(id) {
                return Err(AppError::msg("the clip notes archive cannot be renamed"));
            }
        }
        if name.eq_ignore_ascii_case(SAVED_GIFS_COLLECTION)
            || name.eq_ignore_ascii_case(CLIP_NOTES_COLLECTION)
        {
            return Err(AppError::msg(format!(
                "the name \"{name}\" is reserved"
            )));
        }
        let previous = self.collection_name(id).ok();
        let archived = self.state.read().archived.contains(&id);
        {
            let conn = self.conn.lock();
            // Checked here rather than left to the UNIQUE index: the raw SQLite
            // message ("UNIQUE constraint failed: collections.name") is not
            // something to show a person who mistyped a name.
            let duplicate = conn
                .query_row(
                    "SELECT id FROM collections WHERE name = ?1 COLLATE NOCASE AND id <> ?2",
                    params![name, id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .is_some();
            if duplicate {
                return Err(AppError::msg(format!(
                    "a collection or archive named \"{name}\" already exists"
                )));
            }
            let changed = conn.execute(
                "UPDATE collections SET name = ?2 WHERE id = ?1",
                params![id, name],
            )?;
            if changed == 0 {
                return Err(AppError::NotFound(format!("collection {id}")));
            }
        }
        if archived && let Some(previous) = previous {
            self.rename_archive_dir(&previous, name);
        }
        Ok(())
    }

    /// Moves an archive folder to follow a rename, best-effort.
    fn rename_archive_dir(&self, previous: &str, next: &str) {
        let data_dir = self.data_dir();
        let from = crate::storage::archive_dir(data_dir, previous);
        let to = crate::storage::archive_dir(data_dir, next);
        if from != to && from.is_dir() {
            if let Some(parent) = to.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = std::fs::rename(&from, &to) {
                log::warn!("could not rename the archive folder: {e}");
            }
        }
    }

    pub fn delete_collection(&self, id: i64) -> Result<()> {
        {
            let state = self.state.read();
            if state.saved_gifs == Some(id) {
                return Err(AppError::msg("the saved GIFs collection cannot be deleted"));
            }
            if state.notes == Some(id) {
                return Err(AppError::msg("the clip notes archive cannot be deleted"));
            }
        }
        let name = self.collection_name(id).ok();
        {
            let conn = self.conn.lock();
            let changed = conn.execute("DELETE FROM collections WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(AppError::NotFound(format!("collection {id}")));
            }
        }
        self.state.write().archived.remove(&id);
        if let Some(name) = name {
            crate::storage::remove_archive_dir(self.data_dir(), &name);
        }
        // Links cascade, so affected clips need their projections refreshed.
        let affected: Vec<i64> = self
            .state
            .read()
            .clips
            .iter()
            .filter(|(_, entry)| entry.summary.collection_ids.contains(&id))
            .map(|(id, _)| *id)
            .collect();
        for clip_id in affected {
            let ids = {
                let conn = self.conn.lock();
                load_collection_ids(&conn, clip_id)?
            };
            if let Some(entry) = self.state.write().clips.get_mut(&clip_id) {
                entry.summary.collection_ids = ids;
            }
        }
        Ok(())
    }

    /// Replaces the *ordinary* collections a clip is filed under.
    ///
    /// Archive membership is deliberately left alone: archiving is a single slot
    /// (see [`Store::set_clip_archive`]) and unticking a collection in the preview
    /// pane must not silently unarchive the clip.
    pub fn set_clip_collections(&self, clip_id: i64, ids: &[i64]) -> Result<Vec<i64>> {
        let archived = self.state.read().archived.clone();
        {
            let mut conn = self.conn.lock();
            let tx = conn.transaction()?;
            // Only the non-archive links are being replaced.
            tx.execute(
                "DELETE FROM clip_collections
                  WHERE clip_id = ?1
                    AND collection_id NOT IN (SELECT id FROM collections WHERE archived = 1)",
                params![clip_id],
            )?;
            for collection_id in ids {
                if archived.contains(collection_id) {
                    // Archives are chosen through the archive slot instead.
                    continue;
                }
                // Silently skip ids that no longer exist rather than failing the
                // whole update; the UI may be holding a stale list.
                let exists: bool = tx
                    .query_row(
                        "SELECT 1 FROM collections WHERE id = ?1",
                        params![collection_id],
                        |_| Ok(true),
                    )
                    .optional()?
                    .unwrap_or(false);
                if exists {
                    tx.execute(
                        "INSERT OR IGNORE INTO clip_collections (clip_id, collection_id)
                         VALUES (?1, ?2)",
                        params![clip_id, collection_id],
                    )?;
                }
            }
            tx.commit()?;
        }
        let applied = {
            let conn = self.conn.lock();
            load_collection_ids(&conn, clip_id)?
        };
        // Rebuild instead of patching the field: filing a clip has to be reflected
        // in the list and in the counts right away.
        self.refresh_entry(clip_id)?;
        Ok(applied)
    }

    /// Files a clip into exactly one archive collection, or takes it out of every
    /// archive when `archive_id` is `None`.
    pub fn set_clip_archive(&self, clip_id: i64, archive_id: Option<i64>) -> Result<Vec<i64>> {
        let saved = { self.state.read().saved_gifs };
        {
            let mut conn = self.conn.lock();
            let tx = conn.transaction()?;
            if let Some(archive_id) = archive_id {
                let archived: bool = tx
                    .query_row(
                        "SELECT archived FROM collections WHERE id = ?1",
                        params![archive_id],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?
                    .is_some_and(|value| value != 0);
                if !archived {
                    return Err(AppError::msg("that collection is not an archive"));
                }
            }
            // One archive at a time: clearing first is what makes the slot singular.
            // The hidden saved-GIF archive sits outside that slot, so a shelf clip
            // stays saved when it is filed into a user archive.
            tx.execute(
                "DELETE FROM clip_collections
                  WHERE clip_id = ?1
                    AND collection_id IN (SELECT id FROM collections WHERE archived = 1)
                    AND collection_id IS NOT ?2",
                params![clip_id, saved],
            )?;
            if let Some(archive_id) = archive_id {
                tx.execute(
                    "INSERT OR IGNORE INTO clip_collections (clip_id, collection_id)
                     VALUES (?1, ?2)",
                    params![clip_id, archive_id],
                )?;
            }
            tx.commit()?;
        }
        let applied = {
            let conn = self.conn.lock();
            load_collection_ids(&conn, clip_id)?
        };
        self.refresh_entry(clip_id)?;
        Ok(applied)
    }

    // -----------------------------------------------------------------------
    // Tags
    // -----------------------------------------------------------------------

    pub fn tags(&self) -> Result<Vec<Tag>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT t.id, t.name, t.color,
                    (SELECT COUNT(*) FROM clip_tags ct WHERE ct.tag_id = t.id)
               FROM tags t
              ORDER BY t.name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Tag {
                id: row.get(0)?,
                name: row.get(1)?,
                color: row.get(2)?,
                clip_count: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn tag_clip_ids(conn: &Connection, tag_id: i64) -> Result<Vec<i64>> {
        let mut stmt = conn.prepare("SELECT clip_id FROM clip_tags WHERE tag_id = ?1")?;
        let rows = stmt.query_map(params![tag_id], |row| row.get::<_, i64>(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn refresh_many(&self, ids: &[i64]) -> Result<()> {
        for id in ids {
            self.refresh_entry(*id)?;
        }
        Ok(())
    }

    /// Renames a tag. Renaming onto a name that already exists merges the two
    /// instead of failing, which is what a user asking for the rename expects.
    pub fn rename_tag(&self, id: i64, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(AppError::msg("tag name cannot be empty"));
        }
        let mut affected: Vec<i64> = {
            let mut conn = self.conn.lock();
            let tx = conn.transaction()?;
            let current: Option<String> = tx
                .query_row("SELECT name FROM tags WHERE id = ?1", params![id], |row| {
                    row.get::<_, String>(0)
                })
                .optional()?;
            let Some(current) = current else {
                return Err(AppError::NotFound(format!("tag {id}")));
            };
            if current == name {
                return Ok(());
            }
            let mut affected = Self::tag_clip_ids(&tx, id)?;
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM tags WHERE name = ?1 COLLATE NOCASE AND id != ?2",
                    params![name, id],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            match existing {
                Some(target) => {
                    tx.execute(
                        "INSERT OR IGNORE INTO clip_tags (clip_id, tag_id)
                         SELECT clip_id, ?2 FROM clip_tags WHERE tag_id = ?1",
                        params![id, target],
                    )?;
                    tx.execute("DELETE FROM tags WHERE id = ?1", params![id])?;
                    affected.extend(Self::tag_clip_ids(&tx, target)?);
                }
                None => {
                    tx.execute(
                        "UPDATE tags SET name = ?2 WHERE id = ?1",
                        params![id, name],
                    )?;
                }
            }
            tx.commit()?;
            affected
        };
        affected.sort_unstable();
        affected.dedup();
        // Tag names are part of the search index, so the projection is stale now.
        self.refresh_many(&affected)?;
        Ok(())
    }

    pub fn delete_tag(&self, id: i64) -> Result<()> {
        let affected = {
            let conn = self.conn.lock();
            let affected = Self::tag_clip_ids(&conn, id)?;
            let removed = conn.execute("DELETE FROM tags WHERE id = ?1", params![id])?;
            if removed == 0 {
                return Err(AppError::NotFound(format!("tag {id}")));
            }
            affected
        };
        self.refresh_many(&affected)?;
        Ok(())
    }

    /// Sets (or clears) the color a tag is painted with in the sidebar.
    pub fn set_tag_color(&self, id: i64, color: Option<&str>) -> Result<()> {
        let color = match color.map(str::trim).filter(|value| !value.is_empty()) {
            Some(raw) => Some(
                crate::color::parse(raw)
                    .ok_or_else(|| AppError::msg(format!("\"{raw}\" is not a color")))?,
            ),
            None => None,
        };
        let conn = self.conn.lock();
        let changed = conn.execute(
            "UPDATE tags SET color = ?2 WHERE id = ?1",
            params![id, color],
        )?;
        if changed == 0 {
            return Err(AppError::NotFound(format!("tag {id}")));
        }
        Ok(())
    }

    pub fn set_clip_tags(&self, clip_id: i64, names: &[String]) -> Result<Vec<String>> {
        let mut cleaned: Vec<String> = Vec::new();
        for name in names {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            if !cleaned
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(name))
            {
                cleaned.push(name.to_string());
            }
        }
        if cleaned.len() > 32 {
            return Err(AppError::msg("at most 32 tags per clip"));
        }

        {
            let mut conn = self.conn.lock();
            let tx = conn.transaction()?;
            tx.execute("DELETE FROM clip_tags WHERE clip_id = ?1", params![clip_id])?;
            for name in &cleaned {
                let created_at = now_ms();
                tx.execute(
                    "INSERT OR IGNORE INTO tags (name, created_at) VALUES (?1, ?2)",
                    params![name, created_at],
                )?;
                let tag_id: i64 = tx.query_row(
                    "SELECT id FROM tags WHERE name = ?1 COLLATE NOCASE",
                    params![name],
                    |row| row.get(0),
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO clip_tags (clip_id, tag_id) VALUES (?1, ?2)",
                    params![clip_id, tag_id],
                )?;
            }
            // Drop tags that are no longer attached to anything.
            tx.execute(
                "DELETE FROM tags WHERE id NOT IN (SELECT tag_id FROM clip_tags)",
                [],
            )?;
            tx.commit()?;
        }

        let applied = {
            let conn = self.conn.lock();
            load_tag_names(&conn, clip_id)?
        };
        // Tags feed the search index, so the projection has to be rebuilt rather
        // than patched.
        self.refresh_entry(clip_id)?;
        Ok(applied)
    }

    // -----------------------------------------------------------------------
    // Stats
    // -----------------------------------------------------------------------

    pub fn stats(&self) -> Result<Stats> {
        let state = self.state.read();
        let mut stats = Stats {
            total: 0,
            pinned: 0,
            images: 0,
            files: 0,
            image_files: 0,
            archived: 0,
            colors: 0,
            media_bytes: 0,
            database_bytes: 0,
        };
        for entry in state.clips.values() {
            if entry
                .summary
                .collection_ids
                .iter()
                .any(|id| state.archived.contains(id))
            {
                stats.archived += 1;
                continue;
            }
            stats.total += 1;
            if entry.summary.pinned {
                stats.pinned += 1;
            }
            if entry.summary.color.is_some() {
                stats.colors += 1;
            }
            match entry.summary.kind {
                ClipKind::Image => stats.images += 1,
                ClipKind::Files => {
                    stats.files += 1;
                    // Counted apart from `images` so the text count, which is
                    // `total - images - files`, cannot double-count it.
                    if entry.summary.thumb_file.is_some() {
                        stats.image_files += 1;
                    }
                }
                ClipKind::Text => {}
            }
        }
        drop(state);

        if let Ok(entries) = std::fs::read_dir(&self.media_dir) {
            stats.media_bytes = entries
                .flatten()
                .filter_map(|entry| entry.metadata().ok())
                .filter(|meta| meta.is_file())
                .map(|meta| meta.len() as i64)
                .sum();
        }
        for suffix in ["", "-wal", "-shm"] {
            let candidate = PathBuf::from(format!("{}{suffix}", self.db_path.display()));
            if let Ok(meta) = std::fs::metadata(&candidate) {
                stats.database_bytes += meta.len() as i64;
            }
        }

        Ok(stats)
    }

    // -----------------------------------------------------------------------
    // Paste stack
    // -----------------------------------------------------------------------

    /// The queue, in the order items were added.
    ///
    /// Clip items are resolved from the projection, so this costs one small query
    /// and no decryption. A queued clip that is no longer in the projection is
    /// dropped from the answer rather than shown as a hole.
    pub fn stack(&self) -> Result<Vec<StackEntry>> {
        let rows = self.stack_rows()?;
        let state = self.state.read();
        let mut entries = Vec::with_capacity(rows.len());
        for (id, clip_id, text) in rows {
            match (clip_id, text) {
                (Some(clip_id), _) => {
                    if let Some(entry) = state.clips.get(&clip_id) {
                        entries.push(StackEntry {
                            id,
                            clip: Some(entry.summary.clone()),
                            text: None,
                        });
                    }
                }
                (_, Some(text)) => entries.push(StackEntry {
                    id,
                    clip: None,
                    text: Some(text),
                }),
                _ => {}
            }
        }
        Ok(entries)
    }

    fn stack_rows(&self) -> Result<Vec<(i64, Option<i64>, Option<String>)>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT id, clip_id, text FROM paste_stack ORDER BY id")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// How many items are queued, without building the entries.
    pub fn stack_len(&self) -> Result<usize> {
        let conn = self.conn.lock();
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM paste_stack", [], |row| row.get(0))?;
        Ok(count.max(0) as usize)
    }

    /// Appends clips, skipping ids that are not stored clips and stopping at the
    /// cap. Answers how many were queued.
    pub fn stack_push(&self, ids: &[i64]) -> Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut room = STACK_LIMIT.saturating_sub(stack_count(&tx)?);
        let now = now_ms();
        let mut added = 0;
        for id in ids {
            if room == 0 {
                break;
            }
            // A stale id would trip the foreign key and abort the whole batch, so
            // it is checked rather than assumed.
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM clips WHERE id = ?1)",
                params![id],
                |row| row.get(0),
            )?;
            if !exists {
                continue;
            }
            tx.execute(
                "INSERT INTO paste_stack (clip_id, added_at) VALUES (?1, ?2)",
                params![id, now],
            )?;
            added += 1;
            room -= 1;
        }
        tx.commit()?;
        Ok(added)
    }

    /// Appends literal lines, stopping at the cap. Answers how many were queued.
    pub fn stack_push_lines(&self, lines: &[String]) -> Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut room = STACK_LIMIT.saturating_sub(stack_count(&tx)?);
        let now = now_ms();
        let mut added = 0;
        for line in lines {
            if room == 0 {
                break;
            }
            tx.execute(
                "INSERT INTO paste_stack (text, added_at) VALUES (?1, ?2)",
                params![line, now],
            )?;
            added += 1;
            room -= 1;
        }
        tx.commit()?;
        Ok(added)
    }

    /// Replaces the queue with a collection's clips, in the order the collection
    /// view lists them.
    pub fn stack_replace_from_collection(&self, collection_id: i64) -> Result<usize> {
        let ids: Vec<i64> = self
            .list(
                &ClipFilter {
                    collection_id: Some(collection_id),
                    include_archived: true,
                    ..Default::default()
                },
                "",
                STACK_LIMIT,
                0,
            )
            .items
            .into_iter()
            .map(|clip| clip.id)
            .collect();
        self.stack_clear()?;
        self.stack_push(&ids)
    }

    /// Drops one item by its row id.
    pub fn stack_remove(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM paste_stack WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn stack_clear(&self) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute("DELETE FROM paste_stack", [])?;
        Ok(())
    }

    /// The item at the front of the queue, as `(row id, clip id or literal text)`.
    pub fn stack_first(&self) -> Result<Option<(i64, Option<i64>, Option<String>)>> {
        let conn = self.conn.lock();
        Ok(conn
            .query_row(
                "SELECT id, clip_id, text FROM paste_stack ORDER BY id LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?)
    }
}

/// How many items the queue holds, read inside a transaction.
fn stack_count(conn: &Connection) -> Result<usize> {
    let count: i64 = conn.query_row("SELECT COUNT(*) FROM paste_stack", [], |row| row.get(0))?;
    Ok(count.max(0) as usize)
}

/// Splits pasted text into one stack item per line.
///
/// Two shapes are the same rule: a Markdown bullet list, where the marker is
/// removed, and plain text, where there is nothing to remove. A marker only counts
/// when whitespace follows it, so `**bold**` and `*emphasis*` keep their asterisks
/// instead of losing them to the split.
pub fn split_lines(text: &str) -> Vec<String> {
    let mut items = Vec::new();
    for raw in text.lines() {
        let mut line = raw.trim_start();
        if line.trim().is_empty() {
            continue;
        }
        if let Some(rest) = strip_list_marker(line) {
            line = rest.trim_start();
        }
        // A task box rides with the marker it followed: "- [ ] call back".
        if let Some(rest) = strip_task_box(line) {
            line = rest.trim_start();
        }
        if line.trim().is_empty() {
            continue;
        }
        items.push(line.trim_end().to_string());
    }
    items
}

/// Removes a leading bullet or ordered marker, with the whitespace after it.
fn strip_list_marker(line: &str) -> Option<&str> {
    let first = line.chars().next()?;
    if matches!(first, '-' | '*' | '+' | '•' | '·') {
        let rest = &line[first.len_utf8()..];
        return rest.starts_with([' ', '\t']).then_some(rest);
    }

    // "(1) text" and "(a) text".
    if first == '(' {
        if let Some(close) = line.find(')') {
            let inner = &line[1..close];
            if !inner.is_empty()
                && inner.len() <= 3
                && inner.chars().all(|c| c.is_ascii_alphanumeric())
            {
                let rest = &line[close + 1..];
                if rest.starts_with([' ', '\t']) {
                    return Some(rest);
                }
            }
        }
        return None;
    }

    // "1. text", "1) text", "a. text".
    let marker_len = match line.chars().next() {
        Some(c) if c.is_ascii_digit() => line
            .char_indices()
            .take_while(|(_, c)| c.is_ascii_digit())
            .count(),
        // One letter only: "Note. This" is prose, not a list item.
        Some(c) if c.is_ascii_alphabetic() => 1,
        _ => return None,
    };
    let rest = &line[marker_len..];
    let after = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))?;
    after.starts_with([' ', '\t']).then_some(after)
}

/// Removes a leading Markdown task box: `[ ]`, `[x]` or `[X]`.
fn strip_task_box(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('[')?;
    let close = rest.find(']')?;
    let inner = rest[..close].trim();
    if !inner.is_empty() && !inner.eq_ignore_ascii_case("x") {
        return None;
    }
    Some(&rest[close + 1..])
}

// ---------------------------------------------------------------------------
// Free helpers
// ---------------------------------------------------------------------------

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// A path in `dir` that does not exist yet, appending " (2)", " (3)" … as needed.
/// What a text payload is, as far as saving it is concerned.
fn text_format(text: &str) -> SaveFormat {
    match crate::color::classify(text) {
        Some(crate::color::ContentKind::Url) => SaveFormat::Url,
        Some(crate::color::ContentKind::Json) => SaveFormat::Json,
        Some(crate::color::ContentKind::Markdown) => SaveFormat::Markdown,
        _ => SaveFormat::Text,
    }
}

/// The body of a Windows `.url` shortcut, so a saved link opens in a browser
/// with a double-click instead of landing in Notepad.
fn internet_shortcut(url: &str) -> String {
    format!("[InternetShortcut]\r\nURL={}\r\n", url.trim())
}

/// A colour as a custom property, ready to paste into a stylesheet.
fn css_snippet(text: &str) -> String {
    let hex = crate::color::parse(text).unwrap_or_else(|| text.trim().to_string());
    format!(":root {{\n  --color: {hex};\n}}\n")
}

/// A styled copy is normally the captured HTML. A clip that had none still gets
/// a document, so choosing that format is never a dead end.
fn html_document(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            c => escaped.push(c),
        }
    }
    format!(
        "<!doctype html>\n<html>\n<head><meta charset=\"utf-8\"><title>Kept clip</title></head>\n\
         <body>\n<pre>{escaped}</pre>\n</body>\n</html>\n"
    )
}

/// A file-name stem for a link: its host and path, with anything Windows refuses
/// in a name replaced by a dash.
fn url_stem(url: &str) -> String {
    let without_scheme = url
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let path = without_scheme.split(['?', '#']).next().unwrap_or_default();
    let stem: String = path
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .take(60)
        .collect();
    let stem = stem.trim_matches('-').trim_end_matches('.').to_string();
    if stem.is_empty() {
        "link".to_string()
    } else {
        stem
    }
}

/// Subfolder a sorted export gives each kind of clip.
fn kind_folder(kind: ClipKind) -> &'static str {
    match kind {
        ClipKind::Image => "Images",
        ClipKind::Text => "Text",
        ClipKind::Files => "Files",
    }
}

/// Local creation time in a form that sorts and survives every file system.
fn file_stamp(ms: i64) -> String {
    let time = match chrono::DateTime::from_timestamp_millis(ms) {
        Some(utc) => utc.with_timezone(&chrono::Local),
        None => chrono::DateTime::UNIX_EPOCH.with_timezone(&chrono::Local),
    };
    time.format("%Y-%m-%d-%H%M%S").to_string()
}

pub(crate) fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "clip".to_string());
    let extension = path
        .extension()
        .map(|ext| format!(".{}", ext.to_string_lossy()))
        .unwrap_or_default();
    for index in 2..10_000 {
        let candidate = dir.join(format!("{stem} ({index}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem}-{}{extension}", now_ms()))
}

/// Turns the first meaningful line of a clip into a usable file name.
fn file_stem_suggestion(text: &str) -> String {
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("clip");
    let mut stem: String = first
        .chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .take(60)
        .collect();
    stem = stem.split_whitespace().collect::<Vec<_>>().join(" ");
    let stem = stem.trim().trim_end_matches('.').to_string();
    if stem.is_empty() {
        "clip".to_string()
    } else {
        stem
    }
}

/// Timestamp guaranteed to be strictly newer than every stored clip.
///
/// Wall-clock milliseconds are not fine-grained enough to order two writes that
/// land in the same tick, and the list is sorted by `updated_at`. Without the
/// `max(...)` the promise "the clip you just picked moves to the top" would depend
/// on timer resolution and could quietly stop holding.
///
/// Must be called while holding the connection lock, so that reading
/// `MAX(updated_at)` and the write it accompanies form one atomic step.
fn next_stamp(conn: &Connection) -> Result<i64> {
    let newest: i64 = conn.query_row(
        "SELECT COALESCE(MAX(updated_at), 0) FROM clips",
        [],
        |row| row.get(0),
    )?;
    Ok(now_ms().max(newest.saturating_add(1)))
}

/// Whether the folder a database lives in can host SQLite's write-ahead log.
///
/// WAL keeps its state in a shared-memory file that is memory-mapped, and it is the
/// one part of SQLite that a network filesystem or a streamed cloud drive cannot
/// support: the client moves the file underneath SQLite, which then reports a
/// "locking protocol" error and stalls. A FAT volume is the same story for a
/// different reason — no memory-mapped shared files. Those folders keep the rollback
/// journal, which is slower per write and correct.
///
/// Anything that cannot be examined is treated as local: guessing wrong towards WAL
/// costs speed at worst, while guessing wrong the other way would make every write
/// slower on a normal disk. A volume that answers the query with an error is the one
/// exception — an emulated volume is exactly what cannot be trusted with WAL.
fn folder_supports_wal(db_path: &Path) -> bool {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetVolumeInformationW};

        let text = db_path.to_string_lossy();
        let Some((drive, _)) = text.split_once(":\\") else {
            return true;
        };
        let root: Vec<u16> = format!("{drive}:\\")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: the string is NUL-terminated and outlives the call. The numbers are
        // DRIVE_UNKNOWN, DRIVE_NO_ROOT_DIR and DRIVE_REMOTE from the Win32 header;
        // the constants themselves live behind a feature this crate does not enable.
        let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
        if matches!(kind, 0 | 1 | 4) {
            return false;
        }
        // MAX_PATH + 1: Windows documents this buffer in characters, and a virtual
        // volume — Google Drive's, for one — rejects anything shorter with
        // ERROR_BAD_LENGTH instead of filling in a name that would have fitted.
        let mut filesystem = [0u16; 261];
        // SAFETY: the buffer is a local with a length the call is told about.
        let read = unsafe {
            GetVolumeInformationW(PCWSTR(root.as_ptr()), None, None, None, None, Some(&mut filesystem))
        };
        if read.is_err() {
            // A volume that cannot even be asked what it is has no business hosting
            // the write-ahead log; the rollback journal works anywhere.
            return false;
        }
        let name = String::from_utf16_lossy(&filesystem);
        !name.trim_end_matches('\0').to_ascii_uppercase().starts_with("FAT")
    }
    #[cfg(not(windows))]
    {
        let _ = db_path;
        true
    }
}

fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;

    // Databases created before archives existed need the column added by hand;
    // `CREATE TABLE IF NOT EXISTS` leaves an existing table alone.
    let has_archived = {
        let mut stmt = conn.prepare("PRAGMA table_info(collections)")?;
        let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
        names
            .collect::<rusqlite::Result<Vec<String>>>()?
            .iter()
            .any(|name| name == "archived")
    };
    if !has_archived {
        conn.execute(
            "ALTER TABLE collections ADD COLUMN archived INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
        log::info!("added the archived flag to collections");
    }

    // OCR arrived later than the first schema; add its columns to older databases.
    let clip_columns: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(clips)")?;
        let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
        names.collect::<rusqlite::Result<Vec<String>>>()?
    };
    for (column, ddl) in [
        ("ocr_text", "ALTER TABLE clips ADD COLUMN ocr_text BLOB"),
        ("ocr_nonce", "ALTER TABLE clips ADD COLUMN ocr_nonce BLOB"),
        (
            "ocr_state",
            "ALTER TABLE clips ADD COLUMN ocr_state INTEGER NOT NULL DEFAULT 0",
        ),
        ("html", "ALTER TABLE clips ADD COLUMN html BLOB"),
        ("html_nonce", "ALTER TABLE clips ADD COLUMN html_nonce BLOB"),
        ("rtf", "ALTER TABLE clips ADD COLUMN rtf BLOB"),
        ("rtf_nonce", "ALTER TABLE clips ADD COLUMN rtf_nonce BLOB"),
        ("note", "ALTER TABLE clips ADD COLUMN note BLOB"),
        ("note_nonce", "ALTER TABLE clips ADD COLUMN note_nonce BLOB"),
        ("secret_level", "ALTER TABLE clips ADD COLUMN secret_level TEXT"),
        (
            "face_count",
            "ALTER TABLE clips ADD COLUMN face_count INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "face_state",
            "ALTER TABLE clips ADD COLUMN face_state INTEGER NOT NULL DEFAULT 0",
        ),
        // Marks a row whose image, thumbnail and animation files are ciphertext.
        // A separate flag from `secret_level` because sealing media is a second
        // step that can fail on its own: a clip whose pixels refused to encrypt
        // must not claim to be sealed.
        (
            "media_sealed",
            "ALTER TABLE clips ADD COLUMN media_sealed INTEGER NOT NULL DEFAULT 0",
        ),
        // The address a recovered video came from, for the context menu's
        // "Copy Video URL".
        (
            "motion_url",
            "ALTER TABLE clips ADD COLUMN motion_url TEXT",
        ),
        // Measured once, the first time a clip's details are shown.
        (
            "duration_ms",
            "ALTER TABLE clips ADD COLUMN duration_ms INTEGER",
        ),
        // The address a cleaned link was copied from, for "Copy uncleaned URL".
        (
            "original_url",
            "ALTER TABLE clips ADD COLUMN original_url TEXT",
        ),
    ] {
        if !clip_columns.iter().any(|name| name == column) {
            conn.execute(ddl, [])?;
            log::info!("added the {column} column to clips");
        }
    }

    let tag_columns: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(tags)")?;
        let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
        names.collect::<rusqlite::Result<Vec<String>>>()?
    };
    if !tag_columns.iter().any(|name| name == "color") {
        conn.execute("ALTER TABLE tags ADD COLUMN color TEXT", [])?;
        log::info!("added the color column to tags");
    }

    // One-time correction: `hideOnBlur` used to default to on, and writing any
    // other setting persisted that default into the database. Anyone who changed
    // a setting therefore carries `true` around even though they never chose it,
    // so the new off-by-default would otherwise appear to be ignored.
    let already_reset = conn
        .query_row(
            "SELECT 1 FROM meta WHERE key = ?1",
            params![FOCUS_HIDE_RESET_KEY],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !already_reset {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES ('hideOnBlur', 'false')
             ON CONFLICT(key) DO UPDATE SET value = 'false'",
            [],
        )?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            params![FOCUS_HIDE_RESET_KEY],
        )?;
        log::info!("reset hide-on-blur to the new default (off)");
    }

    // The first-run wizard arrived after the app did. A database that already
    // holds clips, or a setting the user changed, belongs to someone who has
    // used Kept before, so do not interrupt them with setup on upgrade.
    // A fresh database only has the `hideOnBlur` row written just above.
    let already_backfilled = conn
        .query_row(
            "SELECT 1 FROM meta WHERE key = ?1",
            params![SETUP_BACKFILL_KEY],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if !already_backfilled {
        let has_history: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM clips)
                OR EXISTS(SELECT 1 FROM settings WHERE key <> 'hideOnBlur')",
            [],
            |row| row.get(0),
        )?;
        if has_history {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('setupComplete', 'true')
                 ON CONFLICT(key) DO UPDATE SET value = 'true'",
                [],
            )?;
            log::info!("marked setup complete for an existing installation");
        }
        conn.execute(
            "INSERT INTO meta (key, value) VALUES (?1, '1')
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            params![SETUP_BACKFILL_KEY],
        )?;
    }

    conn.execute(
        "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![SCHEMA_VERSION],
    )?;
    Ok(())
}

/// Rewrites any rows written by an encrypting build as plain text.
///
/// Migration is per row and leaves nonces NULL, so a crash midway simply resumes
/// on the next launch. The legacy key is deleted once nothing encrypted remains.
fn migrate_encrypted_rows(
    conn: &Connection,
    cipher: Option<&Cipher>,
    key_path: &Path,
) -> Result<()> {
    let encrypted = has_encrypted_rows(conn)?;
    let Some(cipher) = cipher else {
        if encrypted {
            log::warn!(
                "history contains encrypted clips but key.bin is unavailable; those clips are skipped"
            );
        }
        return Ok(());
    };

    if !encrypted {
        // A leftover key from an old install whose history was already cleared.
        remove_legacy_key(key_path);
        return Ok(());
    }

    let rows = query_clips(conn, None)?;
    let mut migrated = 0usize;
    let mut failures = 0usize;
    for row in rows {
        // Only legacy rows: a vault-sealed one is not this migration's business,
        // and decrypting it with the old key would only produce a failure.
        if !has_legacy_seal(&row) {
            continue;
        }

        let decrypted = (|| -> Result<_> {
            Ok((
                decrypt_pair(cipher, &row.preview, &row.preview_nonce)?,
                decrypt_pair(cipher, &row.body, &row.body_nonce)?,
                decrypt_pair(cipher, &row.files, &row.files_nonce)?,
                decrypt_pair(cipher, &row.ocr_text, &row.ocr_nonce)?,
                decrypt_pair(cipher, &row.html, &row.html_nonce)?,
                decrypt_pair(cipher, &row.rtf, &row.rtf_nonce)?,
                decrypt_pair(cipher, &row.note, &row.note_nonce)?,
            ))
        })();

        let Ok((preview, body, files, ocr, html, rtf, note)) = decrypted else {
            failures += 1;
            log::warn!("could not decrypt legacy clip {}", row.id);
            continue;
        };

        conn.execute(
            "UPDATE clips
                SET preview = ?2, preview_nonce = NULL,
                    body = ?3, body_nonce = NULL,
                    files = ?4, files_nonce = NULL,
                    ocr_text = ?5, ocr_nonce = NULL,
                    html = ?6, html_nonce = NULL,
                    rtf = ?7, rtf_nonce = NULL,
                    note = ?8, note_nonce = NULL
              WHERE id = ?1",
            params![row.id, preview, body, files, ocr, html, rtf, note],
        )?;
        migrated += 1;
    }

    if failures == 0 {
        remove_legacy_key(key_path);
        log::info!("migrated {migrated} encrypted clip(s) to plain text");
    } else {
        log::warn!(
            "migrated {migrated} encrypted clip(s); {failures} could not be read and key.bin was kept"
        );
    }
    Ok(())
}

/// True when any row still carries *legacy* encryption.
///
/// The vault's one-byte marker is excluded: those rows are the normal state now,
/// and treating them as orphaned would report every secret on every start and try
/// to decrypt them with the wrong key.
fn has_encrypted_rows(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM clips
             WHERE (preview_nonce IS NOT NULL AND preview_nonce <> x'76')
                OR (body_nonce IS NOT NULL AND body_nonce <> x'76')
                OR (files_nonce IS NOT NULL AND files_nonce <> x'76')
                OR (ocr_nonce IS NOT NULL AND ocr_nonce <> x'76')
                OR (html_nonce IS NOT NULL AND html_nonce <> x'76')
                OR (rtf_nonce IS NOT NULL AND rtf_nonce <> x'76')
                OR (note_nonce IS NOT NULL AND note_nonce <> x'76')
         )",
        [],
        |row| row.get::<_, i64>(0),
    )? != 0)
}

fn decrypt_pair(
    cipher: &Cipher,
    value: &Option<Vec<u8>>,
    nonce: &Option<Vec<u8>>,
) -> Result<Option<Vec<u8>>> {
    match (value, nonce) {
        (Some(ciphertext), Some(nonce)) => Ok(Some(cipher.open(nonce, ciphertext)?)),
        (Some(plain), None) => Ok(Some(plain.clone())),
        _ => Ok(None),
    }
}

fn remove_legacy_key(key_path: &Path) {
    if let Err(e) = std::fs::remove_file(key_path)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        log::warn!("could not remove the legacy key file: {e}");
    }
}

/// Reads a payload column as UTF-8. A legacy row that could not be migrated is
/// left with a nonce and deliberately reads as empty rather than as ciphertext.
/// A stored text column.
///
/// A column with no nonce is plain text, exactly as before. A column *with* one was
/// sealed by the vault: while the vault is open it is decrypted here and nowhere
/// else, and while it is locked the answer is `None`, which is what keeps a locked
/// secret from being read, searched, copied or exported by any code path.
fn vault_text(
    vault: Option<&crate::vault::VaultKey>,
    value: &Option<Vec<u8>>,
    nonce: &Option<Vec<u8>>,
) -> Option<String> {
    let bytes = value.as_ref()?;
    let Some(_sealed) = nonce.as_ref() else {
        return String::from_utf8(bytes.clone()).ok();
    };
    let key = vault?;
    let plain = key.open(bytes).ok()?;
    String::from_utf8(plain).ok()
}

/// Every media file belonging to `row`: the full image, its thumbnail, and the
/// recovered moving asset, which lives under the row id rather than in a column.
fn media_names(media_dir: &Path, row: &ClipRow) -> Vec<String> {
    let mut names: Vec<String> = [row.image_path.clone(), row.thumb_path.clone()]
        .into_iter()
        .flatten()
        .collect();
    for extension in ["gif", "mp4"] {
        let name = format!("{}.{extension}", row.id);
        if media_dir.join(&name).is_file() {
            names.push(name);
        }
    }
    names
}

/// What sits in the nonce column of a vault-sealed field.
///
/// It is not a nonce any more — that travels inside the sealed blob — it is a
/// marker saying "encrypted by the vault". One byte, and recognisable, which is
/// what lets the legacy DPAPI migration tell its own rows from these and leave
/// them alone.
const VAULT_SEALED: &[u8] = b"v";

/// True when this column was sealed by the vault rather than by the legacy cipher.
fn is_vault_sealed(nonce: &Option<Vec<u8>>) -> bool {
    nonce.as_deref() == Some(VAULT_SEALED)
}

/// True when any of a clip's readable columns was sealed by the vault.
fn is_sealed(row: &ClipRow) -> bool {
    row.preview_nonce.is_some()
        || row.body_nonce.is_some()
        || row.files_nonce.is_some()
        || row.ocr_nonce.is_some()
        || row.html_nonce.is_some()
        || row.rtf_nonce.is_some()
        || row.note_nonce.is_some()
}

/// True when a row still carries *legacy* encryption, which is the only thing the
/// one-time DPAPI migration has any business touching.
///
/// Vault-sealed rows are excluded: they are the normal state now, so counting them
/// would report every secret as an orphaned legacy clip on every start.
fn has_legacy_seal(row: &ClipRow) -> bool {
    let legacy = |nonce: &Option<Vec<u8>>| nonce.is_some() && !is_vault_sealed(nonce);
    legacy(&row.preview_nonce)
        || legacy(&row.body_nonce)
        || legacy(&row.files_nonce)
        || legacy(&row.ocr_nonce)
        || legacy(&row.html_nonce)
        || legacy(&row.rtf_nonce)
        || legacy(&row.note_nonce)
}

/// Moves every readable column of `row` into the vault.
///
/// The nonce column becomes a one-byte marker rather than a real nonce: the nonce
/// now travels inside the sealed blob. Its only remaining job is to say "this
/// column is sealed", which is exactly what `plain_text` and `is_sealed` ask.
fn seal_row(conn: &rusqlite::Connection, key: &crate::vault::VaultKey, row: &ClipRow) -> Result<()> {
    let seal = |value: &Option<Vec<u8>>, nonce: &Option<Vec<u8>>| -> Result<(Option<Vec<u8>>, Option<Vec<u8>>)> {
        if nonce.is_some() {
            // Already sealed: leave it exactly as it is rather than sealing twice.
            return Ok((value.clone(), nonce.clone()));
        }
        match value {
            Some(bytes) => Ok((Some(key.seal(bytes)?), Some(VAULT_SEALED.to_vec()))),
            None => Ok((None, None)),
        }
    };

    let preview = seal(&row.preview, &row.preview_nonce)?;
    let body = seal(&row.body, &row.body_nonce)?;
    let files = seal(&row.files, &row.files_nonce)?;
    let ocr = seal(&row.ocr_text, &row.ocr_nonce)?;
    let html = seal(&row.html, &row.html_nonce)?;
    let rtf = seal(&row.rtf, &row.rtf_nonce)?;
    let note = seal(&row.note, &row.note_nonce)?;

    conn.execute(
        "UPDATE clips
            SET preview = ?2, preview_nonce = ?3,
                body = ?4, body_nonce = ?5,
                files = ?6, files_nonce = ?7,
                ocr_text = ?8, ocr_nonce = ?9,
                html = ?10, html_nonce = ?11,
                rtf = ?12, rtf_nonce = ?13,
                note = ?14, note_nonce = ?15,
                -- A sealed clip's payload is all ciphertext, so the plaintext copy
                -- of the original link cannot stay readable beside it.
                original_url = NULL
          WHERE id = ?1",
        params![
            row.id, preview.0, preview.1, body.0, body.1, files.0, files.1, ocr.0, ocr.1, html.0,
            html.1, rtf.0, rtf.1, note.0, note.1
        ],
    )?;
    Ok(())
}

/// The inverse of [`seal_row`]: back to plain text, which is what unmarking means.
fn unseal_row(
    conn: &rusqlite::Connection,
    key: &crate::vault::VaultKey,
    row: &ClipRow,
) -> Result<()> {
    let open = |value: &Option<Vec<u8>>,
                nonce: &Option<Vec<u8>>|
     -> Result<(Option<Vec<u8>>, Option<Vec<u8>>)> {
        if nonce.is_none() {
            return Ok((value.clone(), None));
        }
        match value {
            Some(bytes) => Ok((Some(key.open(bytes)?), None)),
            None => Ok((None, None)),
        }
    };

    let preview = open(&row.preview, &row.preview_nonce)?;
    let body = open(&row.body, &row.body_nonce)?;
    let files = open(&row.files, &row.files_nonce)?;
    let ocr = open(&row.ocr_text, &row.ocr_nonce)?;
    let html = open(&row.html, &row.html_nonce)?;
    let rtf = open(&row.rtf, &row.rtf_nonce)?;
    let note = open(&row.note, &row.note_nonce)?;

    conn.execute(
        "UPDATE clips
            SET preview = ?2, preview_nonce = ?3,
                body = ?4, body_nonce = ?5,
                files = ?6, files_nonce = ?7,
                ocr_text = ?8, ocr_nonce = ?9,
                html = ?10, html_nonce = ?11,
                rtf = ?12, rtf_nonce = ?13,
                note = ?14, note_nonce = ?15
          WHERE id = ?1",
        params![
            row.id, preview.0, preview.1, body.0, body.1, files.0, files.1, ocr.0, ocr.1, html.0,
            html.1, rtf.0, rtf.1, note.0, note.1
        ],
    )?;
    Ok(())
}

fn row_to_clip(row: &rusqlite::Row<'_>) -> rusqlite::Result<ClipRow> {
    let kind: String = row.get(1)?;
    let kind = ClipKind::parse(&kind).unwrap_or(ClipKind::Text);
    Ok(ClipRow {
        id: row.get(0)?,
        kind,
        byte_size: row.get(2)?,
        char_count: row.get(3)?,
        file_count: row.get(4)?,
        preview: row.get(5)?,
        preview_nonce: row.get(6)?,
        body: row.get(7)?,
        body_nonce: row.get(8)?,
        files: row.get(9)?,
        files_nonce: row.get(10)?,
        image_path: row.get(11)?,
        thumb_path: row.get(12)?,
        width: row.get(13)?,
        height: row.get(14)?,
        source_app: row.get(15)?,
        pinned: row.get::<_, i64>(16)? != 0,
        created_at: row.get(17)?,
        updated_at: row.get(18)?,
        copy_count: row.get(19)?,
        ocr_text: row.get(20)?,
        ocr_nonce: row.get(21)?,
        html: row.get(22)?,
        html_nonce: row.get(23)?,
        rtf: row.get(24)?,
        rtf_nonce: row.get(25)?,
        note: row.get(26)?,
        note_nonce: row.get(27)?,
        secret_level: row.get(28)?,
        face_count: row.get(29)?,
        face_state: row.get(30)?,
        media_sealed: row.get::<_, i64>(31)? != 0,
        motion_url: row.get(32)?,
        original_url: row.get(33)?,
    })
}

fn load_clip_row(conn: &Connection, id: i64) -> Result<Option<ClipRow>> {
    let sql = format!("SELECT {CLIP_COLUMNS} FROM clips WHERE id = ?1");
    Ok(conn.query_row(&sql, params![id], row_to_clip).optional()?)
}

fn query_clips(conn: &Connection, kind: Option<ClipKind>) -> Result<Vec<ClipRow>> {
    let (sql, kind_param) = match kind {
        Some(kind) => (
            format!("SELECT {CLIP_COLUMNS} FROM clips WHERE kind = ?1"),
            Some(kind.as_str()),
        ),
        None => (format!("SELECT {CLIP_COLUMNS} FROM clips"), None),
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = match kind_param {
        Some(kind) => stmt.query_map(params![kind], row_to_clip)?,
        None => stmt.query_map([], row_to_clip)?,
    };
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn find_by_hash(conn: &Connection, hash: &str) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM clips WHERE content_hash = ?1",
            params![hash],
            |row| row.get::<_, i64>(0),
        )
        .optional()?)
}

fn insert_row(
    conn: &Connection,
    new: &NewClip,
    now: i64,
    media: Option<&ImageFiles>,
    files_thumb: Option<&str>,
    secret_level: Option<&str>,
    original_url: Option<&str>,
) -> Result<i64> {
    let preview = new.preview.as_bytes().to_vec();

    let body = match &new.content {
        ClipContent::Text(text) => Some(text.as_bytes().to_vec()),
        _ => None,
    };

    let (files, file_count) = match &new.content {
        ClipContent::Files(paths) => (
            Some(serde_json::to_string(paths)?.into_bytes()),
            paths.len() as i64,
        ),
        _ => (None, 0),
    };

    // Rich flavours are optional: most sources offer none, and an empty string is
    // no more useful than a missing one.
    let optional = |value: &Option<String>| -> Option<Vec<u8>> {
        match value {
            Some(text) if !text.trim().is_empty() => Some(text.as_bytes().to_vec()),
            _ => None,
        }
    };
    let html = optional(&new.html);
    let rtf = optional(&new.rtf);

    let byte_size = match &new.content {
        ClipContent::Text(text) => text.len() as i64,
        ClipContent::Image { .. } => media.map(|m| m.byte_size).unwrap_or(0),
        ClipContent::Files(paths) => paths.iter().map(|p| p.len() as i64).sum(),
    };
    let char_count = match &new.content {
        ClipContent::Text(text) => text.chars().count() as i64,
        _ => 0,
    };
    let (width, height) = match &new.content {
        ClipContent::Image { width, height, .. } => (Some(*width as i64), Some(*height as i64)),
        _ => (None, None),
    };

    conn.execute(
        "INSERT INTO clips (
            kind, content_hash, byte_size, char_count, file_count,
            preview, preview_nonce, body, body_nonce, files, files_nonce,
            image_path, thumb_path, width, height, source_app,
            html, html_nonce, rtf, rtf_nonce,
            pinned, created_at, updated_at, copy_count, secret_level, original_url
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, NULL, ?8, NULL,
            ?9, ?10, ?11, ?12, ?13, ?14, NULL, ?15, NULL, 0, ?16, ?16, 1, ?17, ?18
         )",
        params![
            new.content.kind().as_str(),
            new.content_hash,
            byte_size,
            char_count,
            file_count,
            preview,
            body,
            files,
            media.map(|m| m.image.as_str()),
            media.map(|m| m.thumb.as_str()).or(files_thumb),
            width,
            height,
            new.source_app,
            html,
            rtf,
            now,
            secret_level,
            original_url,
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

fn delete_rows(conn: &Connection, media_dir: &Path, ids: &[i64]) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let bindings: Vec<&dyn rusqlite::ToSql> =
        ids.iter().map(|id| id as &dyn rusqlite::ToSql).collect();

    // Collect media paths before the rows disappear, so image files can be unlinked.
    let mut media_files: Vec<String> = Vec::new();
    {
        let sql = format!("SELECT image_path, thumb_path FROM clips WHERE id IN ({placeholders})");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(bindings.as_slice(), |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })?;
        for row in rows {
            let (image, thumb) = row?;
            media_files.extend(image);
            media_files.extend(thumb);
        }
    }

    let sql = format!("DELETE FROM clips WHERE id IN ({placeholders})");
    let removed = conn.execute(&sql, bindings.as_slice())?;

    for name in media_files {
        let _ = std::fs::remove_file(media_dir.join(name));
    }
    // The recovered asset is stored under the row id rather than in a column.
    for id in ids {
        for extension in ["gif", "mp4"] {
            let _ = std::fs::remove_file(media_dir.join(format!("{id}.{extension}")));
        }
    }

    Ok(removed)
}

fn load_collection_ids(conn: &Connection, clip_id: i64) -> Result<Vec<i64>> {
    let mut stmt = conn.prepare(
        "SELECT collection_id FROM clip_collections WHERE clip_id = ?1 ORDER BY collection_id",
    )?;
    let rows = stmt.query_map(params![clip_id], |row| row.get::<_, i64>(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn load_tag_names(conn: &Connection, clip_id: i64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT t.name FROM clip_tags ct
           JOIN tags t ON t.id = ct.tag_id
          WHERE ct.clip_id = ?1
          ORDER BY t.name COLLATE NOCASE",
    )?;
    let rows = stmt.query_map(params![clip_id], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn load_archived_collections(conn: &Connection) -> Result<HashSet<i64>> {
    let mut stmt = conn.prepare("SELECT id FROM collections WHERE archived = 1")?;
    let rows = stmt.query_map([], |row| row.get::<_, i64>(0))?;
    Ok(rows.collect::<rusqlite::Result<HashSet<i64>>>()?)
}

/// The id remembered for the hidden saved-GIF archive, if the row still exists.
fn load_archive_id(conn: &Connection, key: &str) -> Result<Option<i64>> {
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?;
    let Some(raw) = stored.and_then(|value| value.parse::<i64>().ok()) else {
        return Ok(None);
    };
    let exists = conn
        .query_row("SELECT 1 FROM collections WHERE id = ?1", params![raw], |_| {
            Ok(true)
        })
        .optional()?
        .unwrap_or(false);
    Ok(exists.then_some(raw))
}

/// Whether a clip is held by the hidden saved-GIF archive.
///
/// Those clips belong to the GIF shelf only; the history never lists them, not
/// even through the "include archived" escape hatch.
fn is_saved_gif(entry: &IndexedClip, saved_gifs: Option<i64>) -> bool {
    saved_gifs.is_some_and(|id| entry.summary.collection_ids.contains(&id))
}

/// Drops the clips held by `archive` from a delete request.
fn without_saved_gifs(conn: &Connection, archive: i64, ids: &[i64]) -> Result<Vec<i64>> {
    let mut stmt =
        conn.prepare("SELECT clip_id FROM clip_collections WHERE collection_id = ?1")?;
    let rows = stmt.query_map(params![archive], |row| row.get::<_, i64>(0))?;
    let held: HashSet<i64> = rows.collect::<rusqlite::Result<HashSet<_>>>()?;
    Ok(ids.iter().copied().filter(|id| !held.contains(id)).collect())
}

type LinkMap<T> = HashMap<i64, Vec<T>>;

fn load_all_links(conn: &Connection) -> Result<(LinkMap<i64>, LinkMap<String>)> {
    let mut collections: LinkMap<i64> = HashMap::new();
    {
        let mut stmt = conn.prepare("SELECT clip_id, collection_id FROM clip_collections")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?;
        for row in rows {
            let (clip_id, collection_id) = row?;
            collections.entry(clip_id).or_default().push(collection_id);
        }
    }

    let mut tags: LinkMap<String> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT ct.clip_id, t.name FROM clip_tags ct JOIN tags t ON t.id = ct.tag_id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (clip_id, name) = row?;
            tags.entry(clip_id).or_default().push(name);
        }
    }

    Ok((collections, tags))
}

fn matches_filter(
    summary: &ClipSummary,
    filter: &ClipFilter,
    tag: Option<&str>,
    archived: &HashSet<i64>,
) -> bool {
    if let Some(kind) = filter.kind {
        // A file list that begins with a picture is listed with the images too: it
        // is a copy of a picture the user made, and its card can show it. The
        // preview is only generated for image files, so its presence is the test.
        let image_file = kind == ClipKind::Image
            && summary.kind == ClipKind::Files
            && summary.thumb_file.is_some();
        if summary.kind != kind && !image_file {
            return false;
        }
    }
    if filter.pinned_only && !summary.pinned {
        return false;
    }
    if filter.colors_only && summary.color.is_none() {
        return false;
    }
    if let Some(collection_id) = filter.collection_id
        && !summary.collection_ids.contains(&collection_id)
    {
        return false;
    }
    if let Some(tag) = tag
        && !summary.tags.iter().any(|t| t.eq_ignore_ascii_case(tag))
    {
        return false;
    }
    if let Some(app) = &filter.app
        && !summary
            .source_app
            .as_deref()
            .is_some_and(|actual| actual.to_lowercase().contains(&app.to_lowercase()))
    {
        return false;
    }
    if let Some(before) = filter.before
        && summary.created_at >= before
    {
        return false;
    }
    if let Some(start) = filter.day_start
        && summary.created_at < start
    {
        return false;
    }
    if let Some(end) = filter.day_end
        && summary.created_at >= end
    {
        return false;
    }
    if let Some(color) = &filter.color
        && !summary
            .color
            .as_deref()
            .is_some_and(|actual| actual.eq_ignore_ascii_case(color))
    {
        return false;
    }
    if let Some(kind) = &filter.content_kind
        && !summary
            .content_kind
            .as_deref()
            .is_some_and(|actual| actual.eq_ignore_ascii_case(kind))
    {
        return false;
    }
    if filter.secrets_only && summary.secret_level.is_none() {
        return false;
    }
    if filter.faces_only && summary.face_count <= 0 {
        return false;
    }
    if filter.animated_only && !summary.animated {
        return false;
    }
    if filter.gif_only && !(summary.animated && !summary.video) {
        return false;
    }
    if filter.video_only && !summary.video {
        return false;
    }

    // Archived clips only appear when their own collection is the one selected;
    // that is the whole point of the archive. The search bar can opt back in.
    let viewing_archive = filter
        .collection_id
        .is_some_and(|id| archived.contains(&id));
    if !filter.include_archived
        && !viewing_archive
        && summary.collection_ids.iter().any(|id| archived.contains(id))
    {
        return false;
    }
    true
}

#[cfg(test)]
pub fn test_store() -> (Store, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = Store::open(dir.path()).expect("store");
    (store, dir)
}

#[cfg(test)]
impl Store {
    /// A store on a throwaway directory that cleans itself up with the store.
    pub fn open_in_memory() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let mut store = Store::open(dir.path())?;
        store.fixture = Some(dir);
        Ok(store)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unrecognised_folder_is_assumed_to_support_the_write_ahead_log() {
        // Guessing "supports WAL" costs speed if it is wrong; guessing the other way
        // would slow every write on an ordinary disk, so unknown paths keep it.
        assert!(folder_supports_wal(Path::new("relative/copypaste.db")));
        assert!(folder_supports_wal(Path::new("")));
    }

    fn unique_text_clip(body: &str) -> NewClip {
        NewClip {
            content: ClipContent::Text(body.to_string()),
            // Mirrors the real capture path: hash the payload, never store it.
            content_hash: crate::hashing::of_str(body),
            source_app: Some("test.exe".into()),
            search_text: search::normalize(body),
            preview: body.chars().take(80).collect(),
            html: None,
            rtf: None,
        }
    }

    fn files_clip(paths: &[&str]) -> NewClip {
        let owned: Vec<String> = paths.iter().map(|p| (*p).to_string()).collect();
        let content = ClipContent::Files(owned.clone());
        NewClip {
            content_hash: crate::hashing::of_content(&content),
            content,
            source_app: None,
            search_text: search::normalize(&owned.join(" ")),
            preview: owned.join(", "),
            html: None,
            rtf: None,
        }
    }

    fn image_clip(width: u32, height: u32, seed: u8) -> NewClip {
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for i in 0..(width * height) {
            rgba.extend_from_slice(&[seed, (i % 256) as u8, 200, 255]);
        }
        let content = ClipContent::Image {
            width,
            height,
            rgba,
        };
        NewClip {
            content_hash: crate::hashing::of_content(&content),
            content,
            source_app: None,
            search_text: String::new(),
            preview: format!("Image {width}×{height}"),
            html: None,
            rtf: None,
        }
    }

    fn all(store: &Store) -> ClipPage {
        store.list(&ClipFilter::default(), "", 100, 0)
    }

    #[test]
    fn insert_then_list_returns_the_clip() {
        let (store, _dir) = test_store();
        let outcome = store
            .insert_clip(unique_text_clip("hello clipboard"))
            .unwrap();
        assert!(matches!(outcome, InsertOutcome::Inserted(_)));

        let page = all(&store);
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].preview, "hello clipboard");
        assert_eq!(page.items[0].kind, ClipKind::Text);
        assert_eq!(page.items[0].char_count, 15);
        assert_eq!(page.items[0].copy_count, 1);
    }

    #[test]
    fn a_copied_link_is_stored_clean_and_keeps_the_address_it_came_from() {
        let (store, _dir) = test_store();
        let id = match store
            .insert_clip(unique_text_clip("https://youtu.be/dQw4w9WgXcQ?si=abc"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Duplicate(_) => panic!("the first capture is new"),
        };

        // The stored body is the clean link, so pasting, the search index and the
        // link preview all agree, while the address as copied stays available.
        assert_eq!(
            store.text_content(id).unwrap().as_deref(),
            Some("https://youtu.be/dQw4w9WgXcQ")
        );
        assert_eq!(
            store.original_url(id).unwrap().as_deref(),
            Some("https://youtu.be/dQw4w9WgXcQ?si=abc")
        );
        let summary = store.detail(id).unwrap().summary;
        assert!(summary.url_cleaned);
        assert_eq!(summary.content_kind.as_deref(), Some("url"));

        // The same video shared again carries a different share id, so it has to
        // land on this row instead of becoming a second clip.
        let again = store
            .insert_clip(unique_text_clip("https://youtu.be/dQw4w9WgXcQ?si=xyz"))
            .unwrap();
        assert!(matches!(again, InsertOutcome::Duplicate(existing) if existing == id));
        assert_eq!(store.total(), 1);
        assert_eq!(
            store.original_url(id).unwrap().as_deref(),
            Some("https://youtu.be/dQw4w9WgXcQ?si=abc"),
            "the address the user actually copied is the one remembered"
        );
    }

    #[test]
    fn an_ordinary_text_clip_is_left_exactly_as_it_was() {
        let (store, _dir) = test_store();
        let body = "see https://youtu.be/x?si=abc for the talk";
        let id = match store.insert_clip(unique_text_clip(body)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Duplicate(_) => panic!("the first capture is new"),
        };
        assert_eq!(store.text_content(id).unwrap().as_deref(), Some(body));
        assert!(store.original_url(id).unwrap().is_none());
        assert!(!store.detail(id).unwrap().summary.url_cleaned);
    }

    #[test]
    fn turning_the_setting_off_keeps_the_address_as_copied() {
        let (store, _dir) = test_store();
        store
            .update_settings(&serde_json::json!({ "stripUrlTrackers": false }))
            .unwrap();
        let copy = "https://youtu.be/dQw4w9WgXcQ?si=abc";
        let id = match store.insert_clip(unique_text_clip(copy)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Duplicate(_) => panic!("the first capture is new"),
        };
        assert_eq!(store.text_content(id).unwrap().as_deref(), Some(copy));
        assert!(store.original_url(id).unwrap().is_none());
        assert!(!store.detail(id).unwrap().summary.url_cleaned);
    }

    #[test]
    fn editing_a_cleaned_link_forgets_the_original() {
        let (store, _dir) = test_store();
        let id = match store
            .insert_clip(unique_text_clip("https://youtu.be/dQw4w9WgXcQ?si=abc"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Duplicate(_) => panic!("the first capture is new"),
        };
        store.set_text(id, "https://example.com/edited").unwrap();
        assert!(
            store.original_url(id).unwrap().is_none(),
            "the remembered original described the text that was replaced"
        );
        assert!(!store.detail(id).unwrap().summary.url_cleaned);
    }

    #[test]
    fn sealing_a_cleaned_link_forgets_the_plaintext_original() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();
        let id = match store
            .insert_clip(unique_text_clip("https://youtu.be/dQw4w9WgXcQ?si=abc"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            InsertOutcome::Duplicate(_) => panic!("the first capture is new"),
        };
        assert!(store.original_url(id).unwrap().is_some());

        store.set_secret(id, true).unwrap();

        // The body is ciphertext now, so a readable copy of the address beside it
        // would give the secret away.
        assert!(store.original_url(id).unwrap().is_none());
        assert!(!store.detail(id).unwrap().summary.url_cleaned);
    }

    #[test]
    fn recency_first_drops_the_pinned_rule_but_keeps_it_otherwise() {
        let (store, _dir) = test_store();
        let pinned = match store
            .insert_clip(unique_text_clip("older pinned note"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => panic!("expected insert"),
        };
        store.set_pinned(pinned, true).unwrap();
        let newer = match store
            .insert_clip(unique_text_clip("newer plain note"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => panic!("expected insert"),
        };

        // The history wants a pinned clip first, whatever its age.
        let history = store.list(&ClipFilter::default(), "", 10, 0);
        assert_eq!(history.items[0].id, pinned);

        // The `::` popup wants the clip that was copied a moment ago.
        let popup = store.list(
            &ClipFilter {
                recency_first: true,
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(popup.items[0].id, newer);
    }

    #[test]
    fn text_content_round_trips() {        let (store, _dir) = test_store();
        let id = match store.insert_clip(unique_text_clip("secret body")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => panic!("expected insert"),
        };
        assert_eq!(
            store.text_content(id).unwrap().as_deref(),
            Some("secret body")
        );
        assert_eq!(
            store.detail(id).unwrap().text.as_deref(),
            Some("secret body")
        );
    }

    #[test]
    fn body_is_stored_in_plaintext() {
        let (store, dir) = test_store();
        const CANARY: &str = "PLAINTEXT-CANARY-VALUE";
        store.insert_clip(unique_text_clip(CANARY)).unwrap();

        // Fold the WAL back into the main file so the assertion covers every page
        // that has actually been written, not just the checkpointed prefix.
        {
            let conn = store.conn.lock();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
                .unwrap();
        }

        let needle = CANARY.as_bytes();
        let raw = std::fs::read(dir.path().join("copypaste.db")).unwrap();
        assert!(
            raw.windows(needle.len()).any(|window| window == needle),
            "clip bodies are stored as plain text now"
        );
    }

    /// The legacy rows are DPAPI-wrapped, so this needs Windows to run.
    #[cfg(windows)]
    #[test]
    fn legacy_encrypted_rows_are_migrated_to_plaintext() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("key.bin");
        let key = crate::crypto::test_key();
        crate::crypto::write_test_key(&key, &key_path).unwrap();

        // First open creates the schema and removes the unused key.
        let store = Store::open(dir.path()).unwrap();
        let id = match store.insert_clip(unique_text_clip("placeholder")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let db_path = dir.path().join("copypaste.db");
        drop(store);

        // Rewrite the row the way an encrypting build would have stored it.
        let cipher = Cipher::new(&key);
        let body = cipher.seal_for_test("legacy body — ünïcödé").unwrap();
        let preview = cipher.seal_for_test("legacy body").unwrap();
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute(
                "UPDATE clips
                    SET preview = ?2, preview_nonce = ?3, body = ?4, body_nonce = ?5
                  WHERE id = ?1",
                params![
                    id,
                    preview.ciphertext,
                    preview.nonce.to_vec(),
                    body.ciphertext,
                    body.nonce.to_vec(),
                ],
            )
            .unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        }
        crate::crypto::write_test_key(&key, &key_path).unwrap();

        let store = Store::open(dir.path()).unwrap();
        assert_eq!(
            store.text_content(id).unwrap().as_deref(),
            Some("legacy body — ünïcödé")
        );
        assert_eq!(store.detail(id).unwrap().summary.preview, "legacy body");
        assert!(!key_path.exists(), "the legacy key is deleted after migration");

        let (nonce, body): (Option<Vec<u8>>, Vec<u8>) = {
            let conn = store.conn.lock();
            conn.query_row(
                "SELECT body_nonce, body FROM clips WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
        };
        assert!(nonce.is_none(), "no nonce remains on a migrated row");
        assert_eq!(body, "legacy body — ünïcödé".as_bytes());
    }

    #[test]
    fn color_palettes_become_numbered_archives() {
        let (store, _dir) = test_store();
        let first = store
            .create_palette_archive(&["#112233".into(), "#445566".into()])
            .unwrap();
        assert_eq!(first.name, "Color Palette 1");
        assert!(first.archived, "a palette is an archive");
        assert_eq!(first.clip_count, 2);

        let second = store
            .create_palette_archive(&["#778899".into()])
            .unwrap();
        assert_eq!(second.name, "Color Palette 2", "numbers increment");

        assert_eq!(all(&store).total, 0, "palette swatches stay out of history");
        let filed = store.list(
            &ClipFilter {
                collection_id: Some(first.id),
                include_archived: true,
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(filed.total, 2);
        assert!(filed.items.iter().all(|item| item.color.is_some()));
    }

    #[test]
    fn a_secret_can_be_marked_by_hand_and_cleared_again() {
        let (store, _dir) = test_store();
        // Marking secret encrypts the clip, which needs a key to encrypt with.
        store.create_vault("a good passphrase").unwrap();
        let id = match store.insert_clip(unique_text_clip("ordinary body")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert!(store.detail(id).unwrap().summary.secret_level.is_none());

        store.set_secret(id, true).unwrap();
        assert_eq!(
            store.detail(id).unwrap().summary.secret_level.as_deref(),
            Some("high"),
            "an explicit mark is the highest confidence"
        );

        store.set_secret(id, false).unwrap();
        assert!(
            store.detail(id).unwrap().summary.secret_level.is_none(),
            "clearing the mark leaves an ordinary text clip"
        );
    }

    #[test]
    fn a_palette_is_remembered_and_removed_with_its_clip() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(image_clip(4, 4, 3)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert_eq!(store.palette(id).unwrap(), None, "nothing is stored yet");

        let colors = vec!["#112233".to_string(), "#aabbcc".to_string()];
        store.set_palette(id, &colors).unwrap();
        assert_eq!(store.palette(id).unwrap(), Some(colors.clone()));

        // Overwriting keeps one row rather than accumulating.
        store.set_palette(id, &colors[..1]).unwrap();
        assert_eq!(store.palette(id).unwrap(), Some(colors[..1].to_vec()));

        // The row cascades with the clip, so deleting never orphans a palette.
        store.delete(id).unwrap();
        assert_eq!(store.palette(id).unwrap(), None);
        let remaining: i64 = {
            let conn = store.conn.lock();
            conn.query_row("SELECT COUNT(*) FROM clip_palettes", [], |row| row.get(0))
                .unwrap()
        };
        assert_eq!(remaining, 0);
    }

    #[test]
    fn a_picked_colour_joins_the_scheme_once() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(image_clip(4, 4, 3)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .set_palette(id, &["#112233".into(), "#aabbcc".into()])
            .unwrap();

        let (colors, added) = store.add_palette_color(id, "#FF8800").unwrap();
        assert!(added, "a colour the scheme lacks is new");
        assert_eq!(colors, vec!["#112233", "#aabbcc", "#ff8800"]);
        assert_eq!(
            store.palette(id).unwrap().unwrap(),
            colors,
            "the add is persisted, not just reported"
        );

        // The same colour again — in another case — changes nothing.
        let (colors, added) = store.add_palette_color(id, "#ff8800").unwrap();
        assert!(!added);
        assert_eq!(colors.len(), 3, "no duplicate swatch: {colors:?}");
        assert_eq!(store.palette(id).unwrap().unwrap().len(), 3);

        assert!(
            store.add_palette_color(id, "not a color").is_err(),
            "only colours can join a scheme"
        );
    }

    #[test]
    fn a_picked_colour_starts_a_scheme_when_none_was_extracted() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(image_clip(4, 4, 3)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let (colors, added) = store.add_palette_color(id, "#00ff00").unwrap();
        assert!(added);
        assert_eq!(colors, vec!["#00ff00"]);
        assert_eq!(store.palette(id).unwrap(), Some(colors));
    }

    #[test]
    fn notes_round_trip_and_are_searchable() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(unique_text_clip("a link")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert!(store.detail(id).unwrap().note.is_none());
        assert!(!all(&store).items[0].has_note);

        let applied = store.set_note(id, Some("  renewal code for the vault  ")).unwrap();
        assert_eq!(applied.as_deref(), Some("renewal code for the vault"));
        let detail = store.detail(id).unwrap();
        assert_eq!(detail.note.as_deref(), Some("renewal code for the vault"));
        assert!(detail.summary.has_note);
        assert_eq!(
            store.list(&ClipFilter::default(), "vault", 10, 0).total,
            1,
            "note text is part of the search index"
        );

        store.set_note(id, Some("   ")).unwrap();
        assert!(store.detail(id).unwrap().note.is_none());
        assert!(!all(&store).items[0].has_note);
        assert_eq!(store.list(&ClipFilter::default(), "vault", 10, 0).total, 0);
    }

    #[test]
    fn editing_text_replaces_the_body_and_index() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(unique_text_clip("original wording")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        store.set_text(id, "edited wording").unwrap();
        let detail = store.detail(id).unwrap();
        assert_eq!(detail.text.as_deref(), Some("edited wording"));
        assert_eq!(detail.summary.preview, "edited wording");
        assert_eq!(detail.summary.char_count, 14);
        assert!(!detail.summary.has_rich, "stale rich flavours are dropped");
        assert_eq!(store.list(&ClipFilter::default(), "edited", 10, 0).total, 1);
        assert_eq!(store.list(&ClipFilter::default(), "original", 10, 0).total, 0);
    }

    #[test]
    fn editing_text_refuses_a_duplicate_payload() {
        let (store, _dir) = test_store();
        let first = match store.insert_clip(unique_text_clip("first body")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.insert_clip(unique_text_clip("second body")).unwrap();

        let error = store.set_text(first, "second body").unwrap_err().to_string();
        assert!(error.contains("another clip"), "got: {error}");
        assert_eq!(store.detail(first).unwrap().text.as_deref(), Some("first body"));
    }

    #[test]
    fn notes_are_stored_in_plaintext() {
        let (store, dir) = test_store();
        let id = match store.insert_clip(unique_text_clip("clip")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        const CANARY: &str = "NOTE-PLAINTEXT-CANARY";
        store.set_note(id, Some(CANARY)).unwrap();
        {
            let conn = store.conn.lock();
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").unwrap();
        }
        let raw = std::fs::read(dir.path().join("copypaste.db")).unwrap();
        assert!(
            raw.windows(CANARY.len()).any(|window| window == CANARY.as_bytes()),
            "notes are stored as plain text now"
        );
    }

    #[test]
    fn duplicate_content_is_promoted_not_duplicated() {
        let (store, _dir) = test_store();
        let first = store.insert_clip(unique_text_clip("repeat me")).unwrap();
        let second = store.insert_clip(unique_text_clip("repeat me")).unwrap();

        assert!(matches!(first, InsertOutcome::Inserted(_)));
        let id = match first {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert_eq!(second, InsertOutcome::Duplicate(id));

        let page = all(&store);
        assert_eq!(page.total, 1, "the same content must not create two rows");
        assert_eq!(page.items[0].copy_count, 2);
    }

    #[test]
    fn recency_ordering_puts_newest_first() {
        let (store, _dir) = test_store();
        store.insert_clip(unique_text_clip("first")).unwrap();
        store.insert_clip(unique_text_clip("second")).unwrap();

        let page = all(&store);
        assert_eq!(page.items[0].preview, "second");
        assert_eq!(page.items[1].preview, "first");
    }

    #[test]
    fn pinned_clips_float_above_newer_unpinned_ones() {
        let (store, _dir) = test_store();
        let old = match store
            .insert_clip(unique_text_clip("old but pinned"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .insert_clip(unique_text_clip("new and unpinned"))
            .unwrap();

        store.set_pinned(old, true).unwrap();

        let page = all(&store);
        assert_eq!(page.items[0].preview, "old but pinned");
        assert!(page.items[0].pinned);

        let pinned_only = store.list(
            &ClipFilter {
                pinned_only: true,
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(pinned_only.total, 1);
    }

    #[test]
    fn search_matches_body_text_and_respects_paging() {
        let (store, _dir) = test_store();
        for body in ["alpha one", "beta two", "alpha three", "gamma four"] {
            store.insert_clip(unique_text_clip(body)).unwrap();
        }

        let page = store.list(&ClipFilter::default(), "alpha", 10, 0);
        assert_eq!(page.total, 2);

        let first = store.list(&ClipFilter::default(), "alpha", 1, 0);
        let second = store.list(&ClipFilter::default(), "alpha", 1, 1);
        assert_eq!(first.items.len(), 1);
        assert_eq!(second.items.len(), 1);
        assert_ne!(
            first.items[0].id, second.items[0].id,
            "pages must not overlap"
        );
    }

    #[test]
    fn search_is_scoped_by_kind_filter() {
        let (store, _dir) = test_store();
        store
            .insert_clip(unique_text_clip("budget report"))
            .unwrap();
        store
            .insert_clip(files_clip(&["C:\\docs\\budget.xlsx"]))
            .unwrap();

        let text_only = store.list(
            &ClipFilter {
                kind: Some(ClipKind::Text),
                ..Default::default()
            },
            "budget",
            10,
            0,
        );
        assert_eq!(text_only.total, 1);
        assert_eq!(text_only.items[0].kind, ClipKind::Text);

        let files_only = store.list(
            &ClipFilter {
                kind: Some(ClipKind::Files),
                ..Default::default()
            },
            "budget",
            10,
            0,
        );
        assert_eq!(files_only.total, 1);
        assert_eq!(files_only.items[0].kind, ClipKind::Files);
    }

    #[test]
    fn file_clips_expose_their_paths() {
        let (store, _dir) = test_store();
        let id = match store
            .insert_clip(files_clip(&["C:\\a.txt", "D:\\b.png"]))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert_eq!(
            store.file_paths(id).unwrap(),
            vec!["C:\\a.txt", "D:\\b.png"]
        );
        assert_eq!(store.detail(id).unwrap().file_paths.len(), 2);
        assert_eq!(all(&store).items[0].file_count, 2);
        // The list carries the paths too, so a row can offer them without a
        // second round trip for the payload.
        assert_eq!(
            all(&store).items[0].file_paths,
            vec!["C:\\a.txt", "D:\\b.png"]
        );
    }

    #[test]
    fn attaching_an_animation_marks_the_image_clip() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(image_clip(8, 8, 3)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert!(!all(&store).items[0].animated);
        assert!(store.motion(id).is_none());

        store
            .attach_motion(id, crate::animated::MotionKind::Gif, b"GIF89a demo")
            .unwrap();

        assert!(all(&store).items[0].animated);
        assert!(!all(&store).items[0].video);
        assert!(store.motion_path(id).is_some());

        store.delete_many(&[id]).unwrap();
        assert!(
            store.motion(id).is_none(),
            "deleting the clip removes the animation"
        );
    }

    #[test]
    fn attaching_a_video_marks_the_clip_and_wins_over_a_gif() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(image_clip(8, 8, 4)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        store
            .attach_motion(id, crate::animated::MotionKind::Gif, b"GIF89a demo")
            .unwrap();
        store
            .attach_motion(id, crate::animated::MotionKind::Video, b"\0\0\0\x18ftypisom")
            .unwrap();

        let summary = &all(&store).items[0];
        assert!(summary.animated);
        assert!(summary.video, "the video flag drives the player in the UI");
        // The copy path publishes this file, so it must be the MP4.
        let (kind, path) = store.motion(id).expect("a moving asset is kept");
        assert_eq!(kind, crate::animated::MotionKind::Video);
        assert_eq!(path.extension().unwrap(), "mp4");

        store.delete_many(&[id]).unwrap();
        assert!(store.motion(id).is_none());
        assert!(!store.media_dir().join(format!("{id}.gif")).exists());
        assert!(!store.media_dir().join(format!("{id}.mp4")).exists());
    }

    #[test]
    fn a_movie_address_clip_reports_its_video() {
        let (store, _dir) = test_store();
        let url = "https://external-preview.redd.it/abc.gif?width=268&format=mp4";
        let id = match store.insert_clip(unique_text_clip(url)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        // Nothing on disk yet: a plain link is just text.
        assert!(!all(&store).items[0].animated);
        assert!(store.motion_path(id).is_none());

        store
            .attach_motion(id, crate::animated::MotionKind::Video, b"\0\0\0\x18ftypisom")
            .unwrap();

        let summary = &all(&store).items[0];
        assert_eq!(summary.kind, ClipKind::Text, "the payload is still the link");
        assert!(summary.animated);
        assert!(summary.video);
        assert_eq!(
            store.motion_path(id).unwrap().extension().unwrap(),
            "mp4",
            "copying this clip publishes the movie"
        );

        store.delete_many(&[id]).unwrap();
        assert!(store.motion_path(id).is_none());
    }

    #[test]
    fn a_video_remembers_the_address_it_came_from() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(image_clip(8, 8, 21)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let url = "https://cdn.example.com/clip.mp4";

        // Recorded first, while the download is still in flight, so a fetch that
        // fails still leaves the address available to "Copy Video URL".
        store.set_motion_url(id, url).unwrap();
        assert_eq!(
            all(&store).items[0].video_url,
            None,
            "a clip with no video has no address to offer"
        );

        store
            .attach_motion(id, crate::animated::MotionKind::Video, b"\0\0\0\x18ftypisom")
            .unwrap();

        let summary = &all(&store).items[0];
        assert!(summary.video);
        assert_eq!(summary.video_url.as_deref(), Some(url));
        assert_eq!(store.video_url(id).as_deref(), Some(url));
        assert!(
            store.video_path(id).is_some(),
            "the menu's Copy Video File needs the file"
        );
        assert!(!store.media_is_sealed(&format!("{id}.mp4")));
    }

    #[test]
    fn a_pasted_movie_address_is_its_own_video_url() {
        let (store, _dir) = test_store();
        let url = "https://i.imgur.com/abcdefg.mp4";
        let id = match store.insert_clip(unique_text_clip(url)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .attach_motion(id, crate::animated::MotionKind::Video, b"\0\0\0\x18ftypisom")
            .unwrap();

        assert_eq!(
            all(&store).items[0].video_url.as_deref(),
            Some(url),
            "a clip whose payload is the movie address needs no extra column"
        );
    }

    #[test]
    fn the_animated_filter_includes_a_pasted_movie_link() {
        let (store, _dir) = test_store();
        let id = match store
            .insert_clip(unique_text_clip("https://i.imgur.com/SDVUMC4.mp4"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .attach_motion(id, crate::animated::MotionKind::Video, b"\0\0\0\x18ftypisom")
            .unwrap();

        // "GIFs & videos" is a filter over any clip kind, not just images.
        let filter = ClipFilter {
            animated_only: true,
            ..Default::default()
        };
        let page = store.list(&filter, "", 100, 0);
        assert!(
            page.items.iter().any(|clip| clip.id == id),
            "a link clip with a video belongs in the view"
        );
    }

    #[test]
    fn a_clip_says_it_is_downloading_until_the_asset_lands() {
        let (store, _dir) = test_store();
        let id = match store
            .insert_clip(unique_text_clip("https://i.imgur.com/SDVUMC4.mp4"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert!(!all(&store).items[0].motion_pending);

        store.set_motion_pending(id, true);
        store.refresh(id).unwrap();
        assert!(
            all(&store).items[0].motion_pending,
            "the card can say the video is on its way"
        );

        store
            .attach_motion(id, crate::animated::MotionKind::Video, b"\0\0\0\x18ftypisom")
            .unwrap();
        let summary = &all(&store).items[0];
        assert!(summary.video);
        assert!(!summary.motion_pending, "the asset ends the wait");

        // A fetch that failed clears the flag too, leaving an ordinary link.
        store.set_motion_pending(id, true);
        store.set_motion_pending(id, false);
        store.refresh(id).unwrap();
        assert!(!all(&store).items[0].motion_pending);
    }

    #[test]
    fn the_gif_and_video_views_split_the_moving_assets() {
        use crate::animated::MotionKind;

        let (store, _dir) = test_store();
        let gif_id = match store
            .insert_clip(unique_text_clip("https://example.com/a.gif"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .attach_motion(gif_id, MotionKind::Gif, b"GIF89a demo")
            .unwrap();
        let video_id = match store.insert_clip(image_clip(8, 8, 9)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .attach_motion(video_id, MotionKind::Video, b"\0\0\0\x18ftypisom")
            .unwrap();

        let ids = |filter: ClipFilter| -> Vec<i64> {
            let mut ids: Vec<i64> = store
                .list(&filter, "", 100, 0)
                .items
                .iter()
                .map(|clip| clip.id)
                .collect();
            ids.sort_unstable();
            ids
        };

        assert_eq!(
            ids(ClipFilter {
                gif_only: true,
                ..Default::default()
            }),
            vec![gif_id],
            "the GIFs view holds only the GIF"
        );
        assert_eq!(
            ids(ClipFilter {
                video_only: true,
                ..Default::default()
            }),
            vec![video_id],
            "the Video view holds only the video, whatever the clip kind"
        );
        assert_eq!(
            ids(ClipFilter {
                animated_only: true,
                ..Default::default()
            })
            .len(),
            2,
            "and the combined filter still sees both"
        );
    }

    #[test]
    fn a_link_preview_is_stored_replaced_and_removed_with_the_clip() {
        let (store, _dir) = test_store();
        let id = match store
            .insert_clip(unique_text_clip("https://example.com/article"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert!(all(&store).items[0].thumb_file.is_none());

        let first = store.attach_link_preview(id, b"\x89PNG first").unwrap();
        assert_eq!(
            all(&store).items[0].thumb_file.as_deref(),
            Some(first.as_str()),
            "the fetched picture rides on the clip's thumbnail"
        );
        assert!(store.media_dir().join(&first).is_file());

        let second = store.attach_link_preview(id, b"\x89PNG second").unwrap();
        assert_ne!(first, second);
        assert!(
            !store.media_dir().join(&first).is_file(),
            "the preview it replaced is deleted, not left behind"
        );
        assert_eq!(
            all(&store).items[0].thumb_file.as_deref(),
            Some(second.as_str())
        );

        store.delete_many(&[id]).unwrap();
        assert!(!store.media_dir().join(&second).exists());
    }

    #[test]
    fn a_link_preview_on_a_secret_clip_is_sealed() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();
        let id = match store
            .insert_clip(unique_text_clip("https://example.com/private"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_secret(id, true).unwrap();

        let bytes = b"\x89PNG secret preview".to_vec();
        let name = store.attach_link_preview(id, &bytes).unwrap();
        let on_disk = std::fs::read(store.media_dir().join(&name)).unwrap();
        assert_ne!(on_disk, bytes, "the picture must not sit in the clear");
        assert_eq!(
            store.media_bytes(&name).unwrap().as_deref(),
            Some(bytes.as_slice()),
            "readable while the vault is open"
        );

        store.lock_vault().unwrap();
        assert!(store.media_bytes(&name).unwrap().is_none());
    }

    #[test]
    fn a_video_attached_to_a_secret_clip_is_stored_sealed() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();

        let id = match store.insert_clip(image_clip(8, 8, 6)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_secret(id, true).unwrap();

        let bytes = b"\0\0\0\x18ftypisom and the rest of the movie".to_vec();
        store
            .attach_motion(id, crate::animated::MotionKind::Video, &bytes)
            .unwrap();

        let name = format!("{id}.mp4");
        let on_disk = std::fs::read(store.media_dir().join(&name)).unwrap();
        assert_ne!(on_disk, bytes, "the video must not sit in the clear");
        // Readable through the store while the vault is open, because the media
        // scheme asks it rather than reading the file.
        assert_eq!(store.media_bytes(&name).unwrap().as_deref(), Some(bytes.as_slice()));

        store.lock_vault().unwrap();
        assert!(
            store.media_bytes(&name).unwrap().is_none(),
            "a locked vault serves no video"
        );
    }

    #[test]
    fn a_secret_clip_does_not_store_its_video_address() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();

        let id = match store.insert_clip(image_clip(8, 8, 7)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_secret(id, true).unwrap();
        store
            .attach_motion(id, crate::animated::MotionKind::Video, b"\0\0\0\x18ftypisom")
            .unwrap();

        store
            .set_motion_url(id, "https://cdn.example.com/private.mp4")
            .unwrap();

        assert!(
            all(&store).items[0].video_url.is_none(),
            "the address column is plaintext, so a secret keeps it out"
        );
        assert!(
            store.video_path(id).is_some(),
            "the media itself is still kept"
        );
        assert!(
            store.media_is_sealed(&format!("{id}.mp4")),
            "copying it as a file would publish ciphertext, so the command refuses"
        );
    }

    #[test]
    fn a_video_wins_even_when_the_gif_was_stored_first() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(image_clip(8, 8, 5)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        // Stored in the opposite order to the previous test: the preference must
        // come from the kind, not from which file was written last.
        store
            .attach_motion(id, crate::animated::MotionKind::Video, b"\0\0\0\x18ftypisom")
            .unwrap();
        store
            .attach_motion(id, crate::animated::MotionKind::Gif, b"GIF89a demo")
            .unwrap();
        assert_eq!(all(&store).items[0].video, true);
        assert_eq!(
            store.motion(id).unwrap().0,
            crate::animated::MotionKind::Video
        );    }

    #[test]
    fn image_clips_write_media_and_survive_reload() {
        let (store, dir) = test_store();
        let image = image_clip(24, 12, 7);
        let id = match store.insert_clip(image).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        let page = all(&store);
        let summary = &page.items[0];
        assert_eq!(summary.kind, ClipKind::Image);
        assert_eq!(summary.width, Some(24));
        assert_eq!(summary.height, Some(12));
        let thumb = summary.thumb_file.clone().expect("thumbnail recorded");
        assert!(dir.path().join("media").join(&thumb).is_file());

        // A fresh Store over the same directory must recover the same projection.
        drop(store);
        let reopened = Store::open(dir.path()).unwrap();
        let page = all(&reopened);
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].thumb_file.as_deref(), Some(thumb.as_str()));

        // And the same pixels must still dedupe, even though the projection was
        // rebuilt from disk on reopen.
        assert!(matches!(
            reopened.insert_clip(image_clip(24, 12, 7)).unwrap(),
            InsertOutcome::Duplicate(duplicate) if duplicate == id
        ));
    }

    #[test]
    fn deleting_an_image_removes_its_files() {
        let (store, dir) = test_store();
        let id = match store.insert_clip(image_clip(16, 16, 3)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let media_files = std::fs::read_dir(dir.path().join("media")).unwrap().count();
        assert_eq!(media_files, 2, "full image plus thumbnail");

        store.delete(id).unwrap();
        assert_eq!(store.list(&ClipFilter::default(), "", 10, 0).total, 0);
        assert_eq!(
            std::fs::read_dir(dir.path().join("media")).unwrap().count(),
            0,
            "media files must be unlinked with the row"
        );
        assert!(store.detail(id).is_err());
    }

    #[test]
    fn pinned_items_survive_clear_but_can_be_removed_explicitly() {
        let (store, _dir) = test_store();
        let keep = match store.insert_clip(unique_text_clip("keeper")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.insert_clip(unique_text_clip("throwaway")).unwrap();
        store.set_pinned(keep, true).unwrap();

        assert_eq!(store.clear(true).unwrap(), 1);
        assert_eq!(all(&store).total, 1);
        assert_eq!(store.clear(false).unwrap(), 1);
        assert_eq!(all(&store).total, 0);
    }

    #[test]
    fn prune_enforces_max_item_count_ignoring_pinned() {
        let (store, _dir) = test_store();
        let keeper = match store
            .insert_clip(unique_text_clip("pinned oldest"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_pinned(keeper, true).unwrap();
        for i in 0..9 {
            store
                .insert_clip(unique_text_clip(&format!("clip {i}")))
                .unwrap();
        }
        assert_eq!(all(&store).total, 10);

        store
            .update_settings(&serde_json::json!({ "maxItems": 3 }))
            .unwrap();
        assert_eq!(store.prune().unwrap(), 6, "9 unpinned minus 3 kept");

        let page = all(&store);
        assert_eq!(page.total, 4, "3 newest unpinned plus the pinned one");
        assert!(page.items.iter().any(|item| item.id == keeper));
        assert_eq!(
            store.list(&ClipFilter::default(), "", 10, 0).items[0].id,
            keeper
        );
    }

    #[test]
    fn prune_by_age_removes_only_stale_unpinned_clips() {
        let (store, _dir) = test_store();
        let pinned = match store.insert_clip(unique_text_clip("old pinned")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let stale = match store.insert_clip(unique_text_clip("old unpinned")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_pinned(pinned, true).unwrap();

        // Backdate both rows well beyond the retention window.
        {
            let conn = store.conn.lock();
            let ancient = now_ms() - 400 * 86_400_000;
            conn.execute(
                "UPDATE clips SET updated_at = ?1 WHERE id IN (?2, ?3)",
                params![ancient, pinned, stale],
            )
            .unwrap();
        }
        store.rebuild_index().unwrap();

        store
            .update_settings(&serde_json::json!({ "maxAgeDays": 30 }))
            .unwrap();
        assert_eq!(store.prune().unwrap(), 1);

        let page = all(&store);
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, pinned);
    }

    /// A secret expires on its own clock, and neither pinning nor an archive buys
    /// it more time — the whole point is that a secret stops existing.
    #[test]
    fn expired_secrets_are_removed_even_when_pinned_or_archived() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();
        let pinned = match store.insert_clip(unique_text_clip("pinned secret")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let archived = match store.insert_clip(unique_text_clip("archived secret")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let fresh = match store.insert_clip(unique_text_clip("fresh secret")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let ordinary = match store.insert_clip(unique_text_clip("ordinary clip")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        for id in [pinned, archived, fresh] {
            store.set_secret(id, true).unwrap();
        }
        store.set_pinned(pinned, true).unwrap();

        let collection = store.create_collection("Kept", None).unwrap();
        store.set_clip_collections(archived, &[collection.id]).unwrap();

        // Two of the three secrets are past the limit; the ordinary clip is older
        // still and must survive, because this limit is only about secrets.
        {
            let conn = store.conn.lock();
            let stale = now_ms() - 3 * 3_600_000;
            conn.execute(
                "UPDATE clips SET updated_at = ?1 WHERE id IN (?2, ?3, ?4)",
                params![stale, pinned, archived, ordinary],
            )
            .unwrap();
        }
        store.rebuild_index().unwrap();

        store
            .update_settings(&serde_json::json!({ "secretMaxAgeMins": 60 }))
            .unwrap();
        assert_eq!(store.prune().unwrap(), 2, "the two stale secrets only");

        let remaining: Vec<i64> = store
            .list(&ClipFilter::default(), "", 20, 0)
            .items
            .iter()
            .map(|item| item.id)
            .collect();
        assert!(remaining.contains(&fresh), "a secret inside the window stays");
        assert!(remaining.contains(&ordinary), "ordinary clips are not affected");
        assert!(!remaining.contains(&pinned));
        assert!(!remaining.contains(&archived));
    }

    /// With the setting at its default nothing is expired by it: the feature is
    /// opt-in and must not delete anything on a fresh install.
    #[test]
    fn secrets_never_expire_until_the_option_is_set() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();
        let secret = match store.insert_clip(unique_text_clip("ancient secret")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_secret(secret, true).unwrap();
        {
            let conn = store.conn.lock();
            let ancient = now_ms() - 400 * 86_400_000;
            conn.execute("UPDATE clips SET updated_at = ?1 WHERE id = ?2", params![ancient, secret])
                .unwrap();
        }
        store.rebuild_index().unwrap();

        assert_eq!(store.prune().unwrap(), 0);
        assert_eq!(all(&store).total, 1);
    }

    /// Marking a clip secret encrypts it, and the plaintext is gone from the row —
    /// that is the whole point, so it is checked in the database rather than
    /// through the reader that would happily decrypt it again.
    #[test]
    fn marking_a_secret_seals_the_row_and_unmarking_returns_it() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();

        let clip = unique_text_clip("sk_live_super_secret_value");
        let id = match store.insert_clip(clip).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        store.set_secret(id, true).unwrap();

        {
            let conn = store.conn.lock();
            let (body, nonce): (Vec<u8>, Option<Vec<u8>>) = conn
                .query_row(
                    "SELECT body, body_nonce FROM clips WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert!(nonce.is_some(), "the column is marked as sealed");
            assert!(
                !body.windows(8).any(|w| w == b"sk_live_"),
                "the plaintext must not survive in the row"
            );
        }

        // With the vault open the clip reads exactly as it did before.
        assert_eq!(
            store.text_content(id).unwrap().as_deref(),
            Some("sk_live_super_secret_value")
        );

        store.set_secret(id, false).unwrap();
        {
            let conn = store.conn.lock();
            let (body, nonce): (Vec<u8>, Option<Vec<u8>>) = conn
                .query_row(
                    "SELECT body, body_nonce FROM clips WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert!(nonce.is_none(), "unmarking clears the seal");
            assert_eq!(body, b"sk_live_super_secret_value");
        }
        assert_eq!(store.text_content(id).unwrap().as_deref(), Some("sk_live_super_secret_value"));
    }

    /// A locked vault cannot read a sealed clip, and locking again after reading
    /// takes the plaintext away with it.
    #[test]
    fn a_locked_vault_cannot_read_a_sealed_clip() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();
        let id = match store
            .insert_clip(unique_text_clip("another secret payload"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_secret(id, true).unwrap();

        store.lock_vault();
        assert_eq!(store.vault_status(), "locked");
        assert_eq!(
            store.text_content(id).unwrap(),
            None,
            "a locked vault returns nothing at all, not a blurred version"
        );

        store.unlock_vault("a good passphrase").unwrap();
        assert_eq!(
            store.text_content(id).unwrap().as_deref(),
            Some("another secret payload")
        );
    }

    #[test]
    fn marking_a_secret_without_a_vault_is_refused_rather_than_stored_in_the_clear() {
        let (store, _dir) = test_store();
        let id = match store
            .insert_clip(unique_text_clip("plain payload"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert_eq!(store.vault_status(), "none");
        let error = store.set_secret(id, true).expect_err("there is no key to encrypt with");
        assert!(
            error.to_string().contains("vault"),
            "the refusal explains itself: {error}"
        );
        assert_eq!(
            store.text_content(id).unwrap().as_deref(),
            Some("plain payload"),
            "the clip is untouched"
        );
    }

    /// Changing the passphrase must not touch the rows: only the wrapped key moves.
    #[test]
    fn changing_the_passphrase_keeps_sealed_clips_readable() {
        let (store, _dir) = test_store();
        store.create_vault("the first phrase").unwrap();
        let id = match store
            .insert_clip(unique_text_clip("survives a passphrase change"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_secret(id, true).unwrap();

        store.change_vault_passphrase("the first phrase", "the second phrase").unwrap();
        store.lock_vault();
        assert!(store.unlock_vault("the first phrase").is_err(), "the old phrase is dead");
        store.unlock_vault("the second phrase").unwrap();
        assert_eq!(
            store.text_content(id).unwrap().as_deref(),
            Some("survives a passphrase change")
        );
    }

    /// The thing the whole design is for: seal a clip, close the database, open it
    /// again — as a restart or another machine would — and the passphrase is the
    /// only thing needed to read it back.
    #[test]
    fn a_sealed_clip_survives_a_restart_and_opens_with_the_passphrase() {
        let dir = tempfile::tempdir().expect("temp dir");

        let id = {
            let store = Store::open(dir.path()).expect("store");
            assert_eq!(store.vault_status(), "none");
            store.create_vault("a portable passphrase").unwrap();
            let id = match store
                .insert_clip(unique_text_clip("a secret worth moving"))
                .unwrap()
            {
                InsertOutcome::Inserted(id) => id,
                _ => unreachable!(),
            };
            store.set_secret(id, true).unwrap();
            id
        };

        // A fresh open sees a vault it does not have the key for.
        let reopened = Store::open(dir.path()).expect("store");
        assert_eq!(reopened.vault_status(), "locked");
        assert_eq!(
            reopened.text_content(id).unwrap(),
            None,
            "sealed and locked reads as nothing"
        );

        reopened.unlock_vault("a portable passphrase").unwrap();
        assert_eq!(
            reopened.text_content(id).unwrap().as_deref(),
            Some("a secret worth moving"),
            "the passphrase is all that was needed"
        );

        // And the wrong one is still refused after a restart.
        let locked_again = Store::open(dir.path()).expect("store");
        assert!(locked_again.unlock_vault("the wrong phrase").is_err());
    }

    /// A clip flagged secret before the vault existed is plaintext with a level. It
    /// is encrypted the first time the vault is opened, and only then — nothing can
    /// happen without the key.
    #[test]
    fn a_clip_flagged_before_the_vault_was_sealed_when_the_vault_opens() {
        let (store, _dir) = test_store();
        let id = match store
            .insert_clip(unique_text_clip("flagged before the vault existed"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        // Exactly the legacy shape: a secret level with no seal on the columns.
        {
            let conn = store.conn.lock();
            conn.execute(
                "UPDATE clips SET secret_level = 'high' WHERE id = ?1",
                params![id],
            )
            .unwrap();
        }
        store.rebuild_index().unwrap();
        let plaintext_in_row = |store: &Store| -> bool {
            let conn = store.conn.lock();
            let (body, nonce): (Vec<u8>, Option<Vec<u8>>) = conn
                .query_row(
                    "SELECT body, body_nonce FROM clips WHERE id = ?1",
                    params![id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            nonce.is_none() && body == b"flagged before the vault existed"
        };
        assert!(plaintext_in_row(&store), "the starting point is the legacy shape");
        assert_eq!(
            store.seal_pending_secrets().unwrap(),
            0,
            "with no vault there is no key, so nothing is touched"
        );
        assert!(plaintext_in_row(&store));

        let sealed = store.create_vault("a good passphrase").unwrap();
        assert_eq!(sealed, 1, "creating the vault seals what was waiting");
        assert!(!plaintext_in_row(&store), "the plaintext is gone");
        assert_eq!(
            store.text_content(id).unwrap().as_deref(),
            Some("flagged before the vault existed"),
            "and the clip still reads correctly"
        );

        // Idempotent: a second pass finds nothing left to do.
        assert_eq!(store.seal_pending_secrets().unwrap(), 0);
        store.lock_vault();
        store.unlock_vault("a good passphrase").unwrap();
        assert_eq!(store.seal_pending_secrets().unwrap(), 0);
    }

    /// Unlocking is where the migration runs, so a database whose flag predates the
    /// vault is fixed the first time it is opened rather than staying exposed.
    #[test]
    fn unlocking_seals_a_clip_that_was_still_in_the_clear() {
        let dir = tempfile::tempdir().expect("temp dir");
        let id = {
            let store = Store::open(dir.path()).expect("store");
            let id = match store
                .insert_clip(unique_text_clip("left in the clear by an older build"))
                .unwrap()
            {
                InsertOutcome::Inserted(id) => id,
                _ => unreachable!(),
            };
            {
                let conn = store.conn.lock();
                conn.execute(
                    "UPDATE clips SET secret_level = 'medium' WHERE id = ?1",
                    params![id],
                )
                .unwrap();
            }
            store.create_vault("a good passphrase").unwrap();
            id
        };

        let reopened = Store::open(dir.path()).expect("store");
        // Put it back into the legacy shape, as a database restored from a backup
        // taken before the upgrade would be.
        // The metadata first: `vault_meta` takes the connection lock itself, and
        // asking for it while already holding that lock would deadlock.
        let meta = reopened.vault_meta().unwrap().unwrap();
        let sealed = crate::vault::unlock("a good passphrase", &meta).unwrap();
        {
            let conn = reopened.conn.lock();
            let row = load_clip_row(&conn, id).unwrap().unwrap();
            unseal_row(&conn, &sealed, &row).unwrap();
            conn.execute(
                "UPDATE clips SET secret_level = 'medium' WHERE id = ?1",
                params![id],
            )
            .unwrap();
        }
        reopened.rebuild_index().unwrap();

        assert_eq!(
            reopened.seal_pending_secrets().unwrap(),
            0,
            "still locked, so still untouched"
        );

        let sealed = reopened.unlock_vault("a good passphrase").unwrap();
        assert_eq!(sealed, 1);
        assert_eq!(
            reopened.text_content(id).unwrap().as_deref(),
            Some("left in the clear by an older build")
        );
    }

    /// The pixels of a secret clip are encrypted with everything else: a screenshot
    /// of a password is as readable as the password.
    #[test]
    fn marking_an_image_secret_encrypts_its_files_and_locking_hides_them() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();

        let id = match store.insert_clip(image_clip(4, 4, 9)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let row = {
            let conn = store.conn.lock();
            load_clip_row(&conn, id).unwrap().unwrap()
        };
        let names = media_names(store.media_dir(), &row);
        assert!(!names.is_empty(), "the fixture wrote media files");
        let plain_png = std::fs::read(store.media_dir().join(&names[0])).unwrap();
        assert!(plain_png.starts_with(b"\x89PNG"), "it starts as a real PNG");

        store.set_secret(id, true).unwrap();

        for name in &names {
            let stored = std::fs::read(store.media_dir().join(name)).unwrap();
            assert!(
                !stored.starts_with(b"\x89PNG"),
                "{name} is still a readable PNG on disk"
            );
        }
        // While unlocked the bytes come back exactly as they went in.
        assert_eq!(
            store.media_bytes(&names[0]).unwrap().as_deref(),
            Some(plain_png.as_slice())
        );

        store.lock_vault();
        assert_eq!(
            store.media_bytes(&names[0]).unwrap(),
            None,
            "a locked vault hands out no pixels at all"
        );
        let summary = store.list(&ClipFilter::default(), "", 10, 0).items.remove(0);
        assert!(summary.media_locked, "the list is told the image cannot be shown");

        store.unlock_vault("a good passphrase").unwrap();
        assert_eq!(
            store.media_bytes(&names[0]).unwrap().as_deref(),
            Some(plain_png.as_slice()),
            "unlocking restores the image"
        );
    }

    /// Unmarking has to give the files back, or a clip the user un-secreted would
    /// stay unreadable forever.
    #[test]
    fn unmarking_an_image_secret_restores_its_files() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();
        let id = match store.insert_clip(image_clip(4, 4, 9)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let row = {
            let conn = store.conn.lock();
            load_clip_row(&conn, id).unwrap().unwrap()
        };
        let names = media_names(store.media_dir(), &row);
        let plain_png = std::fs::read(store.media_dir().join(&names[0])).unwrap();

        store.set_secret(id, true).unwrap();
        store.set_secret(id, false).unwrap();

        let restored = std::fs::read(store.media_dir().join(&names[0])).unwrap();
        assert_eq!(restored, plain_png, "the original bytes are back on disk");
        let row = {
            let conn = store.conn.lock();
            load_clip_row(&conn, id).unwrap().unwrap()
        };
        assert!(!row.media_sealed, "and the row no longer claims to be sealed");
    }

    /// A sealed clip is not an orphaned legacy row: the one-time DPAPI migration
    /// must ignore it, or every start would warn about a key that is not missing.
    #[test]
    fn the_legacy_migration_ignores_vault_sealed_rows() {
        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();
        let id = match store.insert_clip(unique_text_clip("a sealed payload")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_secret(id, true).unwrap();

        let conn = store.conn.lock();
        assert!(
            !has_encrypted_rows(&conn).unwrap(),
            "nothing here belongs to the old cipher"
        );
        let row = load_clip_row(&conn, id).unwrap().unwrap();
        assert!(is_sealed(&row), "the row is sealed by the vault");
        assert!(!has_legacy_seal(&row), "but not by the legacy cipher");
    }

    #[test]
    fn collections_can_be_assigned_and_filtered() {
        let (store, _dir) = test_store();
        let clip = match store
            .insert_clip(unique_text_clip("in a collection"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .insert_clip(unique_text_clip("not in a collection"))
            .unwrap();

        let work = store
            .create_collection("Work", Some("#ff0000".into()))
            .unwrap();
        assert!(
            store.create_collection("work", None).is_err(),
            "names are case-insensitively unique"
        );

        let applied = store.set_clip_collections(clip, &[work.id]).unwrap();
        assert_eq!(applied, vec![work.id]);

        let filtered = store.list(
            &ClipFilter {
                collection_id: Some(work.id),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.items[0].id, clip);

        let listed = store.collections().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].clip_count, 1);

        store.rename_collection(work.id, "Office").unwrap();
        assert_eq!(store.collections().unwrap()[0].name, "Office");

        store.delete_collection(work.id).unwrap();
        assert!(store.collections().unwrap().is_empty());
        assert!(
            store
                .list(&ClipFilter::default(), "", 10, 0)
                .items
                .iter()
                .find(|item| item.id == clip)
                .unwrap()
                .collection_ids
                .is_empty(),
            "the projection must drop links to a deleted collection"
        );
    }

    #[test]
    fn tags_are_attached_deduplicated_and_filtered() {
        let (store, _dir) = test_store();
        let clip = match store.insert_clip(unique_text_clip("tagged clip")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .insert_clip(unique_text_clip("untagged clip"))
            .unwrap();

        let applied = store
            .set_clip_tags(
                clip,
                &["  ops ".into(), "Ops".into(), "".into(), "urgent".into()],
            )
            .unwrap();
        assert_eq!(applied, vec!["ops", "urgent"]);

        let filtered = store.list(
            &ClipFilter {
                tag: Some("URGENT".into()),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.items[0].id, clip);

        // Replacing the tag set must drop the orphaned tag row.
        store.set_clip_tags(clip, &["later".into()]).unwrap();
        let names: Vec<String> = store.tags().unwrap().into_iter().map(|t| t.name).collect();
        assert_eq!(names, vec!["later".to_string()]);
    }

    #[test]
    fn archive_collections_hide_their_clips_until_selected() {
        let (store, _dir) = test_store();
        let archived_clip = match store.insert_clip(unique_text_clip("kept forever")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let normal_clip = match store.insert_clip(unique_text_clip("ordinary clip")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        let vault = store.create_collection("Vault", None).unwrap();
        assert!(!vault.archived, "collections start as ordinary ones");
        store.set_clip_collections(archived_clip, &[vault.id]).unwrap();

        // Before archiving, everything is part of history.
        assert_eq!(all(&store).total, 2);

        store.set_collection_archived(vault.id, true).unwrap();
        let history = all(&store);
        assert_eq!(history.total, 1, "archived clips leave the history view");
        assert_eq!(history.items[0].id, normal_clip);

        let inside = store.list(
            &ClipFilter {
                collection_id: Some(vault.id),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(inside.total, 1, "selecting the archive reveals its clips");
        assert_eq!(inside.items[0].id, archived_clip);

        let stats = store.stats().unwrap();
        assert_eq!(stats.total, 1);
        assert_eq!(stats.archived, 1);

        store.set_collection_archived(vault.id, false).unwrap();
        assert_eq!(all(&store).total, 2, "unarchiving restores the clips");
        assert_eq!(store.collections().unwrap()[0].archived, false);
    }

    #[test]
    fn clear_history_keeps_archived_clips() {
        let (store, _dir) = test_store();
        let archived_clip = match store.insert_clip(unique_text_clip("archive keeper")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.insert_clip(unique_text_clip("ordinary clip")).unwrap();

        let vault = store.create_collection("Vault", None).unwrap();
        store.set_clip_collections(archived_clip, &[vault.id]).unwrap();
        store.set_collection_archived(vault.id, true).unwrap();

        // Even the "delete everything" variant leaves archives alone; the archive
        // collection is how the user manages that content.
        assert_eq!(store.clear(false).unwrap(), 1);
        let remaining = store.list(
            &ClipFilter {
                collection_id: Some(vault.id),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(remaining.total, 1);
        assert_eq!(remaining.items[0].id, archived_clip);
    }

    #[test]
    fn retention_honours_hours_and_skips_archives() {
        let (store, _dir) = test_store();
        let archived_clip = match store.insert_clip(unique_text_clip("archived stale")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let stale = match store.insert_clip(unique_text_clip("stale clip")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let fresh = match store.insert_clip(unique_text_clip("fresh clip")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        let vault = store.create_collection("Vault", None).unwrap();
        store.set_clip_collections(archived_clip, &[vault.id]).unwrap();
        store.set_collection_archived(vault.id, true).unwrap();

        {
            let conn = store.conn.lock();
            let two_hours_ago = now_ms() - 2 * 3_600_000;
            conn.execute(
                "UPDATE clips SET updated_at = ?1 WHERE id IN (?2, ?3)",
                params![two_hours_ago, archived_clip, stale],
            )
            .unwrap();
        }
        store.rebuild_index().unwrap();

        store
            .update_settings(&serde_json::json!({ "maxAgeHours": 1 }))
            .unwrap();

        assert_eq!(store.prune().unwrap(), 1, "only the stale history clip goes");
        let ids: Vec<i64> = store
            .list(&ClipFilter::default(), "", 10, 0)
            .items
            .iter()
            .map(|item| item.id)
            .collect();
        assert_eq!(ids, vec![fresh]);
        let archived = store.list(
            &ClipFilter {
                collection_id: Some(vault.id),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(archived.total, 1);
    }

    #[test]
    fn the_notes_archive_is_created_once_and_stays_out_of_the_collection_lists() {
        let (store, _dir) = test_store();
        let notes = store.clip_notes().unwrap();
        assert!(notes.archived, "notes live in an archive, so retention skips them");
        assert_eq!(notes.name, CLIP_NOTES_COLLECTION);
        assert_eq!(store.clip_notes().unwrap().id, notes.id, "one archive");

        // A restart finds the same row through the meta table.
        store.rebuild_index().unwrap();
        assert_eq!(store.state.read().notes, Some(notes.id));
        assert!(
            store.collections().unwrap().is_empty(),
            "the notes archive has its own row in the sidebar, not a listing"
        );

        // It is permanent: no rename, no unarchive, no delete.
        assert!(store.rename_collection(notes.id, "Notes!").is_err());
        assert!(store.set_collection_archived(notes.id, false).is_err());
        assert!(store.delete_collection(notes.id).is_err());
    }

    #[test]
    fn a_clip_filed_as_a_note_survives_retention() {
        let (store, _dir) = test_store();
        let note = match store.insert_clip(unique_text_clip("a kept note")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let loose = match store.insert_clip(unique_text_clip("a loose clip")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.add_clip_note(note).unwrap();
        // Filing twice must not double the link.
        store.add_clip_note(note).unwrap();

        {
            let conn = store.conn.lock();
            let two_hours_ago = now_ms() - 2 * 3_600_000;
            conn.execute(
                "UPDATE clips SET updated_at = ?1 WHERE id IN (?2, ?3)",
                params![two_hours_ago, note, loose],
            )
            .unwrap();
        }
        store.rebuild_index().unwrap();
        store
            .update_settings(&serde_json::json!({ "maxAgeHours": 1 }))
            .unwrap();

        assert_eq!(store.prune().unwrap(), 1, "only the loose clip goes");
        let notes = store.clip_notes().unwrap();
        assert_eq!(notes.clip_count, 1, "the note is still in the archive");

        // The collections the user sees are unaffected by the hidden archive.
        let listed = store
            .list(
                &ClipFilter {
                    collection_id: Some(notes.id),
                    ..Default::default()
                },
                "",
                10,
                0,
            );
        assert_eq!(listed.items.len(), 1);
        assert_eq!(listed.items[0].id, note);
    }

    #[test]
    fn search_finds_clips_by_tag_name() {
        let (store, _dir) = test_store();
        let tagged = match store.insert_clip(unique_text_clip("quarterly numbers")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.insert_clip(unique_text_clip("unrelated notes")).unwrap();
        store.set_clip_tags(tagged, &["Invoice".into()]).unwrap();

        let page = store.list(&ClipFilter::default(), "invoice", 10, 0);
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].id, tagged);

        // Removing the tag removes it from the index again.
        store.set_clip_tags(tagged, &[]).unwrap();
        assert_eq!(store.list(&ClipFilter::default(), "invoice", 10, 0).total, 0);
    }

    #[test]
    fn order_by_capture_date_or_last_used() {
        let (store, _dir) = test_store();
        let first = match store.insert_clip(unique_text_clip("older capture")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let second = match store.insert_clip(unique_text_clip("newer capture")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        // Reusing the older clip moves it ahead of the newer one in "last used".
        store.record_copy(first).unwrap();

        let ids = |store: &Store| -> Vec<i64> {
            store
                .list(&ClipFilter::default(), "", 10, 0)
                .items
                .iter()
                .map(|item| item.id)
                .collect()
        };

        assert_eq!(ids(&store), vec![first, second], "last used, newest first");
        store
            .update_settings(&serde_json::json!({ "sortOrder": "created-desc" }))
            .unwrap();
        assert_eq!(ids(&store), vec![second, first], "captured, newest first");
        store
            .update_settings(&serde_json::json!({ "sortOrder": "created-asc" }))
            .unwrap();
        assert_eq!(ids(&store), vec![first, second], "captured, oldest first");
        store
            .update_settings(&serde_json::json!({ "sortOrder": "updated-asc" }))
            .unwrap();
        assert_eq!(ids(&store), vec![second, first], "last used, oldest first");
    }

    #[test]
    fn image_text_is_recognised_and_searchable() {
        let (store, _dir) = test_store();
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join("ocr-sample.png");
        let source = image::open(&fixture)
            .expect("the OCR fixture must decode")
            .to_rgba8();
        let (width, height) = source.dimensions();
        let content = ClipContent::Image {
            width,
            height,
            rgba: source.into_raw(),
        };
        let id = match store
            .insert_clip(NewClip {
                content_hash: crate::hashing::of_content(&content),
                content,
                source_app: None,
                search_text: String::new(),
                preview: format!("Image {width}×{height}"),
                html: None,
                rtf: None,
            })
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        store.run_ocr(id).unwrap();
        let text = store.ocr_text(id).unwrap().unwrap_or_default();
        if text.trim().is_empty() {
            eprintln!("skipping: no OCR engine is installed");
            return;
        }
        assert!(text.to_lowercase().contains("copypaste"), "got {text:?}");

        let page = store.list(&ClipFilter::default(), "copypaste", 10, 0);
        assert_eq!(page.total, 1, "recognised text feeds the search index");
        assert!(page.items[0].has_ocr);
        assert_eq!(store.detail(id).unwrap().ocr_text.as_deref(), Some(text.trim()));
    }

    #[test]
    fn archiving_creates_a_folder_and_unarchiving_removes_it() {
        let (store, _dir) = test_store();
        let archive = store.create_collection("Q3 / invoices", None).unwrap();

        store.set_collection_archived(archive.id, true).unwrap();
        let folder = crate::storage::archive_dir(store.data_dir(), "Q3 / invoices");
        assert!(folder.is_dir(), "an archive gets its own folder");
        assert!(
            folder.ends_with("Q3 - invoices"),
            "path separators are replaced: {}",
            folder.display()
        );

        store.rename_collection(archive.id, "Q3 funds").unwrap();
        assert!(!folder.exists(), "the folder follows a rename");
        let renamed = crate::storage::archive_dir(store.data_dir(), "Q3 funds");
        assert!(renamed.is_dir());

        store.set_collection_archived(archive.id, false).unwrap();
        assert!(!renamed.exists(), "unarchiving removes the empty folder");
        assert!(store.collection_name(archive.id).is_ok());
    }

    /// An editor saves over the stored PNG, so the thumbnail, the pixel size and
    /// the row's file names all have to follow it.
    #[test]
    fn an_edited_image_rebuilds_its_thumbnail_and_metadata() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(image_clip(4, 4, 7)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let path = store.image_file_to_edit(id).unwrap();
        let before = crate::media::FileStamp::of(&path).expect("the stored image exists");
        let old_row = {
            let conn = store.conn.lock();
            load_clip_row(&conn, id).unwrap().unwrap()
        };

        // What an editor would leave behind: different pixels, different size.
        let edited = image::RgbaImage::from_pixel(9, 6, image::Rgba([10, 120, 200, 255]));
        let mut encoded = Vec::new();
        image::DynamicImage::ImageRgba8(edited)
            .write_to(
                &mut std::io::Cursor::new(&mut encoded),
                image::ImageFormat::Png,
            )
            .unwrap();
        std::fs::write(&path, &encoded).unwrap();

        assert!(
            store.refresh_image_files(id, &path, Some(before)).unwrap(),
            "a changed file is rebuilt"
        );

        let summary = store.list(&ClipFilter::default(), "", 10, 0).items.remove(0);
        assert_eq!((summary.width, summary.height), (Some(9), Some(6)));
        let new_row = {
            let conn = store.conn.lock();
            load_clip_row(&conn, id).unwrap().unwrap()
        };
        assert_ne!(new_row.image_path, old_row.image_path, "a fresh name");
        assert_ne!(new_row.thumb_path, old_row.thumb_path);
        let thumb = store.media_dir().join(new_row.thumb_path.clone().unwrap());
        assert!(thumb.is_file(), "the thumbnail is regenerated");
        // The old thumbnail is gone, but the full image stays: it is the file the
        // editor is still saving into, and it is still the row's source next save.
        assert!(path.is_file(), "the editor's own file is left in place");
        assert!(!store.media_dir().join(old_row.thumb_path.clone().unwrap()).exists());

        // The editor is still open, so its second save lands in the same file the
        // first one did — which the row no longer points at.
        let again = image::RgbaImage::from_pixel(3, 8, image::Rgba([200, 60, 10, 255]));
        let mut encoded = Vec::new();
        image::DynamicImage::ImageRgba8(again)
            .write_to(
                &mut std::io::Cursor::new(&mut encoded),
                image::ImageFormat::Png,
            )
            .unwrap();
        std::fs::write(&path, &encoded).unwrap();
        assert!(
            store.refresh_image_files(id, &path, Some(before)).unwrap(),
            "a later save rebuilds again, from the editor's own file"
        );
        let summary = store.list(&ClipFilter::default(), "", 10, 0).items.remove(0);
        assert_eq!((summary.width, summary.height), (Some(3), Some(8)));
        assert!(
            !store.media_dir().join(new_row.image_path.unwrap()).exists(),
            "the pair from the previous save is cleaned up"
        );

        // A pass with the current stamp is a no-op, which is what an editor opened
        // and closed without saving looks like.
        let after = crate::media::FileStamp::of(&path);
        assert!(!store.refresh_image_files(id, &path, after).unwrap());
    }

    #[test]
    fn a_text_clip_has_no_image_to_refresh() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(unique_text_clip("no picture")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let source = store.media_dir().join("missing.png");
        assert!(!store.refresh_image_files(id, &source, None).unwrap());
    }

    /// Revealing a file splits a Windows path; the Linux behaviour is not written
    /// yet, so the assertions below are Win32-shaped.
    #[cfg(windows)]
    #[test]
    fn reveal_path_points_at_stored_files() {
        let (store, _dir) = test_store();
        let image = match store.insert_clip(image_clip(4, 4, 3)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let image_path = store.reveal_path(image).unwrap();
        assert!(image_path.is_file());
        assert!(image_path.starts_with(store.media_dir()));

        let files = match store
            .insert_clip(files_clip(&["C:\\definitely\\missing\\a.txt"]))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        // A path that no longer exists falls back to its folder.
        assert_eq!(
            store.reveal_path(files).unwrap(),
            std::path::PathBuf::from("C:\\definitely\\missing")
        );

        let text = match store.insert_clip(unique_text_clip("no file")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert!(store.reveal_path(text).is_err());
    }

    /// An editor handed a ciphertext file would show nonsense and then write
    /// plaintext back over the seal, so encrypted images are refused outright.
    #[test]
    fn image_file_to_edit_refuses_encrypted_and_non_images() {        let (store, _dir) = test_store();
        store.create_vault("a good passphrase").unwrap();
        let image = match store.insert_clip(image_clip(4, 4, 5)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let path = store.image_file_to_edit(image).unwrap();
        assert!(path.is_file());
        assert_eq!(
            path,
            store.reveal_path(image).unwrap(),
            "the editable file is the stored one"
        );

        store.set_secret(image, true).unwrap();
        assert!(
            store.image_file_to_edit(image).is_err(),
            "a sealed image has no editable file"
        );

        let text = match store.insert_clip(unique_text_clip("no file")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert!(store.image_file_to_edit(text).is_err());
    }

    #[test]
    fn color_clips_are_recognised_and_filtered() {
        let (store, _dir) = test_store();
        let hex = match store.insert_clip(unique_text_clip("#FF8800")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let rgb = match store
            .insert_clip(unique_text_clip("rgb(0, 128, 255)"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let prose = match store
            .insert_clip(unique_text_clip("use #FF8800 on the button"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        let page = store.list(&ClipFilter::default(), "", 10, 0);
        let color_of = |id: i64| {
            page.items
                .iter()
                .find(|item| item.id == id)
                .and_then(|item| item.color.clone())
        };
        assert_eq!(color_of(hex).as_deref(), Some("#ff8800"));
        assert_eq!(color_of(rgb).as_deref(), Some("#0080ff"));
        assert_eq!(color_of(prose), None, "prose mentioning a color is text");

        let filtered = store.list(
            &ClipFilter {
                colors_only: true,
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(filtered.total, 2);
        assert_eq!(store.stats().unwrap().colors, 2);

        // The detail payload carries the derived value too.
        assert_eq!(
            store.detail(hex).unwrap().summary.color.as_deref(),
            Some("#ff8800")
        );
    }

    #[test]
    fn record_copy_promotes_the_clip() {
        let (store, _dir) = test_store();
        let first = match store
            .insert_clip(unique_text_clip("will be reused"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.insert_clip(unique_text_clip("newer")).unwrap();
        assert_eq!(all(&store).items[0].preview, "newer");

        store.record_copy(first).unwrap();
        let page = all(&store);
        assert_eq!(page.items[0].id, first);
        assert_eq!(page.items[0].copy_count, 2);
    }

    /// Guards the ordering contract: the list is sorted by `updated_at`, so the
    /// store must never hand two clips the same timestamp. Deliberately does not
    /// sleep, so the writes all land inside one millisecond.
    #[test]
    fn rapid_writes_get_strictly_increasing_timestamps() {
        let (store, _dir) = test_store();
        for index in 0..25 {
            store
                .insert_clip(unique_text_clip(&format!("rapid {index}")))
                .unwrap();
        }

        let page = all(&store);
        assert_eq!(page.total, 25);
        let stamps: Vec<i64> = page.items.iter().map(|item| item.updated_at).collect();
        assert!(
            stamps.windows(2).all(|pair| pair[0] > pair[1]),
            "timestamps must be strictly decreasing down the list, got {stamps:?}"
        );
    }

    /// The user-visible promise behind `next_stamp`: picking a clip promotes it
    /// even when no clock tick separates it from the previous write.
    #[test]
    fn promotion_wins_without_a_clock_tick() {
        let (store, _dir) = test_store();
        let older = match store.insert_clip(unique_text_clip("older")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.insert_clip(unique_text_clip("newer")).unwrap();
        assert_eq!(all(&store).items[0].preview, "newer");

        store.record_copy(older).unwrap();
        let page = all(&store);
        assert_eq!(page.items[0].id, older, "a re-copied clip always floats up");
        assert_eq!(page.items[0].copy_count, 2);
    }

    #[test]
    fn stats_reflect_content_mix() {
        let (store, _dir) = test_store();
        store.insert_clip(unique_text_clip("text")).unwrap();
        store.insert_clip(files_clip(&["C:\\x.txt"])).unwrap();
        store.insert_clip(image_clip(16, 16, 1)).unwrap();

        let stats = store.stats().unwrap();
        assert_eq!(stats.total, 3);
        assert_eq!(stats.images, 1);
        assert_eq!(stats.files, 1);
        assert_eq!(stats.pinned, 0);
        assert!(stats.media_bytes > 0);
        assert!(stats.database_bytes > 0);
    }

    /// A name someone just typed is not worth a SQLite constraint message.
    #[test]
    fn renaming_onto_an_existing_name_explains_itself() {
        let (store, _dir) = test_store();
        let work = store.create_collection("Work", None).unwrap();
        let home = store.create_collection("Home", None).unwrap();

        let error = store.rename_collection(home.id, "Work").unwrap_err().to_string();
        assert!(
            error.contains("already exists") && !error.contains("UNIQUE"),
            "got {error:?}"
        );
        // Case is not a way around it, and the original name still stands.
        assert!(store.rename_collection(home.id, "  work  ").is_err());
        assert_eq!(store.collection_name(home.id).unwrap(), "Home");
        assert_eq!(store.collection_name(work.id).unwrap(), "Work");

        // Renaming a collection to the name it already has is not a clash with
        // itself, whitespace and case aside.
        store.rename_collection(home.id, "  Home  ").unwrap();
        assert_eq!(store.collection_name(home.id).unwrap(), "Home");
    }

    #[test]
    fn errors_are_returned_for_missing_ids() {
        let (store, _dir) = test_store();
        assert!(store.detail(999).is_err());
        assert!(store.text_content(999).is_err());
        assert!(store.set_pinned(999, true).is_err());
        assert!(store.record_copy(999).is_err());
        assert!(store.rename_collection(999, "x").is_err());
        assert!(store.delete_collection(999).is_err());
        // Deleting something already gone is not an error, it is a no-op.
        assert_eq!(store.delete_many(&[]).unwrap(), 0);
    }

    #[test]
    fn empty_preview_and_unicode_bodies_are_handled() {
        let (store, _dir) = test_store();
        store.insert_clip(unique_text_clip("")).unwrap();
        store
            .insert_clip(unique_text_clip("日本語 ✓ emoji 🎉"))
            .unwrap();

        let page = all(&store);
        assert_eq!(page.total, 2);
        let unicode = page
            .items
            .iter()
            .find(|item| item.preview.contains("日本語"))
            .expect("unicode preview preserved");
        assert_eq!(
            unicode.char_count,
            "日本語 ✓ emoji 🎉".chars().count() as i64
        );
    }

    #[test]
    fn rich_text_round_trips_alongside_plain_text() {
        let (store, _dir) = test_store();
        let mut clip = unique_text_clip("<b>bold</b>");
        clip.html = Some("<b>bold</b>".into());
        clip.rtf = Some(r"{\rtf1\b bold}".into());
        let id = match store.insert_clip(clip).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        let rich = store.rich_text(id).unwrap();
        assert_eq!(rich.html.as_deref(), Some("<b>bold</b>"));
        assert_eq!(rich.rtf.as_deref(), Some(r"{\rtf1\b bold}"));
        assert!(store.detail(id).unwrap().summary.has_rich);

        // The plain body is still there, so a rich-unaware target still works.
        assert_eq!(store.text_content(id).unwrap().as_deref(), Some("<b>bold</b>"));

        let plain = match store.insert_clip(unique_text_clip("plain")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert!(store.rich_text(plain).unwrap().html.is_none());
        assert!(!store.detail(plain).unwrap().summary.has_rich);
    }

    #[test]
    fn rich_text_is_stored_in_plaintext() {
        let (store, _dir) = test_store();
        let mut clip = unique_text_clip("secret body");
        clip.html = Some("<i>secret html</i>".into());
        let id = match store.insert_clip(clip).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let conn = store.conn.lock();
        let (html, nonce): (Vec<u8>, Option<Vec<u8>>) = conn
            .query_row(
                "SELECT html, html_nonce FROM clips WHERE id = ?1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        drop(conn);
        assert_eq!(html, b"<i>secret html</i>");
        assert!(nonce.is_none(), "no nonce is written any more");
    }

    #[test]
    fn content_kind_is_derived_for_actionable_text() {
        let (store, _dir) = test_store();
        let id = match store
            .insert_clip(unique_text_clip("https://example.com/a"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert_eq!(
            all(&store)
                .items
                .iter()
                .find(|item| item.id == id)
                .and_then(|item| item.content_kind.clone())
                .as_deref(),
            Some("url")
        );
    }

    #[test]
    fn markdown_is_derived_from_the_body_not_the_collapsed_preview() {
        let (store, _dir) = test_store();
        let mut clip = unique_text_clip("# Notes\n\n- one\n- two");
        // Capture collapses the preview onto one line, which hides the structure.
        clip.preview = "Notes - one - two".into();
        let id = match store.insert_clip(clip).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert_eq!(
            store.detail(id).unwrap().summary.content_kind.as_deref(),
            Some("markdown")
        );
    }

    #[test]
    fn image_summaries_carry_an_absolute_path() {
        let (store, _dir) = test_store();
        store.insert_clip(image_clip(4, 4, 9)).unwrap();
        let summary = all(&store).items.into_iter().next().unwrap();
        let path = summary.image_path.expect("images expose their stored file");
        assert!(std::path::Path::new(&path).is_absolute());
        assert!(std::path::Path::new(&path).is_file());
    }

    #[test]
    fn saved_clips_become_files_with_unique_names() {
        let (store, _dir) = test_store();
        let out = tempfile::tempdir().unwrap();

        let text = match store
            .insert_clip(unique_text_clip("Quarterly report\nsecond line"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let written = store.save_clip(text, out.path()).unwrap().written;
        assert_eq!(written.len(), 1);
        assert!(written[0].ends_with("Quarterly report.txt"));
        assert_eq!(
            std::fs::read_to_string(&written[0]).unwrap(),
            "Quarterly report\nsecond line"
        );

        // Saving the same clip again must not overwrite the first file.
        let again = store.save_clip(text, out.path()).unwrap().written;
        assert_ne!(again[0], written[0]);
        assert!(again[0].ends_with("Quarterly report (2).txt"));

        // A picture is named after when it was captured, not after the hash of
        // its stored file.
        let image = match store.insert_clip(image_clip(3, 3, 5)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let written = store.save_clip(image, out.path()).unwrap().written;
        assert!(written[0].ends_with(".png"));
        let name = std::path::Path::new(&written[0])
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(name.starts_with("capture-"), "{name} should carry its date");
        assert!(std::path::Path::new(&written[0]).is_file());
    }

    #[test]
    fn a_moving_clip_saves_its_gif_rather_than_the_still_frame() {
        let (store, _dir) = test_store();
        let out = tempfile::tempdir().unwrap();
        let id = match store.insert_clip(image_clip(3, 3, 11)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .attach_motion(id, crate::animated::MotionKind::Gif, b"GIF89a demo")
            .unwrap();

        let written = store.save_clip(id, out.path()).unwrap().written;
        assert_eq!(written.len(), 1);
        assert!(
            written[0].ends_with(".gif"),
            "the still frame is an implementation detail"
        );
        assert_eq!(std::fs::read(&written[0]).unwrap(), b"GIF89a demo");
        assert_eq!(
            store
                .suggest_save_name(id, SaveFormat::Motion)
                .unwrap()
                .rsplit_once('.')
                .unwrap()
                .1,
            "gif"
        );
    }

    #[test]
    fn a_link_saves_as_a_shortcut_and_a_color_as_css() {
        let (store, _dir) = test_store();
        let out = tempfile::tempdir().unwrap();

        let link = match store
            .insert_clip(unique_text_clip("https://github.com/kept/app/releases"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert_eq!(
            store.suggest_save_name(link, SaveFormat::Url).unwrap(),
            "github.com-kept-app-releases.url"
        );
        let target = out.path().join("link.url");
        store.save_clip_as(link, &target, SaveFormat::Url).unwrap();
        let shortcut = std::fs::read_to_string(&target).unwrap();
        assert!(shortcut.contains("[InternetShortcut]"));
        assert!(shortcut.contains("URL=https://github.com/kept/app/releases"));

        let color = match store.insert_clip(unique_text_clip("#E0992D")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        assert_eq!(
            store.suggest_save_name(color, SaveFormat::Text).unwrap(),
            "e0992d.txt"
        );
        let target = out.path().join("color.css");
        store.save_clip_as(color, &target, SaveFormat::Css).unwrap();
        assert!(std::fs::read_to_string(&target).unwrap().contains("--color: #e0992d;"));
    }

    #[test]
    fn save_as_writes_the_exact_path_it_is_given() {
        let (store, _dir) = test_store();
        let out = tempfile::tempdir().unwrap();
        let id = match store.insert_clip(unique_text_clip("chosen name")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let target = out.path().join("my own name.md");
        store.save_clip_as(id, &target, SaveFormat::Markdown).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "chosen name");
    }

    #[test]
    fn a_clip_converts_through_the_store() {
        let (store, _dir) = test_store();
        let out = tempfile::tempdir().unwrap();
        let id = match store
            .insert_clip(unique_text_clip("# Heading\n\nBody **text**.\n"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        // The name a dialog offers carries the target extension, never the source's.
        assert_eq!(
            store.convert_name(id, crate::convert::ConvertFormat::Pdf).unwrap(),
            "Heading.pdf"
        );

        // And the whole path works: read the clip once, then write every document
        // target from that one read.
        let source = store.clip_source(id).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let ctx = crate::convert::ConvertContext::quiet(&cancel);
        for format in [
            crate::convert::ConvertFormat::Pdf,
            crate::convert::ConvertFormat::Docx,
            crate::convert::ConvertFormat::Html,
            crate::convert::ConvertFormat::Text,
            crate::convert::ConvertFormat::Rtf,
        ] {
            let target = out.path().join(format!("clip.{}", format.extension()));
            crate::convert::convert_to_file(&source, format, &target, &ctx).unwrap();
            let written = std::fs::read(&target).unwrap();
            assert!(!written.is_empty(), "{} wrote nothing", format.key());
        }
    }

    #[test]
    fn a_file_clip_reports_the_originals_it_could_not_copy() {
        let (store, _dir) = test_store();
        let out = tempfile::tempdir().unwrap();
        let present = out.path().join("here.txt");
        std::fs::write(&present, "x").unwrap();
        let gone = out.path().join("gone.txt");

        let id = match store
            .insert_clip(files_clip(&[
                &present.to_string_lossy(),
                &gone.to_string_lossy(),
            ]))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let into = tempfile::tempdir().unwrap();
        let report = store.save_clip(id, into.path()).unwrap();
        assert_eq!(report.written.len(), 1, "the file that still exists is copied");
        assert_eq!(report.missing.len(), 1, "and the one that went is reported");
        assert!(report.missing[0].ends_with("gone.txt"));
    }

    #[test]
    fn a_sorted_export_files_clips_into_kind_folders() {
        let (store, _dir) = test_store();
        let out = tempfile::tempdir().unwrap();
        let text = match store.insert_clip(unique_text_clip("note")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let image = match store.insert_clip(image_clip(2, 2, 3)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        let report = store.save_clips(&[text, image], out.path(), true).unwrap();
        assert_eq!(report.written.len(), 2);
        assert!(out.path().join("Text").join("note.txt").is_file());
        assert!(
            out.path()
                .join("Images")
                .read_dir()
                .unwrap()
                .any(|entry| entry.unwrap().path().extension().unwrap() == "png")
        );
    }

    #[test]
    fn archives_are_a_single_slot_while_collections_stack() {
        let (store, _dir) = test_store();
        let first = store.create_collection("Photos", None).unwrap();
        let second = store.create_collection("Screenshots", None).unwrap();
        store.set_collection_archived(first.id, true).unwrap();
        store.set_collection_archived(second.id, true).unwrap();
        let normal = store.create_collection("Reference", None).unwrap();

        let id = match store.insert_clip(unique_text_clip("both")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        // Ordinary collections stack.
        store.set_clip_collections(id, &[normal.id]).unwrap();
        let detail = store.detail(id).unwrap();
        assert_eq!(detail.summary.collection_ids, vec![normal.id]);

        // Archiving replaces the previous archive instead of adding one.
        store.set_clip_archive(id, Some(first.id)).unwrap();
        assert_eq!(store.detail(id).unwrap().summary.collection_ids.len(), 2);
        store.set_clip_archive(id, Some(second.id)).unwrap();
        let ids = store.detail(id).unwrap().summary.collection_ids;
        assert_eq!(ids.iter().filter(|id| **id != normal.id).count(), 1);
        assert!(ids.contains(&second.id));
        assert!(!ids.contains(&first.id));

        // Ticking a collection later must not disturb the archive slot.
        store.set_clip_collections(id, &[]).unwrap();
        let ids = store.detail(id).unwrap().summary.collection_ids;
        assert_eq!(ids, vec![second.id]);

        // And clearing it brings the clip back into the ordinary history.
        store.set_clip_archive(id, None).unwrap();
        assert!(store.detail(id).unwrap().summary.collection_ids.is_empty());
        assert!(store.set_clip_archive(id, Some(normal.id)).is_err());
    }

    #[test]
    fn bulk_filing_into_an_archive_keeps_one_archive_per_clip() {
        let (store, _dir) = test_store();
        let photos = store.create_collection("Photos", None).unwrap();
        let shots = store.create_collection("Shots", None).unwrap();
        store.set_collection_archived(photos.id, true).unwrap();
        store.set_collection_archived(shots.id, true).unwrap();

        let ids: Vec<i64> = ["a", "b"]
            .iter()
            .map(|body| match store.insert_clip(unique_text_clip(body)).unwrap() {
                InsertOutcome::Inserted(id) => id,
                _ => unreachable!(),
            })
            .collect();
        store.add_to_collection_many(&ids, photos.id).unwrap();
        store.add_to_collection_many(&ids, shots.id).unwrap();
        for id in ids {
            let collections = store.detail(id).unwrap().summary.collection_ids;
            assert_eq!(collections, vec![shots.id], "one archive, not two");
        }
    }

    #[test]
    fn exporting_several_clips_writes_each_of_them() {
        let (store, _dir) = test_store();
        let out = tempfile::tempdir().unwrap();
        let ids: Vec<i64> = ["first export", "second export", "third export"]
            .iter()
            .map(|body| match store.insert_clip(unique_text_clip(body)).unwrap() {
                InsertOutcome::Inserted(id) => id,
                _ => unreachable!(),
            })
            .collect();

        let written = store.save_clips(&ids, out.path(), false).unwrap().written;
        assert_eq!(written.len(), 3);
        assert!(written.iter().all(|path| std::path::Path::new(path).is_file()));
        assert_eq!(
            store.save_clips(&[], out.path(), false).unwrap().written.len(),
            0
        );
        assert!(store.save_clips(&[9_999], out.path(), false).is_err());
    }

    #[test]
    fn markdown_export_writes_text_clips_and_skips_others() {
        let (store, _dir) = test_store();
        let out = tempfile::tempdir().unwrap();

        let text = match store
            .insert_clip(unique_text_clip("# Release notes\r\n\r\n- one\r\n- two"))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let image = match store.insert_clip(image_clip(2, 2, 3)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let files = match store
            .insert_clip(files_clip(&["missing.txt"]))
            .unwrap()
        {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        let export = store
            .export_markdown(&[text, image, files], out.path(), false, false)
            .unwrap();
        assert_eq!(export.skipped, 2, "images and file lists have no note body");
        assert_eq!(export.written.len(), 1);
        assert!(export.written[0].ends_with("Release notes.md"));
        assert_eq!(
            std::fs::read_to_string(&export.written[0]).unwrap(),
            "# Release notes\n\n- one\n- two",
            "the body is copied as-is, with CRLF normalised"
        );

        // A folder that moved is an error, not a fresh directory to write into.
        let gone = out.path().join("moved-vault");
        assert!(store.export_markdown(&[text], &gone, false, false).is_err());
        assert!(!gone.exists());
    }

    #[test]
    fn tags_can_be_renamed_merged_recolored_and_deleted() {
        let (store, _dir) = test_store();
        let first = match store.insert_clip(unique_text_clip("first")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let second = match store.insert_clip(unique_text_clip("second")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store
            .set_clip_tags(first, &["invoice".into(), "q3".into()])
            .unwrap();
        store.set_clip_tags(second, &["Invoices".into()]).unwrap();

        let tags = store.tags().unwrap();
        let invoice = tags.iter().find(|tag| tag.name == "invoice").unwrap();
        store.set_tag_color(invoice.id, Some("#00FF00")).unwrap();
        let recolored = store.tags().unwrap();
        assert_eq!(
            recolored
                .iter()
                .find(|tag| tag.name == "invoice")
                .and_then(|tag| tag.color.clone())
                .as_deref(),
            Some("#00ff00")
        );
        assert!(store.set_tag_color(invoice.id, Some("not a color")).is_err());

        // Renaming onto an existing name merges the two tags.
        store.rename_tag(invoice.id, "Invoices").unwrap();
        let merged = store.tags().unwrap();
        assert_eq!(
            merged.iter().filter(|tag| tag.name.eq_ignore_ascii_case("invoices")).count(),
            1
        );
        let detail = store.detail(first).unwrap();
        assert_eq!(detail.summary.tags, vec!["Invoices".to_string(), "q3".to_string()]);

        // Renaming re-indexes: the old name no longer matches, the new one does.
        assert_eq!(store.list(&ClipFilter::default(), "invoice", 10, 0).total, 2);

        let q3 = store.tags().unwrap().into_iter().find(|tag| tag.name == "q3").unwrap();
        store.delete_tag(q3.id).unwrap();
        assert_eq!(store.tags().unwrap().len(), 1);
        assert!(store.detail(first).unwrap().summary.tags == vec!["Invoices".to_string()]);
    }

    #[test]
    fn bulk_actions_apply_to_several_clips() {
        let (store, _dir) = test_store();
        let ids: Vec<i64> = ["one", "two", "three"]
            .iter()
            .map(|body| match store.insert_clip(unique_text_clip(body)).unwrap() {
                InsertOutcome::Inserted(id) => id,
                _ => unreachable!(),
            })
            .collect();
        let collection = store.create_collection("Triaged", None).unwrap();

        assert_eq!(store.set_pinned_many(&ids[..2], true).unwrap(), 2);
        assert_eq!(
            all(&store).items.iter().filter(|item| item.pinned).count(),
            2
        );

        assert_eq!(
            store
                .add_tags_many(&ids, &["bulk".into(), "bulk".into()])
                .unwrap(),
            3
        );
        assert!(all(&store)
            .items
            .iter()
            .all(|item| item.tags == vec!["bulk".to_string()]));

        assert_eq!(
            store.add_to_collection_many(&ids[1..], collection.id).unwrap(),
            2
        );
        let in_collection = store
            .list(
                &ClipFilter {
                    collection_id: Some(collection.id),
                    ..Default::default()
                },
                "",
                10,
                0,
            )
            .total;
        assert_eq!(in_collection, 2);
        assert!(store.add_to_collection_many(&ids, 9_999).is_err());
    }

    #[test]
    fn archives_can_be_included_or_excluded_from_listing() {
        let (store, _dir) = test_store();
        let archive = store.create_collection("Old", None).unwrap();
        store.set_collection_archived(archive.id, true).unwrap();
        match store.insert_clip(unique_text_clip("filed away")).unwrap() {
            InsertOutcome::Inserted(id) => {
                store.set_clip_archive(id, Some(archive.id)).unwrap();
            }
            _ => unreachable!(),
        }
        store.insert_clip(unique_text_clip("in the open")).unwrap();

        assert_eq!(all(&store).total, 1, "archived clips stay hidden by default");
        let everything = store.list(
            &ClipFilter {
                include_archived: true,
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(everything.total, 2);
    }

    #[test]
    fn saved_gifs_archive_is_created_once_and_never_listed() {
        let (store, _dir) = test_store();
        let archive = store.saved_gifs_archive().unwrap();
        assert_eq!(store.saved_gifs_archive().unwrap(), archive, "one archive");
        assert_eq!(
            store
                .conn
                .lock()
                .query_row("SELECT COUNT(*) FROM collections", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            1,
            "a second call must not add another collection"
        );

        // A restart finds the same row through the meta table.
        store.rebuild_index().unwrap();
        assert_eq!(store.state.read().saved_gifs, Some(archive));
        assert!(store.collections().unwrap().is_empty(), "never listed");
        assert_eq!(
            store
                .conn
                .lock()
                .query_row(
                    "SELECT archived FROM collections WHERE id = ?1",
                    params![archive],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1,
            "always an archive"
        );

        // The reserved name and the system archive are closed to the UI paths.
        assert!(store.create_collection("saved gifs", None).is_err());
        assert!(store.rename_collection(archive, "Mine").is_err());
        assert!(store.delete_collection(archive).is_err());
        assert!(store.set_collection_archived(archive, false).is_err());
    }

    #[test]
    fn saved_gifs_stay_out_of_the_history_even_with_archives_included() {
        let (store, _dir) = test_store();
        let saved = match store.insert_clip(unique_text_clip("gif shelf")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.set_saved_gif(saved, true).unwrap();
        store.insert_clip(unique_text_clip("normal clip")).unwrap();

        assert_eq!(all(&store).total, 1, "the shelf clip leaves the history");
        let everything = store.list(
            &ClipFilter {
                include_archived: true,
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(everything.total, 1, "it is not an archive the user browses");
        let archive = store.state.read().saved_gifs;
        let by_archive = store.list(
            &ClipFilter {
                collection_id: archive,
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(by_archive.total, 0);
        assert_eq!(store.stats().unwrap().archived, 1);
    }

    #[test]
    fn saved_gifs_survive_history_deletes_until_released() {
        let (store, _dir) = test_store();
        let id = match store.insert_clip(image_clip(2, 2, 7)).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let media = store.detail(id).unwrap().summary.image_file.clone();
        assert!(media.is_some(), "the image has stored media");

        store.set_saved_gif(id, true).unwrap();
        let archive = store.state.read().saved_gifs.unwrap();
        assert!(store.detail(id).unwrap().summary.collection_ids.contains(&archive));

        // Every delete path leaves it alone, media included.
        assert_eq!(store.delete_many(&[id]).unwrap(), 0);
        store.delete(id).unwrap();
        assert_eq!(store.clear(false).unwrap(), 0);
        assert!(store.detail(id).is_ok());
        let name = media.unwrap();
        assert!(store.media_dir.join(name).is_file(), "stored image survives");

        // Filing it into a user archive keeps the shelf link too.
        let vault = store.create_collection("Vault", None).unwrap();
        store.set_collection_archived(vault.id, true).unwrap();
        store.set_clip_archive(id, Some(vault.id)).unwrap();
        assert!(store.detail(id).unwrap().summary.collection_ids.contains(&archive));

        // Releasing it from the shelf lets the history delete it again.
        store.set_saved_gif(id, false).unwrap();
        assert!(!store.detail(id).unwrap().summary.collection_ids.contains(&archive));
        assert_eq!(store.delete_many(&[id]).unwrap(), 1);
        assert!(store.detail(id).is_err());
    }

    #[test]
    fn filters_narrow_by_app_before_and_color() {
        let (store, _dir) = test_store();
        let older = match store.insert_clip(unique_text_clip("#112233")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        store.insert_clip(unique_text_clip("later text")).unwrap();

        let by_app = store.list(
            &ClipFilter {
                app: Some("TEST.EXE".into()),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(by_app.total, 2, "the app match is case-insensitive");

        let cutoff = store.detail(older).unwrap().summary.created_at + 1;
        let by_before = store.list(
            &ClipFilter {
                before: Some(cutoff),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(by_before.total, 1);

        let by_color = store.list(
            &ClipFilter {
                color: Some("#112233".into()),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(by_color.total, 1);
        assert_eq!(by_color.items[0].id, older);

        // A single day is a half-open span, so the clip captured on it is found and
        // the boundary itself is excluded.
        let captured = store.detail(older).unwrap().summary.created_at;
        let on_day = store.list(
            &ClipFilter {
                day_start: Some(captured),
                day_end: Some(captured + 1),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(on_day.total, 1);
        assert_eq!(on_day.items[0].id, older);

        let earlier = store.list(
            &ClipFilter {
                day_start: Some(captured - 10),
                day_end: Some(captured),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert!(
            earlier.items.iter().all(|item| item.id != older),
            "the end of the span is exclusive"
        );
    }

    #[test]
    fn a_copied_image_file_is_previewed_and_listed_with_the_images() {
        let (store, dir) = test_store();
        let source = dir.path().join("holiday.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([10, 20, 30, 255]))
            .save(&source)
            .expect("write the picture being copied");
        let path = source.to_string_lossy().into_owned();

        let id = match store.insert_clip(files_clip(&[&path])).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };

        let files = store.list(
            &ClipFilter {
                kind: Some(ClipKind::Files),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(files.total, 1, "the copy stays in Files");

        let images = store.list(
            &ClipFilter {
                kind: Some(ClipKind::Image),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(images.total, 1, "and is listed with the images");
        assert_eq!(images.items[0].id, id);
        let thumb = images.items[0]
            .thumb_file
            .clone()
            .expect("a preview was generated from the file");
        assert!(store.media_dir().join(&thumb).is_file());
        assert_eq!(store.stats().unwrap().image_files, 1);
    }

    #[test]
    fn a_copied_file_that_is_not_a_picture_gets_no_preview() {
        let (store, _dir) = test_store();
        store
            .insert_clip(files_clip(&["C:\\definitely\\missing\\notes.txt"]))
            .unwrap();

        let images = store.list(
            &ClipFilter {
                kind: Some(ClipKind::Image),
                ..Default::default()
            },
            "",
            10,
            0,
        );
        assert_eq!(images.total, 0, "a text file is not an image");
        assert_eq!(store.stats().unwrap().image_files, 0);
    }

    #[test]
    fn fresh_databases_leave_the_setup_wizard_pending() {
        let store = Store::open_in_memory().unwrap();
        assert!(!store.settings().setup_complete);
    }

    #[test]
    fn existing_settings_mark_the_setup_wizard_complete() {
        let dir = tempfile::tempdir().unwrap();
        {
            let conn = Connection::open(dir.path().join("copypaste.db")).unwrap();
            conn.execute_batch(SCHEMA).unwrap();
            conn.execute(
                "INSERT INTO settings (key, value) VALUES ('autoPaste', 'true')",
                [],
            )
            .unwrap();
        }

        let store = Store::open(dir.path()).unwrap();
        assert!(
            store.settings().setup_complete,
            "an upgraded installation must not be shown the wizard"
        );
    }

    // ---- paste stack -------------------------------------------------------

    fn stack_of(store: &Store) -> Vec<String> {
        store
            .stack()
            .unwrap()
            .into_iter()
            .map(|entry| match (entry.clip, entry.text) {
                (Some(clip), _) => clip.preview,
                (_, Some(text)) => text,
                _ => String::new(),
            })
            .collect()
    }

    fn two_clips(store: &Store) -> (i64, i64) {
        let first = match store.insert_clip(unique_text_clip("first")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        let second = match store.insert_clip(unique_text_clip("second")).unwrap() {
            InsertOutcome::Inserted(id) => id,
            _ => unreachable!(),
        };
        (first, second)
    }

    #[test]
    fn the_stack_keeps_the_order_items_were_added_in() {
        let (store, _dir) = test_store();
        let (first, second) = two_clips(&store);
        assert_eq!(store.stack_push(&[second, first]).unwrap(), 2);
        assert_eq!(stack_of(&store), ["second", "first"]);

        // The same clip twice is two pastes, so both rows stay.
        store.stack_push(&[first]).unwrap();
        assert_eq!(stack_of(&store), ["second", "first", "first"]);

        let ids: Vec<i64> = store.stack().unwrap().into_iter().map(|e| e.id).collect();
        store.stack_remove(ids[1]).unwrap();
        assert_eq!(stack_of(&store), ["second", "first"]);
    }

    #[test]
    fn deleting_a_clip_takes_its_queued_row_with_it() {
        let (store, _dir) = test_store();
        let (first, second) = two_clips(&store);
        store.stack_push(&[first, second]).unwrap();
        store.delete(first).unwrap();
        assert_eq!(stack_of(&store), ["second"]);
    }

    #[test]
    fn a_split_line_outlives_the_clip_it_came_from() {
        let (store, _dir) = test_store();
        let (first, _) = two_clips(&store);
        store
            .stack_push_lines(&["one".to_string(), "two".to_string()])
            .unwrap();
        store.delete(first).unwrap();
        assert_eq!(stack_of(&store), ["one", "two"]);
    }

    #[test]
    fn the_stack_stops_at_its_cap() {
        let (store, _dir) = test_store();
        let lines: Vec<String> = (0..(STACK_LIMIT + 20)).map(|i| format!("line {i}")).collect();
        assert_eq!(store.stack_push_lines(&lines).unwrap(), STACK_LIMIT);
        assert_eq!(store.stack_len().unwrap(), STACK_LIMIT);
        // A later push has no room and must not silently drop the oldest items.
        assert_eq!(store.stack_push_lines(&["extra".to_string()]).unwrap(), 0);
        assert_eq!(store.stack_len().unwrap(), STACK_LIMIT);

        store.stack_clear().unwrap();
        assert_eq!(store.stack_len().unwrap(), 0);
    }

    #[test]
    fn a_collection_conversion_replaces_the_stack_in_view_order() {
        let (store, _dir) = test_store();
        let (first, second) = two_clips(&store);
        let collection = store.create_collection("Run order", None).unwrap();
        store.add_to_collection_many(&[first, second], collection.id).unwrap();
        store.stack_push_lines(&["stale".to_string()]).unwrap();

        let queued = store.stack_replace_from_collection(collection.id).unwrap();
        assert_eq!(queued, 2);
        let entries = store.stack().unwrap();
        let ids: Vec<i64> = entries
            .iter()
            .filter_map(|entry| entry.clip.as_ref().map(|clip| clip.id))
            .collect();
        assert_eq!(ids.len(), 2, "the stale literal line is gone");
        assert!(ids.contains(&first) && ids.contains(&second));
    }

    #[test]
    fn a_bullet_list_is_split_with_its_markers_removed() {
        let text = "- one\n- two\n* three\n+ four\n• five\n· six";
        assert_eq!(
            split_lines(text),
            ["one", "two", "three", "four", "five", "six"]
        );
    }

    #[test]
    fn ordered_and_task_list_markers_are_removed() {
        assert_eq!(
            split_lines("1. one\n2) two\n(3) three\n\na. four"),
            ["one", "two", "three", "four"]
        );
        assert_eq!(
            split_lines("- [ ] call back\n- [x] booked\n[X] shipped"),
            ["call back", "booked", "shipped"]
        );
    }

    /// The counts printed on the samples in `docs/demo.html`. They are the promise
    /// the page makes to whoever is testing by hand, so they are checked here too.
    #[test]
    fn the_demo_page_split_counts_are_right() {
        let cases: [(&str, usize); 6] = [
            (
                "- Draft the release notes\n* Check the updater signature\n\
                 + Tag the commit\n\u{2022} Attach the installer checksums\n\u{b7} Tell the users",
                5,
            ),
            (
                "1. Sign the installer\n2) Upload the latest.json\n\
                 (3) Bump the version everywhere\na. Reinstall from the release page",
                4,
            ),
            (
                "- [ ] Call the venue back\n- [x] Booked the caterer\n[X] Shipped the invitations",
                3,
            ),
            (
                "api.kept.app\nwww.kept.app\ndocs.kept.app\nstatus.kept.app",
                4,
            ),
            (
                "**Nothing else changes.**\n*Emphasis is not a bullet.*\nNote. This line is prose.",
                3,
            ),
            (
                "  - Indented under a heading\n\n- Second item, after a blank line\n",
                2,
            ),
        ];
        for (payload, expected) in cases {
            assert_eq!(
                split_lines(payload).len(),
                expected,
                "the demo page promises {expected} items for:\n{payload}"
            );
        }
    }

    #[test]
    fn plain_lines_are_one_item_per_newline() {
        assert_eq!(
            split_lines("first line\nsecond line\n\n  third line  "),
            ["first line", "second line", "third line"]
        );
    }

    #[test]
    fn emphasis_and_prose_survive_a_split() {
        // No space after the marker, so it is formatting rather than a bullet.
        assert_eq!(split_lines("**bold text**"), ["**bold text**"]);
        assert_eq!(split_lines("*emphasis*"), ["*emphasis*"]);
        // A word followed by a full stop is prose.
        assert_eq!(split_lines("Note. This is prose."), ["Note. This is prose."]);
        // Commas do not split anything.
        assert_eq!(split_lines("a, b, c"), ["a, b, c"]);
        // Whitespace-only input produces nothing at all.
        assert!(split_lines("   \n\t\n").is_empty());
    }
}
