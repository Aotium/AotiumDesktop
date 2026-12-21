//! The glyph shadow, verified against the renderer the app actually links.
//!
//! Aotium draws every glyph with Minecraft's own shadow: a quarter-strength
//! copy of the glyph one font unit down and to the right, composited while the
//! glyph is rasterized. That lives in the vendored `gpui_renderer_wgpu`, which
//! is pinned through `[patch.crates-io]` and therefore is not a workspace
//! member — `cargo test -p` cannot reach its unit tests, so the assertion is
//! made here, through the same public text-system API the launcher uses.
//!
//! Without the patch the tiles below shrink to the bare glyph and the extra
//! columns come back empty, which is exactly the regression the gpui-kit
//! 0.13 -> 1.0 bump introduced.

use std::borrow::Cow;
use std::io::Read as _;
use std::sync::Arc;

use flate2::read::GzDecoder;
use gpui_kit::{font, px, Bounds, DevicePixels, PlatformTextSystem, RenderGlyphParams, Size};
use gpui_renderer_wgpu::CosmicTextSystem;

/// Aotium Pixel 8, drawn on an 8 px grid.
const PIXEL: &[u8] = include_bytes!("../../../assets/fonts/aotium-pixel8.ttf.gz");

/// Aotium Unifont, a 16 px bitmap grid.
const UNIFONT: &[u8] = include_bytes!("../../../assets/fonts/aotium-unifont.otf.gz");

type Fallible<T> = Result<T, Box<dyn std::error::Error>>;

fn face(gz: &[u8]) -> Vec<u8> {
    let mut raw = Vec::new();
    GzDecoder::new(gz)
        .read_to_end(&mut raw)
        .expect("the embedded faces are valid gzip");
    raw
}

fn text_system() -> Arc<CosmicTextSystem> {
    let system = Arc::new(CosmicTextSystem::new_without_system_fonts("Aotium Pixel 8"));
    system
        .add_fonts(vec![Cow::Owned(face(PIXEL)), Cow::Owned(face(UNIFONT))])
        .expect("the embedded faces load");
    system
}

fn params(
    system: &CosmicTextSystem,
    family: &str,
    character: char,
    size: f32,
) -> Fallible<RenderGlyphParams> {
    let font_id = system.font_id(&font(family))?;
    let glyph_id = system
        .glyph_for_char(font_id, character)
        .ok_or_else(|| format!("{family} has no glyph for {character:?}"))?;
    Ok(RenderGlyphParams {
        font_id,
        glyph_id,
        font_size: px(size),
        subpixel_variant: Default::default(),
        scale_factor: 1.0,
        is_emoji: false,
        subpixel_rendering: false,
        dilation: 0,
    })
}

fn raster(
    system: &CosmicTextSystem,
    params: &RenderGlyphParams,
) -> Fallible<(Size<DevicePixels>, Vec<u8>)> {
    let bounds: Bounds<DevicePixels> = system.glyph_raster_bounds(params)?;
    Ok(system.rasterize_glyph(params, bounds)?)
}

/// The tile of a glyph is its bare ink box plus the shadow: the pixel face
/// moves its copy a full unit (an eighth of the em), Unifont half a unit,
/// because its glyph is drawn at half the em.
#[test]
fn the_tile_grows_by_the_shadow() -> Fallible<()> {
    let system = text_system();
    assert_eq!(
        system.all_font_names(),
        ["Aotium Pixel 8", "Aotium Unifont"],
        "both embedded faces are installed"
    );

    // Measured with swash directly: 'A' is 10x14 in the pixel face at 16 px and
    // 8x16 / 16x32 in Unifont. The tiles below are those boxes grown by the
    // shadow, right and down, which is where Minecraft draws the copy.
    for (family, size, bare, shadow) in [
        ("Aotium Pixel 8", 16.0, (10, 14), 2),
        ("Aotium Unifont", 16.0, (8, 16), 1),
        ("Aotium Unifont", 32.0, (16, 32), 2),
    ] {
        let params = params(&system, family, 'A', size)?;
        let (tile, mask) = raster(&system, &params)?;
        assert_eq!(
            tile,
            Size {
                width: DevicePixels(bare.0 + shadow),
                height: DevicePixels(bare.1 + shadow),
            },
            "{family} {size}px: the tile is the ink box plus the shadow"
        );
        assert_eq!(
            mask.len(),
            (tile.width.0 * tile.height.0) as usize,
            "{family} {size}px: one alpha byte per pixel"
        );

        // The glyph is drawn opaque and its copy at a quarter strength, so the
        // tile carries both: full-strength ink and the dimmed copy of it. A
        // tile without the patch has the glyph's own levels only.
        let peak = mask.iter().copied().max().unwrap_or(0);
        assert!(peak > 0, "{family} {size}px: the glyph draws nothing");
        assert!(
            mask.contains(&(peak / 4)),
            "{family} {size}px: no quarter-strength copy in the tile"
        );
        assert!(
            mask.iter().any(|&alpha| alpha > peak / 4),
            "{family} {size}px: the glyph itself is missing from the tile"
        );
    }
    Ok(())
}

/// Subpixel rendering expands the same alpha mask to RGBA; the copy has to
/// survive that expansion, because that is the path the pixel face uses on
/// Windows.
#[test]
fn subpixel_tiles_keep_the_copy() -> Fallible<()> {
    let system = text_system();
    let mut params = params(&system, "Aotium Pixel 8", 'A', 16.0)?;
    params.subpixel_rendering = true;

    let (tile, pixels) = raster(&system, &params)?;
    assert_eq!(
        pixels.len(),
        (tile.width.0 * tile.height.0 * 4) as usize,
        "subpixel tiles are RGBA"
    );
    let width = tile.width.0 as usize;
    let last_column: Vec<u8> = (0..tile.height.0 as usize)
        .map(|y| pixels[(y * width + width - 1) * 4])
        .collect();
    assert!(
        last_column.iter().any(|&alpha| alpha != 0),
        "the shadow reaches the last column in the subpixel path too"
    );
    Ok(())
}

/// The copy sits one unit right and down from every ink pixel of the glyph,
/// and the unit is a fraction of the em — the same distance at every size, and
/// half of it for Unifont, whose glyph is drawn at half the em.
#[test]
fn the_copy_sits_one_unit_right_and_down() -> Fallible<()> {
    let system = text_system();

    for (family, size, expected) in [
        ("Aotium Pixel 8", 16.0f32, 2i32),
        ("Aotium Pixel 8", 24.0, 3),
        ("Aotium Unifont", 16.0, 1),
        ("Aotium Unifont", 32.0, 2),
    ] {
        let params = params(&system, family, 'A', size)?;
        let (tile, mask) = raster(&system, &params)?;
        let width = tile.width.0;
        let height = tile.height.0;
        let at = |x: i32, y: i32| mask[(y * width + x) as usize];

        // The glyph is drawn opaque and its copy at a quarter strength, so an
        // alpha above a quarter of the peak is ink, and below it is the copy.
        let peak = mask.iter().copied().max().unwrap_or(0);
        let ink = peak / 2;
        let mut copied = 0;
        for y in 0..height - expected {
            for x in 0..width - expected {
                if at(x, y) > ink {
                    assert!(
                        at(x + expected, y + expected) != 0,
                        "{family} {size}px: no copy {expected} px right and down of ({x}, {y})"
                    );
                    copied += 1;
                }
            }
        }
        assert!(
            copied > 0,
            "{family} {size}px: the glyph has no ink to copy"
        );

        // The distance is the em fraction the game uses, rounded to the
        // nearest device pixel — never the glyph's advance or its ink box.
        let fraction = if family.contains("Unifont") {
            0.5 / 8.0
        } else {
            1.0 / 8.0
        };
        assert_eq!(
            (size * fraction).round() as i32,
            expected,
            "{family} {size}px: the offset is a fraction of the em"
        );
    }
    Ok(())
}
