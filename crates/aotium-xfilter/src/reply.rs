//! The reply and event directions of the policy connection: what to swap in
//! for a refused reply, what fields to blank, and which events to withhold.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! This is the original's `forward` (the part that turns a verdict into bytes
//! sent upstream), `substitution`, `patch_event` and `patch_generic_event`.
//! Substitutions and scrubs are keyed by the request's 16-bit sequence number,
//! exactly as the original does -- a queue-by-arrival would desynchronise the
//! moment a reply-bearing request is refused, because the denial is a
//! different request from the one the client sent.

use crate::judge::{Answer, PointerLayout, PolicyConnection, Verdict};
use crate::policy;
use crate::relay::{ConnState, EventAction, Policy};
use crate::wire::{Endian, Wire};

impl Policy for PolicyConnection {
    fn on_setup(&mut self, endian: Endian, setup_body: &[u8]) {
        self.find_root(endian, setup_body);
    }

    fn forward(
        &mut self,
        sequence: u16,
        state: &ConnState<'_>,
        opcode: u8,
        minor: u8,
        head: &[u8],
        body: &[u8],
    ) -> Option<Vec<u8>> {
        let endian = state.endian;
        let verdict = self.judge(state, opcode, minor, body);

        // Identity comes from ChangeProperty, so the log can name the app.
        if opcode == 18 {
            self.note_identity(state, body);
        }
        // Log each new operation once, with its verdict.
        let passed = verdict_passed(&verdict);
        self.sentinel(state, opcode, minor, passed, verdict_reason(&verdict));
        // Keep the keyboard-grab model in step with what the server will see:
        // only a grab that is actually forwarded can take effect.
        let xinput = opcode >= 128
            && (state.profile.extension_name(opcode).as_deref() == Some("XInputExtension")
                || self.extension_opcodes.get(&opcode).map(String::as_str)
                    == Some("XInputExtension"));
        self.track_grab(
            state,
            sequence,
            opcode,
            minor,
            xinput,
            body,
            matches!(verdict, Verdict::Allow),
        );

        match verdict {
            Verdict::Allow => {
                if opcode == 99 && self.enforce {
                    // ListExtensions: remember to filter the reply.
                    self.listings.insert(sequence);
                }
                None
            }
            Verdict::Block | Verdict::Silent | Verdict::Answer(_) => {
                if !self.enforce {
                    // Dry run: report, refuse nothing.
                    return None;
                }
                if policy::reply_required(opcode) {
                    // Needs an answer: remember what to send, forward a
                    // harmless reply-bearing request as the barrier.
                    let answer = match verdict {
                        Verdict::Answer(a) => a,
                        _ => Answer::Error(policy::BAD_ACCESS),
                    };
                    self.substitutions.insert(sequence, answer);
                    Some(request(policy::GET_INPUT_FOCUS, endian))
                } else {
                    Some(request(policy::NOOP, endian))
                }
            }
            Verdict::Gate => {
                if !self.enforce {
                    return None;
                }
                // Rewrite the selection atom to one nobody owns, so the server
                // generates the standard "no owner" answer by itself; the
                // resulting SelectionNotify is patched back in patch_event.
                let mut full = body.to_vec();
                if full.len() >= 8 {
                    let requestor = endian.u32(&full, 0).unwrap_or(0);
                    let target = endian.u32(&full, 8).unwrap_or(0);
                    let selection = endian.u32(&full, 4).unwrap_or(0);
                    self.gated.insert((requestor, target), selection);
                    let bytes = u32_bytes(policy::UNOWNED_ATOM, endian);
                    full[4..8].copy_from_slice(&bytes);
                }
                let mut out = Vec::with_capacity(head.len() + full.len());
                out.extend_from_slice(head);
                out.extend_from_slice(&full);
                Some(out)
            }
            Verdict::HideExtension => {
                if self.enforce {
                    // Forward the real QueryExtension so we learn the opcode,
                    // then lie about it to the client (see substitution).
                    self.query_denied.insert(sequence);
                }
                None
            }
            Verdict::Fullscreen { deny_body } => {
                if !self.enforce || self.gate_mode.allows() {
                    return None;
                }
                match deny_body {
                    Some(deny) => {
                        let mut out = Vec::with_capacity(head.len() + deny.len());
                        out.extend_from_slice(head);
                        out.extend_from_slice(&deny);
                        Some(out)
                    }
                    None => Some(request(policy::NOOP, endian)),
                }
            }
            Verdict::Rewrite(patched) => {
                if !self.enforce {
                    return None;
                }
                let mut out = Vec::with_capacity(head.len() + patched.len());
                out.extend_from_slice(head);
                out.extend_from_slice(&patched);
                Some(out)
            }
            Verdict::Scrub(ranges) => {
                if self.enforce {
                    self.reply_scrubs.insert(sequence, ranges);
                }
                None
            }
            Verdict::ScrubForeign { offsets, stand_in } => {
                if self.enforce {
                    self.reply_foreign.insert(sequence, (offsets, stand_in));
                }
                None
            }
            Verdict::Pointer { size, layout } => {
                if self.enforce {
                    self.reply_pointer.insert(sequence, (size, layout));
                }
                None
            }
            Verdict::Feedback => {
                if self.enforce {
                    self.reply_leds.insert(sequence);
                }
                None
            }
        }
    }

    fn substitution(
        &mut self,
        state: &ConnState<'_>,
        sequence: u16,
        head: &[u8],
        body: &[u8],
    ) -> Option<Vec<u8>> {
        let endian = state.endian;

        // An XIGrabDevice reply carries the grab's status; only Success makes
        // the grab exist, and only an existing grab may withhold keys.
        if let Some((device, window)) = self.pending_xi_grabs.remove(&sequence) {
            if head.first().copied() == Some(1) && head.len() >= 9 {
                self.note_grab_reply(state, device, window, sequence, head[8]);
            }
        }

        if let Some(ranges) = self.reply_scrubs.remove(&sequence) {
            return Some(scrub_reply(head, body, &ranges));
        }
        if let Some((offsets, stand_in)) = self.reply_foreign.remove(&sequence) {
            return Some(scrub_foreign_windows(
                endian, state, head, body, &offsets, stand_in,
            ));
        }
        if let Some((size, layout)) = self.reply_pointer.remove(&sequence) {
            return Some(bound_pointer_reply(endian, head, body, size, layout));
        }
        if self.reply_leds.remove(&sequence) {
            return Some(blank_feedback_leds(endian, head, body));
        }
        if let Some(answer) = self.substitutions.remove(&sequence) {
            return Some(build_answer(endian, self, sequence, answer));
        }
        if self.listings.remove(&sequence) {
            return Some(filter_extension_list(head, body));
        }
        if self.query_denied.remove(&sequence) {
            // The real QueryExtension said "present", learn the opcode and lie:
            // report the extension absent.
            let _opcode = head[9];
            return Some(empty_reply(endian, sequence));
        }
        None
    }

    fn patch_event(&mut self, state: &ConnState<'_>, head: &[u8]) -> EventAction {
        let endian = state.endian;
        let profile = state.profile;
        let code = head[0] & 0x7F;

        if code == 30 && head.len() >= 28 {
            // SelectionRequest.  Learn which foreign windows a paste-out may
            // write to only from a *server-generated* one; a forged one has the
            // 0x80 "sent via SendEvent" bit set.
            if head[0] & 0x80 == 0 {
                let window = endian.u32(head, 12).unwrap_or(0);
                let prop = endian.u32(head, 24).unwrap_or(0);
                self.grant_selection(window, prop);
            }
            return EventAction::Pass;
        }

        if code == 11 {
            // KeymapNotify: 32 bytes of global key state.  Zero it.
            if self.enforce {
                let mut out = Vec::with_capacity(32);
                out.push(head[0]);
                out.extend_from_slice(&[0u8; 31]);
                return EventAction::Replace(out);
            }
            return EventAction::Pass;
        }

        if let Some(base) = profile.event_base("XKEYBOARD") {
            if code == base && head.len() >= 2 {
                if !policy::xkb_event_allowed(head[1]) {
                    return self.withhold();
                }
                return EventAction::Pass;
            }
        }

        if policy::key_event_code(code) {
            let ours = self.focus_is_ours(state);
            self.note_keys(
                state,
                !ours,
                if code == 2 {
                    "core KeyPress"
                } else {
                    "core KeyRelease"
                },
            );
            if !ours {
                return self.withhold();
            }
        }

        if policy::pointer_event_code(code) && head.len() >= 32 {
            if self.enforce {
                if let Some(patched) = bound_event_position(endian, state, head) {
                    return EventAction::Replace(patched);
                }
            }
            return EventAction::Pass;
        }

        if code == 28 && head.len() >= 12 {
            // PropertyNotify: withhold unless the property is readable.
            let window = endian.u32(head, 4).unwrap_or(0);
            let atom = endian.u32(head, 8).unwrap_or(0);
            let allow = profile
                .atom_name(atom)
                .map(|n| policy::foreign_property_allowed(&n))
                .unwrap_or(false);
            if state.is_foreign(window) && !allow {
                if !self.granted(self.selection_requestors.get(&window).copied()) {
                    return self.withhold();
                }
                if head[0] & 0x80 == 0 {
                    self.renew_selection_grant(window, atom);
                }
            }
            return EventAction::Pass;
        }

        if code == 31 && head.len() >= 24 {
            // SelectionNotify: restore the real selection atom after a gated
            // ConvertSelection was rewritten.
            let requestor = endian.u32(head, 8).unwrap_or(0);
            let target = endian.u32(head, 16).unwrap_or(0);
            if let Some(selection) = self.gated.remove(&(requestor, target)) {
                let mut patched = head.to_vec();
                let bytes = u32_bytes(selection, endian);
                patched[12..16].copy_from_slice(&bytes);
                return EventAction::Replace(patched);
            }
        }

        EventAction::Pass
    }

    fn patch_generic_event(
        &mut self,
        state: &ConnState<'_>,
        head: &[u8],
        body: &[u8],
    ) -> EventAction {
        let endian = state.endian;
        let profile = state.profile;
        if head.len() < 10 {
            return EventAction::Pass;
        }
        let major = head[1];
        let evtype = endian.u16(head, 8).unwrap_or(0);
        let name = self
            .extension_opcodes
            .get(&major)
            .cloned()
            .or_else(|| profile.extension_name(major));
        let passed = name
            .as_deref()
            .and_then(|n| policy::generic_event_allow(n, evtype))
            .unwrap_or(false);
        if !passed {
            return self.withhold();
        }
        if name.as_deref() == Some("XInputExtension") && matches!(evtype, 2..=8) {
            return self.bound_xi_event(endian, state, evtype, head, body);
        }
        EventAction::Pass
    }

    fn discard_sequence(&mut self, state: &ConnState<'_>, sequence: u16) {
        // A grab whose request failed never took effect (and without this a
        // refused GrabKeyboard would keep every key withheld for the session).
        self.forget_grab(state, sequence);
        // A failed request produces no reply: drop whatever was registered for
        // it.  More than tidiness -- the tables are keyed by a 16-bit sequence,
        // so an entry left behind is a mine applied to an unrelated reply
        // 65,536 requests later.
        self.substitutions.remove(&sequence);
        self.reply_scrubs.remove(&sequence);
        self.reply_foreign.remove(&sequence);
        self.reply_pointer.remove(&sequence);
        self.reply_leds.remove(&sequence);
        self.listings.remove(&sequence);
        self.query_denied.remove(&sequence);
    }
}

// ---------------------------------------------------------------------------
// reply builders
// ---------------------------------------------------------------------------

fn u32_bytes(v: u32, endian: Endian) -> [u8; 4] {
    match endian {
        Endian::Little => v.to_le_bytes(),
        Endian::Big => v.to_be_bytes(),
    }
}

/// Whether a verdict reads as "allowed" in the operation log.  Scrub and its
/// siblings forward the real request with a blanked reply, so they count as
/// allowed even though something was withheld.
fn verdict_passed(v: &Verdict) -> bool {
    matches!(
        v,
        Verdict::Allow
            | Verdict::Scrub(_)
            | Verdict::ScrubForeign { .. }
            | Verdict::Pointer { .. }
            | Verdict::Feedback
    )
}

fn verdict_reason(v: &Verdict) -> &'static str {
    match v {
        Verdict::Allow => "",
        Verdict::Block => "not on the allowlist",
        Verdict::Silent => "refused",
        Verdict::Gate => "selection gated",
        Verdict::HideExtension => "extension denied",
        Verdict::Fullscreen { .. } => "fullscreen gated",
        Verdict::Rewrite(_) => "field removed",
        Verdict::Scrub(_) => "reply scrubbed",
        Verdict::ScrubForeign { .. } => "foreign window blanked",
        Verdict::Pointer { .. } => "pointer bounded",
        Verdict::Feedback => "LED state blanked",
        Verdict::Answer(_) => "answered blank",
    }
}

fn request(opcode: u8, endian: Endian) -> Vec<u8> {
    let mut w = Wire::new(endian);
    w.push_u8(opcode);
    w.push_u8(0);
    w.push_u16(1);
    w.into_vec()
}

fn empty_reply(endian: Endian, sequence: u16) -> Vec<u8> {
    let mut w = Wire::new(endian);
    w.push_u8(1);
    w.push_u8(0);
    w.push_u16(sequence);
    w.push_u32(0);
    w.push_zero(24);
    w.into_vec()
}

fn error_reply(endian: Endian, sequence: u16, code: u8) -> Vec<u8> {
    let mut w = Wire::new(endian);
    w.push_u8(0);
    w.push_u8(code);
    w.push_u16(sequence);
    w.push_u32(0);
    w.push_zero(4);
    w.push_u8(0);
    w.push_u8(0);
    w.push_u8(0);
    w.push_zero(20);
    w.into_vec()
}

/// Build a synthesized answer from its recipe, with the connection's facts.
fn build_answer(endian: Endian, conn: &PolicyConnection, sequence: u16, answer: Answer) -> Vec<u8> {
    match answer {
        Answer::Error(code) => error_reply(endian, sequence, code),
        Answer::Empty => empty_reply(endian, sequence),
        Answer::EmptyFirst(first) => {
            let mut w = Wire::new(endian);
            w.push_u8(1);
            w.push_u8(first);
            w.push_u16(sequence);
            w.push_u32(0);
            w.push_zero(24);
            w.into_vec()
        }
        Answer::Data { data, first } => {
            let mut w = Wire::new(endian);
            w.push_u8(1);
            w.push_u8(first);
            w.push_u16(sequence);
            w.push_u32(0);
            w.push_raw(&data);
            let _ = conn;
            // pad to 32 bytes minimum
            while w.len() < 32 {
                w.push_u8(0);
            }
            w.into_vec()
        }
        Answer::EmptyKeymap => {
            // length 2 (eight words past the 32-byte base), all zero.
            let mut w = Wire::new(endian);
            w.push_u8(1);
            w.push_u8(0);
            w.push_u16(sequence);
            w.push_u32(2);
            w.push_zero(32);
            w.into_vec()
        }
        Answer::BlankGeometry => {
            // a zero-sized rectangle at the origin, on this screen's root.
            let mut w = Wire::new(endian);
            w.push_u8(1);
            w.push_u8(conn.root_depth);
            w.push_u16(sequence);
            w.push_u32(0);
            w.push_u32(conn.root);
            w.push_i16(0);
            w.push_i16(0);
            w.push_u16(0);
            w.push_u16(0);
            w.push_u16(0);
            w.push_u16(0);
            w.push_zero(2);
            w.into_vec()
        }
        Answer::BlankAttributes => {
            // InputOutput window, unmapped, on the root visual -- coherent so
            // Xlib does not dereference a NULL Visual*.
            let mut w = Wire::new(endian);
            w.push_u8(1);
            w.push_u8(0);
            w.push_u16(sequence);
            w.push_u32(3);
            w.push_u32(conn.root_visual);
            w.push_u8(1); // class InputOutput
            w.push_u8(0); // bit gravity
            w.push_u8(0); // win gravity
            w.push_u8(0); // backing store
            w.push_u32(0); // backing planes
            w.push_u32(0); // backing pixel
            w.push_u8(0); // save-under
            w.push_u8(0); // map-is-installed
            w.push_u8(0); // map state
            w.push_u8(0); // override
            w.push_u32(0); // colormap
            w.push_u32(0);
            w.push_u32(0);
            w.push_u32(0);
            w.push_u32(0);
            w.push_u16(0);
            w.push_zero(2);
            w.into_vec()
        }
        Answer::BlankCursor { named } => {
            // a 1x1 fully transparent cursor.
            let mut w = Wire::new(endian);
            w.push_u8(1);
            w.push_u8(0);
            w.push_u16(sequence);
            w.push_u32(1);
            w.push_i16(0);
            w.push_i16(0);
            w.push_u16(1);
            w.push_u16(1);
            w.push_u16(0);
            w.push_u16(0);
            w.push_u32(0);
            if named {
                w.push_u32(0); // atom None
                w.push_u16(0); // zero-length name
                w.push_u8(0);
                w.push_u8(0);
            } else {
                w.push_zero(8);
            }
            w.push_zero(4);
            w.into_vec()
        }
    }
}

/// Blank byte ranges of the real reply (head + body as one buffer).
fn scrub_reply(head: &[u8], body: &[u8], ranges: &[(usize, Option<usize>)]) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(head.len() + body.len());
    buffer.extend_from_slice(head);
    buffer.extend_from_slice(body);
    for &(off, len) in ranges {
        let end = len.map(|l| off + l).unwrap_or(buffer.len());
        for b in buffer.iter_mut().take(end).skip(off) {
            *b = 0;
        }
    }
    buffer
}

/// Replace 4-byte window fields of a reply, but only where foreign.
fn scrub_foreign_windows(
    endian: Endian,
    state: &ConnState<'_>,
    head: &[u8],
    body: &[u8],
    offsets: &[usize],
    stand_in: u32,
) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(head.len() + body.len());
    buffer.extend_from_slice(head);
    buffer.extend_from_slice(body);
    for &off in offsets {
        if off + 4 <= buffer.len() {
            let window = endian.u32(&buffer, off).unwrap_or(0);
            if window != 0 && state.is_foreign(window) {
                let bytes = u32_bytes(stand_in, endian);
                buffer[off..off + 4].copy_from_slice(&bytes);
            }
        }
    }
    buffer
}

/// QueryPointer reply layouts: core (INT16) and XInput2 (FP1616).
struct PointerSpec {
    same_screen: usize,
    win_x: (usize, bool), // (offset, is_i16)
    win_y: (usize, bool),
    position: Vec<(usize, usize)>,
    always: Vec<(usize, Option<usize>)>,
}

fn pointer_spec(layout: PointerLayout) -> PointerSpec {
    match layout {
        PointerLayout::Core => PointerSpec {
            same_screen: 1,
            win_x: (20, true),
            win_y: (22, true),
            position: vec![(1, 1), (12, 12)],
            always: vec![(24, Some(2))],
        },
        PointerLayout::Xi => PointerSpec {
            same_screen: 32,
            win_x: (24, false),
            win_y: (28, false),
            position: vec![(12, 20), (32, 1)],
            always: vec![(36, None)],
        },
    }
}

/// Blank a QueryPointer reply's global position unless the pointer is provably
/// over the queried own-window.
fn bound_pointer_reply(
    endian: Endian,
    head: &[u8],
    body: &[u8],
    size: Option<(u16, u16)>,
    layout: PointerLayout,
) -> Vec<u8> {
    let spec = pointer_spec(layout);
    let mut buffer = Vec::with_capacity(head.len() + body.len());
    buffer.extend_from_slice(head);
    buffer.extend_from_slice(body);

    for &(off, len) in &spec.always {
        let end = len.map(|l| off + l).unwrap_or(buffer.len());
        for b in buffer.iter_mut().take(end).skip(off) {
            *b = 0;
        }
    }

    let (win_x_off, win_x_i16) = spec.win_x;
    let (win_y_off, win_y_i16) = spec.win_y;
    let mut blank = true;
    if let Some((width, height)) = size {
        if buffer.len() > win_y_off + 4 && buffer.len() > spec.same_screen {
            let same_screen = buffer[spec.same_screen] != 0;
            let win_x = if win_x_i16 {
                endian.i16(&buffer, win_x_off).unwrap_or(0) as i32
            } else {
                endian.i32(&buffer, win_x_off).unwrap_or(0) >> 16
            };
            let win_y = if win_y_i16 {
                endian.i16(&buffer, win_y_off).unwrap_or(0) as i32
            } else {
                endian.i32(&buffer, win_y_off).unwrap_or(0) >> 16
            };
            let inside = same_screen
                && width > 0
                && height > 0
                && (0..width as i32).contains(&win_x)
                && (0..height as i32).contains(&win_y);
            blank = !inside;
        }
    }
    if blank {
        for &(off, len) in &spec.position {
            for b in buffer.iter_mut().take(off + len).skip(off) {
                *b = 0;
            }
        }
    }
    buffer
}

/// Zero the LED words of every keyboard feedback in a GetFeedbackControl reply.
fn blank_feedback_leds(endian: Endian, head: &[u8], body: &[u8]) -> Vec<u8> {
    let mut buffer = Vec::with_capacity(head.len() + body.len());
    buffer.extend_from_slice(head);
    buffer.extend_from_slice(body);
    let count = endian.u16(&buffer, 8).unwrap_or(0) as usize;
    let mut off = 32usize;
    for _ in 0..count {
        if off + 4 > buffer.len() {
            break;
        }
        let len = endian.u16(&buffer, off + 2).unwrap_or(0) as usize;
        if len < 4 {
            break;
        }
        if buffer[off] == 0 {
            // KbdFeedbackClass: blank led_mask and led_values at +8.
            let end = (off + 16).min(buffer.len());
            for b in buffer.iter_mut().take(end).skip(off + 8) {
                *b = 0;
            }
        }
        off += len;
    }
    buffer
}

/// Keep only allowlisted extensions in a ListExtensions reply.
fn filter_extension_list(head: &[u8], body: &[u8]) -> Vec<u8> {
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut off = 0usize;
    for _ in 0..head[1] {
        if off >= body.len() {
            break;
        }
        let size = body[off] as usize;
        names.push(body[off + 1..off + 1 + size].to_vec());
        off += 1 + size;
    }
    let kept: Vec<Vec<u8>> = names
        .into_iter()
        .filter(|n| {
            let name = String::from_utf8_lossy(n).into_owned();
            policy::extension_allowed(&name)
        })
        .collect();
    let mut packed = Vec::new();
    for n in &kept {
        packed.push(n.len() as u8);
        packed.extend_from_slice(n);
    }
    let pad = crate::wire::pad4(packed.len());
    packed.extend_from_slice(&vec![0u8; pad]);

    let mut patched = head.to_vec();
    patched[1] = kept.len() as u8;
    let len_units = (packed.len() / 4) as u32;
    let bytes = len_units.to_ne_bytes();
    patched[4..8].copy_from_slice(&bytes);
    let mut out = Vec::with_capacity(head.len() + packed.len());
    out.extend_from_slice(&patched);
    out.extend_from_slice(&packed);
    out
}

/// Blank the global position in a pointer event that is not over its window.
fn bound_event_position(endian: Endian, state: &ConnState<'_>, head: &[u8]) -> Option<Vec<u8>> {
    let window = endian.u32(head, 12).unwrap_or(0);
    let Some(win_state) = state.profile.window_state(window) else {
        return Some(blank_event_position(endian, head));
    };
    if !win_state.mapped {
        return Some(blank_event_position(endian, head));
    }
    let event_x = endian.i16(head, 24).unwrap_or(0) as i32;
    let event_y = endian.i16(head, 26).unwrap_or(0) as i32;
    let inside = (0..win_state.width as i32).contains(&event_x)
        && (0..win_state.height as i32).contains(&event_y);
    if inside {
        None
    } else {
        Some(blank_event_position(endian, head))
    }
}

fn blank_event_position(endian: Endian, head: &[u8]) -> Vec<u8> {
    let mut patched = head.to_vec();
    if patched.len() >= 30 {
        for b in &mut patched[16..20] {
            *b = 0; // child
        }
        for b in &mut patched[20..24] {
            *b = 0; // root x, y
        }
        let zero = 0u16;
        let bytes = match endian {
            Endian::Little => zero.to_le_bytes(),
            Endian::Big => zero.to_be_bytes(),
        };
        patched[28..30].copy_from_slice(&bytes); // modifiers
    }
    patched
}
