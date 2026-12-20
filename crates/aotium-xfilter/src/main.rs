//! The xfilter command: a policy-enforcing X11 proxy for Minecraft.
//!
//! ```text
//! xfilter --display :21 --auth /tmp/xfr/xa --upstream :0 --upstream-auth ~/.Xauthority
//! XAUTHORITY=/tmp/xfr/xa DISPLAY=:21 ./game
//! ```
//!
//! The policy is default-deny: the render path (GLX/DRI3/Present) is open so
//! the game draws with hardware acceleration, the capture path (XTEST/RECORD/
//! MIT-SHM/Composite/DAMAGE/XVideo reads) is closed.  `--dry-run` records what
//! it would refuse without refusing anything.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use aotium_xfilter::judge::{Gate, PolicyConnection};
use aotium_xfilter::learn::{self, Anchor};
use aotium_xfilter::policy;
use aotium_xfilter::profile::Profile;
use aotium_xfilter::relay::Connection;
use aotium_xfilter::socket;
use aotium_xfilter::xauth;

fn main() -> ExitCode {
    let args = match Args::parse() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("xfilter: {msg}");
            eprintln!("usage: xfilter [--display :N] [--upstream :N] [--auth FILE] [--upstream-auth FILE] [--gate deny|allow] [--dry-run]");
            return ExitCode::from(2);
        }
    };

    if let Err(msg) = run(args) {
        eprintln!("xfilter: {msg}");
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

struct Args {
    display: String,
    upstream: String,
    auth: PathBuf,
    upstream_auth: Option<PathBuf>,
    gate: Gate,
    dry_run: bool,
}

impl Args {
    fn parse() -> Result<Args, String> {
        let mut display: Option<String> = None;
        let mut upstream = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".to_string());
        let mut auth: Option<PathBuf> = None;
        let mut upstream_auth: Option<PathBuf> = None;
        let mut gate = Gate::Deny;
        let mut dry_run = false;

        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            let mut take = |name: &str| -> Result<String, String> {
                it.next().ok_or_else(|| format!("{name} needs a value"))
            };
            match arg.as_str() {
                "--display" => display = Some(take("--display")?),
                "--upstream" => upstream = take("--upstream")?,
                "--auth" => auth = Some(PathBuf::from(take("--auth")?)),
                "--upstream-auth" => upstream_auth = Some(PathBuf::from(take("--upstream-auth")?)),
                "--gate" => {
                    gate = match take("--gate")?.as_str() {
                        "deny" => Gate::Deny,
                        "allow" => Gate::Allow,
                        other => return Err(format!("--gate must be deny or allow, got {other}")),
                    }
                }
                "--dry-run" => dry_run = true,
                other => return Err(format!("unknown argument: {other}")),
            }
        }

        let display = display.unwrap_or_else(|| socket::free_display(20, 100).unwrap_or_else(|_| ":21".to_string()));
        let auth = auth.unwrap_or_else(|| {
            // A private temp authority, removed on exit.
            std::env::temp_dir().join(format!("xfilter-display-{}", std::process::id()))
        });

        Ok(Args {
            display,
            upstream,
            auth,
            upstream_auth,
            gate,
            dry_run,
        })
    }
}

fn run(args: Args) -> Result<(), String> {
    let enforce = !args.dry_run;

    // Resolve the upstream target and cookie.
    let target = socket::parse_display(&args.upstream).map_err(|e| e.to_string())?;
    let upstream_cookie = pick_upstream_cookie(&args.upstream, args.upstream_auth.as_deref())?;

    // The cookie clients must present to the proxy's own display.
    let display_number = xauth::display_number(&args.display).to_string();
    let client_cookie = mint_client_cookie(&args.auth, &display_number)?;

    // Learn the server's vocabulary before any client connects.
    let anchor = Anchor::connect(&target, (&upstream_cookie.0, &upstream_cookie.1))
        .map_err(|e| format!("cannot reach the upstream display: {e}"))?;

    let mut all_extensions: Vec<&str> = policy::PASSTHROUGH_EXTENSIONS.to_vec();
    all_extensions.extend(policy::EXTENSION_INSPECTORS.iter().map(|(n, _)| *n));
    let (extension_opcodes, extension_events) = learn::learn_extension_opcodes(&anchor, &all_extensions);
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

    // Listen.
    let (listener, socket_path) = socket::listen(&args.display).map_err(|e| e.to_string())?;

    eprintln!(
        "xfilter: listening on {}, forwarding to {} ({})",
        args.display,
        args.upstream,
        if enforce { "enforcing" } else { "DRY RUN, nothing denied" }
    );
    eprintln!("xfilter: denied extensions hold opcodes: {}",
        format_opcodes(&denied_opcodes));
    eprintln!("xfilter: argument-inspected extensions: {}",
        format_opcodes(&extension_opcodes));

    let denied_set: HashSet<u8> = denied_opcodes.keys().copied().collect();
    let extension_map: HashMap<u8, String> = extension_opcodes
        .iter()
        .map(|(op, name)| (*op, name.clone()))
        .collect();

    // Accept loop.
    loop {
        let (client, _) = match listener.accept() {
            Ok(c) => c,
            Err(_) => break,
        };
        let client = socket::Stream::Unix(client);
        let policy_conn = Arc::new(Mutex::new(PolicyConnection::new(
            enforce,
            args.gate,
            extension_map.clone(),
            denied_set.clone(),
            gated_ids.clone(),
        )));
        let conn = Connection::new(
            client,
            target.clone(),
            upstream_cookie.clone(),
            Some(client_cookie.clone()),
            Arc::clone(&profile),
            policy_conn,
        );
        std::thread::spawn(move || conn.run());
    }

    // Clean up the listening socket on exit.
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&args.auth);
    Ok(())
}

fn format_opcodes(opcodes: &HashMap<u8, String>) -> String {
    let mut v: Vec<(u8, &String)> = opcodes.iter().map(|(op, name)| (*op, name)).collect();
    v.sort_by_key(|(op, _)| *op);
    if v.is_empty() {
        return "none".to_string();
    }
    v.iter()
        .map(|(op, name)| format!("{name}={op}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Pick the cookie that authenticates us to the upstream display.
fn pick_upstream_cookie(
    upstream_spec: &str,
    explicit: Option<&std::path::Path>,
) -> Result<(Vec<u8>, Vec<u8>), String> {
    let display_number = xauth::display_number(upstream_spec);

    // Candidate authority files: the explicit --upstream-auth, else $XAUTHORITY
    // then ~/.Xauthority.
    let mut paths: Vec<PathBuf> = Vec::new();
    if let Some(p) = explicit {
        paths.push(p.to_path_buf());
    } else {
        if let Ok(x) = std::env::var("XAUTHORITY") {
            paths.push(PathBuf::from(x));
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
        return Err(format!(
            "no MIT-MAGIC-COOKIE-1 for display :{display_number} in {} (check --upstream and --upstream-auth)",
            paths
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }

    Ok((xauth::COOKIE_NAME.to_vec(), candidates.remove(0)))
}

/// Mint (or reuse) the cookie clients must present to the proxy's display.
fn mint_client_cookie(auth_path: &std::path::Path, display_number: &str) -> Result<Vec<u8>, String> {
    let existing = xauth::cookies_for(auth_path, display_number);
    if let Some(cookie) = existing.into_iter().next() {
        return Ok(cookie);
    }
    let cookie = xauth::random_cookie().map_err(|e| e.to_string())?;
    xauth::write_xauth_entry(auth_path, display_number, xauth::COOKIE_NAME, &cookie)
        .map_err(|e| format!("cannot write --auth {}: {e}", auth_path.display()))?;
    Ok(cookie.to_vec())
}