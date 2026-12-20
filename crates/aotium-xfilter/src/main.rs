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

use std::process::ExitCode;

#[cfg(unix)]
mod cli;

#[cfg(unix)]
fn main() -> ExitCode {
    cli::main()
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("xfilter: the X11 filter is only supported on Unix");
    ExitCode::from(2)
}
