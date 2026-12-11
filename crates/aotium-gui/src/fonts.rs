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
use std::io::Read;

use flate2::read::GzDecoder;
use gpui_kit::App;

/// Aotium Pixel 8: Pixel Operator 8 with Minecraft's advances, gzipped so the
/// repository carries 7 KB instead of 22 KB.
const PIXEL_GZ: &[u8] = include_bytes!("../../../assets/fonts/aotium-pixel8.ttf.gz");

/// Aotium Unifont 16.0.04 with 16 px and 32 px bitmap strikes.
///
/// The OTF is gzipped in the repository so the executable carries 3.3 MB rather
/// than the 15 MB uncompressed outline+bitmap file.
const UNIFONT_GZ: &[u8] = include_bytes!("../../../assets/fonts/aotium-unifont.otf.gz");

/// Install the embedded faces before the first window renders.
pub(crate) fn install(cx: &App) {
    install_one(cx, PIXEL_GZ, "Aotium Pixel 8");
    install_one(cx, UNIFONT_GZ, "Aotium Unifont");
}

fn install_one(cx: &App, compressed: &[u8], name: &str) {
    // Reserve exactly the decompressed size: the face stays in one allocation
    // for the life of the process, so an over-estimate is a hole nothing else
    // can use, and an under-estimate copies the whole face once while growing.
    let mut data = Vec::with_capacity(uncompressed_len(compressed));
    GzDecoder::new(compressed)
        .read_to_end(&mut data)
        .unwrap_or_else(|error| panic!("embedded {name} must decompress: {error}"));
    cx.text_system()
        .add_fonts(vec![Cow::Owned(data)])
        .unwrap_or_else(|error| panic!("embedded {name} must load: {error}"));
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
}
