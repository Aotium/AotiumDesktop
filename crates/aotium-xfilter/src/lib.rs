//! Policy-enforcing X11 filtering proxy, ported from `a-d-j-i/x11_filter`.
//!
//! This is the Minecraft fork: the render path (GLX / DRI3 / Present) is open
//! so the game draws with hardware acceleration, the capture path (XTEST /
//! RECORD / MIT-SHM / Composite / DAMAGE / XVideo reads) is closed.  The
//! original is two files -- `xfilter_core.py` (relay) and `xfilter.py`
//! (policy) -- which is the split preserved here, one Rust module each.
//!
//! ```text
//! wire      byte order + a growable, order-aware buffer (struct.pack's role)
//! xauth     libXau authority files and MIT-MAGIC-COOKIE-1 handling
//! protocol  core request names, resource/atom field offsets, extension minors
//! socket    SCM_RIGHTS fd passthrough, connect/listen, display parsing
//! relay     (next) frame parsing, handshake, BIG-REQUESTS, Connection
//! profile   (next) atom/extension bookkeeping and the own-window model
//! policy    (next) the allowlists and foreign-resource tables
//! judge     (next) per-request and per-extension judgement
//! reply     (next) substituted answers, scrubs, event patching
//! learn     (next) startup atom/opcode learning, focus oracle, upstream watch
//! ```

pub mod judge;
pub mod learn;
pub mod policy;
pub mod profile;
pub mod protocol;
pub mod relay;
pub mod reply;
pub mod server;
pub mod socket;
pub mod wire;
pub mod xauth;
