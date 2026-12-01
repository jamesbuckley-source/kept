//! The pictures that ship behind the two top rows, one per bundled palette.
//!
//! They are held in the binary rather than in a resources folder: they are a handful
//! of small JPEGs, and this way a dev run, an installed build and a portable copy all
//! have them with no packaging step to get right. Setup copies the ones the media
//! folder is missing, so the webview loads them over the `media` scheme it is already
//! allowed to use, and a picture that is somehow absent leaves the rows solid rather
//! than broken.

use std::path::Path;

/// A bundled picture and the palette it belongs to.
struct Backdrop {
    /// Id of the preset whose colours the picture is drawn from.
    preset: &'static str,
    /// The name it is stored under in the media folder.
    name: &'static str,
    bytes: &'static [u8],
}

const ALL: &[Backdrop] = &[
    Backdrop {
        preset: "dark",
        name: "backdrop-dark.jpg",
        bytes: include_bytes!("../assets/backdrops/dark.jpg"),
    },
    Backdrop {
        preset: "light",
        name: "backdrop-light.jpg",
        bytes: include_bytes!("../assets/backdrops/light.jpg"),
    },
    Backdrop {
        preset: "midnight",
        name: "backdrop-midnight.jpg",
        bytes: include_bytes!("../assets/backdrops/midnight.jpg"),
    },
    Backdrop {
        preset: "slate",
        name: "backdrop-slate.jpg",
        bytes: include_bytes!("../assets/backdrops/slate.jpg"),
    },
    Backdrop {
        preset: "sandstone",
        name: "backdrop-sandstone.jpg",
        bytes: include_bytes!("../assets/backdrops/sandstone.jpg"),
    },
    Backdrop {
        preset: "forest",
        name: "backdrop-forest.jpg",
        bytes: include_bytes!("../assets/backdrops/forest.jpg"),
    },
    Backdrop {
        preset: "mono",
        name: "backdrop-mono.jpg",
        bytes: include_bytes!("../assets/backdrops/mono.jpg"),
    },
    Backdrop {
        preset: "high-contrast",
        name: "backdrop-high-contrast.jpg",
        bytes: include_bytes!("../assets/backdrops/high-contrast.jpg"),
    },
];

/// The stored name of the picture belonging to `preset`, when it has one.
pub fn name(preset: &str) -> Option<&'static str> {
    ALL.iter()
        .find(|backdrop| backdrop.preset == preset)
        .map(|backdrop| backdrop.name)
}

/// Whether `name` is one of the pictures that ships in the binary.
///
/// Those are restored on every start, so a theme may point at one as it stands.
/// Any other picture is somebody's own copy, which a theme has to own outright.
pub fn is_bundled(name: &str) -> bool {
    ALL.iter().any(|backdrop| backdrop.name == name)
}

/// Writes every picture the media folder is missing, or holds in an older version.
///
/// Returns how many files were written, which is nothing on the usual start. A size
/// comparison is enough to spot a picture a later build replaced: these are fixed by
/// the code that ships them, never edited in place.
pub fn install(media_dir: &Path) -> std::io::Result<usize> {
    let mut written = 0;
    for backdrop in ALL {
        let path = media_dir.join(backdrop.name);
        let current = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
        if current == backdrop.bytes.len() as u64 {
            continue;
        }
        std::fs::write(&path, backdrop.bytes)?;
        written += 1;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "kept-backdrops-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn every_bundled_palette_names_a_picture_that_is_here() {
        assert_eq!(
            crate::themes::builtins().len(),
            ALL.len(),
            "a palette was added or removed without a picture"
        );
        for preset in crate::themes::builtins() {
            let expected = name(&preset.id)
                .unwrap_or_else(|| panic!("{} has no picture in the binary", preset.id));
            assert_eq!(preset.background_image.as_deref(), Some(expected));
            assert!(
                crate::media::is_safe_name(expected),
                "{expected} is not a name the media scheme would serve"
            );
        }
    }

    #[test]
    fn every_picture_decodes_at_the_size_the_two_rows_want() {
        for backdrop in ALL {
            let picture =
                image::load_from_memory(backdrop.bytes).expect("a readable JPEG for every palette");
            assert_eq!(
                (picture.width(), picture.height()),
                (1600, 400),
                "{} is not the size the backdrops are drawn at",
                backdrop.name
            );
        }
    }

    #[test]
    fn installing_fills_the_folder_once_and_again_after_a_change() {
        let dir = temp_dir();
        assert_eq!(install(&dir).unwrap(), ALL.len());
        assert_eq!(install(&dir).unwrap(), 0, "a second start writes nothing");

        let replaced = dir.join(ALL[0].name);
        std::fs::write(&replaced, b"an older picture").unwrap();
        assert_eq!(install(&dir).unwrap(), 1, "only the changed picture is rewritten");
        assert_eq!(
            std::fs::read(&replaced).unwrap().len(),
            ALL[0].bytes.len()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
