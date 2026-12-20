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

use std::path::PathBuf;
use std::process::ExitCode;

use aotium_xfilter::judge::Gate;
use aotium_xfilter::server::{self, Options};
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

        let display = display
            .unwrap_or_else(|| socket::free_display(20, 100).unwrap_or_else(|_| ":21".to_string()));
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

    // The cookie clients must present to the proxy's own display.
    let display_number = xauth::display_number(&args.display).to_string();
    let client_cookie = xauth::ensure_cookie(&args.auth, &display_number)
        .map_err(|e| format!("cannot write --auth {}: {e}", args.auth.display()))?;

    let prepared = server::prepare(&Options {
        upstream_display: args.upstream.clone(),
        upstream_auth: args.upstream_auth.clone(),
        allow_empty_auth: false,
        enforce,
        gate: args.gate,
    })?;

    // Listen.
    let (listener, socket_path) = socket::listen(&args.display).map_err(|e| e.to_string())?;

    eprintln!(
        "xfilter: listening on {}, forwarding to {} ({})",
        args.display,
        args.upstream,
        if enforce {
            "enforcing"
        } else {
            "DRY RUN, nothing denied"
        }
    );
    eprintln!(
        "xfilter: denied extensions hold opcodes: {}",
        server::format_opcodes(&prepared.denied_opcodes)
    );
    eprintln!(
        "xfilter: argument-inspected extensions: {}",
        server::format_opcodes(&prepared.extension_opcodes)
    );

    let result = server::serve(listener, prepared, client_cookie, enforce, args.gate);

    // Clean up the listening socket on exit.
    let _ = std::fs::remove_file(&socket_path);
    let _ = std::fs::remove_file(&args.auth);
    result.map_err(|e| e.to_string())
}
