# bwrap-rs (vendored)

This directory contains the Rust crates from
[bramheerink/bwrap-rs](https://github.com/bramheerink/bwrap-rs) used to run
Minecraft inside a bubblewrap sandbox on Linux.

- Upstream: <https://github.com/bramheerink/bwrap-rs>
- Commit: `8659442f885ef6e78d53e144f9e181341f3845b7`
- Version: `0.1.5-alpha`
- License: **LGPL-2.1-or-later** (see `LICENSE` in this directory)

Vendored contents: the workspace manifest, `crates/bwrap-core`,
`crates/bwrap-sys`, `crates/bwrap-cli`, and upstream documentation
(`README.md`, `CHANGELOG.md`, `DIFFERENCES.md`, `ROADMAP.md`,
`THREAT-MODEL.md`, `SECURITY.md`, `LICENSE`, `clippy.toml`, `deny.toml`).
The fuzzing harness, upstream shell/Vm test suites and release tooling were not
copied. Local change: added the internal `SetupOp::HardenedProc` operation, which
tries to mount a fresh read-only `hidepid=invisible` procfs (falling back to the
numeric `hidepid=2` spelling on kernels older than 5.8, which only parse the
number). Inside a pid namespace it retries a fresh read-only procfs without
`hidepid` if the kernel refuses that option; without a pid namespace it falls
back to a read-only bind of the host procfs.

Local change: `drop_privs` keeps the helper monitor and sandbox pid-1 reaper
non-dumpable (`PR_SET_DUMPABLE=0`) instead of marking them dumpable, so
`/proc/<pid>/mem` and similar same-UID introspection stay unavailable to the
sandbox. The game process regains normal dumpability on `exec`.
