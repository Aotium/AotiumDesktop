//! Startup learning against the real X server: extension opcodes and event
//! bases, and the atom ids the policy decides on.  These are resolved once,
//! before any client connects, so no rule waits on a client to ask a question
//! it can simply not ask -- a client that guesses a stable major opcode, or
//! names an atom by id it never interned, still meets a policy that knows the
//! mapping.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! The learning connection is held open for the life of the proxy: an X server
//! resets when its last client disconnects, which would throw away the atom
//! table and invalidate every id-keyed rule.  One held connection means the
//! ids stay the ids the server hands its clients.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Mutex;

use crate::socket::{self, Stream, Target};
use crate::wire::{Endian, Wire};

/// The upstream connection the startup questions are asked on, held open.
pub struct Anchor {
    pub stream: Mutex<Stream>,
    pub endian: Endian,
}

impl Anchor {
    /// Open (or reuse) the anchor connection, authenticated with `cookie`.
    pub fn connect(target: &Target, cookie: (&[u8], &[u8])) -> io::Result<Anchor> {
        let endian = if cfg!(target_endian = "little") {
            Endian::Little
        } else {
            Endian::Big
        };
        let mut sock = socket::connect_upstream(target)?;
        let (name, data) = cookie;
        let mut setup = Wire::new(endian);
        setup.push_u8(endian.order_byte());
        setup.push_u8(0);
        setup.push_u16(11);
        setup.push_u16(0);
        setup.push_u16(name.len() as u16);
        setup.push_u16(data.len() as u16);
        setup.push_zero(2);
        setup.push_raw(name);
        setup.push_zero(crate::wire::pad4(name.len()));
        setup.push_raw(data);
        setup.push_zero(crate::wire::pad4(data.len()));
        let mut fds = Vec::new();
        socket::send_fds(&mut sock, setup.as_slice(), &mut fds)?;
        let head = match socket::recv_fds(&mut sock, 8, &mut fds)? {
            Some(h) => h,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "no setup reply",
                ))
            }
        };
        if head[0] != 1 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "upstream refused cookie",
            ));
        }
        let extra = endian.u16(&head, 6).unwrap_or(0) as usize * 4;
        let _ = socket::recv_fds(&mut sock, extra, &mut fds)?;
        Ok(Anchor {
            stream: Mutex::new(sock),
            endian,
        })
    }

    /// Send a QueryExtension for `name`, return `(present, major_opcode, first_event)`.
    fn query_extension(&self, name: &str) -> io::Result<Option<(u8, u8)>> {
        let endian = self.endian;
        let mut sock = self.stream.lock().unwrap();
        let mut req = Wire::new(endian);
        req.push_u8(98);
        req.push_u8(0);
        let padded = name.len() + crate::wire::pad4(name.len());
        req.push_u16(2 + padded as u16 / 4);
        req.push_u16(name.len() as u16);
        // QueryExtension/InternAtom carry 2 bytes of padding between name-length
        // and the name itself.
        req.push_u16(0);
        req.push_raw(name.as_bytes());
        req.push_zero(crate::wire::pad4(name.len()));
        let mut fds = Vec::new();
        socket::send_fds(&mut sock, req.as_slice(), &mut fds)?;
        let reply = match socket::recv_fds(&mut sock, 32, &mut fds)? {
            Some(r) => r,
            None => return Ok(None),
        };
        let extra = endian.u32(&reply, 4).unwrap_or(0) as usize * 4;
        if extra > 0 {
            let _ = socket::recv_fds(&mut sock, extra, &mut fds)?;
        }
        if reply[8] != 0 {
            Ok(Some((reply[9], reply[10])))
        } else {
            Ok(None)
        }
    }

    /// Intern `name` (creating it if absent), return its atom id.
    fn intern_atom(&self, name: &str) -> io::Result<Option<u32>> {
        let endian = self.endian;
        let mut sock = self.stream.lock().unwrap();
        let mut req = Wire::new(endian);
        req.push_u8(16);
        req.push_u8(0);
        let padded = name.len() + crate::wire::pad4(name.len());
        req.push_u16(2 + padded as u16 / 4);
        req.push_u16(name.len() as u16);
        // QueryExtension/InternAtom carry 2 bytes of padding between name-length
        // and the name itself.
        req.push_u16(0);
        req.push_raw(name.as_bytes());
        req.push_zero(crate::wire::pad4(name.len()));
        let mut fds = Vec::new();
        socket::send_fds(&mut sock, req.as_slice(), &mut fds)?;
        let reply = match socket::recv_fds(&mut sock, 32, &mut fds)? {
            Some(r) => r,
            None => return Ok(None),
        };
        let atom = endian.u32(&reply, 8).unwrap_or(0);
        Ok(if atom != 0 { Some(atom) } else { None })
    }
}

/// `(major opcode -> name)` for every allowlisted / pass-through extension.
pub fn learn_extension_opcodes(
    anchor: &Anchor,
    names: &[&str],
) -> (HashMap<u8, String>, HashMap<String, u8>) {
    let mut opcodes = HashMap::new();
    let mut events = HashMap::new();
    for name in names {
        if let Ok(Some((opcode, first_event))) = anchor.query_extension(name) {
            opcodes.insert(opcode, (*name).to_string());
            if first_event != 0 {
                events.insert((*name).to_string(), first_event);
            }
        }
    }
    (opcodes, events)
}

/// `name -> atom id` for every name the policy decides on.
pub fn learn_atoms(anchor: &Anchor, names: &[&str]) -> HashMap<String, u32> {
    let mut resolved = HashMap::new();
    for name in names {
        if let Ok(Some(atom)) = anchor.intern_atom(name) {
            resolved.insert((*name).to_string(), atom);
        }
    }
    resolved
}

/// The server-global atom ids of the gated selections.
pub fn learn_selection_atoms(anchor: &Anchor, gated: &[&str]) -> HashSet<u32> {
    // PRIMARY and SECONDARY are predefined, ids 1 and 2.
    let mut ids = HashSet::new();
    for (name, id) in [("PRIMARY", 1u32), ("SECONDARY", 2u32)] {
        if gated.contains(&name) {
            ids.insert(id);
        }
    }
    let resolved = learn_atoms(anchor, gated);
    ids.extend(resolved.values().copied());
    ids
}

/// The union of every atom name the policy tables mention, gathered so it
/// cannot fall behind the rules that reference them.
pub fn policy_atom_names() -> Vec<&'static str> {
    let mut names: HashSet<&'static str> = HashSet::new();
    for n in crate::policy::GATED_SELECTIONS {
        names.insert(*n);
    }
    for (prop, _) in crate::policy::IDENTITY_PROPERTIES {
        names.insert(*prop);
    }
    // FOREIGN_PROPERTY_ALLOW and the EWMH sets are matches in policy.rs; gather
    // them here so main() resolves every name the rules can act on.
    for n in [
        "RESOURCE_MANAGER",
        "_XSETTINGS_SETTINGS",
        "_NET_SUPPORTED",
        "_NET_SUPPORTING_WM_CHECK",
        "_WIN_SUPPORTING_WM_CHECK",
        "_NET_CURRENT_DESKTOP",
        "_NET_WORKAREA",
        "_NET_DESKTOP_GEOMETRY",
        "_NET_DESKTOP_VIEWPORT",
        "_NET_NUMBER_OF_DESKTOPS",
        "_GTK_WORKAREAS_D4",
        "_GTK_FRAME_EXTENTS",
        "_NET_FRAME_EXTENTS",
        "GDK_VISUALS",
        "_NET_WM_STATE",
        "_NET_ACTIVE_WINDOW",
        "_NET_CLOSE_WINDOW",
        "_NET_WM_MOVERESIZE",
        "_NET_MOVERESIZE_WINDOW",
        "_NET_RESTACK_WINDOW",
        "_NET_CURRENT_DESKTOP",
        "_NET_WM_DESKTOP",
        "_NET_REQUEST_FRAME_EXTENTS",
        "_NET_WM_FULLSCREEN_MONITORS",
        "WM_PROTOCOLS",
        "_NET_SHOWING_DESKTOP",
        "MANAGER",
        "_XSETTINGS_S0",
        "WM_CHANGE_STATE",
        "_NET_WM_ICON_GEOMETRY",
        "_NET_WM_STATE_FULLSCREEN",
        "WM_CLASS",
        "_NET_WM_NAME",
        "WM_NAME",
        "_NET_WM_PID",
        "WM_CLIENT_MACHINE",
    ] {
        names.insert(n);
    }
    names.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_atom_names_covers_the_gated_selections() {
        let names = policy_atom_names();
        assert!(names.contains(&"CLIPBOARD"));
        assert!(names.contains(&"PRIMARY"));
        assert!(names.contains(&"_NET_WM_STATE"));
        assert!(names.contains(&"WM_CLASS"));
    }
}
