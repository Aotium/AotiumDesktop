//! The X protocol relay: connection setup and cookie swap, request/reply
//! framing, and the two per-connection directions.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! This is the original's `xfilter_core.py` `Connection`.  The policy is a
//! separate trait [`Policy`], so the relay parses and forwards bytes without
//! knowing what the policy rules on -- a parsing mistake shows up as a wrong
//! log line, never as a corrupted session, because the exact bytes are
//! relayed.  The one place the relay must refuse is a request it cannot frame:
//! a hostile client that lies in a length field would desynchronise the parser
//! and smuggle bytes the policy cannot see, so the connection is dropped
//! rather than guessed at.
//!
//! Each connection is two threads: one parses client→server into requests, one
//! parses server→client into replies, errors and events.  A unix socket is
//! full duplex, so each socket is cloned once -- a read half and a write half
//! -- and the only state shared across the two threads is the pending-reply
//! table and the BIG-REQUESTS length ceiling.

use std::collections::HashMap;
use std::io;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::profile::Profile;
use crate::socket::{self, Stream, Target};
use crate::wire::{Endian, Wire};

/// Core opcodes that expect a reply, so a denial has to answer something.
pub const REPLY_REQUESTS: &[u8] = &[
    3, 14, 15, 16, 17, 20, 21, 23, 26, 31, 38, 39, 40, 43, 44, 47, 48, 49, 50, 52, 73, 83, 84, 85,
    86, 87, 91, 92, 97, 98, 99, 101, 103, 106, 108, 110, 116, 117, 118, 119,
];

/// What the policy layer implements.  The relay calls these at the one point
/// each direction has to make a decision, and forwards whatever it is told to.
pub trait Policy: Send {
    /// Called once, after the handshake, with the upstream's setup reply body
    /// (its 8-byte header stripped).  The policy parses screens, root windows
    /// and the resource-id range it needs to judge and to build answers.
    fn on_setup(&mut self, endian: Endian, setup_body: &[u8]);

    /// Judge a client→server request.  Return `None` to forward `head + body`
    /// unchanged, or `Some(bytes)` to send those bytes upstream instead
    /// (a rewritten request, a NoOperation, a harmless reply-bearing request).
    ///
    /// `sequence` is the sequence number the server will use for this request's
    /// reply, which is how the policy correlates a substitution it registers
    /// here with the reply it rewrites in [`Policy::substitution`].
    fn forward(
        &mut self,
        sequence: u16,
        state: &ConnState<'_>,
        opcode: u8,
        minor: u8,
        head: &[u8],
        body: &[u8],
    ) -> Option<Vec<u8>>;

    /// Rewrite a server→client reply, or `None` to pass it on.
    fn substitution(
        &mut self,
        state: &ConnState<'_>,
        sequence: u16,
        head: &[u8],
        body: &[u8],
    ) -> Option<Vec<u8>>;

    /// Rewrite a fixed server→client event.
    fn patch_event(&mut self, state: &ConnState<'_>, head: &[u8]) -> EventAction;

    /// Rewrite a generic (XGE) event.
    fn patch_generic_event(
        &mut self,
        state: &ConnState<'_>,
        head: &[u8],
        body: &[u8],
    ) -> EventAction;

    /// A request at `sequence` failed (the server sent an error, no reply
    /// follows): whatever the policy held for its reply will never be claimed.
    fn discard_sequence(&mut self, state: &ConnState<'_>, sequence: u16);
}

/// The policy's decision about an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventAction {
    /// Forward the event unchanged.
    Pass,
    /// Withhold the event.  Safe for events (unlike requests): the server does
    /// not count events, so dropping one desynchronises nothing.
    Drop,
    /// Replace the event with these bytes.
    Replace(Vec<u8>),
}

/// Immutable, handshake-fixed connection facts the policy reads.
pub struct ConnState<'a> {
    pub endian: Endian,
    pub id_base: u32,
    pub id_mask: u32,
    pub profile: &'a Profile,
    /// unforgeable local credentials, `None` for a remote (TCP) client.
    pub peer_pid: Option<u32>,
    pub peer_uid: Option<u32>,
    pub peer_gid: Option<u32>,
}

impl ConnState<'_> {
    /// True if no connection we proxy could have created this XID.
    ///
    /// The common case -- a client naming its own resource -- is two integer
    /// operations against this connection's own id range, no lock taken; only
    /// an id outside it pays for the full scan.
    pub fn is_foreign(&self, xid: u32) -> bool {
        if xid & !self.id_mask == self.id_base {
            return false;
        }
        self.profile.is_foreign(xid)
    }
}

/// What a pending reply is expected to deliver, carrying the value its
/// resolution needs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pending {
    /// QueryExtension: learn the major opcode and first_event for this name.
    Extension(String),
    /// BigReqEnable: learn the new maximum request length.
    BigReq,
    /// InternAtom: learn the atom id for this name.
    Intern(String),
    /// GetAtomName: learn the name for this atom id.
    AtomName(u32),
}

/// State shared by the two directions of one connection.
struct Shared {
    /// sequence -> reply the policy asked to be told about.
    pending: Mutex<HashMap<u16, Pending>>,
    /// the major opcode BIG-REQUESTS was assigned, learned from a
    /// QueryExtension reply (read by the request thread, written by the reply
    /// thread).
    bigreq_opcode: Mutex<Option<u8>>,
    /// the server-advertised maximum request length, in 4-byte units (written
    /// by the reply thread from the BigReqEnable reply, read by the request
    /// thread).
    max_units: AtomicU32,
}

impl Shared {
    fn new(max_units: u32) -> Shared {
        Shared {
            pending: Mutex::new(HashMap::new()),
            bigreq_opcode: Mutex::new(None),
            max_units: AtomicU32::new(max_units),
        }
    }
}

/// One client connection.  After [`Connection::run`], the sockets are cloned
/// and the two directions run on two threads sharing the policy and profile.
pub struct Connection<P: Policy> {
    client: Stream,
    upstream_target: Target,
    upstream_cookie: (Vec<u8>, Vec<u8>),
    expected_cookie: Option<Vec<u8>>,
    profile: Arc<Profile>,
    policy: Arc<Mutex<P>>,
}

impl<P: Policy + 'static> Connection<P> {
    pub fn new(
        client: Stream,
        upstream_target: Target,
        upstream_cookie: (Vec<u8>, Vec<u8>),
        expected_cookie: Option<Vec<u8>>,
        profile: Arc<Profile>,
        policy: Arc<Mutex<P>>,
    ) -> Connection<P> {
        Connection {
            client,
            upstream_target,
            upstream_cookie,
            expected_cookie,
            profile,
            policy,
        }
    }

    /// Handshake, then run both directions concurrently.  Returns when both
    /// sides have closed.
    pub fn run(mut self) {
        let (cfg, setup_body, upstream) = match self.handshake() {
            Ok(v) => v,
            Err(_) => return,
        };

        // Let the policy parse screens and root windows before any request is
        // judged -- a GetGeometry refusal has to answer with the real root.
        {
            let mut policy = self.policy.lock().unwrap();
            policy.on_setup(cfg.endian, &setup_body);
        }

        let id_base = cfg.id_base;
        let id_mask = cfg.id_mask;
        let initial_max_units = cfg.max_units;

        // Clone the client socket: a read half for the request thread, a write
        // half for the reply thread.
        let client_read = match self.client.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        };
        let client_write = self.client;

        // Split the upstream connection the handshake established: one half is
        // read by the reply thread, the other written by the request thread.
        // Both directions must share that one setup-negotiated connection; a
        // fresh connection has not sent a setup request and would be closed by
        // the server.
        let server_read = match upstream.try_clone() {
            Ok(s) => s,
            Err(_) => return,
        };
        let server_write = upstream;

        let shared = Arc::new(Shared::new(initial_max_units));
        let profile = Arc::clone(&self.profile);
        let policy = Arc::clone(&self.policy);

        let req_shared = Arc::clone(&shared);
        let req_profile = Arc::clone(&profile);
        let req_policy = Arc::clone(&policy);
        let req_cfg = cfg.clone();
        let req_thread = thread::spawn(move || {
            Direction::client_to_server(
                client_read,
                server_write,
                req_cfg,
                req_profile,
                req_policy,
                req_shared,
            );
        });

        let rep_profile = Arc::clone(&profile);
        let rep_policy = Arc::clone(&policy);
        let rep_thread = thread::spawn(move || {
            Direction::server_to_client(
                server_read,
                client_write,
                cfg,
                rep_profile,
                rep_policy,
                shared,
            );
        });

        let _ = req_thread.join();
        let _ = rep_thread.join();

        // The range goes back before we fully exit: the moment the server sees
        // this client leave it may hand the same range to the next one.
        if id_mask != 0 {
            self.profile.forget_range(id_base, id_mask);
        }
    }

    // -- handshake ---------------------------------------------------------

    fn handshake(&mut self) -> io::Result<(ConnCfg, Vec<u8>, Stream)> {
        let peer = self.read_peer_credentials();

        let mut fds = Vec::new();
        let head = match socket::recv_fds(&mut self.client, 12, &mut fds)? {
            Some(h) => h,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "no setup request",
                ))
            }
        };
        let order = head[0];
        let Some(endian) = Endian::from_order(order) else {
            self.reject("Invalid byte order")?;
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad byte order"));
        };
        let name_len = endian.u16(&head, 6).unwrap_or(0) as usize;
        let data_len = endian.u16(&head, 8).unwrap_or(0) as usize;
        let rest_len =
            name_len + crate::wire::pad4(name_len) + data_len + crate::wire::pad4(data_len);
        let rest = match socket::recv_fds(&mut self.client, rest_len, &mut fds)? {
            Some(r) => r,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "no setup auth",
                ))
            }
        };
        let data = rest[name_len + crate::wire::pad4(name_len)..][..data_len].to_vec();

        // The cookie is the gate.  Constant-time compare: the value is a
        // credential, not a label.
        if let Some(expected) = &self.expected_cookie {
            if !constant_time_eq(&data, expected) {
                eprintln!(
                    "rejected a connection: client presented {} (is XAUTHORITY pointing at the proxy's --auth?)",
                    if data.is_empty() { "no auth data".to_string() } else { "a different cookie".to_string() }
                );
                self.reject("Invalid MIT-MAGIC-COOKIE-1 key")?;
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "bad cookie",
                ));
            }
        }

        // Forward the setup upstream, presenting the real cookie.
        let mut server = socket::connect_upstream(&self.upstream_target)?;
        let (auth_name, auth_data) = &self.upstream_cookie;
        let mut setup = Wire::new(endian);
        setup.push_u8(order);
        setup.push_u8(0);
        setup.push_u16(11);
        setup.push_u16(0);
        setup.push_u16(auth_name.len() as u16);
        setup.push_u16(auth_data.len() as u16);
        setup.push_zero(2);
        setup.push_raw(auth_name);
        setup.push_zero(crate::wire::pad4(auth_name.len()));
        setup.push_raw(auth_data);
        setup.push_zero(crate::wire::pad4(auth_data.len()));
        socket::send_fds(&mut server, setup.as_slice(), &mut fds)?;

        let upstream_head = match socket::recv_fds(&mut server, 8, &mut fds)? {
            Some(h) => h,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "no setup reply",
                ))
            }
        };
        let status = upstream_head[0];
        let extra = endian.u16(&upstream_head, 6).unwrap_or(0) as usize * 4;
        let body = socket::recv_fds(&mut server, extra, &mut fds)?.unwrap_or_default();

        // Forward the setup reply to the client as-is.
        let mut reply = Vec::with_capacity(8 + body.len());
        reply.extend_from_slice(&upstream_head);
        reply.extend_from_slice(&body);
        socket::send_fds(&mut self.client, &reply, &mut fds)?;

        if status != 1 {
            eprintln!(
                "the upstream display refused our connection setup; the client will report a cookie error that is ours, not its own"
            );
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "upstream refused",
            ));
        }

        // The resource-id range: what this connection may create.  Anything
        // outside it belongs to somebody else.
        let id_base = endian.u32(&body, 4).unwrap_or(0);
        let id_mask = endian.u32(&body, 8).unwrap_or(0);
        // The setup reply's maximum-request-length is a 16-bit count of 4-byte
        // units; 0 means the server did not report one, in which case the
        // protocol floor of 65535 units applies (the original's `... or 65535`).
        let reported = endian.u16(&body, 18).unwrap_or(0);
        let max_units = if reported == 0 {
            65535
        } else {
            reported as u32
        };
        self.profile.note_range(id_base, id_mask);

        Ok((
            ConnCfg {
                endian,
                id_base,
                id_mask,
                max_units,
                peer_pid: peer.0,
                peer_uid: peer.1,
                peer_gid: peer.2,
            },
            body,
            server,
        ))
    }

    fn reject(&mut self, reason: &str) -> io::Result<()> {
        // The setup reply always travels in the client's byte order; reject
        // fires before the order is read, so use the default little-endian the
        // original starts from.
        let body = reason.as_bytes();
        let pad = crate::wire::pad4(body.len());
        let mut w = Wire::new(Endian::Little);
        w.push_u8(0);
        w.push_u8(body.len() as u8);
        w.push_u16(11);
        w.push_u16(0);
        w.push_u16((body.len() as u16 + pad as u16) / 4);
        w.push_raw(body);
        w.push_zero(pad);
        self.client.write_all(w.as_slice())
    }

    fn read_peer_credentials(&mut self) -> (Option<u32>, Option<u32>, Option<u32>) {
        if let Stream::Unix(ref sock) = self.client {
            let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
            let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
            let rc = unsafe {
                libc::getsockopt(
                    sock.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    &mut cred as *mut libc::ucred as *mut libc::c_void,
                    &mut len,
                )
            };
            if rc == 0 {
                return (Some(cred.pid as u32), Some(cred.uid), Some(cred.gid));
            }
        }
        (None, None, None)
    }
}

/// Handshake-fixed facts shared (immutably) with both directions.
#[derive(Clone)]
struct ConnCfg {
    endian: Endian,
    id_base: u32,
    id_mask: u32,
    max_units: u32,
    peer_pid: Option<u32>,
    peer_uid: Option<u32>,
    peer_gid: Option<u32>,
}

impl ConnCfg {
    fn state<'a>(&self, profile: &'a Profile) -> ConnState<'a> {
        ConnState {
            endian: self.endian,
            id_base: self.id_base,
            id_mask: self.id_mask,
            profile,
            peer_pid: self.peer_pid,
            peer_uid: self.peer_uid,
            peer_gid: self.peer_gid,
        }
    }
}

/// The two directions, as free functions so each can own its sockets and only
/// the pending table and BIG-REQUESTS state are shared.
struct Direction;

impl Direction {
    fn client_to_server<P: Policy>(
        mut client: Stream,
        mut server: Stream,
        cfg: ConnCfg,
        profile: Arc<Profile>,
        policy: Arc<Mutex<P>>,
        shared: Arc<Shared>,
    ) {
        let endian = cfg.endian;
        let mut sequence: u16 = 0;
        let mut bigreq_enabled = false;
        let mut request_fds: Vec<i32> = Vec::new();

        loop {
            for fd in request_fds.drain(..) {
                unsafe { libc::close(fd) };
            }
            let head = match socket::recv_fds(&mut client, 4, &mut request_fds) {
                Ok(Some(h)) => h,
                Ok(None) | Err(_) => break,
            };
            let opcode = head[0];
            let minor = head[1];
            let length = endian.u16(&head, 2).unwrap_or(0) as usize;

            let mut full_head = head;

            let body: Vec<u8> = if length == 0 {
                // Claims the BIG-REQUESTS form.  Illegal before BigReqEnable:
                // the server would answer BadLength and resume parsing four
                // bytes in, mid-body, so any bytes that follow would reach it
                // unclassified.  Drop the link rather than guess.
                if !bigreq_enabled {
                    eprintln!("closing a connection: zero-length request before BigReqEnable (possible request smuggling)");
                    break;
                }
                let extra = match socket::recv_fds(&mut client, 4, &mut request_fds) {
                    Ok(Some(e)) => e,
                    _ => break,
                };
                let total_units = endian.u32(&extra, 0).unwrap_or(0) as usize;
                let cap = shared.max_units.load(Ordering::Relaxed) as usize;
                if total_units < 2 || total_units > cap {
                    eprintln!("closing a connection: big request of {total_units} units past the {cap}-unit maximum");
                    break;
                }
                full_head.extend_from_slice(&extra);
                let total = total_units * 4;
                if total > 8 {
                    match socket::recv_fds(&mut client, total - 8, &mut request_fds) {
                        Ok(Some(b)) => b,
                        _ => break,
                    }
                } else {
                    Vec::new()
                }
            } else {
                let cap = shared.max_units.load(Ordering::Relaxed) as usize;
                if length > cap {
                    eprintln!("closing a connection: request of {length} units past the {cap}-unit maximum");
                    break;
                }
                if length > 1 {
                    match socket::recv_fds(&mut client, length * 4 - 4, &mut request_fds) {
                        Ok(Some(b)) => b,
                        _ => break,
                    }
                } else {
                    Vec::new()
                }
            };

            sequence = sequence.wrapping_add(1);

            // BigReqEnable makes the zero-length form legal from here on.  It
            // is recognised in this same thread that reads the next request, so
            // no following big request races the flag.
            if *shared.bigreq_opcode.lock().unwrap() == Some(opcode) && minor == 0 {
                bigreq_enabled = true;
                shared
                    .pending
                    .lock()
                    .unwrap()
                    .insert(sequence, Pending::BigReq);
            }

            Self::learn(endian, &shared.pending, sequence, opcode, &body);

            let state = cfg.state(&profile);
            let replacement = {
                let mut policy = policy.lock().unwrap();
                policy.forward(sequence, &state, opcode, minor, &full_head, &body)
            };

            let outgoing = match replacement {
                Some(bytes) => bytes,
                None => {
                    let mut v = Vec::with_capacity(full_head.len() + body.len());
                    v.extend_from_slice(&full_head);
                    v.extend_from_slice(&body);
                    v
                }
            };
            if socket::send_fds(&mut server, &outgoing, &mut request_fds).is_err() {
                break;
            }
        }
    }

    fn learn(
        endian: Endian,
        pending: &Mutex<HashMap<u16, Pending>>,
        sequence: u16,
        opcode: u8,
        body: &[u8],
    ) {
        let mut pending = pending.lock().unwrap();
        match opcode {
            98 if body.len() >= 4 => {
                let len = endian.u16(body, 0).unwrap_or(0) as usize;
                if let Some(name) = body.get(4..4 + len) {
                    let name = String::from_utf8_lossy(name).into_owned();
                    pending.insert(sequence, Pending::Extension(name));
                }
            }
            16 if body.len() >= 4 => {
                let len = endian.u16(body, 0).unwrap_or(0) as usize;
                if let Some(name) = body.get(4..4 + len) {
                    let name = String::from_utf8_lossy(name).into_owned();
                    pending.insert(sequence, Pending::Intern(name));
                }
            }
            17 if body.len() >= 4 => {
                let atom = endian.u32(body, 0).unwrap_or(0);
                pending.insert(sequence, Pending::AtomName(atom));
            }
            _ => {}
        }
    }

    fn server_to_client<P: Policy>(
        mut server: Stream,
        mut client: Stream,
        cfg: ConnCfg,
        profile: Arc<Profile>,
        policy: Arc<Mutex<P>>,
        shared: Arc<Shared>,
    ) {
        let endian = cfg.endian;
        let mut reply_fds: Vec<i32> = Vec::new();

        loop {
            for fd in reply_fds.drain(..) {
                unsafe { libc::close(fd) };
            }
            let head = match socket::recv_fds(&mut server, 32, &mut reply_fds) {
                Ok(Some(h)) => h,
                Ok(None) | Err(_) => break,
            };
            let kind = head[0];

            if kind == 1 {
                // reply
                let extra = endian.u32(&head, 4).unwrap_or(0) as usize * 4;
                let body = if extra > 0 {
                    match socket::recv_fds(&mut server, extra, &mut reply_fds) {
                        Ok(Some(b)) => b,
                        _ => break,
                    }
                } else {
                    Vec::new()
                };
                let sequence = endian.u16(&head, 2).unwrap_or(0);
                let pend = shared.pending.lock().unwrap().remove(&sequence);
                if let Some(pend) = pend {
                    Self::resolve(endian, &profile, &shared, pend, &head, &body);
                }

                let state = cfg.state(&profile);
                let replacement = {
                    let mut policy = policy.lock().unwrap();
                    policy.substitution(&state, sequence, &head, &body)
                };
                let mut outgoing = Vec::with_capacity(head.len() + body.len());
                match replacement {
                    Some(bytes) => outgoing.extend_from_slice(&bytes),
                    None => {
                        outgoing.extend_from_slice(&head);
                        outgoing.extend_from_slice(&body);
                    }
                }
                if socket::send_fds(&mut client, &outgoing, &mut reply_fds).is_err() {
                    break;
                }
            } else if kind == 35 {
                // generic event (XGE)
                let extra = endian.u32(&head, 4).unwrap_or(0) as usize * 4;
                let body = if extra > 0 {
                    match socket::recv_fds(&mut server, extra, &mut reply_fds) {
                        Ok(Some(b)) => b,
                        _ => break,
                    }
                } else {
                    Vec::new()
                };
                let state = cfg.state(&profile);
                let action = {
                    let mut policy = policy.lock().unwrap();
                    policy.patch_generic_event(&state, &head, &body)
                };
                Self::dispatch_event(action, &head, &body, &mut client, &mut reply_fds);
            } else {
                // error or fixed event
                if kind == 0 {
                    let sequence = endian.u16(&head, 2).unwrap_or(0);
                    shared.pending.lock().unwrap().remove(&sequence);
                    let state = cfg.state(&profile);
                    policy.lock().unwrap().discard_sequence(&state, sequence);
                    if socket::send_fds(&mut client, &head, &mut reply_fds).is_err() {
                        break;
                    }
                } else {
                    let state = cfg.state(&profile);
                    let action = {
                        let mut policy = policy.lock().unwrap();
                        policy.patch_event(&state, &head)
                    };
                    Self::dispatch_event(action, &head, &[], &mut client, &mut reply_fds);
                }
            }
        }
    }

    fn dispatch_event(
        action: EventAction,
        head: &[u8],
        body: &[u8],
        client: &mut Stream,
        reply_fds: &mut Vec<i32>,
    ) {
        match action {
            EventAction::Pass => {
                let mut out = Vec::with_capacity(head.len() + body.len());
                out.extend_from_slice(head);
                out.extend_from_slice(body);
                let _ = socket::send_fds(client, &out, reply_fds);
            }
            EventAction::Drop => {}
            EventAction::Replace(bytes) => {
                let _ = socket::send_fds(client, &bytes, reply_fds);
            }
        }
    }

    fn resolve(
        endian: Endian,
        profile: &Profile,
        shared: &Shared,
        pend: Pending,
        head: &[u8],
        body: &[u8],
    ) {
        match pend {
            Pending::Extension(name) => {
                let present = head[8];
                let opcode = head[9];
                let first_event = head[10];
                if present != 0 {
                    profile.note_extension(opcode, &name, Some(first_event));
                    if name == "BIG-REQUESTS" {
                        *shared.bigreq_opcode.lock().unwrap() = Some(opcode);
                    }
                } else {
                    profile.note_missing_extension(&name);
                }
            }
            Pending::BigReq => {
                // The BigReqEnable reply carries the new, larger maximum
                // request length as a 32-bit count of 4-byte units.
                let new_units = endian.u32(head, 8).unwrap_or(0);
                if new_units != 0 {
                    shared.max_units.store(new_units, Ordering::Relaxed);
                }
            }
            Pending::Intern(name) => {
                let atom = endian.u32(head, 8).unwrap_or(0);
                if atom != 0 {
                    profile.note_atom(atom, &name);
                }
            }
            Pending::AtomName(atom) => {
                let len = endian.u16(head, 8).unwrap_or(0) as usize;
                let name = String::from_utf8_lossy(&body[..len]).into_owned();
                profile.note_atom(atom, &name);
            }
        }
    }
}

/// Constant-time byte equality for cookie comparison.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol;

    #[test]
    fn constant_time_eq_compares() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[test]
    fn reply_requests_table_is_complete() {
        assert!(REPLY_REQUESTS.contains(&73)); // GetImage
        assert!(REPLY_REQUESTS.contains(&43)); // GetInputFocus
        assert!(REPLY_REQUESTS.contains(&98)); // QueryExtension
    }

    #[test]
    fn core_names_resolve() {
        assert_eq!(protocol::core_name(73), Some("GetImage"));
        assert_eq!(protocol::core_name(98), Some("QueryExtension"));
    }
}
