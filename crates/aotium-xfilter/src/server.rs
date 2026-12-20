//! The proxy's run loop, shared by the standalone `xfilter` command and the
//! launcher's re-exec helper mode.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! [`prepare`] resolves the upstream cookie, learns the server's vocabulary
//! (extension opcodes, gated-selection atom ids, policy atoms) and builds the
//! shared [`Profile`].  [`serve`] accepts client connections on an already
//! bound listener and hands each one to a [`Connection`].

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::judge::{Gate, PolicyConnection};
use crate::learn::{self, Anchor};
use crate::policy;
use crate::profile::Profile;
use crate::relay::Connection;
use crate::socket::{self, Stream, Target};
use crate::xauth;

/// What the server needs to know before it can accept clients.
pub struct Options {
    /// The real display to forward to: `":0"` or `"host:0"`.
    pub upstream_display: String,
    /// Authority file holding the cookie for the upstream display; `None`
    /// falls back to `$XAUTHORITY` then `~/.Xauthority`.
    pub upstream_auth: Option<PathBuf>,
    /// When no cookie is found, proceed with an empty auth payload rather than
    /// failing. The launcher sets this when the host display has no authority
    /// file at all (a server configured to accept local connections without a
    /// cookie).
    pub allow_empty_auth: bool,
    /// `false` is the dry-run mode (log what would be refused, refuse nothing).
    pub enforce: bool,
    pub gate: Gate,
}

/// The vocabulary learned from the upstream server, ready for [`serve`].
pub struct Prepared {
    target: Target,
    upstream_cookie: (Vec<u8>, Vec<u8>),
    extension_map: HashMap<u8, String>,
    denied_set: HashSet<u8>,
    gated_ids: HashSet<u32>,
    profile: Arc<Profile>,
    /// The persistent learning connection. Dropping it would close the proxy's
    /// last client connection to the server -- and an X server resets when its
    /// last client disconnects, throwing away the atom table every id-keyed
    /// rule was resolved against. Held for the life of the proxy.
    _anchor: Anchor,
    pub extension_opcodes: HashMap<u8, String>,
    pub denied_opcodes: HashMap<u8, String>,
}

/// Pick the cookie that authenticates the proxy to the upstream display.
fn pick_upstream_cookie(
    upstream_spec: &str,
    explicit: Option<&std::path::Path>,
    allow_empty: bool,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let display_number = xauth::display_number(upstream_spec);

    // Candidate authority files: the explicit auth file, else $XAUTHORITY then
    // ~/.Xauthority.
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(path) = explicit {
        paths.push(path.to_path_buf());
    } else {
        if let Ok(value) = std::env::var("XAUTHORITY") {
            paths.push(PathBuf::from(value));
        }
        if let Ok(home) = std::env::var("HOME") {
            paths.push(PathBuf::from(home).join(".Xauthority"));
        }
    }

    let mut seen: HashSet<Vec<u8>> = HashSet::new();
    let mut candidates: Vec<Vec<u8>> = Vec::new();
    for path in &paths {
        for cookie in xauth::cookies_for(path, display_number) {
            if seen.insert(cookie.clone()) {
                candidates.push(cookie);
            }
        }
    }

    if candidates.is_empty() {
        if allow_empty {
            return Ok((xauth::COOKIE_NAME.to_vec(), Vec::new()));
        }
        return Err(format!(
            "no MIT-MAGIC-COOKIE-1 for display :{display_number} in {}",
            paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    Ok((xauth::COOKIE_NAME.to_vec(), candidates.remove(0)))
}

/// Resolve the upstream cookie and learn the server's vocabulary.
pub fn prepare(options: &Options) -> Result<Prepared, String> {
    let target = socket::parse_display(&options.upstream_display).map_err(|e| e.to_string())?;
    let upstream_cookie = pick_upstream_cookie(
        &options.upstream_display,
        options.upstream_auth.as_deref(),
        options.allow_empty_auth,
    )?;

    // Learn the server's vocabulary before any client connects.
    let anchor = Anchor::connect(&target, (&upstream_cookie.0, &upstream_cookie.1))
        .map_err(|e| format!("cannot reach the upstream display: {e}"))?;

    let mut all_extensions: Vec<&str> = policy::PASSTHROUGH_EXTENSIONS.to_vec();
    all_extensions.extend(policy::EXTENSION_INSPECTORS.iter().map(|(n, _)| *n));
    let (extension_opcodes, extension_events) =
        learn::learn_extension_opcodes(&anchor, &all_extensions);
    let denied_names: Vec<&str> = policy::KNOWN_DENIED_EXTENSIONS.to_vec();
    let (denied_opcodes, _) = learn::learn_extension_opcodes(&anchor, &denied_names);

    let atom_names = learn::policy_atom_names();
    let policy_atoms = learn::learn_atoms(&anchor, &atom_names);
    let gated_ids = learn::learn_selection_atoms(&anchor, policy::GATED_SELECTIONS);

    // Seed the profile with what we learned.
    let profile = Arc::new(Profile::new());
    for (name, atom) in &policy_atoms {
        profile.note_atom(*atom, name);
    }
    for (opcode, name) in &extension_opcodes {
        profile.note_extension(*opcode, name, extension_events.get(name).copied());
    }

    let extension_map: HashMap<u8, String> = extension_opcodes
        .iter()
        .map(|(op, name)| (*op, name.clone()))
        .collect();
    let denied_set: HashSet<u8> = denied_opcodes.keys().copied().collect();

    Ok(Prepared {
        target,
        upstream_cookie,
        extension_map,
        denied_set,
        gated_ids,
        profile,
        _anchor: anchor,
        extension_opcodes,
        denied_opcodes,
    })
}

/// Accept client connections until the listener fails.  Each connection runs
/// on its own thread; the policy state is per connection, the profile shared.
pub fn serve(
    listener: UnixListener,
    prepared: Prepared,
    expected_cookie: Vec<u8>,
    enforce: bool,
    gate: Gate,
) -> io::Result<()> {
    loop {
        let (client, _) = match listener.accept() {
            Ok(pair) => pair,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let client = Stream::Unix(client);
        let policy_conn = Arc::new(Mutex::new(PolicyConnection::new(
            enforce,
            gate,
            prepared.extension_map.clone(),
            prepared.denied_set.clone(),
            prepared.gated_ids.clone(),
        )));
        let conn = Connection::new(
            client,
            prepared.target.clone(),
            prepared.upstream_cookie.clone(),
            Some(expected_cookie.clone()),
            Arc::clone(&prepared.profile),
            policy_conn,
        );
        std::thread::spawn(move || conn.run());
    }
}

/// Format learned opcodes for the startup log line.
pub fn format_opcodes(opcodes: &HashMap<u8, String>) -> String {
    let mut entries: Vec<(u8, &String)> = opcodes.iter().map(|(op, name)| (*op, name)).collect();
    entries.sort_by_key(|(op, _)| *op);
    if entries.is_empty() {
        return "none".to_string();
    }
    entries
        .iter()
        .map(|(op, name)| format!("{name}={op}"))
        .collect::<Vec<_>>()
        .join(", ")
}
