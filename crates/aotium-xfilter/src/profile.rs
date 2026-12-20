//! Thread-safe bookkeeping shared by every connection.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! This is the original's `Profile`: extension and atom resolution, the
//! resource-id ranges that decide "own vs. foreign", and per-request counters
//! for the profiler.  The enforcing proxy keeps only the naming tables and the
//! ranges -- it records operations once rather than counting every request --
//! but both modes share this one model so "which ids are ours" has a single
//! source of truth.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use crate::protocol;

/// Server-global bookkeeping, shared across an application's connections.
#[derive(Default)]
pub struct Profile {
    inner: Mutex<ProfileInner>,
}

/// A window the application owns, as the policy understands it.
#[derive(Debug, Clone, Copy)]
pub struct WindowState {
    pub width: u16,
    pub height: u16,
    pub override_redirect: bool,
    pub mapped: bool,
    pub parent: u32,
    pub root: u32,
}

#[derive(Default)]
struct ProfileInner {
    /// major opcode -> extension name (learned from QueryExtension replies).
    extensions: HashMap<u8, String>,
    /// extension name -> first_event base.
    extension_events: HashMap<String, u8>,
    /// names a client asked QueryExtension about that the server lacks.
    missing_extensions: HashSet<String>,
    /// atom id -> name, server-wide.  Seeded with the predefined atoms.
    atoms: HashMap<u32, String>,
    /// `(base, mask)` of every connection this proxy currently serves.
    ranges: Vec<(u32, u32)>,
    /// how many connections have come and gone.
    connections: u64,
    /// window id -> its tracked state.  Shared by every connection because
    /// "own" is a fact about the application, not the connection.
    windows: HashMap<u32, WindowState>,
    /// parent id -> set of tracked child ids, for subtree teardown.
    children: HashMap<u32, HashSet<u32>>,
}

impl Profile {
    pub fn new() -> Profile {
        let profile = Profile::default();
        for atom in 1u32..=68 {
            if let Some(name) = protocol::predefined_atom(atom) {
                profile.note_atom(atom, name);
            }
        }
        profile
    }

    pub fn note_extension(&self, opcode: u8, name: &str, first_event: Option<u8>) {
        let mut inner = self.inner.lock().unwrap();
        inner.extensions.insert(opcode, name.to_string());
        // first_event == 0 means the extension defines no events; only a
        // non-zero base names a range we could recognise an event in.
        if let Some(base) = first_event.filter(|&b| b != 0) {
            inner.extension_events.insert(name.to_string(), base);
        }
    }

    pub fn extension_name(&self, opcode: u8) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        inner.extensions.get(&opcode).cloned()
    }

    /// The first_event an extension was assigned, or `None` if it has no
    /// events or has not been seen.  The event filter uses this to recognise an
    /// extension's events by their type byte.
    pub fn event_base(&self, name: &str) -> Option<u8> {
        let inner = self.inner.lock().unwrap();
        inner.extension_events.get(name).copied()
    }

    pub fn note_missing_extension(&self, name: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.missing_extensions.insert(name.to_string());
    }

    pub fn note_atom(&self, atom: u32, name: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.atoms.insert(atom, name.to_string());
    }

    pub fn atom_name(&self, atom: u32) -> Option<String> {
        let inner = self.inner.lock().unwrap();
        inner.atoms.get(&atom).cloned()
    }

    pub fn note_range(&self, base: u32, mask: u32) {
        let mut inner = self.inner.lock().unwrap();
        inner.ranges.push((base, mask));
    }

    /// A proxied connection has ended, so its resource-id range is no longer
    /// ours.
    ///
    /// This is not tidiness, it is the boundary.  The X server hands each
    /// client a resource-id range out of a fixed table and **reuses a range
    /// once its client disconnects**, so a range kept after its owner has gone
    /// is a range that will be issued to somebody else -- and while the proxy
    /// still lists it, every rule that asks `is_foreign()` answers "ours" about
    /// a *trusted* application's windows: readable, capturable, writable.
    pub fn forget_range(&self, base: u32, mask: u32) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(pos) = inner
            .ranges
            .iter()
            .position(|&(b, m)| b == base && m == mask)
        {
            inner.ranges.remove(pos);
        }
    }

    /// True if no connection we proxy could have created this XID.
    ///
    /// Applications open several connections -- an IDE may open nine -- and
    /// each gets its own resource-id range, so a per-connection test would flag
    /// an application's own windows as somebody else's.
    pub fn is_foreign(&self, xid: u32) -> bool {
        if xid == 0 {
            return false;
        }
        let inner = self.inner.lock().unwrap();
        for &(base, mask) in &inner.ranges {
            if (xid & !mask) == base {
                return false;
            }
        }
        true
    }

    pub fn note_connection(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.connections += 1;
    }

    pub fn connections(&self) -> u64 {
        let inner = self.inner.lock().unwrap();
        inner.connections
    }

    // -- the own-window model ---------------------------------------------

    /// A window the application just created.
    pub fn note_window(
        &self,
        window: u32,
        parent: u32,
        width: u16,
        height: u16,
        override_redirect: bool,
        root: u32,
    ) {
        let mut inner = self.inner.lock().unwrap();
        Self::forget_locked(&mut inner, window);
        inner.windows.insert(
            window,
            WindowState {
                width,
                height,
                override_redirect,
                mapped: false,
                parent,
                root,
            },
        );
        inner.children.entry(parent).or_default().insert(window);
    }

    pub fn note_geometry(&self, window: u32, width: u16, height: u16) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(state) = inner.windows.get_mut(&window) {
            state.width = width;
            state.height = height;
        }
    }

    pub fn note_override(&self, window: u32, override_redirect: bool) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(state) = inner.windows.get_mut(&window) {
            state.override_redirect = override_redirect;
        }
    }

    /// Map or unmap a window, or (subwindows) its tracked children.
    pub fn note_mapped(&self, window: u32, mapped: bool, subwindows: bool) {
        let mut inner = self.inner.lock().unwrap();
        let targets: Vec<u32> = if subwindows {
            inner
                .children
                .get(&window)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect()
        } else {
            vec![window]
        };
        for target in targets {
            if let Some(state) = inner.windows.get_mut(&target) {
                state.mapped = mapped;
            }
        }
    }

    /// Drop a destroyed window, or (subwindows) its subtree: the server has
    /// freed them, and so must the model.
    pub fn forget_window(&self, window: u32, subwindows: bool) {
        let mut inner = self.inner.lock().unwrap();
        if subwindows {
            for child in inner.children.get(&window).cloned().unwrap_or_default() {
                Self::forget_locked(&mut inner, child);
            }
        } else {
            Self::forget_locked(&mut inner, window);
        }
    }

    pub fn reparent_window(&self, window: u32, parent: u32) {
        let mut inner = self.inner.lock().unwrap();
        let Some(old_parent) = inner.windows.get(&window).map(|s| s.parent) else {
            return;
        };
        if let Some(siblings) = inner.children.get_mut(&old_parent) {
            siblings.remove(&window);
        }
        if let Some(state) = inner.windows.get_mut(&window) {
            state.parent = parent;
        }
        inner.children.entry(parent).or_default().insert(window);
    }

    fn forget_locked(inner: &mut ProfileInner, window: u32) {
        let mut stack = vec![window];
        while let Some(current) = stack.pop() {
            if let Some(children) = inner.children.remove(&current) {
                stack.extend(children);
            }
            if let Some(state) = inner.windows.remove(&current) {
                if let Some(siblings) = inner.children.get_mut(&state.parent) {
                    siblings.remove(&current);
                }
            }
        }
    }

    /// `(width, height, override, mapped, parent, root)` for a tracked window.
    pub fn window_state(&self, window: u32) -> Option<WindowState> {
        let inner = self.inner.lock().unwrap();
        inner.windows.get(&window).copied()
    }

    /// Total area of the app's mapped override-redirect windows, per screen.
    /// The fullscreen gate asks whether *a* window covers a screen, and four
    /// quarter-screen windows are none of them fullscreen yet together they are
    /// the whole screen.  Area (not a union of rectangles) over-estimates, so
    /// it can only gate early, never late.
    pub fn override_area_by_screen(&self) -> HashMap<u32, u64> {
        let inner = self.inner.lock().unwrap();
        let mut totals: HashMap<u32, u64> = HashMap::new();
        for state in inner.windows.values() {
            if state.override_redirect && state.mapped {
                let area = state.width as u64 * state.height as u64;
                *totals.entry(state.root).or_default() += area;
            }
        }
        totals
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predefined_atoms_are_seeded() {
        let profile = Profile::new();
        assert_eq!(profile.atom_name(1), Some("PRIMARY".to_string()));
        assert_eq!(profile.atom_name(39), Some("WM_NAME".to_string()));
    }

    #[test]
    fn ranges_decide_own_vs_foreign() {
        let profile = Profile::new();
        // base 0xc00000, mask 0x1fffff: owns 0xc00000 ..= 0xdfffff.
        profile.note_range(0xc0_0000, 0x1f_ffff);
        assert!(!profile.is_foreign(0xc0_0000));
        assert!(!profile.is_foreign(0xd1_2345));
        assert!(profile.is_foreign(0x00_0001));
        assert!(!profile.is_foreign(0)); // 0 is "no window", never foreign
    }

    #[test]
    fn forget_range_removes_ownership() {
        let profile = Profile::new();
        profile.note_range(0xc0_0000, 0x1f_ffff);
        profile.forget_range(0xc0_0000, 0x1f_ffff);
        assert!(profile.is_foreign(0xc0_0000));
    }

    #[test]
    fn extensions_resolve_both_ways() {
        let profile = Profile::new();
        profile.note_extension(140, "XKEYBOARD", Some(120));
        assert_eq!(profile.extension_name(140), Some("XKEYBOARD".to_string()));
        assert_eq!(profile.event_base("XKEYBOARD"), Some(120));
        assert_eq!(profile.extension_name(141), None);
    }
}
