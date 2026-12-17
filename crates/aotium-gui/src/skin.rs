//! The signed-in player's skin, drawn in the sidebar.
//!
//! The texture comes from Mojang's public profile endpoint, so only a real
//! (Microsoft) session has one: an offline identity has no profile to fetch and
//! the slot stays empty rather than showing a Steve nobody asked for.
//!
//! The PNGs are cached under `data/cache/skins/<uuid>.png` (and `-披风.png` for the
//! cape), and the slot renders that copy first, so the sidebar fills as soon as
//! the frame that starts the work is done, without waiting for the network. A
//! refresh (startup, and every token refresh before a launch) then replaces the
//! picture only when the textures really changed.
//!
//! Rendering happens on one thread per account. It owns the wgpu renderer and
//! the built model, so dragging only costs a re-render of the same scene, and
//! the UI thread never blocks on the GPU.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use eidolon::back_equipment::{BackEquipment, BackEquipmentKind};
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
/// A slight three-quarter turn to the player's left (the viewer's right).
/// Straight on is the inventory's angle, but it hides a cape entirely behind
/// the body; this much still reads as "facing you" while the cape shows along
/// the player's far side.
const YAW: f32 = 145.0;
/// Degrees of turn per pixel dragged, the same feel as eidolon's own preview.
const DRAG_SENSITIVITY: f32 = 0.4;

/// Work for the render thread.
enum Job {
    /// New textures to build the model from.
    Load {
        skin: Vec<u8>,
        cape: Option<Vec<u8>>,
        fingerprint: u64,
    },
    /// Turn to this yaw (degrees) and render.
    Yaw(f32),
    /// The fetch thread is done, whether it produced textures or not.
    FetchDone,
    Failed(String),
}

enum SkinEvent {
    Rendered {
        image: Arc<RenderImage>,
        /// The yaw this frame was rendered at.
        yaw: f32,
    },
    FetchDone,
    Failed(String),
}

/// What the sidebar's skin slot currently has.
pub(crate) struct SkinPreview {
    /// The account file the slot belongs to; `None` when nobody is signed in.
    account: Option<PathBuf>,
    /// The player's UUID, for asking Mojang about the textures.
    uuid: Option<String>,
    /// Where that player's skin PNG is cached.
    cache: Option<PathBuf>,
    /// Where the cape PNG is cached; written only when the profile has a cape.
    cape_cache: Option<PathBuf>,
    texture: Option<Arc<RenderImage>>,
    /// Rotation on screen, in degrees. Only yaw: the camera never pitches.
    yaw: f32,
    /// The yaw the last frame arrived at, so a drag knows it is ahead.
    rendered_yaw: Option<f32>,
    /// Pointer x at the previous move while the left button is down.
    dragging: Option<f32>,
    /// Commands for the render thread. Dropping it ends the thread.
    jobs: Option<Sender<Job>>,
    /// A frame was requested and has not come back yet.
    awaiting_frame: bool,
    /// A cache read or network fetch is running.
    fetching: bool,
    /// Account whose token was just refreshed; the next frame re-fetches.
    refresh: Option<PathBuf>,
}

impl Default for SkinPreview {
    fn default() -> Self {
        Self {
            account: None,
            uuid: None,
            cache: None,
            cape_cache: None,
            texture: None,
            yaw: YAW,
            rendered_yaw: None,
            dragging: None,
            jobs: None,
            awaiting_frame: false,
            fetching: false,
            refresh: None,
        }
    }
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
    /// per account — from the cached PNGs first, then from the network.
    pub(crate) fn ensure_skin_preview(&mut self, cx: &mut Context<Self>) {
        // Two settings in 设置 -> 外观 can take the preview away: its own switch,
        // and the always-compact sidebar, whose 48px strip has no room for a
        // model. Either one drops the render thread (by dropping its sender) and
        // the picture instead of rendering frames nobody sees; turning it back
        // on starts from the cache again, so nothing is refetched. The hover
        // mode keeps the renderer, because expanding the sidebar shows the
        // model and it should be there instantly.
        if !self.state.config.settings.show_player_model
            || self.state.config.settings.sidebar_mode
                == aotium_core::settings::SidebarMode::Compact
        {
            if self.chrome.skin.jobs.is_some() || self.chrome.skin.texture.is_some() {
                self.chrome.skin = SkinPreview::default();
            }
            return;
        }
        let Some(file) = signed_in_file(&self.state.library.account) else {
            self.chrome.skin = SkinPreview::default();
            return;
        };

        if self.chrome.skin.account.as_ref() != Some(&file) {
            let Ok(Some(uuid)) = accounts::player_uuid(&file) else {
                self.chrome.skin = SkinPreview::default();
                return;
            };
            let dir = self.paths.cache.join("skins");
            let cache = dir.join(format!("{uuid}.png"));
            let cape_cache = dir.join(t!("gui_skin_001", uuid = uuid).to_string());

            // One render thread per account: it owns the renderer and the built
            // model, so later rotations are cheap and the UI never waits on the
            // GPU.
            let (jobs, job_rx) = mpsc::channel();
            let (events, event_rx) = futures::channel::mpsc::unbounded();
            std::thread::Builder::new()
                .name("aotium-skin".to_string())
                .spawn(move || render_worker(job_rx, events))
                .ok();

            self.chrome.skin = SkinPreview {
                account: Some(file.clone()),
                uuid: Some(uuid),
                cache: Some(cache),
                cape_cache: Some(cape_cache),
                jobs: Some(jobs),
                fetching: true,
                ..SkinPreview::default()
            };
            self.watch_skin_events(file, event_rx, cx);
            // Cache first: the picture is on screen before the profile request
            // even goes out. A missing cache just means the render waits for
            // the download.
            self.spawn_fetch(true);
            return;
        }

        // A finished token refresh re-checks the textures, in case the player
        // changed their skin or cape since the cache was written.
        if self.chrome.skin.refresh.as_ref() == Some(&file) {
            self.chrome.skin.refresh = None;
            if !self.chrome.skin.fetching {
                self.chrome.skin.fetching = true;
                self.spawn_fetch(false);
            }
        }
    }

    /// Apply render results and fetch completions for one account.
    fn watch_skin_events(
        &mut self,
        file: PathBuf,
        mut events: futures::channel::mpsc::UnboundedReceiver<SkinEvent>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let _ = this.update(cx, |this, cx| {
                    if this.chrome.skin.account.as_ref() != Some(&file) {
                        return;
                    }
                    match event {
                        SkinEvent::Rendered { image, yaw } => {
                            this.chrome.skin.awaiting_frame = false;
                            this.chrome.skin.rendered_yaw = Some(yaw);
                            this.chrome.skin.texture = Some(image);
                            // The pointer may have moved on while this frame was
                            // being drawn; follow it now.
                            this.request_skin_frame();
                            cx.notify();
                        }
                        SkinEvent::FetchDone => this.chrome.skin.fetching = false,
                        SkinEvent::Failed(error) => {
                            this.state
                                .log(t!("gui_skin_002", error = error).to_string());
                            cx.notify();
                        }
                    }
                });
            }
        })
        .detach();
    }

    /// Read the caches (when asked) and refresh them from Mojang.
    fn spawn_fetch(&mut self, use_cache: bool) {
        let Some(jobs) = self.chrome.skin.jobs.clone() else {
            self.chrome.skin.fetching = false;
            return;
        };
        let (Some(uuid), Some(cache), Some(cape_cache)) = (
            self.chrome.skin.uuid.clone(),
            self.chrome.skin.cache.clone(),
            self.chrome.skin.cape_cache.clone(),
        ) else {
            self.chrome.skin.fetching = false;
            return;
        };
        let client = self.shell.blocking_client.clone();
        std::thread::spawn(move || {
            fetch_worker(jobs, client, uuid, cache, cape_cache, use_cache);
        });
    }

    /// Arm a rotation: the press happened on the preview itself.
    pub(crate) fn begin_skin_drag(&mut self, x: f32) {
        if self.chrome.skin.texture.is_some() {
            self.chrome.skin.dragging = Some(x);
        }
    }

    /// Rotate the model by a horizontal drag, and only horizontally.
    ///
    /// The move arrives from the window root, so the pointer may leave the
    /// preview (or the sidebar) mid-drag and still turn the model. `pressed`
    /// comes from the event, so a release anywhere ends the drag even without a
    /// matching mouse-up.
    pub(crate) fn drag_skin(&mut self, x: f32, pressed: Option<MouseButton>) {
        if pressed != Some(MouseButton::Left) {
            self.chrome.skin.dragging = None;
            return;
        }
        let Some(last) = self.chrome.skin.dragging else {
            // Not a drag that started on the preview: leave the model alone.
            return;
        };
        self.chrome.skin.dragging = Some(x);
        let dx = x - last;
        if dx.abs() < 0.5 {
            return;
        }
        self.chrome.skin.yaw = turned(self.chrome.skin.yaw, dx);
        self.request_skin_frame();
    }

    /// Ask the render thread for the yaw the pointer has reached, unless a frame
    /// is already on its way. One frame in flight keeps a fast drag from queuing
    /// work the user never sees.
    fn request_skin_frame(&mut self) {
        let preview = &mut self.chrome.skin;
        if preview.awaiting_frame || preview.rendered_yaw == Some(preview.yaw) {
            return;
        }
        let Some(jobs) = preview.jobs.as_ref() else {
            return;
        };
        if jobs.send(Job::Yaw(preview.yaw)).is_ok() {
            preview.awaiting_frame = true;
        }
    }
}

/// Render thread: owns the renderer and the model, answers yaw requests.
fn render_worker(jobs: Receiver<Job>, events: UnboundedSender<SkinEvent>) {
    let mut renderer: Option<Renderer> = None;
    let mut character: Option<Character> = None;
    let mut loaded: Option<u64> = None;
    let mut yaw = YAW;

    while let Ok(job) = jobs.recv() {
        match job {
            Job::Load {
                skin,
                cape,
                fingerprint,
            } => {
                if loaded == Some(fingerprint) {
                    continue;
                }
                if renderer.is_none() {
                    match Renderer::new() {
                        Ok(created) => renderer = Some(created),
                        Err(error) => {
                            let _ = events.unbounded_send(SkinEvent::Failed(
                                t!("gui_skin_003", error = error).to_string(),
                            ));
                            continue;
                        }
                    }
                }
                let gpu = renderer.as_ref().expect("renderer was just created");
                match build_character(gpu, &skin, cape.as_deref()) {
                    Ok(built) => {
                        character = Some(built);
                        loaded = Some(fingerprint);
                    }
                    Err(error) => {
                        let _ = events.unbounded_send(SkinEvent::Failed(error));
                        continue;
                    }
                }
            }
            Job::Yaw(next) => yaw = next,
            Job::FetchDone => {
                let _ = events.unbounded_send(SkinEvent::FetchDone);
                continue;
            }
            Job::Failed(error) => {
                let _ = events.unbounded_send(SkinEvent::Failed(error));
                continue;
            }
        }

        let (Some(gpu), Some(character)) = (renderer.as_ref(), character.as_ref()) else {
            continue;
        };
        match render(gpu, character, yaw) {
            Ok(image) => {
                let _ = events.unbounded_send(SkinEvent::Rendered { image, yaw });
            }
            Err(error) => {
                let _ = events.unbounded_send(SkinEvent::Failed(error));
            }
        }
    }
}

/// Fetch thread: caches first (when asked), then Mojang.
fn fetch_worker(
    jobs: Sender<Job>,
    client: reqwest::blocking::Client,
    uuid: String,
    cache: PathBuf,
    cape_cache: PathBuf,
    use_cache: bool,
) {
    if use_cache {
        if let Ok(skin) = std::fs::read(&cache) {
            let cape = std::fs::read(&cape_cache).ok();
            send_load(&jobs, skin, cape);
        }
    }

    match aotium_core::skin::fetch(&client, &uuid) {
        Ok(textures) => {
            if let Some(dir) = cache.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&cache, &textures.skin);
            match &textures.cape {
                // A player who took the cape off must lose the cached one too,
                // or it would come back on the next start.
                Some(cape) => {
                    let _ = std::fs::write(&cape_cache, cape);
                }
                None => {
                    let _ = std::fs::remove_file(&cape_cache);
                }
            }
            send_load(&jobs, textures.skin, textures.cape);
        }
        // The cached picture, if there was one, stays on screen.
        Err(error) => {
            let _ = jobs.send(Job::Failed(error.to_string()));
        }
    }
    let _ = jobs.send(Job::FetchDone);
}

fn send_load(jobs: &Sender<Job>, skin: Vec<u8>, cape: Option<Vec<u8>>) {
    let fingerprint = fingerprint(&skin, cape.as_deref());
    let _ = jobs.send(Job::Load {
        skin,
        cape,
        fingerprint,
    });
}

/// The yaw after dragging `dx` pixels.
///
/// Dragging right turns the player to its right, like spinning it by the
/// shoulders: the camera moves the other way around. The result stays in
/// `0..360`, so a long drag can wrap any number of times without drifting.
fn turned(yaw: f32, dx: f32) -> f32 {
    (yaw - dx * DRAG_SENSITIVITY).rem_euclid(360.0)
}

/// A cheap identity for "the same outfit": two download results with equal
/// hashes are the same textures, so the model is not rebuilt (and the sidebar
/// not repainted) for nothing.
fn fingerprint(skin: &[u8], cape: Option<&[u8]>) -> u64 {
    let mut hasher = DefaultHasher::new();
    skin.hash(&mut hasher);
    cape.hash(&mut hasher);
    hasher.finish()
}

fn build_character(gpu: &Renderer, skin: &[u8], cape: Option<&[u8]>) -> Result<Character, String> {
    let body = gpu
        .load_body_from_memory(skin, skin_type(skin))
        .map_err(|error| t!("gui_skin_004", error = error).to_string())?;
    let mut character = Character::from_body(body);
    // The cape is a separate 64×32 atlas. A broken one must not cost the player
    // their body, so a cape that fails to load is simply left off.
    if let Some(cape) = cape {
        if let Ok(atlas) = gpu.load_back_equipment_atlas_from_memory(cape) {
            character.equip(BackEquipment::new(atlas, BackEquipmentKind::Cape));
        }
    }
    Ok(character)
}

fn render(gpu: &Renderer, character: &Character, yaw: f32) -> Result<Arc<RenderImage>, String> {
    let mut camera = Camera::new();
    camera.scale = ZOOM;
    camera.yaw = yaw;
    let mut image = gpu
        .render(character, &camera, WIDTH, HEIGHT)
        .map_err(|error| t!("gui_skin_005", error = error).to_string())?;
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
    use super::{fingerprint, turned, ZOOM};

    /// The default camera must frame the whole player inside the sidebar slot,
    /// with a margin at the top and the feet near the bottom.
    #[test]
    fn zoom_keeps_the_player_inside_the_frame() {
        let visible_height = 8.0 * (30.0_f32.to_radians()).tan() / ZOOM;
        // The player stands from y = 0 to y = 1.8, the camera looks at y = 1.
        assert!(visible_height > 2.1, "visible height {visible_height}");
        assert!(visible_height < 2.6, "visible height {visible_height}");
    }

    /// Dragging right must bring the back into view (yaw towards 0/360), and a
    /// long drag must wrap instead of running off to negative degrees.
    #[test]
    fn dragging_right_turns_the_player_right() {
        assert!(turned(145.0, 100.0) < 145.0);
        assert_eq!(turned(10.0, 50.0), 350.0);
        // Wrapping the other way too.
        assert_eq!(turned(350.0, -50.0), 10.0);
    }

    #[test]
    fn fingerprint_separates_different_textures() {
        assert_ne!(fingerprint(b"skin-a", None), fingerprint(b"skin-b", None));
        assert_eq!(fingerprint(b"skin-a", None), fingerprint(b"skin-a", None));
        // A different cape is a different outfit even with the same skin.
        assert_ne!(
            fingerprint(b"skin-a", None),
            fingerprint(b"skin-a", Some(b"cape"))
        );
    }
}
