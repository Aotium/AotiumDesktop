//! The signed-in player's skin, drawn in the sidebar.
//!
//! The texture comes from Mojang's public profile endpoint, so only a real
//! (Microsoft) session has one: an offline identity has no profile to fetch and
//! the slot stays empty rather than showing a Steve nobody asked for.
//!
//! The PNG is cached under `data/缓存/皮肤/<uuid>.png` and the slot renders that
//! copy first, so the sidebar fills as soon as the frame that starts the work is
//! done, without waiting for the network. A refresh (startup, and every token
//! refresh before a launch) then replaces the picture only when the skin really
//! changed.
//!
//! Rendering runs on its own thread — eidolon builds a wgpu device for the
//! offscreen pass — and the result is a plain RGBA image that GPUI uploads like
//! any other picture.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

use eidolon::body::SkinType;
use eidolon::camera::Camera;
use eidolon::character::Character;
use eidolon::renderer::Renderer;
use futures::channel::mpsc::UnboundedSender;
use futures::StreamExt;
use gpui::RenderImage;

use super::*;

/// Twice the displayed size, so the model stays crisp on a scaled display.
const WIDTH: u32 = 320;
const HEIGHT: u32 = 560;
/// The default 60° view leaves the player small in frame; the inventory's
/// close-up is about this much magnification.
const ZOOM: f32 = 1.95;

/// What the sidebar's skin slot currently has.
#[derive(Default)]
pub(crate) struct SkinPreview {
    /// The account file the slot belongs to; `None` when nobody is signed in.
    account: Option<PathBuf>,
    /// The player's UUID, for asking Mojang about the skin.
    uuid: Option<String>,
    /// Where that skin's PNG is cached.
    cache: Option<PathBuf>,
    texture: Option<Arc<RenderImage>>,
    /// Hash of the PNG bytes behind `texture`: a refresh that brings the same
    /// skin back must not repaint the sidebar.
    fingerprint: Option<u64>,
    /// A worker is rendering or fetching for `account`.
    busy: bool,
    /// Account whose token was just refreshed; the next frame re-fetches.
    refresh: Option<PathBuf>,
}

impl SkinPreview {
    /// The picture to draw; `None` keeps the slot empty.
    pub(crate) fn texture(&self) -> Option<Arc<RenderImage>> {
        self.texture.clone()
    }

    /// Queue a texture refresh for the account whose token refresh just ended.
    pub(crate) fn note_session_refresh(&mut self, file: PathBuf) {
        self.refresh = Some(file);
    }

    /// One rendered frame, with the cache fingerprint of the bytes it came from.
    fn show(&mut self, image: Arc<RenderImage>, fingerprint: u64) -> bool {
        if self.fingerprint == Some(fingerprint) {
            return false;
        }
        self.fingerprint = Some(fingerprint);
        self.texture = Some(image);
        true
    }
}

enum SkinEvent {
    Rendered {
        image: Arc<RenderImage>,
        fingerprint: u64,
    },
    Failed(String),
}

/// The account file behind a signed-in identity; offline identities have none.
fn signed_in_file(account: &aotium_core::app::Account) -> Option<PathBuf> {
    match account {
        aotium_core::app::Account::SignedIn { file, .. } => Some(file.clone()),
        _ => None,
    }
}

impl Launcher {
    /// Make the sidebar's skin slot match the current account.
    ///
    /// Called from `render`: comparing paths is cheap, and work only starts once
    /// per account — from the cached PNG first, then from the network.
    pub(crate) fn ensure_skin_preview(&mut self, cx: &mut Context<Self>) {
        let Some(file) = signed_in_file(&self.state.account) else {
            self.skin_preview = SkinPreview::default();
            return;
        };

        if self.skin_preview.account.as_ref() != Some(&file) {
            let Ok(Some(uuid)) = accounts::player_uuid(&file) else {
                self.skin_preview = SkinPreview::default();
                return;
            };
            let cache = self.cache_dir.join("皮肤").join(format!("{uuid}.png"));
            self.skin_preview = SkinPreview {
                account: Some(file.clone()),
                uuid: Some(uuid),
                cache: Some(cache.clone()),
                ..SkinPreview::default()
            };
            self.skin_preview.busy = true;
            // Cache first: the picture is on screen before the profile request
            // even goes out. A missing cache just means the render waits for
            // the download.
            self.spawn_skin_work(file, cache, true, cx);
            return;
        }

        // A finished token refresh re-checks the texture, in case the player
        // changed their skin since the cache was written.
        if self.skin_preview.refresh.as_ref() == Some(&file) {
            self.skin_preview.refresh = None;
            if !self.skin_preview.busy {
                let Some(cache) = self.skin_preview.cache.clone() else {
                    return;
                };
                self.skin_preview.busy = true;
                self.spawn_skin_work(file, cache, false, cx);
            }
        }
    }

    /// Render `cache` (when asked) and then refresh it from Mojang, reporting
    /// every picture to the UI as it becomes available.
    fn spawn_skin_work(
        &mut self,
        file: PathBuf,
        cache: PathBuf,
        use_cache: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(uuid) = self.skin_preview.uuid.clone() else {
            self.skin_preview.busy = false;
            return;
        };
        let client = self.icon_client.clone();
        let (sender, mut receiver) = futures::channel::mpsc::unbounded();
        std::thread::spawn(move || {
            if use_cache {
                if let Ok(bytes) = std::fs::read(&cache) {
                    render_into(&sender, &bytes);
                }
            }
            match aotium_core::skin::fetch(&client, &uuid) {
                Ok(bytes) => {
                    if let Some(dir) = cache.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    let _ = std::fs::write(&cache, &bytes);
                    render_into(&sender, &bytes);
                }
                // The cached picture, if there was one, stays on screen.
                Err(error) => {
                    let _ = sender.unbounded_send(SkinEvent::Failed(error.to_string()));
                }
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.next().await {
                let _ = this.update(cx, |this, cx| {
                    if this.skin_preview.account.as_ref() != Some(&file) {
                        return;
                    }
                    match event {
                        SkinEvent::Rendered { image, fingerprint } => {
                            if this.skin_preview.show(image, fingerprint) {
                                cx.notify();
                            }
                        }
                        SkinEvent::Failed(error) => {
                            this.state.log(format!("皮肤预览：{error}"));
                            cx.notify();
                        }
                    }
                });
            }
            // The sender is dropped only when the worker is done, so this is the
            // one place that clears the flag instead of racing the next refresh.
            let _ = this.update(cx, |this, _| {
                if this.skin_preview.account.as_ref() == Some(&file) {
                    this.skin_preview.busy = false;
                }
            });
        })
        .detach();
    }
}

fn render_into(sender: &UnboundedSender<SkinEvent>, bytes: &[u8]) {
    match render(bytes) {
        Ok(image) => {
            let _ = sender.unbounded_send(SkinEvent::Rendered {
                image,
                fingerprint: fingerprint(bytes),
            });
        }
        Err(error) => {
            let _ = sender.unbounded_send(SkinEvent::Failed(error));
        }
    }
}

/// A cheap identity for "the same skin": two download results with equal hashes
/// are the same texture, so the sidebar keeps the picture it already has.
fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn render(bytes: &[u8]) -> Result<Arc<RenderImage>, String> {
    let renderer = Renderer::new().map_err(|error| format!("无法创建渲染器：{error}"))?;
    let body = renderer
        .load_body_from_memory(bytes, skin_type(bytes))
        .map_err(|error| format!("皮肤贴图无法识别：{error}"))?;
    let character = Character::from_body(body);
    let mut camera = Camera::new();
    camera.scale = ZOOM;
    let mut image = renderer
        .render(&character, &camera, WIDTH, HEIGHT)
        .map_err(|error| format!("渲染皮肤失败：{error}"))?;
    // GPUI's atlas is BGRA; eidolon reads back RGBA.
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    // One-frame animation: `RenderImage` takes the frames as a list.
    Ok(Arc::new(RenderImage::new(vec![image::Frame::new(image)])))
}

/// Classic or slim arms.
///
/// The slim arm is one pixel narrower, which leaves the outermost column of the
/// arm texture unused — the standard way to tell the two apart. Only modern
/// (square) skins have a slim variant; legacy 2:1 skins are always classic.
fn skin_type(bytes: &[u8]) -> SkinType {
    let slim = image::load_from_memory(bytes)
        .map(|image| image.to_rgba8())
        .map(|image| {
            let width = image.width();
            (width == image.height() && width >= 64).then(|| {
                let scale = width / 64;
                image.get_pixel(54 * scale, 20 * scale)[3] == 0
            })
        })
        .ok()
        .flatten()
        .unwrap_or(false);
    if slim {
        SkinType::Slim
    } else {
        SkinType::Classic
    }
}

#[cfg(test)]
mod tests {
    use super::{fingerprint, ZOOM};

    /// The default camera must frame the whole player inside the sidebar slot,
    /// with a margin at the top and the feet near the bottom.
    #[test]
    fn zoom_keeps_the_player_inside_the_frame() {
        let visible_height = 8.0 * (30.0_f32.to_radians()).tan() / ZOOM;
        // The player stands from y = 0 to y = 1.8, the camera looks at y = 1.
        assert!(visible_height > 2.1, "visible height {visible_height}");
        assert!(visible_height < 2.6, "visible height {visible_height}");
    }

    #[test]
    fn fingerprint_separates_different_textures() {
        assert_ne!(fingerprint(b"skin-a"), fingerprint(b"skin-b"));
        assert_eq!(fingerprint(b"skin-a"), fingerprint(b"skin-a"));
    }
}
