//! Build-time platform gate shared by every workspace crate's build script.
//!
//! Aotium is built and run on GNU/Linux only: the target must be Linux with
//! the GNU libc. Both halves are checked separately:
//!
//! * the host check below runs while the build script is compiled, which is
//!   the earliest point Cargo can be stopped from a build script, and rejects
//!   a non-GNU/Linux machine even when it cross-compiles to a Linux target;
//! * [`require_gnu_linux_target`] runs before the build script does anything
//!   else and rejects every target that is not `linux` + `gnu`, including
//!   musl and Android.

/// Build scripts are always compiled for the host, so `cfg!` here describes
/// the machine doing the build, not the binary being produced.
#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
compile_error!(
    "Aotium can only be built on a GNU/Linux host (target_os = \"linux\", \
     target_env = \"gnu\"); musl and every other libc are unsupported."
);

/// Fail before the build script's own work when the compilation target is not
/// GNU/Linux. `CARGO_CFG_TARGET_*` describes the target being compiled for and
/// is set by Cargo for every build script.
pub fn require_gnu_linux_target() {
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "linux" && target_env == "gnu" {
        return;
    }

    let target = std::env::var("TARGET").unwrap_or_else(|_| "unknown".to_owned());
    panic!(
        "Aotium can only target GNU/Linux (target_os = \"linux\", \
         target_env = \"gnu\"); refusing to build for {target} \
         (target_os = \"{target_os}\", target_env = \"{target_env}\"). \
         musl and every other libc are unsupported."
    );
}
