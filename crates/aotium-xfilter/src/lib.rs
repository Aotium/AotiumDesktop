//! Policy-enforcing X11 filtering proxy.
//!
//! Ported from and inspired by [`a-d-j-i/x11_filter`]
//! (<https://github.com/a-d-j-i/x11_filter>) by Andres Adjimann, MIT License.
//! The upstream's two Python files -- `xfilter_core.py` (relay) and
//! `xfilter.py` (policy) -- map onto the Rust modules below, one concern per
//! module.
//!
//! This is the Minecraft fork: the render path (GLX / DRI3 / Present) is open
//! so the game draws with hardware acceleration, the capture path (XTEST /
//! RECORD / MIT-SHM / Composite / DAMAGE / XVideo reads) is closed.
//!
//! ```text
//! wire      byte order + a growable, order-aware buffer (struct.pack's role)
//! xauth     libXau authority files and MIT-MAGIC-COOKIE-1 handling
//! protocol  core request names, resource/atom field offsets, extension minors
//! socket    SCM_RIGHTS fd passthrough, connect/listen, display parsing
//! relay     frame parsing, handshake, BIG-REQUESTS, Connection
//! profile   atom/extension bookkeeping and the own-window model
//! policy    the allowlists and foreign-resource tables
//! judge     per-request and per-extension judgement
//! reply     substituted answers, scrubs, event patching
//! learn     startup atom/opcode learning and the held-open anchor connection
//! server    the proxy's run loop, shared by the CLI and the launcher helper
//! ```

#[cfg(unix)]
pub mod judge;
#[cfg(unix)]
pub mod learn;
#[cfg(unix)]
pub mod policy;
#[cfg(unix)]
pub mod profile;
#[cfg(unix)]
pub mod protocol;
#[cfg(unix)]
pub mod relay;
#[cfg(unix)]
pub mod reply;
#[cfg(unix)]
pub mod server;
#[cfg(unix)]
pub mod socket;
#[cfg(unix)]
pub mod wire;
#[cfg(unix)]
pub mod xauth;
