//! The two typefaces Aotium ships, and the rules that pick between them.
//!
//! Both are compiled into the executable; the app never asks the system for a
//! UI or monospace family. The licenses and source notices live next to the
//! files in `assets/fonts`.
//!
//! Latin text uses the pixel face: its glyphs were built on an 8 px grid and
//! rewritten to Minecraft's metrics (advance = ink + 1), so it reads like the
//! game's own font at the sizes this UI uses. Everything the pixel face does
//! not cover — Chinese, symbols, the box drawing the log pane relies on —
//! falls through to Unifont, which is a strict superset of the ranges we need.

use std::borrow::Cow;
use std::io::{Read, Write};
use std::path::Path;

use flate2::read::GzDecoder;
use gpui_kit::App;

/// Aotium Pixel 8: Pixel Operator 8 with Minecraft's advances, gzipped so the
/// repository carries 7 KB instead of 22 KB.
const PIXEL_GZ: &[u8] = include_bytes!("../../../assets/fonts/aotium-pixel8.ttf.gz");

/// Aotium Unifont 16.0.04 with 16 px and 32 px bitmap strikes.
///
/// The OTF is gzipped in the repository so the executable carries 3.3 MB rather
/// than the 15 MB uncompressed outline+bitmap file. It is not kept in memory in
/// that form: see [`unifont`].
const UNIFONT_GZ: &[u8] = include_bytes!("../../../assets/fonts/aotium-unifont.otf.gz");

/// Identifies the expanded face on disk. Stamped by `build.rs` from the asset,
/// so a font update cannot be served from a previous expansion.
const UNIFONT_ID: &str = env!("AOTIUM_UNIFONT_ID");

/// The subdirectory of `data/cache` the expanded faces live in.
pub(crate) const CACHE_DIR: &str = "fonts";

/// Install the embedded faces before the first window renders.
///
/// `cache` is the launcher's download cache (`data/cache`).
pub(crate) fn install(cx: &App, cache: &Path) {
    // 22 KB: decompressing costs nothing, and the compressed form is smaller
    // than the expansion would be for a cache file of its own.
    install_face(cx, decompress(PIXEL_GZ, "Aotium Pixel 8"), "Aotium Pixel 8");
    // 14.2 MB: the text system keeps whatever it is handed for the life of the
    // process, so hand it a mapped file when possible — those pages are clean,
    // shared between instances, dropped under pressure, and only the ranges
    // the glyphs in use touch are ever read in.
    install_face(cx, unifont(cache), "Aotium Unifont");
}

fn install_face(cx: &App, data: Cow<'static, [u8]>, name: &str) {
    cx.text_system()
        .add_fonts(vec![data])
        .unwrap_or_else(|error| panic!("embedded {name} must load: {error}"));
}

/// The expanded Unifont: mapped from the cache when that works, decompressed
/// into memory when it does not (read-only installation, unwritable cache,
/// full disk). Either way the text system gets a `'static` slice it may keep
/// until the process exits.
fn unifont(cache: &Path) -> Cow<'static, [u8]> {
    let path = cache
        .join(CACHE_DIR)
        .join(format!("aotium-unifont-{UNIFONT_ID}.otf"));

    if let Some(mapped) = map(&path) {
        return Cow::Borrowed(mapped);
    }

    let expanded = match decompress(UNIFONT_GZ, "Aotium Unifont") {
        Cow::Owned(data) => data,
        Cow::Borrowed(_) => unreachable!("decompress always owns its output"),
    };
    // Best effort from here: the face is already in hand, so a cache that
    // cannot be written only costs the next start the same decompression.
    if write_cached(&path, &expanded).is_ok() {
        if let Some(mapped) = map(&path) {
            return Cow::Borrowed(mapped);
        }
    }
    Cow::Owned(expanded)
}

/// Map a cached face, or nothing when it is missing or does not look like the
/// expansion of the embedded asset. The length comes from the compressed
/// stream, so a half-written file is rejected before the text system parses it.
fn map(path: &Path) -> Option<&'static [u8]> {
    let expected = uncompressed_len(UNIFONT_GZ);
    if std::fs::metadata(path).ok()?.len() != expected as u64 {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    // SAFETY: the mapping is read-only. The file is only ever replaced by
    // `write_cached`, which renames a fresh file over the name, so this inode
    // (and therefore this mapping) stays valid. The face lives as long as the
    // process does, so the mapping is leaked on purpose.
    let mapped = unsafe { memmap2::Mmap::map(&file) }.ok()?;
    if mapped.len() != expected || &mapped[..4] != b"OTTO" {
        return None;
    }
    let leaked: &'static memmap2::Mmap = Box::leak(Box::new(mapped));
    Some(&leaked[..])
}

/// Write the expanded face and drop older expansions of it.
fn write_cached(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().expect("the cache path has a parent");
    std::fs::create_dir_all(dir)?;
    // Per-process temp name: a second launcher may be expanding the same face
    // at the same time, and clobbering a temp mid-write would publish a short
    // file. Renames are atomic, so the last complete writer wins.
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(data)?;
        // On disk before the name appears: a crash must not leave a name that
        // maps to a truncated face.
        file.sync_all()?;
        // Windows' rename refuses to replace an existing file. Reaching here
        // with one in place means it was rejected by `map`, so dropping it
        // costs nothing; elsewhere the rename stays atomic on its own.
        #[cfg(windows)]
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
        std::fs::rename(&temp, path)
    };
    if let Err(error) = write() {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    // Upgrades write a new name; the previous expansion is dead weight (14 MB
    // each). A failed sweep is not worth reporting.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let candidate = entry.path();
            if candidate == path {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("aotium-unifont-") && name.ends_with(".otf") {
                let _ = std::fs::remove_file(&candidate);
            }
        }
    }
    Ok(())
}

fn decompress(compressed: &[u8], name: &str) -> Cow<'static, [u8]> {
    // Reserve exactly the decompressed size: the face stays in one allocation
    // for the life of the process, so an over-estimate is a hole nothing else
    // can use, and an under-estimate copies the whole face once while growing.
    let mut data = Vec::with_capacity(uncompressed_len(compressed));
    GzDecoder::new(compressed)
        .read_to_end(&mut data)
        .unwrap_or_else(|error| panic!("embedded {name} must decompress: {error}"));
    Cow::Owned(data)
}

/// Size of the payload a gzip stream decompresses to.
///
/// The four bytes before the end of a gzip stream are `ISIZE`, the original
/// length modulo 2^32 — exact for both embedded faces. A stream truncated past
/// the point where they would be readable yields 0, which only costs the growth
/// copies this is here to avoid.
fn uncompressed_len(gz: &[u8]) -> usize {
    match gz.len().checked_sub(4) {
        Some(at) => u32::from_le_bytes([gz[at], gz[at + 1], gz[at + 2], gz[at + 3]]) as usize,
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expanded() -> Vec<u8> {
        let mut raw = Vec::new();
        GzDecoder::new(UNIFONT_GZ).read_to_end(&mut raw).unwrap();
        raw
    }

    /// The reservation is only worth having if it is exact: a mismatch either
    /// wastes address space (too big) or copies the face while growing (small).
    #[test]
    fn reserved_capacity_matches_decompressed_size() {
        for (name, gz) in [("pixel", PIXEL_GZ), ("unifont", UNIFONT_GZ)] {
            let mut data = Vec::new();
            GzDecoder::new(gz).read_to_end(&mut data).unwrap();
            assert_eq!(
                uncompressed_len(gz),
                data.len(),
                "{name}: ISIZE must equal the decompressed length"
            );
        }
    }

    /// The cache is only an optimisation: what comes back out of it must be
    /// byte-for-byte the asset, or the UI would render a different font.
    #[test]
    fn the_cache_round_trips_the_asset_verbatim() {
        let cache = tempfile::tempdir().unwrap();
        let face = unifont(cache.path());
        assert!(
            matches!(face, Cow::Borrowed(_)),
            "the first run maps the face"
        );
        assert_eq!(&face[..], &expanded()[..]);

        // Second run: no embedded bytes are touched, the cached face is mapped.
        let again = unifont(cache.path());
        assert_eq!(&again[..], &face[..]);
        let cached = std::fs::read_dir(cache.path().join(CACHE_DIR))
            .unwrap()
            .count();
        assert_eq!(cached, 1, "one expansion, and no temp file left behind");
    }

    /// A short file must never reach the text system: it would parse garbage.
    #[test]
    fn a_truncated_cache_file_is_ignored_and_replaced() {
        let cache = tempfile::tempdir().unwrap();
        let dir = cache.path().join(CACHE_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("aotium-unifont-{UNIFONT_ID}.otf"));
        std::fs::write(&path, b"OTTO").unwrap();

        assert!(map(&path).is_none(), "a short file is rejected");
        let face = unifont(cache.path());
        assert_eq!(&face[..], &expanded()[..]);
    }

    /// When the cache cannot be written, the face still loads from memory.
    #[test]
    fn an_unwritable_cache_falls_back_to_memory() {
        let cache = tempfile::tempdir().unwrap();
        // A file where the directory should be: creating `fonts/` must fail.
        std::fs::write(cache.path().join(CACHE_DIR), b"not a directory").unwrap();
        let face = unifont(cache.path());
        assert!(matches!(face, Cow::Owned(_)));
        assert_eq!(&face[..], &expanded()[..]);
    }
}
