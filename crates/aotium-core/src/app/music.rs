//! The music page: which installed version, discs or background music, and the
//! track list that follows from those two.
//!
//! Reading an index is a few hundred kilobytes of JSON and a directory check per
//! entry, so the scan runs inline when the cursor moves — the same budget the
//! main screen's directory sizes already spend. No worker, no effect.

use std::time::Duration;

use super::*;

pub use crate::music::{Kind as MusicKind, Library, Track};

/// What happens when a track ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayOrder {
    /// On to the next track, wrapping at the end of the list.
    #[default]
    Sequential,
    /// The same track again.
    One,
    /// A random other track.
    Shuffle,
}

impl PlayOrder {
    pub fn label(self) -> String {
        match self {
            PlayOrder::Sequential => t!("core_app_music_001").to_string(),
            PlayOrder::One => t!("core_app_music_002").to_string(),
            PlayOrder::Shuffle => t!("core_app_music_003").to_string(),
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            PlayOrder::Sequential => PlayOrder::One,
            PlayOrder::One => PlayOrder::Shuffle,
            PlayOrder::Shuffle => PlayOrder::Sequential,
        }
    }
}

/// Which list has the cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MusicFocus {
    Versions,
    Tracks,
}

/// The music page's own state.
#[derive(Debug, Clone)]
pub struct MusicUi {
    /// Directory names of the installed versions that can be read, in the same
    /// order as the main screen's list.
    pub versions: Vec<String>,
    /// Cursor in [`MusicUi::versions`].
    pub selected: usize,
    pub kind: MusicKind,
    /// The last successful scan, or `None` while the current pick has no list.
    pub library: Option<Library>,
    /// Why there is no list, when there is none.
    pub message: Option<String>,
    /// Cursor in the track list; playback starts from here.
    pub cursor: usize,
    pub focus: MusicFocus,
    /// Whether the transport is running. The truth is the audio worker's: this
    /// mirrors it so the button can draw without a round trip.
    pub playing: bool,
    /// How far into the current track the transport is.
    pub position: Duration,
    /// Length of the current track, read from the file's last Ogg page.
    pub duration: Option<Duration>,
    /// 0.0 – 1.0; what the volume slider moves.
    pub volume: f32,
    pub order: PlayOrder,
    /// Xorshift state for [`PlayOrder::Shuffle`]; advanced per pick so two
    /// shuffles in a row do not repeat.
    shuffle: u64,
}

impl Default for MusicUi {
    fn default() -> Self {
        MusicUi {
            versions: Vec::new(),
            selected: 0,
            kind: MusicKind::default(),
            library: None,
            message: None,
            cursor: 0,
            focus: MusicFocus::Versions,
            playing: false,
            position: Duration::ZERO,
            duration: None,
            volume: 0.7,
            order: PlayOrder::default(),
            shuffle: 0x9e37_79b9_7f4a_7c15,
        }
    }
}

impl MusicUi {
    /// The version under the cursor.
    pub fn selected_version(&self) -> Option<&str> {
        self.versions.get(self.selected).map(String::as_str)
    }

    /// How far into the current track the transport is, `0.0` – `1.0`.
    pub fn progress(&self) -> f32 {
        match self.duration {
            Some(duration) if !duration.is_zero() => {
                (self.position.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
            }
            _ => 0.0,
        }
    }

    /// The track under the cursor.
    pub fn selected_track(&self) -> Option<&Track> {
        self.library
            .as_ref()
            .and_then(|library| library.tracks.get(self.cursor))
    }
}

impl App {
    // ---- music ----

    /// Open the music page and list what the last used version ships.
    ///
    /// Every installed version with a readable profile is offered, including
    /// base-only ones: a profile that only exists as a loader's parent still
    /// names its own assets, and its music is the same music.
    pub fn open_music(&mut self) {
        let previous = self.state_version_selection();
        // Re-derive the version list: versions are installed and removed while
        // the page is closed, and the list is the one thing that must not go
        // stale. Everything else below is kept.
        self.pages.music.versions = self
            .library
            .all_versions
            .iter()
            .filter(|version| version.has_profile)
            .map(|version| version.dir.clone())
            .collect();
        self.pages.music.selected = previous
            .as_deref()
            .and_then(|dir| {
                self.pages
                    .music
                    .versions
                    .iter()
                    .position(|name| name == dir)
            })
            .unwrap_or_else(|| {
                self.pages
                    .music
                    .selected
                    .min(self.pages.music.versions.len().saturating_sub(1))
            });
        self.nav.screen = Screen::Music;

        let moved = previous.as_deref() != self.pages.music.selected_version();
        let never_loaded = self.pages.music.library.is_none() && self.pages.music.message.is_none();
        if moved || never_loaded {
            self.log(t!("core_app_music_004").to_string());
            self.reload_music();
        }
    }

    /// The version the page shows.
    fn state_version_selection(&self) -> Option<String> {
        self.pages.music.selected_version().map(str::to_string)
    }

    /// Rescan the selected version with the current kind. Called on every
    /// selection change: the list must always describe what is under the cursor.
    pub fn reload_music(&mut self) {
        self.pages.music.cursor = 0;
        self.pages.music.library = None;
        self.pages.music.message = None;
        // A different version or a different half of the soundtrack is a
        // different queue: nothing from the old one may keep playing.
        self.stop_transport();
        let Some(version) = self.pages.music.selected_version().map(str::to_string) else {
            let message = t!("core_app_music_005").to_string();
            self.feed.status = message.clone();
            self.pages.music.message = Some(message);
            return;
        };
        match crate::music::scan(&self.env.root, &version, self.pages.music.kind) {
            Ok(library) => {
                let missing = library.missing();
                self.feed.status = t!(
                    "core_app_music_013",
                    arg1 = version,
                    arg2 = library.kind.label(),
                    arg3 = library.tracks.len(),
                    arg4 = if missing > 0 {
                        t!("core_app_music_006", missing = missing).to_string()
                    } else {
                        String::new()
                    }
                )
                .to_string();
                self.pages.music.library = Some(library);
                self.load_track_duration();
            }
            Err(error) => {
                let message = error.to_string();
                self.feed.status = message.clone();
                self.pages.music.message = Some(message);
            }
        }
    }

    /// Switch between discs and background music, then rescan.
    pub fn set_music_kind(&mut self, kind: MusicKind) {
        if self.pages.music.kind == kind {
            return;
        }
        self.pages.music.kind = kind;
        self.reload_music();
    }

    /// Pick a version by index (a click, or a key that jumped).
    pub fn select_music_version(&mut self, index: usize) {
        if self.pages.music.versions.is_empty() {
            return;
        }
        let index = index.min(self.pages.music.versions.len() - 1);
        if index == self.pages.music.selected {
            return;
        }
        self.pages.music.selected = index;
        self.pages.music.focus = MusicFocus::Versions;
        self.reload_music();
    }

    /// Pick a track by index and put the transport at its start.
    ///
    /// Moving the cursor is picking a track: the list has no separate "current"
    /// marker, so whatever is under the cursor is what plays.
    pub fn select_music_track(&mut self, index: usize) {
        let Some(library) = &self.pages.music.library else {
            return;
        };
        if index >= library.tracks.len() {
            return;
        }
        let track = &library.tracks[index];
        self.pages.music.cursor = index;
        self.pages.music.position = Duration::ZERO;
        self.pages.music.duration = crate::music::duration(&track.path);
        self.feed.status =
            t!("core_app_music_007", arg1 = track.group, arg2 = track.title).to_string();
        // Picking a track while the transport runs restarts it at the new one.
        if self.pages.music.playing {
            self.play_current();
        }
    }

    /// Read the length of the track under the cursor, leaving the position be.
    fn load_track_duration(&mut self) {
        self.pages.music.position = Duration::ZERO;
        self.pages.music.duration = self
            .pages
            .music
            .selected_track()
            .and_then(|track| crate::music::duration(&track.path));
    }

    fn stop_transport(&mut self) {
        if self.pages.music.playing {
            self.request_ui(UiRequest::Audio(crate::audio::Command::Stop));
        }
        self.pages.music.playing = false;
        self.pages.music.position = Duration::ZERO;
        self.pages.music.duration = None;
    }

    /// Ask the worker to play the track under the cursor from its start.
    fn play_current(&mut self) {
        let Some(track) = self.pages.music.selected_track() else {
            return;
        };
        let command = crate::audio::Command::Play {
            path: track.path.clone(),
            start: self.pages.music.position,
        };
        let volume = self.pages.music.volume;
        self.request_ui(UiRequest::Audio(crate::audio::Command::Volume(volume)));
        self.request_ui(UiRequest::Audio(command));
        self.pages.music.playing = true;
    }

    /// The play/pause button.
    pub fn music_play_pause(&mut self) {
        if self.pages.music.selected_track().is_none() {
            self.feed.status = t!("core_app_music_008").to_string();
            return;
        }
        if self.pages.music.playing {
            self.pages.music.playing = false;
            self.request_ui(UiRequest::Audio(crate::audio::Command::Pause));
            self.feed.status = t!(
                "core_app_music_009",
                arg1 = self
                    .pages
                    .music
                    .selected_track()
                    .map_or("", |track| track.title.as_str())
            )
            .to_string();
            return;
        }
        // Pressing play at the end of a track starts it over rather than sitting
        // there with the bar full.
        if self
            .pages
            .music
            .duration
            .is_some_and(|duration| self.pages.music.position >= duration)
        {
            self.pages.music.position = Duration::ZERO;
        }
        self.play_current();
        self.feed.status = t!(
            "core_app_music_010",
            arg1 = self
                .pages
                .music
                .selected_track()
                .map_or("", |track| track.title.as_str())
        )
        .to_string();
    }

    /// Play the track under the cursor from the beginning.
    pub fn music_play_selected(&mut self) {
        let cursor = self.pages.music.cursor;
        self.select_music_track(cursor);
        // `select_music_track` restarts only when the transport already runs; the
        // button path wants it started either way.
        if !self.pages.music.playing {
            self.play_current();
        }
        self.feed.status = t!(
            "core_app_music_011",
            arg1 = self
                .pages
                .music
                .selected_track()
                .map_or("", |track| track.title.as_str())
        )
        .to_string();
    }

    /// Jump to a point of the current track, as a fraction of its length.
    pub fn music_seek(&mut self, fraction: f32) {
        let Some(duration) = self.pages.music.duration else {
            return;
        };
        let fraction = fraction.clamp(0.0, 1.0);
        self.pages.music.position = duration.mul_f32(fraction);
        if self.pages.music.playing {
            self.request_ui(UiRequest::Audio(crate::audio::Command::Seek(
                self.pages.music.position,
            )));
        }
    }

    pub fn music_set_volume(&mut self, volume: f32) {
        self.pages.music.volume = volume.clamp(0.0, 1.0);
        self.request_ui(UiRequest::Audio(crate::audio::Command::Volume(
            self.pages.music.volume,
        )));
    }

    /// The order button: 顺序 → 单曲 → 随机 → 顺序.
    pub fn music_toggle_order(&mut self) {
        self.pages.music.order = self.pages.music.order.toggled();
        self.feed.status =
            t!("core_app_music_012", arg1 = self.pages.music.order.label()).to_string();
    }

    /// Recompute which track follows the current one.
    fn next_index(&mut self) -> usize {
        let count = self
            .pages
            .music
            .library
            .as_ref()
            .map_or(0, |library| library.tracks.len());
        if count == 0 {
            return 0;
        }
        match self.pages.music.order {
            PlayOrder::One => self.pages.music.cursor,
            PlayOrder::Sequential => (self.pages.music.cursor + 1) % count,
            PlayOrder::Shuffle => {
                // Xorshift64: enough to avoid the same track twice, and it keeps
                // the core free of an RNG dependency.
                let mut state = self.pages.music.shuffle | 1;
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                self.pages.music.shuffle = state;
                // `% (count - 1)` then skip over the current track: never picks
                // what is already playing.
                let pick = (state % (count as u64 - 1).max(1)) as usize;
                if count == 1 {
                    self.pages.music.cursor
                } else if pick < self.pages.music.cursor {
                    pick
                } else {
                    pick + 1
                }
            }
        }
    }

    /// One report from the audio worker.
    ///
    /// Returns whether anything the UI draws has changed.
    pub fn handle_music_event(&mut self, event: crate::audio::Event) -> bool {
        match event {
            crate::audio::Event::Progress(position) => {
                // The device's clock is the transport: what it says is where the
                // bar and the time label go.
                if self.pages.music.playing && position != self.pages.music.position {
                    self.pages.music.position = position;
                    return true;
                }
                false
            }
            crate::audio::Event::Finished => {
                if !self.pages.music.playing {
                    return false;
                }
                // The queue decides what follows. The transport stays running, so
                // `select_music_track` restarts the worker on the next track.
                let index = self.next_index();
                self.select_music_track(index);
                true
            }
            crate::audio::Event::Failed(message) => {
                self.pages.music.playing = false;
                self.feed.status = message.clone();
                self.log(message);
                true
            }
            crate::audio::Event::DeviceWarning(message) => {
                // Playback continues: the stream reported a transient backend
                // error (ALSA's pulse plugin is the usual source). Record it once
                // and leave the transport alone.
                self.log(message);
                true
            }
        }
    }
}
