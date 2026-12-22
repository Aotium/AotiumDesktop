//! The policy connection: every request is judged before being forwarded.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! This is the original's `PolicyConnection` judge family -- the 1200 lines of
//! default-deny rules that make the proxy a proxy and not a straight relay.
//! The relay hands it a framed request; it returns one of a small set of
//! verdicts, and the relay forwards whatever it is told to.  The reply and
//! event directions live in [`crate::reply`].

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::policy;
use crate::profile::Profile;
use crate::protocol;
use crate::relay::{ConnState, EventAction};
use crate::wire::Endian;

/// How long a selection grant lives without being used.
pub const SELECTION_GRANT_SECONDS: u64 = 60;

/// Clipboard / fullscreen gate setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Deny,
    Allow,
}

impl Gate {
    pub fn allows(&self) -> bool {
        matches!(self, Gate::Allow)
    }
}

/// A synthesized reply, built with `sequence` at substitution time rather than
/// judge time (the original passes a `lambda seq: ...` closure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// `error(seq, code, opcode, minor)` -- Xlib's default handler kills the
    /// process on an error, so this is a last resort.
    Error(u8),
    /// `reply(seq)` -- an empty, well-formed reply.
    Empty,
    /// `reply(seq, first=N)` -- empty with a non-zero first byte (AlreadyGrabbed
    /// statuses read it out of a blank shape).
    EmptyFirst(u8),
    /// `reply(seq, data, first=N)`.
    Data { data: Vec<u8>, first: u8 },
    /// QueryKeymap answered with no key down.
    EmptyKeymap,
    /// GetGeometry answered with a zero-sized rectangle.
    BlankGeometry,
    /// GetWindowAttributes answered with an InputOutput window on the root
    /// visual (a coherent blank, so Xlib does not dereference a NULL Visual*).
    BlankAttributes,
    /// GetCursorImage answered with a 1x1 transparent cursor.
    BlankCursor { named: bool },
}

/// A judge's decision, mirroring the original's `(verdict, reason)` tuple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Pass the request unchanged.
    Allow,
    /// Refuse and log; reply-bearing requests get an error, others a NoOperation.
    Block,
    /// Refuse silently (NoOperation, or a substituted reply where the caller
    /// provided one).
    Silent,
    /// The clipboard gate (handled by `forward`'s selection rewrite).
    Gate,
    /// QueryExtension answered "absent".
    HideExtension,
    /// Fullscreen spoof defence; `deny_body` is the neutralized form forwarded
    /// when refused, or None to send a NoOperation.
    Fullscreen { deny_body: Option<Vec<u8>> },
    /// Forward the request with a field removed (return the rewritten body).
    Rewrite(Vec<u8>),
    /// Forward and blank byte ranges of the reply (`(offset, len)`, len None =
    /// to the end).
    Scrub(Vec<(usize, Option<usize>)>),
    /// Forward and blank window fields of the reply only where foreign.
    ScrubForeign { offsets: Vec<usize>, stand_in: u32 },
    /// Forward and bound the pointer reply to the queried own-window's size.
    Pointer {
        size: Option<(u16, u16)>,
        layout: PointerLayout,
    },
    /// Forward and blank the LED words of every keyboard feedback.
    Feedback,
    /// Answer a foreign read with a synthesized reply.
    Answer(Answer),
}

/// Which reply layout a pointer query uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerLayout {
    Core,
    Xi,
}

/// The policy connection: per-connection state plus a shared [`Profile`].
pub struct PolicyConnection {
    pub(crate) enforce: bool,
    pub(crate) gate_mode: Gate,
    pub(crate) extension_opcodes: HashMap<u8, String>,
    pub(crate) denied_opcodes: HashSet<u8>,
    pub(crate) gated_selection_ids: HashSet<u32>,

    // per-connection reply/event bookkeeping, keyed by sequence.
    pub(crate) substitutions: HashMap<u16, Answer>,
    pub(crate) reply_scrubs: HashMap<u16, Vec<(usize, Option<usize>)>>,
    pub(crate) reply_foreign: HashMap<u16, (Vec<usize>, u32)>,
    pub(crate) reply_pointer: HashMap<u16, (Option<(u16, u16)>, PointerLayout)>,
    pub(crate) reply_leds: HashSet<u16>,
    pub(crate) listings: HashSet<u16>,
    pub(crate) query_denied: HashSet<u16>,
    pub(crate) gated: HashMap<(u32, u32), u32>,
    pub(crate) selection_requests: HashMap<(u32, u32), Instant>,
    pub(crate) selection_requestors: HashMap<u32, Instant>,
    /// Derived from the grabs below: true while this client holds a keyboard
    /// grab, which is the only thing that makes its keys "not ours".
    pub(crate) keyboard_grabbed: bool,
    /// The core keyboard grab this client holds: `(grab window, sequence)`.
    ///
    /// `GrabPointer` is deliberately absent from this model.  A pointer grab
    /// moves the pointer and its button events; it does not deliver another
    /// window's keystrokes, so it must never stand in for a keyboard grab.
    pub(crate) core_keyboard_grab: Option<(u32, u16)>,
    /// XInput device grabs, keyed by device id: `(grab window, sequence)`.
    pub(crate) xi_grabs: HashMap<u16, (u32, u16)>,
    /// `XIGrabDevice` requests whose reply decides whether the grab exists:
    /// sequence -> `(device id, grab window)`.
    pub(crate) pending_xi_grabs: HashMap<u16, (u16, u32)>,
    /// Whether the last key event was withheld for the focus rule; only the
    /// transition is logged, so a long key-press stream stays out of the log.
    pub(crate) keys_withheld: bool,
    pub(crate) identity: HashMap<String, String>,
    pub(crate) seen: HashSet<(String, bool)>,

    // screen geometry, read from the setup reply.
    pub(crate) root: u32,
    pub(crate) roots: HashSet<u32>,
    pub(crate) root_depth: u8,
    pub(crate) root_visual: u32,
    pub(crate) screen_width: u16,
    pub(crate) screen_height: u16,
    pub(crate) screen_size: HashMap<u32, (u16, u16)>,
}

impl PolicyConnection {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        enforce: bool,
        gate_mode: Gate,
        extension_opcodes: HashMap<u8, String>,
        denied_opcodes: HashSet<u8>,
        gated_selection_ids: HashSet<u32>,
    ) -> PolicyConnection {
        PolicyConnection {
            enforce,
            gate_mode,
            extension_opcodes,
            denied_opcodes,
            gated_selection_ids,
            substitutions: HashMap::new(),
            reply_scrubs: HashMap::new(),
            reply_foreign: HashMap::new(),
            reply_pointer: HashMap::new(),
            reply_leds: HashSet::new(),
            listings: HashSet::new(),
            query_denied: HashSet::new(),
            gated: HashMap::new(),
            selection_requests: HashMap::new(),
            selection_requestors: HashMap::new(),
            keyboard_grabbed: false,
            core_keyboard_grab: None,
            xi_grabs: HashMap::new(),
            pending_xi_grabs: HashMap::new(),
            keys_withheld: false,
            identity: HashMap::new(),
            seen: HashSet::new(),
            root: 0,
            roots: HashSet::new(),
            root_depth: 24,
            root_visual: 0,
            screen_width: 0,
            screen_height: 0,
            screen_size: HashMap::new(),
        }
    }

    /// Parse the screens out of the setup reply body (header stripped).  Called
    /// by the relay after the handshake, so the policy can rate fullscreen
    /// windows per screen and know the root windows.
    pub fn find_root(&mut self, endian: Endian, setup_body: &[u8]) {
        let vendor = endian.u16(setup_body, 16).unwrap_or(0) as usize;
        let screens = setup_body.get(20).copied().unwrap_or(0) as usize;
        let formats = setup_body.get(21).copied().unwrap_or(0) as usize;
        let mut offset = 32 + vendor + (4 - vendor % 4) % 4 + 8 * formats;

        if endian.u32(setup_body, offset).is_some() {
            self.root = endian.u32(setup_body, offset).unwrap_or(0);
            self.roots.insert(self.root);
        }

        for _ in 0..screens {
            if setup_body.len() < offset + 40 {
                break;
            }
            let root = endian.u32(setup_body, offset).unwrap_or(0);
            self.roots.insert(root);
            let width = endian.u16(setup_body, offset + 20).unwrap_or(0);
            let height = endian.u16(setup_body, offset + 22).unwrap_or(0);
            self.screen_size.insert(root, (width, height));
            if root == self.root {
                self.root_depth = setup_body.get(offset + 38).copied().unwrap_or(24);
                self.root_visual = endian.u32(setup_body, offset + 32).unwrap_or(0);
                self.screen_width = width;
                self.screen_height = height;
            }
            let depths = setup_body.get(offset + 39).copied().unwrap_or(0) as usize;
            offset += 40;
            for _ in 0..depths {
                if setup_body.len() < offset + 8 {
                    break;
                }
                let visuals = endian.u16(setup_body, offset + 2).unwrap_or(0) as usize;
                offset += 8 + 24 * visuals;
            }
        }
    }

    /// Read WM_CLASS and friends out of a ChangeProperty going past, so the
    /// log can name the application behind a connection.  The value is the
    /// client's own testimony -- cleaned on the way out, never matched on.
    pub(crate) fn note_identity(&mut self, state: &ConnState<'_>, body: &[u8]) {
        let endian = state.endian;
        if body.len() < 20 {
            return;
        }
        let atom = endian.u32(body, 4).unwrap_or(0);
        let name = state.profile.atom_name(atom);
        let Some(field) = name.as_deref().and_then(policy::identity_field) else {
            return;
        };
        let format_bits = body.get(12).copied().unwrap_or(0);
        if !matches!(format_bits, 8 | 16 | 32) {
            return;
        }
        let length = endian.u32(body, 16).unwrap_or(0) as usize * (format_bits as usize / 8);
        let raw = body.get(20..20 + length).unwrap_or(&[]);
        let value = if field == "pid" {
            if raw.len() >= 4 {
                endian.u32(raw, 0).unwrap_or(0).to_string()
            } else {
                return;
            }
        } else {
            raw.split(|&b| b == 0)
                .next()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default()
        };
        if value.is_empty() {
            return;
        }
        self.identity.insert(field.to_string(), value);
    }

    /// Change the sticky "the client holds a keyboard grab" flag, logging every
    /// transition.
    ///
    /// The per-operation sentinel only prints the first occurrence of an
    /// opcode, so a grab that is repeated after the first one, or an ungrab
    /// that never comes, leaves no trace in that log. The flag decides whether
    /// key events reach the client at all, so its transitions are logged in
    /// full: both the value and the request that caused it.
    pub(crate) fn set_keyboard_grabbed(&mut self, state: &ConnState<'_>, grabbed: bool, why: &str) {
        if self.keyboard_grabbed == grabbed {
            return;
        }
        self.keyboard_grabbed = grabbed;
        eprintln!(
            "keyboard grab: {} — {} [{}]",
            if grabbed { "HELD" } else { "released" },
            why,
            self.peer_description(state)
        );
    }

    /// Log every grab-family request, including repeats the sentinel skips.
    pub(crate) fn log_grab_request(&self, state: &ConnState<'_>, what: &str, allowed: bool) {
        eprintln!(
            "grab request: {what:<28} {} [{}] keyboard_grabbed={}",
            if allowed { "allowed" } else { "refused" },
            self.peer_description(state),
            self.keyboard_grabbed
        );
    }

    /// Recompute the derived flag after a grab was taken, released, or failed.
    fn refresh_keyboard_grabbed(&mut self, state: &ConnState<'_>, why: &str) {
        let held = self.core_keyboard_grab.is_some() || !self.xi_grabs.is_empty();
        self.set_keyboard_grabbed(state, held, why);
    }

    /// Follow one grab-family request into the model.
    ///
    /// `allowed` says whether the request actually reaches the server: a grab
    /// the policy answers itself (a foreign grab window) never happens, so it
    /// must not change the state either.
    ///
    /// Core `GrabKeyboard` has no reply, so its success is only known by the
    /// absence of an error; [`Self::discard_sequence`] undoes it when the
    /// server refuses.  XInput grabs are reply-bearing: they are held as
    /// pending until the reply's status says whether they took effect.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn track_grab(
        &mut self,
        state: &ConnState<'_>,
        sequence: u16,
        opcode: u8,
        minor: u8,
        xinput: bool,
        body: &[u8],
        allowed: bool,
    ) {
        let endian = state.endian;
        if opcode < 128 {
            match opcode {
                26 => self.log_grab_request(state, "core:GrabPointer", allowed),
                27 => self.log_grab_request(state, "core:UngrabPointer", allowed),
                31 => {
                    self.log_grab_request(state, "core:GrabKeyboard", allowed);
                    if allowed {
                        let window = self.word(endian, body, 0);
                        self.core_keyboard_grab = Some((window, sequence));
                        self.refresh_keyboard_grabbed(state, "core:GrabKeyboard");
                    }
                }
                32 => {
                    self.log_grab_request(state, "core:UngrabKeyboard", allowed);
                    if allowed {
                        self.core_keyboard_grab = None;
                        self.refresh_keyboard_grabbed(state, "core:UngrabKeyboard");
                    }
                }
                4 if allowed => {
                    // DestroyWindow releases every grab whose grab window it
                    // is, server-side; the model has to agree.
                    let window = self.word(endian, body, 0);
                    if self.core_keyboard_grab.is_some_and(|(gw, _)| gw == window) {
                        self.core_keyboard_grab = None;
                        self.refresh_keyboard_grabbed(state, "the grab window was destroyed");
                    }
                    self.xi_grabs.retain(|_, (gw, _)| *gw != window);
                    self.refresh_keyboard_grabbed(state, "the grab window was destroyed");
                }
                _ => {}
            }
            return;
        }
        // Minor numbers are per extension: XKEYBOARD's 13/14 are not XInput
        // grabs. Only the XInput extension is interpreted here.
        if !xinput {
            return;
        }
        match minor {
            // XInput 1: GrabDevice / UngrabDevice. The grab carries a reply, so
            // it is confirmed like the XI2 form; the id field is one byte.
            13 => {
                self.log_grab_request(state, "XInput:XIGrabDevice", allowed);
                if allowed {
                    let window = self.word(endian, body, 0);
                    let device = body.get(13).copied().unwrap_or(0) as u16;
                    self.pending_xi_grabs.insert(sequence, (device, window));
                }
            }
            14 => {
                self.log_grab_request(state, "XInput:XIUngrabDevice", allowed);
                if allowed {
                    let device = body.get(4).copied().unwrap_or(0) as u16;
                    if self.xi_grabs.remove(&device).is_some() {
                        self.refresh_keyboard_grabbed(state, "XInput:XIUngrabDevice");
                    }
                }
            }
            // XInput 2: XIGrabDevice(51) / XIUngrabDevice(52) / passive forms.
            51 => {
                self.log_grab_request(state, "XInput:XIGrabDevice", allowed);
                if allowed {
                    let window = self.word(endian, body, 0);
                    let device = endian.u16(body, 12).unwrap_or(0);
                    self.pending_xi_grabs.insert(sequence, (device, window));
                }
            }
            52 => {
                self.log_grab_request(state, "XInput:XIUngrabDevice", allowed);
                if allowed {
                    let device = endian.u16(body, 4).unwrap_or(0);
                    if self.xi_grabs.remove(&device).is_some() {
                        self.refresh_keyboard_grabbed(state, "XInput:XIUngrabDevice");
                    }
                }
            }
            // Passive grabs only fire on a matching press while the window is
            // focused; they are not a held grab and change nothing here.
            54 => self.log_grab_request(state, "XInput:XIPassiveGrabDevice", allowed),
            55 => self.log_grab_request(state, "XInput:XIPassiveUngrabDevice", allowed),
            _ => {}
        }
    }

    /// Apply an `XIGrabDevice` reply's status to the model.
    ///
    /// `status` is the reply's first data byte: 0 = Success, 1 = AlreadyGrabbed,
    /// 2 = InvalidTime, 3 = NotViewable, 4 = Frozen.
    pub(crate) fn note_grab_reply(
        &mut self,
        state: &ConnState<'_>,
        device: u16,
        window: u32,
        sequence: u16,
        status: u8,
    ) {
        if status == 0 {
            self.xi_grabs.insert(device, (window, sequence));
            self.refresh_keyboard_grabbed(state, "an XInput device grab succeeded");
        } else {
            eprintln!(
                "grab request: XInput:XIGrabDevice        refused by the server (status {status}) [{}]",
                self.peer_description(state)
            );
        }
    }

    /// Undo a grab whose request the server answered with an error.
    pub(crate) fn forget_grab(&mut self, state: &ConnState<'_>, sequence: u16) {
        let mut changed = false;
        if self.core_keyboard_grab.is_some_and(|(_, s)| s == sequence) {
            self.core_keyboard_grab = None;
            changed = true;
        }
        if self.xi_grabs.values().any(|(_, s)| *s == sequence) {
            self.xi_grabs.retain(|_, (_, s)| *s != sequence);
            changed = true;
        }
        changed |= self.pending_xi_grabs.remove(&sequence).is_some();
        if changed {
            self.refresh_keyboard_grabbed(state, "the grab request failed");
        }
    }

    fn peer_description(&self, state: &ConnState<'_>) -> String {
        match state.peer_pid {
            Some(pid) => format!(
                "{}, local pid {pid}, uid {}",
                self.describe(),
                state.peer_uid.unwrap_or(0)
            ),
            None => format!("{}, remote client", self.describe()),
        }
    }

    /// Log when key events start being withheld or stop being withheld for the
    /// focus rule. Called from both event paths; only a change is printed.
    pub(crate) fn note_keys(&mut self, state: &ConnState<'_>, withheld: bool, what: &str) {
        if self.keys_withheld == withheld {
            return;
        }
        self.keys_withheld = withheld;
        let detail = if withheld {
            format!(
                "withheld ({what}; keyboard_grabbed={})",
                self.keyboard_grabbed
            )
        } else {
            format!("delivered again ({what})")
        };
        eprintln!("key events {detail} [{}]", self.peer_description(state));
    }

    /// Log an operation the first time this connection meets it.
    pub(crate) fn sentinel(
        &mut self,
        state: &ConnState<'_>,
        opcode: u8,
        minor: u8,
        passed: bool,
        reason: &str,
    ) {
        let key = if opcode < 128 {
            format!("core:{}", protocol::core_name(opcode).unwrap_or("?"))
        } else {
            let name = state
                .profile
                .extension_name(opcode)
                .unwrap_or_else(|| format!("ext{opcode}"));
            format!("{name}:{minor}")
        };
        if !self.seen.insert((key.clone(), passed)) {
            return;
        }
        let ident = self.describe();
        let peer = match state.peer_pid {
            Some(pid) => format!("local pid {pid}, uid {}", state.peer_uid.unwrap_or(0)),
            None => "remote client".to_string(),
        };
        eprintln!(
            "new operation: {key:<40} {:<8} {ident} [{peer}] {}",
            if passed { "allowed" } else { "blocked" },
            reason
        );
    }

    fn describe(&self) -> String {
        if let (Some(class), Some(pid)) = (self.identity.get("class"), self.identity.get("pid")) {
            return format!(
                "{class} (pid {pid} on {})",
                self.identity.get("host").map(|h| h.as_str()).unwrap_or("?")
            );
        }
        for field in ["class", "name", "pid"] {
            if let Some(v) = self.identity.get(field) {
                return v.clone();
            }
        }
        "unidentified client".to_string()
    }

    // -- resource classification ------------------------------------------

    /// `is_foreign()`, except that a root window is nobody's *and* everybody's.
    pub fn is_foreign_window(&self, state: &ConnState<'_>, window: u32) -> bool {
        !self.roots.contains(&window) && state.is_foreign(window)
    }

    /// `is_foreign()`, but a root counts as foreign too.  The right answer for
    /// a request that *reads* the drawable: `XvGetStill(root)` is a full-screen
    /// capture.
    pub fn is_outside(&self, state: &ConnState<'_>, drawable: u32) -> bool {
        state.is_foreign(drawable) || self.roots.contains(&drawable)
    }

    /// Byte offset of `bit`'s value in a value-list at `base`: values appear
    /// in ascending bit order, 4 bytes each, only for the bits that are set.
    fn value_offset(base: usize, mask: u32, bit: u32) -> usize {
        let set_below = (mask & (bit - 1)).count_ones() as usize;
        base + 4 * set_below
    }

    fn word(&self, endian: Endian, body: &[u8], off: usize) -> u32 {
        endian.u32(body, off).unwrap_or(0)
    }

    fn atom_name(&self, profile: &Profile, atom: u32) -> Option<String> {
        profile.atom_name(atom)
    }

    fn is_gated_selection(&self, profile: &Profile, atom: u32) -> bool {
        self.gated_selection_ids.contains(&atom)
            || self
                .atom_name(profile, atom)
                .map(|n| policy::GATED_SELECTIONS.contains(&n.as_str()))
                .unwrap_or(false)
    }

    // -- the judge ---------------------------------------------------------

    #[allow(clippy::too_many_lines)]
    pub fn judge(&mut self, state: &ConnState<'_>, opcode: u8, minor: u8, body: &[u8]) -> Verdict {
        let endian = state.endian;
        let profile = state.profile;

        // Extensions.
        if opcode >= 128 {
            if self.denied_opcodes.contains(&opcode) {
                // Answered rather than dropped: BadRequest is the truthful
                // answer, exactly what a server with no such extension sends.
                return Verdict::Answer(Answer::Error(policy::BAD_REQUEST));
            }
            let name = self
                .extension_opcodes
                .get(&opcode)
                .cloned()
                .or_else(|| profile.extension_name(opcode));
            let Some(name) = name else {
                return Verdict::Block;
            };
            if name == "GLX" {
                // Pass-through: rendering lives on it, and none of it can
                // capture a foreign window by itself.
                return Verdict::Allow;
            }
            return match name.as_str() {
                "DRI3" => self.judge_dri3(state, minor, body),
                "Present" => self.judge_present(state, minor, body),
                "XVideo" => self.judge_xvideo(state, minor, body),
                "RENDER" => self.judge_render(state, minor, body),
                "XFIXES" => self.judge_xfixes(state, minor, body, profile),
                "XInputExtension" => self.judge_xinput(state, minor, body),
                "SHAPE" => self.judge_shape(state, minor, body),
                "XKEYBOARD" => self.judge_xkb(state, minor, body),
                "RANDR" => self.judge_randr(minor),
                "SYNC" => self.judge_sync(state, minor, body),
                "DOUBLE-BUFFER" => self.judge_dbe(state, minor, body),
                "XC-MISC" => {
                    self.judge_minor_allowlist(minor, policy::xcmisc_allowed(), false, "XC-MISC")
                }
                "XINERAMA" => {
                    self.judge_minor_allowlist(minor, policy::xinerama_allowed(), false, "XINERAMA")
                }
                "Generic Event Extension" => self.judge_minor_allowlist(
                    minor,
                    policy::generic_event_allowed(),
                    false,
                    "Generic Event Extension",
                ),
                "BIG-REQUESTS" => self.judge_minor_allowlist(
                    minor,
                    policy::big_requests_allowed(),
                    false,
                    "BIG-REQUESTS",
                ),
                "MIT-SHM" => self.judge_mit_shm(minor),
                _ => Verdict::Block,
            };
        }

        // The rest is core protocol.
        if opcode == 98 {
            // QueryExtension
            let len = endian.u16(body, 0).unwrap_or(0) as usize;
            let name = body
                .get(4..4 + len)
                .map(|b| String::from_utf8_lossy(b).into_owned());
            let Some(name) = name else {
                return Verdict::Block;
            };
            if policy::KNOWN_DENIED_EXTENSIONS.contains(&name.as_str()) {
                // Advertised-only extensions answer QueryExtension truthfully
                // so a client can size its WSI; every request in them is still
                // judged below. The rest stay hidden.
                if policy::ADVERTISED_ONLY_EXTENSIONS.contains(&name.as_str()) {
                    return Verdict::Allow;
                }
                return Verdict::HideExtension;
            }
            if !policy::extension_allowed(&name) {
                return Verdict::HideExtension;
            }
            return Verdict::Allow;
        }

        if opcode == 24 {
            // ConvertSelection
            if body.len() >= 4 && state.is_foreign(self.word(endian, body, 0)) {
                return Verdict::Silent;
            }
            if body.len() >= 8 && self.is_gated_selection(profile, self.word(endian, body, 4)) {
                if self.enforce && self.gate_mode.allows() {
                    return Verdict::Allow;
                }
                return Verdict::Gate;
            }
            return Verdict::Allow;
        }

        // Requests that only pick a screen by naming a reference.
        let screen_ref = policy::screen_reference_fields(opcode);
        if !screen_ref.is_empty() {
            if self.names_foreign_window(state, screen_ref, body) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }
        let screen_reply = policy::screen_reference_reply_fields(opcode);
        if !screen_reply.is_empty() {
            if self.names_foreign_window(state, screen_reply, body) {
                return Verdict::Answer(Answer::Empty);
            }
            return Verdict::Allow;
        }

        let cursor_src = policy::cursor_source_fields(opcode);
        if !cursor_src.is_empty() {
            if self.names_foreign(state, cursor_src, body) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }

        if opcode == 14 {
            // GetGeometry
            if body.len() >= 4 && self.is_foreign_window(state, self.word(endian, body, 0)) {
                return Verdict::Answer(Answer::BlankGeometry);
            }
            return Verdict::Allow;
        }

        if opcode == 3 {
            // GetWindowAttributes
            if body.len() >= 4 && self.is_foreign_window(state, self.word(endian, body, 0)) {
                return Verdict::Answer(Answer::BlankAttributes);
            }
            return Verdict::Allow;
        }

        if opcode == 40 && body.len() >= 8 {
            // TranslateCoordinates
            if self.is_foreign_window(state, self.word(endian, body, 0))
                || self.is_foreign_window(state, self.word(endian, body, 4))
            {
                return Verdict::Answer(Answer::EmptyFirst(1));
            }
            return Verdict::Allow;
        }

        if opcode == 1 && body.len() >= 8 {
            // CreateWindow: a window created inside a foreign window is clipped
            // to it, collects input across it -- the reparent attack without
            // reparenting anything.
            if self.is_foreign_window(state, self.word(endian, body, 4)) {
                return Verdict::Silent;
            }
            if let Some(fs) = self.judge_fullscreen(state, profile, 1, body) {
                return fs;
            }
            return Verdict::Allow;
        }

        let foreign_res = policy::foreign_resource_fields(opcode);
        if !foreign_res.is_empty() {
            if self.names_foreign(state, foreign_res, body) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }

        if opcode == 51 {
            // SetFontPath: server-global.
            return Verdict::Silent;
        }

        if policy::window_write(opcode) {
            if body.len() >= 4 && state.is_foreign(self.word(endian, body, 0)) {
                return Verdict::Silent;
            }
            if opcode == 12 && self.configures_foreign_sibling(state, body) {
                return Verdict::Silent;
            }
            if opcode == 12 {
                if let Some(fs) = self.judge_fullscreen(state, profile, 12, body) {
                    return fs;
                }
            }
            let window = self.word(endian, body, 0);
            match opcode {
                8 | 9 => {
                    profile.note_mapped(window, true, opcode == 9);
                    if let Verdict::Fullscreen { deny_body } =
                        self.covered_in_pieces(state, profile)
                    {
                        return Verdict::Fullscreen { deny_body };
                    }
                }
                10 | 11 => profile.note_mapped(window, false, opcode == 11),
                4 | 5 => profile.forget_window(window, opcode == 5),
                7 if body.len() >= 8 => {
                    profile.reparent_window(window, self.word(endian, body, 4));
                }
                _ => {}
            }
            return Verdict::Allow;
        }

        if opcode == 22 {
            // SetSelectionOwner
            if body.len() >= 8
                && self.word(endian, body, 0) != 0
                && self.is_gated_selection(profile, self.word(endian, body, 4))
            {
                if self.enforce && self.gate_mode.allows() {
                    return Verdict::Allow;
                }
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }

        if opcode == 20 {
            // GetProperty
            if body.len() >= 8 {
                let window = self.word(endian, body, 0);
                let atom = self.word(endian, body, 4);
                let allow = self
                    .atom_name(profile, atom)
                    .map(|n| policy::foreign_property_allowed(&n))
                    .unwrap_or(false);
                if state.is_foreign(window) && !allow {
                    return Verdict::Answer(Answer::Empty);
                }
            }
            return Verdict::Allow;
        }

        if opcode == 21 {
            // ListProperties
            if body.len() >= 4 && state.is_foreign(self.word(endian, body, 0)) {
                return Verdict::Answer(Answer::Empty);
            }
            return Verdict::Allow;
        }

        if opcode == 43 {
            // GetInputFocus: blank only the foreign focus window.
            return Verdict::ScrubForeign {
                offsets: vec![8],
                stand_in: 0,
            };
        }

        if opcode == 15 {
            // QueryTree
            if body.len() >= 4 && state.is_foreign(self.word(endian, body, 0)) {
                return Verdict::Answer(Answer::Empty);
            }
            return Verdict::Allow;
        }

        if opcode == 73 {
            // GetImage
            if body.len() >= 4 && state.is_foreign(self.word(endian, body, 0)) {
                return Verdict::Answer(Answer::Error(policy::BAD_ACCESS));
            }
            return Verdict::Allow;
        }

        if opcode == 62 || opcode == 63 {
            // CopyArea / CopyPlane
            if body.len() >= 4 && state.is_foreign(self.word(endian, body, 0)) {
                return Verdict::Silent;
            }
            if body.len() >= 8 && state.is_foreign(self.word(endian, body, 4)) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }

        if opcode == 26 || opcode == 31 {
            // Grab{Pointer,Keyboard}
            if body.len() >= 4 && state.is_foreign(self.word(endian, body, 0)) {
                return Verdict::Answer(Answer::EmptyFirst(1));
            }
            // The grab is allowed and the *delivery* is bounded instead: a key
            // event reaches this client only while a window of its own holds
            // the focus. Which of the two grabs this is, and whether it took
            // effect, is tracked by `track_grab` from the forwarding side:
            // only GrabKeyboard touches the keyboard state.
            return Verdict::Allow;
        }

        if opcode == 27 || opcode == 32 {
            // UngrabPointer / UngrabKeyboard
            return Verdict::Allow;
        }

        if matches!(opcode, 28 | 33 | 29 | 34) {
            if body.len() >= 4 && state.is_foreign(self.word(endian, body, 0)) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }

        if opcode == 2 {
            // ChangeWindowAttributes
            if body.len() < 8 {
                return Verdict::Silent;
            }
            let window = self.word(endian, body, 0);
            let mask = self.word(endian, body, 4);
            if state.is_foreign(window) {
                if mask & !policy::CW_PER_CLIENT != 0 {
                    return Verdict::Silent;
                }
                if mask & policy::CW_EVENT_MASK != 0 {
                    let off = Self::value_offset(8, mask, policy::CW_EVENT_MASK);
                    if body.len() < off + 4 {
                        return Verdict::Silent;
                    }
                    let wanted = self.word(endian, body, off);
                    if wanted & !policy::FOREIGN_EVENT_MASK_ALLOW != 0 {
                        return Verdict::Silent;
                    }
                }
            } else if let Some(fs) = self.judge_fullscreen(state, profile, 2, body) {
                return fs;
            }
            return Verdict::Allow;
        }

        if opcode == 25 {
            // SendEvent
            if body.len() < 20 {
                return Verdict::Silent;
            }
            let destination = self.word(endian, body, 0);
            let code = body[8] & 0x7F;
            if (destination == 0 || destination == 1) && policy::synthetic_input_code(code) {
                return Verdict::Silent;
            }
            if destination == 0 || destination == 1 || !state.is_foreign(destination) {
                return Verdict::Allow;
            }
            if code == 33 {
                // ClientMessage
                let message = self.atom_name(profile, self.word(endian, body, 16));
                if let Some(message) = message {
                    if policy::ewmh_message(&message) {
                        if policy::ewmh_window_target(&message)
                            && state.is_foreign(self.word(endian, body, 12))
                        {
                            return Verdict::Silent;
                        }
                        if self.names_fullscreen_state(profile, endian, body) {
                            return Verdict::Fullscreen { deny_body: None };
                        }
                        return Verdict::Allow;
                    }
                }
            } else if code == 31 {
                // SelectionNotify: the outbound half of a paste the gate
                // approved.
                if self.granted(self.selection_requestors.get(&destination).copied()) {
                    return Verdict::Allow;
                }
            }
            return Verdict::Silent;
        }

        if opcode == 18 {
            // ChangeProperty
            if body.len() < 8 {
                return Verdict::Silent;
            }
            let window = self.word(endian, body, 0);
            let atom = self.word(endian, body, 4);
            let granted = self.granted(self.selection_requests.get(&(window, atom)).copied());
            if state.is_foreign(window) && !granted {
                return Verdict::Silent;
            }
            if !state.is_foreign(window) {
                if let Some(patched) = self.property_adds_fullscreen(profile, endian, body) {
                    return Verdict::Rewrite(patched);
                }
            }
            return Verdict::Allow;
        }

        if opcode == 19 || opcode == 114 {
            if body.len() >= 4 && state.is_foreign(self.word(endian, body, 0)) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }

        if matches!(opcode, 109 | 111 | 113) || matches!(opcode, 36 | 37) {
            // ChangeHosts/AccessControl/Kill; GrabServer/UngrabServer
            return Verdict::Silent;
        }

        if opcode == 100 {
            // ChangeKeyboardMapping
            return Verdict::Silent;
        }

        if matches!(opcode, 116 | 118) {
            // Set{Pointer,Modifier}Mapping: answer Success but forward nothing.
            return Verdict::Answer(Answer::Empty);
        }

        if opcode == 42 {
            // SetInputFocus
            if body.len() >= 4 {
                let focus = self.word(endian, body, 0);
                if focus != 0 && focus != 1 && state.is_foreign(focus) {
                    return Verdict::Silent;
                }
            }
            return Verdict::Allow;
        }

        if opcode == 41 {
            // WarpPointer: the global form moves the user's pointer anywhere.
            if body.len() >= 8 {
                let dst = self.word(endian, body, 4);
                if dst == 0 || state.is_foreign(dst) {
                    return Verdict::Silent;
                }
            }
            return Verdict::Allow;
        }

        if opcode == 23 {
            // GetSelectionOwner
            if body.len() >= 4 && self.is_gated_selection(profile, self.word(endian, body, 0)) {
                return Verdict::ScrubForeign {
                    offsets: vec![8],
                    stand_in: policy::SELECTION_OWNER_STANDIN,
                };
            }
            return Verdict::Allow;
        }

        if opcode == 103 {
            // GetKeyboardControl: blank the LED mask (live lock state).
            return Verdict::Scrub(vec![(8, Some(4))]);
        }

        if opcode == 44 {
            // QueryKeymap
            return Verdict::Answer(Answer::EmptyKeymap);
        }

        if opcode == 38 {
            // QueryPointer
            if body.len() >= 4 {
                let size = self.pointer_bound(profile, self.word(endian, body, 0));
                return Verdict::Pointer {
                    size,
                    layout: PointerLayout::Core,
                };
            }
            return Verdict::Allow;
        }

        if matches!(opcode, 107 | 115) {
            // SetScreenSaver / ForceScreenSaver
            return Verdict::Silent;
        }

        if policy::safe_core(opcode) {
            return Verdict::Allow;
        }
        Verdict::Block
    }

    // -- the judges, core --------------------------------------------------

    fn names_foreign(&self, state: &ConnState<'_>, offsets: &[usize], body: &[u8]) -> bool {
        for &off in offsets {
            if body.len() < off + 4 || state.is_foreign(self.word(state.endian, body, off)) {
                return true;
            }
        }
        false
    }

    fn names_foreign_window(&self, state: &ConnState<'_>, offsets: &[usize], body: &[u8]) -> bool {
        for &off in offsets {
            if body.len() < off + 4
                || self.is_foreign_window(state, self.word(state.endian, body, off))
            {
                return true;
            }
        }
        false
    }

    fn configures_foreign_sibling(&self, state: &ConnState<'_>, body: &[u8]) -> bool {
        let endian = state.endian;
        let mask = endian.u16(body, 4).unwrap_or(0) as u32;
        if mask & policy::CW_SIBLING == 0 {
            return false;
        }
        let off = Self::value_offset(8, mask, policy::CW_SIBLING);
        if body.len() < off + 4 {
            return false;
        }
        state.is_foreign(self.word(endian, body, off))
    }

    // -- fullscreen spoof defence ------------------------------------------

    fn is_fullscreen(&self, root: Option<u32>, width: u16, height: u16) -> bool {
        let (sw, sh) = root
            .and_then(|r| self.screen_size.get(&r).copied())
            .unwrap_or((self.screen_width, self.screen_height));
        let frac = policy::FULLSCREEN_FRACTION;
        sw > 0 && sh > 0 && width as f64 >= sw as f64 * frac && height as f64 >= sh as f64 * frac
    }

    fn screen_of(&self, profile: &Profile, parent: u32) -> u32 {
        if self.roots.contains(&parent) {
            parent
        } else {
            profile
                .window_state(parent)
                .map(|w| w.root)
                .unwrap_or(self.root)
        }
    }

    #[allow(clippy::too_many_lines)]
    fn judge_fullscreen(
        &mut self,
        state: &ConnState<'_>,
        profile: &Profile,
        opcode: u8,
        body: &[u8],
    ) -> Option<Verdict> {
        let endian = state.endian;

        if opcode == 1 && body.len() >= 28 {
            // CreateWindow
            let window = self.word(endian, body, 0);
            if state.is_foreign(window) {
                return None;
            }
            let width = endian.u16(body, 12).unwrap_or(0);
            let height = endian.u16(body, 14).unwrap_or(0);
            let mask = self.word(endian, body, 24);
            let mut override_redirect = false;
            if mask & policy::CW_OVERRIDE_REDIRECT != 0 {
                let off = Self::value_offset(28, mask, policy::CW_OVERRIDE_REDIRECT);
                if body.len() < off + 4 {
                    return Some(Verdict::Silent);
                }
                override_redirect = self.word(endian, body, off) != 0;
            }
            let root = self.screen_of(profile, self.word(endian, body, 4));
            profile.note_window(
                window,
                self.word(endian, body, 4),
                width,
                height,
                override_redirect,
                root,
            );
            if override_redirect && self.is_fullscreen(Some(root), width, height) {
                return Some(Verdict::Fullscreen {
                    deny_body: Some(self.stripped_override(endian, body, 28, mask)),
                });
            }
        } else if opcode == 2 && body.len() >= 8 {
            // ChangeWindowAttributes
            let window = self.word(endian, body, 0);
            if state.is_foreign(window) {
                return None;
            }
            let mask = self.word(endian, body, 4);
            if mask & policy::CW_OVERRIDE_REDIRECT != 0 {
                let off = Self::value_offset(8, mask, policy::CW_OVERRIDE_REDIRECT);
                if body.len() < off + 4 {
                    return Some(Verdict::Silent);
                }
                if self.word(endian, body, off) != 0 {
                    profile.note_override(window, true);
                    let st = profile.window_state(window);
                    let (w, h, root) = st
                        .map(|s| (s.width, s.height, s.root))
                        .unwrap_or((0, 0, self.root));
                    if self.is_fullscreen(Some(root), w, h) {
                        return Some(Verdict::Fullscreen {
                            deny_body: Some(self.stripped_override(endian, body, 8, mask)),
                        });
                    }
                    if self.covered_in_pieces(state, profile) != Verdict::Allow {
                        return Some(Verdict::Fullscreen {
                            deny_body: Some(self.stripped_override(endian, body, 8, mask)),
                        });
                    }
                } else {
                    profile.note_override(window, false);
                }
            }
        } else if opcode == 12 && body.len() >= 8 {
            // ConfigureWindow
            let window = self.word(endian, body, 0);
            if state.is_foreign(window) {
                return None;
            }
            let mask = endian.u16(body, 4).unwrap_or(0) as u32;
            let st = profile.window_state(window);
            let (mut width, mut height) = st.map(|s| (s.width, s.height)).unwrap_or((0, 0));
            for (bit, is_width) in [
                (policy::CONFIGURE_WIDTH, true),
                (policy::CONFIGURE_HEIGHT, false),
            ] {
                if mask & bit != 0 {
                    let off = Self::value_offset(8, mask, bit);
                    if body.len() < off + 4 {
                        return Some(Verdict::Silent);
                    }
                    if is_width {
                        width = self.word(endian, body, off) as u16;
                    } else {
                        height = self.word(endian, body, off) as u16;
                    }
                }
            }
            profile.note_geometry(window, width, height);
            let override_redirect = st.map(|s| s.override_redirect).unwrap_or(true);
            let root = st.map(|s| s.root);
            if override_redirect
                && !self.is_fullscreen(root, width, height)
                && self.covered_in_pieces(state, profile) != Verdict::Allow
            {
                return Some(self.covered_in_pieces(state, profile));
            }
            if override_redirect && self.is_fullscreen(root, width, height) {
                return Some(Verdict::Fullscreen { deny_body: None });
            }
        }
        None
    }

    fn stripped_override(&self, endian: Endian, body: &[u8], base: usize, mask: u32) -> Vec<u8> {
        let mut patched = body.to_vec();
        let off = Self::value_offset(base, mask, policy::CW_OVERRIDE_REDIRECT);
        if patched.len() >= off + 4 {
            for b in &mut patched[off..off + 4] {
                *b = 0;
            }
        }
        let _ = endian;
        patched
    }

    fn covered_in_pieces(&self, state: &ConnState<'_>, profile: &Profile) -> Verdict {
        for (root, covered) in profile.override_area_by_screen() {
            let (width, height) = self
                .screen_size
                .get(&root)
                .copied()
                .unwrap_or((self.screen_width, self.screen_height));
            if width == 0 || height == 0 {
                continue;
            }
            let frac = policy::FULLSCREEN_FRACTION;
            if covered as f64 >= width as f64 * height as f64 * frac * frac {
                return Verdict::Fullscreen { deny_body: None };
            }
        }
        let _ = state;
        Verdict::Allow
    }

    fn names_fullscreen_state(&self, profile: &Profile, endian: Endian, body: &[u8]) -> bool {
        if body.len() < 32 {
            return false;
        }
        if self
            .atom_name(profile, self.word(endian, body, 16))
            .as_deref()
            != Some(policy::NET_WM_STATE)
        {
            return false;
        }
        let action = self.word(endian, body, 20);
        if action != 1 && action != 2 {
            return false;
        }
        self.atom_name(profile, self.word(endian, body, 24))
            .as_deref()
            == Some(policy::NET_WM_STATE_FULLSCREEN)
            || self
                .atom_name(profile, self.word(endian, body, 28))
                .as_deref()
                == Some(policy::NET_WM_STATE_FULLSCREEN)
    }

    fn property_adds_fullscreen(
        &self,
        profile: &Profile,
        endian: Endian,
        body: &[u8],
    ) -> Option<Vec<u8>> {
        if body.len() < 20 {
            return None;
        }
        if self
            .atom_name(profile, self.word(endian, body, 4))
            .as_deref()
            != Some(policy::NET_WM_STATE)
        {
            return None;
        }
        if body.get(12).copied() != Some(32) {
            return None;
        }
        let count = self.word(endian, body, 16) as usize;
        for i in 0..count {
            let off = 20 + 4 * i;
            if body.len() < off + 4 {
                break;
            }
            if self
                .atom_name(profile, self.word(endian, body, off))
                .as_deref()
                == Some(policy::NET_WM_STATE_FULLSCREEN)
            {
                let mut patched = body.to_vec();
                for b in &mut patched[off..off + 4] {
                    *b = 0;
                }
                return Some(patched);
            }
        }
        None
    }

    fn pointer_bound(&self, profile: &Profile, window: u32) -> Option<(u16, u16)> {
        let st = profile.window_state(window)?;
        if !st.mapped {
            return None;
        }
        Some((st.width, st.height))
    }

    // -- selection grants --------------------------------------------------

    pub(crate) fn granted(&self, expiry: Option<Instant>) -> bool {
        expiry.map(|e| e > Instant::now()).unwrap_or(false)
    }

    pub(crate) fn grant_selection(&mut self, window: u32, prop: u32) {
        let deadline = Instant::now() + Duration::from_secs(SELECTION_GRANT_SECONDS);
        self.selection_requests.insert((window, prop), deadline);
        self.selection_requestors.insert(window, deadline);
        self.selection_requests.retain(|_, e| *e > Instant::now());
        self.selection_requestors.retain(|_, e| *e > Instant::now());
    }

    pub(crate) fn renew_selection_grant(&mut self, window: u32, prop: u32) -> bool {
        let now = Instant::now();
        if self
            .selection_requestors
            .get(&window)
            .copied()
            .unwrap_or(Instant::now())
            <= now
        {
            return false;
        }
        let deadline = now + Duration::from_secs(SELECTION_GRANT_SECONDS);
        self.selection_requestors.insert(window, deadline);
        if self.selection_requests.contains_key(&(window, prop)) {
            self.selection_requests.insert((window, prop), deadline);
        }
        true
    }

    // -- extension judges ----------------------------------------------------

    fn judge_minor_allowlist(
        &self,
        minor: u8,
        allowed: policy::MinorSet,
        _reply: bool,
        _label: &str,
    ) -> Verdict {
        if allowed.contains(&minor) {
            Verdict::Allow
        } else {
            Verdict::Silent
        }
    }

    /// MIT-SHM is advertised but its read path stays shut: `ShmGetImage` and
    /// `ShmCreateSegment` are answered with an error, everything else is the
    /// client's own buffer transport and passes. The extension is only
    /// advertised because Mesa's lavapipe needs a truthful QueryExtension
    /// answer to initialise its X11 WSI.
    fn judge_mit_shm(&self, minor: u8) -> Verdict {
        if policy::mit_shm_replies().contains(&minor) {
            Verdict::Answer(Answer::Error(policy::BAD_ACCESS))
        } else {
            Verdict::Allow
        }
    }

    fn refuse_extension(&self, minor: u8, replies: policy::MinorSet) -> Verdict {
        if replies.contains(&minor) {
            Verdict::Answer(Answer::Error(policy::BAD_ACCESS))
        } else {
            Verdict::Silent
        }
    }

    fn judge_dri3(&self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> Verdict {
        if policy::dri3_pixmap_arg(minor)
            && body.len() >= 4
            && state.is_foreign(self.word(state.endian, body, 0))
        {
            return Verdict::Answer(Answer::Error(policy::BAD_ACCESS));
        }
        Verdict::Allow
    }

    fn judge_present(&self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> Verdict {
        if minor == 2 && body.len() >= 8 {
            // PresentSelectInput: frame-timing oracle on a foreign window.
            if self.is_outside(state, self.word(state.endian, body, 4)) {
                return Verdict::Silent;
            }
        }
        Verdict::Allow
    }

    fn judge_xvideo(&self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> Verdict {
        if matches!(minor, 5..=10)
            && body.len() >= 8
            && self.is_outside(state, self.word(state.endian, body, 4))
        {
            return Verdict::Silent;
        }
        Verdict::Allow
    }

    fn judge_render(&self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> Verdict {
        if !policy::render_allowed().contains(&minor) {
            return self.refuse_extension(minor, policy::render_replies());
        }
        if minor == 4 && body.len() >= 8 {
            // RenderCreatePicture: a Picture wraps a drawable; a foreign one
            // composited into an own pixmap turns GetImage into screen capture.
            if state.is_foreign(self.word(state.endian, body, 4)) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }
        if self.names_foreign(state, policy::render_foreign(minor), body) {
            return Verdict::Silent;
        }
        Verdict::Allow
    }

    fn judge_xfixes(
        &self,
        state: &ConnState<'_>,
        minor: u8,
        body: &[u8],
        profile: &Profile,
    ) -> Verdict {
        if minor == 3 {
            // SelectCursorInput: cursor-change monitor.
            return Verdict::Silent;
        }
        if matches!(minor, 4 | 25) {
            return Verdict::Answer(Answer::BlankCursor { named: minor == 25 });
        }
        if minor == 29 {
            // HideCursor
            return Verdict::Silent;
        }
        if !policy::xfixes_allowed().contains(&minor) {
            return self.refuse_extension(minor, policy::xfixes_replies());
        }
        if minor == 2 && body.len() >= 8 {
            if self.is_gated_selection(profile, self.word(state.endian, body, 4)) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }
        if minor == 21 && body.len() >= 4 {
            if state.is_foreign(self.word(state.endian, body, 0)) {
                return Verdict::Silent;
            }
            if body.len() >= 16 && state.is_foreign(self.word(state.endian, body, 12)) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }
        if self.names_foreign(state, policy::xfixes_foreign(minor), body) {
            return Verdict::Silent;
        }
        Verdict::Allow
    }

    fn judge_shape(&self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> Verdict {
        if !policy::shape_allowed().contains(&minor) {
            return self.refuse_extension(minor, policy::shape_replies());
        }
        if policy::shape_window_write(minor) && self.names_foreign(state, &[4], body) {
            return Verdict::Silent;
        }
        if policy::shape_source_drawable(minor) && self.names_foreign(state, &[12], body) {
            return Verdict::Silent;
        }
        if policy::shape_window_read(minor) && self.names_foreign_window(state, &[0], body) {
            return Verdict::Answer(Answer::Empty);
        }
        if minor == 6
            && body.len() >= 4
            && self.is_foreign_window(state, self.word(state.endian, body, 0))
        {
            return Verdict::Silent;
        }
        Verdict::Allow
    }

    fn judge_xkb(&self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> Verdict {
        let _ = body;
        match minor {
            4 => Verdict::Scrub(vec![(8, Some(18))]),  // XkbGetState
            12 => Verdict::Scrub(vec![(8, Some(4))]),  // XkbGetIndicatorState
            15 => Verdict::Scrub(vec![(13, Some(1))]), // XkbGetNamedIndicator
            24 if body.len() < 4 => Verdict::Answer(Answer::Error(policy::BAD_ACCESS)),
            24 => {
                // XkbGetDeviceInfo: strip the indicator facets rather than
                // refusing the whole request.
                let wanted = state.endian.u16(body, 2).unwrap_or(0);
                if wanted & policy::XKB_DEVICE_INDICATORS != 0 {
                    let mut patched = body.to_vec();
                    let new = wanted & !policy::XKB_DEVICE_INDICATORS;
                    patched[2] = (new & 0xFF) as u8;
                    patched[3] = (new >> 8) as u8;
                    Verdict::Rewrite(patched)
                } else {
                    Verdict::Allow
                }
            }
            _ if policy::xkb_allowed().contains(&minor) => Verdict::Allow,
            _ => self.refuse_extension(minor, policy::xkb_replies()),
        }
    }

    fn judge_randr(&self, minor: u8) -> Verdict {
        if policy::randr_allowed().contains(&minor) {
            Verdict::Allow
        } else {
            self.refuse_extension(minor, policy::randr_replies())
        }
    }

    fn judge_sync(&self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> Verdict {
        if !policy::sync_allowed().contains(&minor) {
            return self.refuse_extension(minor, policy::sync_replies());
        }
        if minor == 14 && body.len() >= 4 {
            if self.is_foreign_window(state, self.word(state.endian, body, 0)) {
                return Verdict::Silent;
            }
            return Verdict::Allow;
        }
        if matches!(minor, 7..=9) && self.sync_watches_foreign_counter(state, minor, body) {
            // Await/CreateAlarm/ChangeAlarm on a foreign counter (IDLETIME
            // above all) is an idle-time side channel.
            return Verdict::Silent;
        }
        if self.names_foreign(state, policy::sync_foreign_read(minor), body) {
            return Verdict::Answer(Answer::Empty);
        }
        if self.names_foreign(state, policy::sync_foreign(minor), body) {
            return Verdict::Silent;
        }
        Verdict::Allow
    }

    fn sync_watches_foreign_counter(&self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> bool {
        let endian = state.endian;
        if minor == 7 {
            let mut off = 0;
            while off + 28 <= body.len() {
                if state.is_foreign(self.word(endian, body, off)) {
                    return true;
                }
                off += 28;
            }
            return false;
        }
        if body.len() >= 12 && self.word(endian, body, 4) & 0x1 != 0 {
            return state.is_foreign(self.word(endian, body, 8));
        }
        false
    }

    fn judge_dbe(&self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> Verdict {
        let endian = state.endian;
        if !policy::dbe_allowed().contains(&minor) {
            return self.refuse_extension(minor, policy::dbe_replies());
        }
        match minor {
            1 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Silent;
                }
            }
            2 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Silent;
                }
            }
            7 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Answer(Answer::Empty);
                }
            }
            3 if body.len() >= 4 => {
                let count = self.word(endian, body, 0) as usize;
                for i in 0..count {
                    let off = 4 + i * 8;
                    if body.len() < off + 4 {
                        break;
                    }
                    if state.is_foreign(self.word(endian, body, off)) {
                        return Verdict::Silent;
                    }
                }
            }
            _ => {}
        }
        Verdict::Allow
    }

    #[allow(clippy::too_many_lines)]
    fn judge_xinput(&mut self, state: &ConnState<'_>, minor: u8, body: &[u8]) -> Verdict {
        let endian = state.endian;
        if !policy::xi_allowed().contains(&minor) {
            return self.refuse_extension(minor, policy::xi_replies());
        }
        match minor {
            21 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Silent;
                }
            }
            42 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Silent;
                }
            }
            22 => {
                // XI1 GetFeedbackControl: blank per-device LED state.
                return Verdict::Feedback;
            }
            20 | 50 => {
                return Verdict::ScrubForeign {
                    offsets: vec![8],
                    stand_in: 0,
                };
            }
            m if policy::xi_foreign_window_read(m) => {
                if self.names_foreign_window(state, &[0], body) {
                    return Verdict::Answer(Answer::Empty);
                }
            }
            8 if body.len() >= 4 => {
                if self.is_foreign_window(state, self.word(endian, body, 0)) {
                    return Verdict::Silent;
                }
            }
            46 if body.len() >= 8 => {
                // XISelectEvents
                if state.is_foreign(self.word(endian, body, 0)) {
                    if self.mask_is_pointer_only(endian, body) {
                        return Verdict::Allow;
                    }
                    if self.mask_is_input_tap(endian, body) {
                        return Verdict::Silent;
                    }
                }
            }
            40 if body.len() >= 4 => {
                let size = self.pointer_bound(state.profile, self.word(endian, body, 0));
                return Verdict::Pointer {
                    size,
                    layout: PointerLayout::Xi,
                };
            }
            6 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Silent;
                }
            }
            13 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Answer(Answer::Data {
                        data: vec![1],
                        first: 0,
                    });
                }
            }
            14 => {}
            15 | 17 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Silent;
                }
            }
            49 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Silent;
                }
            }
            41 if body.len() >= 8 => {
                if state.is_foreign(self.word(endian, body, 4)) {
                    return Verdict::Silent;
                }
            }
            51 if body.len() >= 4 => {
                if state.is_foreign(self.word(endian, body, 0)) {
                    return Verdict::Answer(Answer::Data {
                        data: vec![1],
                        first: 0,
                    });
                }
            }
            52 => {}
            61 if body.len() >= 4 => {
                for i in 0..self.word(endian, body, 0) as usize {
                    let off = 8 + i * 12;
                    if body.len() < off + 4 {
                        break;
                    }
                    if state.is_foreign(self.word(endian, body, off)) {
                        return Verdict::Silent;
                    }
                }
            }
            54 if body.len() >= 8 && state.is_foreign(self.word(endian, body, 4)) => {
                return Verdict::Answer(Answer::Empty);
            }
            _ => {}
        }
        Verdict::Allow
    }

    fn mask_is_input_tap(&self, endian: Endian, body: &[u8]) -> bool {
        let num_masks = endian.u16(body, 4).unwrap_or(0) as usize;
        let mut off = 8;
        for _ in 0..num_masks {
            if body.len() < off + 4 {
                break;
            }
            let mask_len = endian.u16(body, off + 2).unwrap_or(0) as usize;
            let mut mask = 0u32;
            for i in 0..mask_len.min(1) {
                mask = endian.u32(body, off + 4 + i * 4).unwrap_or(0);
            }
            if mask & policy::XI_FOREIGN_EVENT_MASK != 0 {
                return true;
            }
            off += 4 + mask_len * 4;
        }
        false
    }

    fn mask_is_pointer_only(&self, endian: Endian, body: &[u8]) -> bool {
        let forbidden = policy::XI_KEY_TAP_MASK | policy::XI_CROSSING_FOCUS_MASK;
        let num_masks = endian.u16(body, 4).unwrap_or(0) as usize;
        let mut off = 8;
        let mut wanted = false;
        for _ in 0..num_masks {
            if body.len() < off + 4 {
                return false;
            }
            let mask_len = endian.u16(body, off + 2).unwrap_or(0) as usize;
            let mask = endian.u32(body, off + 4).unwrap_or(0);
            if mask & forbidden != 0 {
                return false;
            }
            if mask & (policy::XI_RAW_MOTION_MASK | (1 << 6)) != 0 {
                wanted = true;
            }
            off += 4 + mask_len * 4;
        }
        wanted
    }

    /// Refuse an event: report always, withhold only when enforcing.
    pub(crate) fn withhold(&self) -> EventAction {
        if self.enforce {
            EventAction::Drop
        } else {
            EventAction::Pass
        }
    }

    /// True unless the server says another application holds the focus.
    ///
    /// The focus oracle is the proxy's own upstream anchor connection.  Wired
    /// through the relay's shared state in the CLI, not here: this method falls
    /// back to the fail-closed rule when no oracle is attached -- a client
    /// holding no keyboard grab is only sent keys because it is focused, so its
    /// keys are "ours"; a client holding a grab is receiving every keystroke
    /// wherever the user is typing, so they are not.
    pub(crate) fn focus_is_ours(&self, _state: &ConnState<'_>) -> bool {
        !self.keyboard_grabbed
    }

    /// The event-position bound, applied to an XInput2 device event.
    pub(crate) fn bound_xi_event(
        &mut self,
        endian: Endian,
        state: &ConnState<'_>,
        evtype: u16,
        head: &[u8],
        body: &[u8],
    ) -> EventAction {
        if evtype == 2 || evtype == 3 {
            // XI_KeyPress / XI_KeyRelease: the focus rule.
            let ours = self.focus_is_ours(state);
            self.note_keys(
                state,
                !ours,
                if evtype == 2 {
                    "XI2 KeyPress"
                } else {
                    "XI2 KeyRelease"
                },
            );
            if !ours {
                return self.withhold();
            }
        }
        if head.len() < 32 || body.len() < 40 {
            return EventAction::Pass;
        }
        let window = endian.u32(head, 24).unwrap_or(0);
        let Some(win_state) = state.profile.window_state(window) else {
            return EventAction::Pass;
        };
        if !win_state.mapped {
            return EventAction::Pass;
        }
        let event_x = endian.i32(body, 8).unwrap_or(0) >> 16;
        let event_y = endian.i32(body, 12).unwrap_or(0) >> 16;
        let inside = 0 <= event_x
            && event_x < win_state.width as i32
            && 0 <= event_y
            && event_y < win_state.height as i32;
        if inside {
            return EventAction::Pass;
        }
        if !self.enforce {
            return EventAction::Pass;
        }
        let mut patched_head = head.to_vec();
        let mut patched_body = body.to_vec();
        for b in &mut patched_head[28..32] {
            *b = 0; // child
        }
        for b in &mut patched_body[0..8] {
            *b = 0; // root x, y
        }
        for b in &mut patched_body[24..40] {
            *b = 0; // modifiers
        }
        let mut out = Vec::with_capacity(head.len() + body.len());
        out.extend_from_slice(&patched_head);
        out.extend_from_slice(&patched_body);
        EventAction::Replace(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Endian;

    fn policy() -> (PolicyConnection, crate::profile::Profile) {
        let profile = crate::profile::Profile::new();
        let policy = PolicyConnection::new(
            true,
            Gate::Deny,
            HashMap::new(),
            HashSet::new(),
            HashSet::new(),
        );
        (policy, profile)
    }

    fn state<'a>(profile: &'a crate::profile::Profile) -> ConnState<'a> {
        ConnState {
            endian: Endian::Little,
            id_base: 0x0200_0000,
            id_mask: 0x001f_ffff,
            profile,
            peer_pid: Some(1),
            peer_uid: Some(1000),
            peer_gid: Some(1000),
        }
    }

    fn word(v: u32) -> Vec<u8> {
        v.to_le_bytes().to_vec()
    }

    #[test]
    fn a_pointer_grab_never_counts_as_a_keyboard_grab() {
        let (mut p, profile) = policy();
        let st = state(&profile);
        // GrabPointer(26): window at body offset 0.
        p.track_grab(&st, 1, 26, 0, false, &word(0x0200_0001), true);
        assert!(!p.keyboard_grabbed, "GrabPointer must not withhold keys");
        p.track_grab(&st, 2, 27, 0, false, &[], true);
        assert!(!p.keyboard_grabbed);
    }

    #[test]
    fn a_keyboard_grab_holds_keys_until_it_is_released_or_fails() {
        let (mut p, profile) = policy();
        let st = state(&profile);
        p.track_grab(&st, 10, 31, 0, false, &word(0x0200_0001), true);
        assert!(p.keyboard_grabbed);
        p.track_grab(&st, 11, 32, 0, false, &[], true);
        assert!(!p.keyboard_grabbed);

        // The server answers AlreadyGrabbed with an error: the hold is undone.
        p.track_grab(&st, 12, 31, 0, false, &word(0x0200_0001), true);
        assert!(p.keyboard_grabbed);
        p.forget_grab(&st, 12);
        assert!(!p.keyboard_grabbed);

        // A grab the policy refused never changed the state.
        p.track_grab(&st, 13, 31, 0, false, &word(0x0200_0001), false);
        assert!(!p.keyboard_grabbed);
    }

    #[test]
    fn destroying_the_grab_window_releases_the_grab() {
        let (mut p, profile) = policy();
        let st = state(&profile);
        p.track_grab(&st, 20, 31, 0, false, &word(0x0200_0001), true);
        assert!(p.keyboard_grabbed);
        // Another window going away leaves the grab in place.
        p.track_grab(&st, 21, 4, 0, false, &word(0x0200_0002), true);
        assert!(p.keyboard_grabbed);
        p.track_grab(&st, 22, 4, 0, false, &word(0x0200_0001), true);
        assert!(!p.keyboard_grabbed);
    }

    #[test]
    fn another_extensions_minor_13_is_not_a_grab() {
        let (mut p, profile) = policy();
        let st = state(&profile);
        // e.g. XKEYBOARD's minor 13, on a non-XInput extension opcode.
        p.track_grab(&st, 40, 135, 13, false, &word(0x0200_0001), true);
        assert!(!p.keyboard_grabbed);
    }

    #[test]
    fn an_xinput_grab_counts_only_after_a_successful_reply() {
        let (mut p, profile) = policy();
        let st = state(&profile);
        // XIGrabDevice(51): window at 0, device id (u16) at 12.
        let mut body = word(0x0200_0001);
        body.extend_from_slice(&[0u8; 8]);
        body.extend_from_slice(&3u16.to_le_bytes());
        body.extend_from_slice(&[0u8; 8]);
        p.track_grab(&st, 30, 128, 51, true, &body, true);
        assert!(!p.keyboard_grabbed, "a pending grab does not hold keys yet");

        // AlreadyGrabbed (status 1) leaves the state alone.
        p.note_grab_reply(&st, 3, 0x0200_0001, 30, 1);
        assert!(!p.keyboard_grabbed);

        p.track_grab(&st, 31, 128, 51, true, &body, true);
        p.note_grab_reply(&st, 3, 0x0200_0001, 31, 0);
        assert!(p.keyboard_grabbed, "a successful device grab holds keys");

        // Ungrabbing a different device must not release it.
        let mut ungrab = [0u8; 4].to_vec();
        ungrab.extend_from_slice(&7u16.to_le_bytes());
        p.track_grab(&st, 32, 128, 52, true, &ungrab, true);
        assert!(p.keyboard_grabbed);
        let mut ungrab = [0u8; 4].to_vec();
        ungrab.extend_from_slice(&3u16.to_le_bytes());
        p.track_grab(&st, 33, 128, 52, true, &ungrab, true);
        assert!(!p.keyboard_grabbed);
    }
}
