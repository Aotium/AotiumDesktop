//! Run the game inside a bubblewrap sandbox on Linux.
//!
//! The launcher itself is multi-threaded (GPUI, Tokio, workers), while bwrap-rs
//! is a process-level sandbox launcher: it changes signal state, the fd table,
//! the environment and finally `exec`s the target. It therefore cannot run on
//! the launcher's main thread or inside the GUI process. On Linux the launcher
//! re-executes its own executable with [`HELPER_ARG`], and that fresh,
//! single-threaded helper builds and enters the sandbox.
//!
//! Networking is deliberately left in the host namespace: Minecraft's LAN
//! discovery and multiplayer servers need the normal network. Filesystem access
//! is restricted to the game's assets, libraries, the selected version folder,
//! the selected Java runtime and the read-only system/runtime paths needed to
//! start the JVM and display the game. The launcher's data root, user home,
//! credentials and other versions are not mounted.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::FileTypeExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bwrap_core::privs::StartupPrivs;
use bwrap_core::run::{run, ExecutionPlan};
use bwrap_core::types::{
    BindKind, Config, HostPath, Mode, OnMissing, SandboxPath, SeccompSource, SetupOp,
};
use bwrap_core::userns::SystemUsernsProbe;
use bwrap_sys::fd::FdTable;

/// Internal argv marker that turns the launcher executable into the sandbox
/// helper process. It is handled before GPUI and every other thread start.
pub const HELPER_ARG: &str = "--aotium-bwrap-helper";

/// Marker argument gamescope passes to stage one of the helper. It must not
/// start with `-`: gamescope reparses its argv with getopt after `--`, and a
/// leading-dash child argument is rejected as an unknown gamescope option.
const GAMESCOPE_HELPER_ARG: &str = "aotium-gamescope-helper";

/// Host display/audio paths computed once by the launcher. The helper mounts
/// these paths and never reads or filters the environment itself.
#[derive(Debug, Default, Clone)]
struct DisplayPlan {
    wayland_host: Option<PathBuf>,
    wayland_display: Option<OsString>,
    x11_host: Option<PathBuf>,
    x11_display: Option<OsString>,
    xauthority: Option<PathBuf>,
    pulse_host: Option<PathBuf>,
    pipewire_host: Option<PathBuf>,
    pulse_cookie: Option<PathBuf>,
}

/// Arguments passed from the launcher to the helper process.
struct Request {
    die_with_parent: bool,
    /// Block connections to abstract Unix sockets created outside this Landlock
    /// domain. Used for the private-Xwayland path so the host X server's
    /// abstract socket cannot be reached; direct host-X11 fallback leaves it
    /// off because it needs that socket.
    isolate_abstract_unix: bool,
    root: PathBuf,
    version: OsString,
    cwd: PathBuf,
    display: DisplayPlan,
    exe: OsString,
    args: Vec<OsString>,
}

fn optional_path(value: OsString) -> Option<PathBuf> {
    if value.is_empty() {
        None
    } else {
        Some(PathBuf::from(value))
    }
}

fn optional_os(value: OsString) -> Option<OsString> {
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// Handle the hidden helper mode at the very start of `main`.
///
/// Returns `Some(exit_code)` when this process was started as the sandbox
/// helper, `None` for a normal launcher start.
pub fn run_helper_if_requested() -> Option<i32> {
    let mut argv = std::env::args_os();
    let program = argv.next();
    if program.as_deref() == Some(OsStr::new(HELPER_ARG)) {
        return Some(run_helper());
    }
    // Gamescope cannot set argv[0] for its child, so it starts the launcher
    // binary with the marker as the first argument. Clean the environment and
    // re-exec with the marker as argv[0] before bwrap mounts /proc, keeping
    // `/proc/1/cmdline` and `/proc/1/environ` identical to the direct path.
    if argv.next().as_deref() == Some(OsStr::new(GAMESCOPE_HELPER_ARG)) {
        return Some(run_gamescope_helper());
    }
    None
}

/// Stage one of the Gamescope launch: strip the host environment, replace the
/// host display plan with Gamescope's private Xwayland, then re-exec the helper
/// with [`HELPER_ARG`] as argv[0]. The request moves across the exec through a
/// memfd on stdin, so no command-line argument carries the game command.
fn run_gamescope_helper() -> i32 {
    let mut request_bytes = Vec::new();
    if let Err(error) = std::io::stdin().read_to_end(&mut request_bytes) {
        eprintln!("aotium sandbox: reading request: {error}");
        return 2;
    }
    let mut request = match parse_request(&request_bytes) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("aotium sandbox: {error}");
            return 2;
        }
    };
    let display = match std::env::var_os("DISPLAY") {
        Some(display) if !display.is_empty() => display,
        _ => {
            eprintln!("aotium sandbox: gamescope did not set DISPLAY");
            return 2;
        }
    };
    let Some(socket) = x11_socket_for(&display) else {
        eprintln!("aotium sandbox: gamescope X11 socket is missing");
        return 2;
    };
    request.display = private_gamescope_display(request.display, display, socket);
    let encoded = encode_request(&request);
    let file = match create_config_memfd(&encoded) {
        Ok(file) => file,
        Err(error) => {
            eprintln!("aotium sandbox: creating helper config: {error}");
            return 2;
        }
    };
    let version = request.version.to_string_lossy();
    let env = sanitized_env(&request.root, &version, &request.display);
    let mut command = Command::new("/proc/self/exe");
    command.arg0(HELPER_ARG);
    command.env_clear();
    command.envs(env);
    command.stdin(Stdio::from(file));
    let error = command.exec();
    eprintln!("aotium sandbox: re-exec failed: {error}");
    1
}

/// Replace whatever host display the launcher passed with the private Xwayland
/// Gamescope put in this process's environment. Host X11/Wayland fields and the
/// host Xauthority are dropped; audio paths stay as the launcher computed them.
fn private_gamescope_display(
    inherited: DisplayPlan,
    _display: OsString,
    socket: PathBuf,
) -> DisplayPlan {
    DisplayPlan {
        wayland_host: None,
        wayland_display: None,
        // Point libxcb at the filesystem socket directly. Without this it tries
        // the abstract socket first; the Landlock scope below rejects that
        // with EPERM and libxcb does not retry the filesystem path on EPERM.
        x11_display: Some(socket.as_os_str().to_os_string()),
        x11_host: Some(socket),
        xauthority: None,
        pulse_host: inherited.pulse_host,
        pipewire_host: inherited.pipewire_host,
        pulse_cookie: inherited.pulse_cookie,
    }
}

/// Put the helper request on a fresh seekable memfd for the re-exec stdin.
fn create_config_memfd(bytes: &[u8]) -> std::io::Result<std::fs::File> {
    let name = c"aotium-helper-config";
    // SAFETY: `name` is a valid NUL-terminated C string.
    let raw = unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the syscall returned a fresh owned file descriptor.
    let mut file = unsafe { std::fs::File::from_raw_fd(raw as i32) };
    file.write_all(bytes)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

fn encode_os(out: &mut Vec<u8>, value: &OsStr) {
    let bytes = value.as_bytes();
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

fn encode_request(request: &Request) -> Vec<u8> {
    let mut out = Vec::new();
    out.push(u8::from(request.die_with_parent));
    out.push(u8::from(request.isolate_abstract_unix));
    encode_os(&mut out, request.root.as_os_str());
    encode_os(&mut out, &request.version);
    encode_os(&mut out, request.cwd.as_os_str());
    encode_os(
        &mut out,
        request
            .display
            .wayland_host
            .as_deref()
            .map_or(OsStr::new(""), Path::as_os_str),
    );
    encode_os(
        &mut out,
        request
            .display
            .wayland_display
            .as_deref()
            .unwrap_or(OsStr::new("")),
    );
    encode_os(
        &mut out,
        request
            .display
            .x11_host
            .as_deref()
            .map_or(OsStr::new(""), Path::as_os_str),
    );
    encode_os(
        &mut out,
        request
            .display
            .xauthority
            .as_deref()
            .map_or(OsStr::new(""), Path::as_os_str),
    );
    encode_os(
        &mut out,
        request
            .display
            .pulse_host
            .as_deref()
            .map_or(OsStr::new(""), Path::as_os_str),
    );
    encode_os(
        &mut out,
        request
            .display
            .pipewire_host
            .as_deref()
            .map_or(OsStr::new(""), Path::as_os_str),
    );
    encode_os(
        &mut out,
        request
            .display
            .pulse_cookie
            .as_deref()
            .map_or(OsStr::new(""), Path::as_os_str),
    );
    encode_os(&mut out, &request.exe);
    out.extend_from_slice(&(request.args.len() as u32).to_le_bytes());
    for arg in &request.args {
        encode_os(&mut out, arg);
    }
    out
}

fn take_bytes<'a>(bytes: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], String> {
    let end = pos
        .checked_add(len)
        .filter(|end| *end <= bytes.len())
        .ok_or_else(|| "sandbox helper: truncated request".to_string())?;
    let slice = &bytes[*pos..end];
    *pos = end;
    Ok(slice)
}

fn take_os(bytes: &[u8], pos: &mut usize) -> Result<OsString, String> {
    let raw = take_bytes(bytes, pos, 4)?;
    let len = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    Ok(OsString::from_vec(take_bytes(bytes, pos, len)?.to_vec()))
}

fn parse_request(bytes: &[u8]) -> Result<Request, String> {
    let mut pos = 0usize;
    let die_with_parent = *take_bytes(bytes, &mut pos, 1)?
        .first()
        .ok_or_else(|| "sandbox helper: truncated request".to_string())?
        != 0;
    let isolate_abstract_unix = *take_bytes(bytes, &mut pos, 1)?
        .first()
        .ok_or_else(|| "sandbox helper: truncated request".to_string())?
        != 0;
    let root = PathBuf::from(take_os(bytes, &mut pos)?);
    let version = take_os(bytes, &mut pos)?;
    let cwd = PathBuf::from(take_os(bytes, &mut pos)?);
    let wayland_host = optional_path(take_os(bytes, &mut pos)?);
    let wayland_display = optional_os(take_os(bytes, &mut pos)?);
    let x11_host = optional_path(take_os(bytes, &mut pos)?);
    let xauthority = optional_path(take_os(bytes, &mut pos)?);
    let pulse_host = optional_path(take_os(bytes, &mut pos)?);
    let pipewire_host = optional_path(take_os(bytes, &mut pos)?);
    let pulse_cookie = optional_path(take_os(bytes, &mut pos)?);
    let exe = take_os(bytes, &mut pos)?;
    let count_raw = take_bytes(bytes, &mut pos, 4)?;
    let count =
        u32::from_le_bytes([count_raw[0], count_raw[1], count_raw[2], count_raw[3]]) as usize;
    let mut args = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        args.push(take_os(bytes, &mut pos)?);
    }
    Ok(Request {
        die_with_parent,
        isolate_abstract_unix,
        root,
        version,
        cwd,
        display: DisplayPlan {
            wayland_host,
            wayland_display,
            x11_host,
            x11_display: None,
            xauthority,
            pulse_host,
            pipewire_host,
            pulse_cookie,
        },
        exe,
        args,
    })
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn run_helper() -> i32 {
    // Undo the Rust runtime's SIGPIPE/SIGCHLD changes before anything else,
    // matching the startup order of bwrap-rs's own CLI.
    bwrap_sys::process::reset_runtime_signal_state();
    let mut request_bytes = Vec::new();
    if let Err(error) = std::io::stdin().read_to_end(&mut request_bytes) {
        eprintln!("aotium sandbox: reading request: {error}");
        return 2;
    }
    let request = match parse_request(&request_bytes) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("aotium sandbox: {error}");
            return 2;
        }
    };
    // The stdin pipe carried the request; give the game a quiet /dev/null.
    if let Ok(devnull) = std::fs::File::open("/dev/null") {
        let _ = unsafe { libc::dup2(devnull.as_raw_fd(), 0) };
    }
    let privs = match StartupPrivs::acquire() {
        Ok(privs) => privs,
        Err(error) => {
            eprintln!("aotium sandbox: {error}");
            return 1;
        }
    };
    let mut fds = match FdTable::acquire() {
        Some(fds) => fds,
        None => {
            eprintln!("aotium sandbox: fd table already exists");
            return 1;
        }
    };
    let config = match build_config(&request) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("aotium sandbox: {error}");
            return 1;
        }
    };
    let plan = match ExecutionPlan::new(config, privs, &SystemUsernsProbe) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("aotium sandbox: {error}");
            return 1;
        }
    };
    if request.isolate_abstract_unix {
        if let Err(error) = restrict_abstract_unix_sockets() {
            eprintln!("aotium sandbox: {error}");
            return 1;
        }
    }
    match run(&plan, &mut fds) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("aotium sandbox: {error}");
            1
        }
    }
}

#[repr(C)]
struct LandlockRulesetAttr {
    handled_access_fs: u64,
    handled_access_net: u64,
    scoped: u64,
}

const LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET: u64 = 1 << 0;

fn create_abstract_socket_ruleset() -> std::io::Result<RawFd> {
    let attr = LandlockRulesetAttr {
        handled_access_fs: 0,
        handled_access_net: 0,
        scoped: LANDLOCK_SCOPE_ABSTRACT_UNIX_SOCKET,
    };
    // SAFETY: `attr` is a valid pointer to the documented Landlock ruleset
    // attribute structure and the size matches the kernel ABI.
    let raw = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            &attr as *const LandlockRulesetAttr,
            std::mem::size_of::<LandlockRulesetAttr>(),
            0u32,
        )
    };
    if raw < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(raw as RawFd)
}

/// Whether this kernel supports scoped isolation of abstract Unix sockets.
pub fn abstract_unix_socket_isolation_supported() -> bool {
    match create_abstract_socket_ruleset() {
        Ok(fd) => {
            // SAFETY: the fd came from landlock_create_ruleset and is owned here.
            unsafe { libc::close(fd) };
            true
        }
        Err(_) => false,
    }
}

/// Restrict this process and its descendants from connecting to abstract Unix
/// sockets created outside its Landlock domain. Filesystem Unix sockets are
/// unaffected, so the mounted private Xwayland/audio sockets still work while
/// the host X server's abstract socket is denied.
fn restrict_abstract_unix_sockets() -> Result<(), String> {
    let fd = create_abstract_socket_ruleset()
        .map_err(|error| format!("creating Landlock ruleset: {error}"))?;
    // SAFETY: prctl with PR_SET_NO_NEW_PRIVS only sets a process flag; Landlock
    // requires it before restricting the process.
    let no_new_privs = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    if no_new_privs != 0 {
        let error = std::io::Error::last_os_error();
        // SAFETY: fd is owned here.
        unsafe { libc::close(fd) };
        return Err(format!("setting no_new_privs: {error}"));
    }
    // SAFETY: `fd` is a valid Landlock ruleset descriptor and flags is zero.
    let restricted = unsafe { libc::syscall(libc::SYS_landlock_restrict_self, fd, 0u32) };
    let error = if restricted != 0 {
        Some(std::io::Error::last_os_error())
    } else {
        None
    };
    // SAFETY: fd is owned here and Landlock has already consumed its reference.
    unsafe { libc::close(fd) };
    if let Some(error) = error {
        return Err(format!("restricting abstract Unix sockets: {error}"));
    }
    Ok(())
}

fn host_path(option: &str, path: &Path) -> bwrap_core::Result<HostPath> {
    HostPath::parse(option, path.as_os_str())
}

fn sandbox_path(option: &str, path: &Path) -> bwrap_core::Result<SandboxPath> {
    SandboxPath::parse(option, path.as_os_str())
}

fn push_bind(
    ops: &mut Vec<SetupOp>,
    src: &Path,
    dest: &Path,
    kind: BindKind,
    missing: OnMissing,
) -> bwrap_core::Result<()> {
    ops.push(SetupOp::Bind {
        src: host_path("--bind", src)?,
        dest: sandbox_path("--bind", dest)?,
        kind,
        missing,
    });
    Ok(())
}

fn push_bind_try(
    ops: &mut Vec<SetupOp>,
    src: &Path,
    dest: &Path,
    kind: BindKind,
) -> bwrap_core::Result<()> {
    push_bind(ops, src, dest, kind, OnMissing::Skip)
}

fn exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn push_dir(ops: &mut Vec<SetupOp>, path: &Path, mode: u16) -> bwrap_core::Result<()> {
    ops.push(SetupOp::Dir {
        dest: sandbox_path("--dir", path)?,
        perms: Mode::from_bits(mode),
    });
    Ok(())
}

fn push_system_mounts(ops: &mut Vec<SetupOp>) -> bwrap_core::Result<()> {
    // Read-only system tree. The host root is never bind-mounted: bwrap starts
    // with an empty tmpfs root, and only these entries appear in it.
    if Path::new("/usr").is_dir() {
        push_bind(
            ops,
            Path::new("/usr"),
            Path::new("/usr"),
            BindKind::ReadOnly,
            OnMissing::Fail,
        )?;
    }
    for link in ["/bin", "/sbin", "/lib", "/lib64", "/lib32"] {
        let path = Path::new(link);
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(path).unwrap_or_else(|_| PathBuf::from("usr/lib"));
            ops.push(SetupOp::Symlink {
                target: host_path("--symlink", &target)?,
                dest: sandbox_path("--symlink", path)?,
            });
        } else if meta.is_dir() {
            push_bind(ops, path, path, BindKind::ReadOnly, OnMissing::Fail)?;
        }
    }

    // Only the host configuration needed by the JVM, graphics, fonts, audio and
    // DNS is visible. Other /etc files stay denied.
    for path in [
        "/etc/ld.so.cache",
        "/etc/ld.so.conf",
        "/etc/ld.so.conf.d",
        "/etc/ssl",
        "/etc/ca-certificates",
        "/etc/fonts",
        "/etc/localtime",
        "/etc/nsswitch.conf",
        "/etc/hosts",
        "/etc/resolv.conf",
        "/etc/host.conf",
        "/etc/gai.conf",
        "/etc/protocols",
        "/etc/services",
        "/etc/mime.types",
        "/etc/pulse",
        "/etc/alsa",
        "/etc/asound.conf",
        "/etc/openal",
        "/etc/drirc",
        "/etc/vulkan",
        "/etc/OpenCL",
        "/etc/nvidia",
    ] {
        let source = Path::new(path);
        if exists(source) {
            push_bind_try(ops, source, source, BindKind::ReadOnly)?;
        }
    }

    if Path::new("/sys").is_dir() {
        push_bind_try(
            ops,
            Path::new("/sys"),
            Path::new("/sys"),
            BindKind::ReadOnly,
        )?;
        // /sys/fs exposes host kernel filesystems: cgroup hierarchy, bpf, fuse,
        // pstore, etc. Games never need it, but its presence leaks host state
        // and may expose privileged interfaces. Mask the whole subtree with an
        // empty read-only tmpfs (this also hides /sys/fs/cgroup).
        if Path::new("/sys/fs").is_dir() {
            ops.push(SetupOp::Tmpfs {
                dest: sandbox_path("--tmpfs", Path::new("/sys/fs"))?,
                perms: Mode::from_bits(0o555),
                size: None,
            });
            ops.push(SetupOp::RemountRo {
                dest: sandbox_path("--remount-ro", Path::new("/sys/fs"))?,
            });
        }
    }

    Ok(())
}

fn push_device_mounts(ops: &mut Vec<SetupOp>) -> bwrap_core::Result<()> {
    ops.push(SetupOp::Dev {
        dest: sandbox_path("--dev", Path::new("/dev"))?,
    });
    // Sound device nodes are deliberately not exposed. Audio can still reach
    // the host through the PulseAudio/PipeWire sockets when present, while the
    // game has no direct ALSA/hardware access.
    let input = Path::new("/dev/input");
    if exists(input) {
        push_bind_try(ops, input, input, BindKind::Dev)?;
    }
    // Only render nodes: card0/modesetting nodes are not needed by the game
    // and would allow more GPU control than render-only workloads require.
    if let Ok(entries) = std::fs::read_dir("/dev/dri") {
        let mut render_nodes: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("renderD"))
                    && std::fs::metadata(path)
                        .map(|meta| meta.file_type().is_char_device())
                        .unwrap_or(false)
            })
            .collect();
        render_nodes.sort();
        if !render_nodes.is_empty() {
            for node in render_nodes {
                push_bind_try(ops, &node, &node, BindKind::Dev)?;
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir("/dev") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if name.to_string_lossy().starts_with("nvidia") {
                let path = entry.path();
                if exists(&path) {
                    push_bind_try(ops, &path, &path, BindKind::Dev)?;
                }
            }
        }
    }
    // Deny /dev/shm entirely: mount an empty, mode-0000 tmpfs over the
    // placeholder created by setup_dev, then make it read-only. Games cannot
    // read, list, create, or share anything through it.
    ops.push(SetupOp::Tmpfs {
        dest: sandbox_path("--tmpfs", Path::new("/dev/shm"))?,
        perms: Mode::from_bits(0o000),
        size: None,
    });
    ops.push(SetupOp::RemountRo {
        dest: sandbox_path("--remount-ro", Path::new("/dev/shm"))?,
    });
    Ok(())
}

fn x11_socket_for(display: &OsStr) -> Option<PathBuf> {
    let display = display.to_string_lossy();
    let rest = display.rsplit_once(':')?.1;
    let number: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if number.is_empty() {
        return None;
    }
    let socket = PathBuf::from(format!("/tmp/.X11-unix/X{number}"));
    exists(&socket).then_some(socket)
}

/// Inspect the launcher's host environment once and derive both the display
/// mounts and the sanitized environment handed to the helper.
fn detect_display_plan() -> DisplayPlan {
    let original_runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    let mut plan = DisplayPlan::default();

    // Wayland first: it has no protocol for global screen capture or input
    // injection. When a Wayland socket is available we deliberately do NOT
    // expose X11/XWayland at all, even if DISPLAY is also set.
    if let Some(runtime) = original_runtime.as_ref() {
        if let Some(display) = std::env::var_os("WAYLAND_DISPLAY") {
            let display_path = PathBuf::from(&display);
            let host_socket = if display_path.is_absolute() {
                display_path.clone()
            } else {
                runtime.join(&display_path)
            };
            if exists(&host_socket) {
                plan.wayland_host = Some(host_socket.clone());
                plan.wayland_display = Some(if display_path.is_absolute() {
                    host_socket
                        .file_name()
                        .map(OsString::from)
                        .unwrap_or(display)
                } else {
                    display
                });
            }
        }
    }

    if plan.wayland_host.is_none() {
        if let Some(display) = std::env::var_os("DISPLAY") {
            if let Some(socket) = x11_socket_for(&display) {
                plan.x11_host = Some(socket);
                plan.x11_display = Some(display);
                let authority = std::env::var_os("XAUTHORITY")
                    .map(PathBuf::from)
                    .or_else(|| {
                        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".Xauthority"))
                    });
                if let Some(authority) = authority.filter(|path| exists(path)) {
                    plan.xauthority = Some(authority);
                }
            }
        }
    }

    if let Some(runtime) = original_runtime.as_ref() {
        let pulse = runtime.join("pulse/native");
        if exists(&pulse) {
            plan.pulse_host = Some(pulse);
        }
        let pipewire = runtime.join("pipewire-0");
        if exists(&pipewire) {
            plan.pipewire_host = Some(pipewire);
        }
        let cookie = std::env::var_os("PULSE_COOKIE")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("XDG_CONFIG_HOME")
                    .map(PathBuf::from)
                    .or_else(|| {
                        std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config"))
                    })
                    .map(|base| base.join("pulse").join("cookie"))
            });
        if let Some(cookie) = cookie.filter(|path| exists(path)) {
            plan.pulse_cookie = Some(cookie);
        }
    }
    plan
}

/// Environment for both the helper process and the sandboxed JVM. It is built
/// in the launcher before the helper starts, so even the sandbox's pid-1 reaper
/// never carries the launcher's original environment in `/proc/1/environ`.
fn sanitized_env(root: &Path, version: &str, plan: &DisplayPlan) -> Vec<(OsString, OsString)> {
    let runtime_dir = PathBuf::from("/tmp/.aotium-runtime");
    let version_dir = absolute(root).join("versions").join(version);
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    let pair = |name: &str, value: &OsStr| (OsString::from(name), value.to_os_string());
    env.push(pair("HOME", version_dir.as_os_str()));
    env.push(pair("TMPDIR", OsStr::new("/tmp")));
    env.push(pair("XDG_RUNTIME_DIR", runtime_dir.as_os_str()));
    env.push(pair("PATH", OsStr::new("/usr/local/bin:/usr/bin:/bin")));
    for name in ["LANG", "LC_ALL", "LC_CTYPE", "TZ"] {
        if let Some(value) = std::env::var_os(name) {
            env.push((OsString::from(name), value));
        }
    }
    if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
        env.push(pair("LANG", OsStr::new("C.UTF-8")));
    }
    if plan.wayland_host.is_some() {
        if let Some(display) = &plan.wayland_display {
            env.push((OsString::from("WAYLAND_DISPLAY"), display.clone()));
        }
    } else if plan.x11_host.is_some() {
        if let Some(display) = &plan.x11_display {
            env.push((OsString::from("DISPLAY"), display.clone()));
        }
        if plan.xauthority.is_some() {
            env.push(pair(
                "XAUTHORITY",
                runtime_dir.join("Xauthority").as_os_str(),
            ));
        }
    }
    if plan.pulse_host.is_some() {
        let server = format!("unix:{}", runtime_dir.join("pulse/native").display());
        env.push(pair("PULSE_SERVER", OsStr::new(&server)));
    }
    if plan.pulse_cookie.is_some() {
        env.push(pair(
            "PULSE_COOKIE",
            runtime_dir.join("pulse-cookie").as_os_str(),
        ));
    }
    env
}

fn push_display_mounts(
    ops: &mut Vec<SetupOp>,
    runtime_dir: &Path,
    display: &DisplayPlan,
) -> bwrap_core::Result<()> {
    // Wayland socket.
    if let (Some(host_socket), Some(display_name)) =
        (&display.wayland_host, &display.wayland_display)
    {
        let target = runtime_dir.join(display_name);
        if let Some(parent) = target.parent() {
            let relative = parent.strip_prefix(runtime_dir).unwrap_or(Path::new(""));
            if !relative.as_os_str().is_empty() {
                push_dir(ops, parent, 0o700)?;
            }
        }
        push_bind_try(ops, host_socket, &target, BindKind::ReadWrite)?;
    }

    // X11 fallback: only the one display socket and its authority cookie.
    if let Some(socket) = &display.x11_host {
        push_dir(ops, Path::new("/tmp/.X11-unix"), 0o1777)?;
        push_bind_try(ops, socket, socket, BindKind::ReadWrite)?;
        if let Some(authority) = &display.xauthority {
            let target = runtime_dir.join("Xauthority");
            push_bind_try(ops, authority, &target, BindKind::ReadOnly)?;
        }
    }

    // PulseAudio/PipeWire sockets and cookie.
    if let Some(host_socket) = &display.pulse_host {
        let target = runtime_dir.join("pulse/native");
        if let Some(parent) = target.parent() {
            push_dir(ops, parent, 0o700)?;
        }
        push_bind_try(ops, host_socket, &target, BindKind::ReadWrite)?;
    }
    if let Some(host_socket) = &display.pipewire_host {
        push_bind_try(
            ops,
            host_socket,
            &runtime_dir.join("pipewire-0"),
            BindKind::ReadWrite,
        )?;
    }
    if let Some(cookie) = &display.pulse_cookie {
        push_bind_try(
            ops,
            cookie,
            &runtime_dir.join("pulse-cookie"),
            BindKind::ReadOnly,
        )?;
    }
    Ok(())
}

fn is_within(path: &Path, prefix: &Path) -> bool {
    path.starts_with(prefix)
}

fn push_launcher_assets(
    ops: &mut Vec<SetupOp>,
    root: &Path,
    version_dir: &Path,
    exe: &Path,
    args: &[OsString],
) -> bwrap_core::Result<()> {
    // Launcher-owned Java agents live outside the allowed game data tree (for
    // example the 26.x fast-menu agent in data/cache). They are exact,
    // read-only launcher files, never a directory the game can enumerate.
    let allowed = [
        root.join("assets"),
        root.join("libraries"),
        version_dir.to_path_buf(),
    ];
    let mut mount_file = |path: &Path, kind: BindKind| -> bwrap_core::Result<()> {
        if !exists(path) || allowed.iter().any(|prefix| is_within(path, prefix)) {
            return Ok(());
        }
        if path.starts_with("/usr")
            || path.starts_with("/lib")
            || path.starts_with("/etc")
            || path.starts_with("/dev")
            || path.starts_with("/proc")
            || path.starts_with("/sys")
        {
            return Ok(());
        }
        push_bind_try(ops, path, path, kind)
    };

    for arg in args {
        if let Some(value) = arg.to_str() {
            if let Some(path) = value.strip_prefix("-javaagent:") {
                let path = path.split('=').next().unwrap_or(path);
                mount_file(Path::new(path), BindKind::ReadOnly)?;
            } else if let Some(paths) = value.strip_prefix("-Djava.library.path=") {
                for entry in paths.split(':').filter(|entry| !entry.is_empty()) {
                    mount_file(Path::new(entry), BindKind::ReadOnly)?;
                }
            }
        }
    }

    // Arthas is attached from the host, but the target JVM loads the agent and
    // core jars from its own filesystem, so this exact dependency directory is
    // readable (and nothing else under data/dependencies is).
    if let Some(arthas) = root
        .parent()
        .map(|data| data.join("dependencies").join("arthas"))
        .filter(|path| path.is_dir())
    {
        push_bind(ops, &arthas, &arthas, BindKind::ReadOnly, OnMissing::Fail)?;
    }

    // The Java runtime itself is not game data, but the JVM binary and its
    // modules have to be executable. Bind exactly the runtime root read-only.
    // Paths under the already-mounted system tree (and `/`) need no extra bind.
    let system = |path: &Path| {
        ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/lib32"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
    };
    if let Some(runtime_root) = exe.parent().and_then(Path::parent) {
        if runtime_root != Path::new("/") && !system(runtime_root) && exists(runtime_root) {
            push_bind(
                ops,
                runtime_root,
                runtime_root,
                BindKind::ReadOnly,
                OnMissing::Fail,
            )?;
        } else if let Some(parent) = exe.parent() {
            if parent != Path::new("/") && !system(parent) && exists(parent) {
                push_bind(ops, parent, parent, BindKind::ReadOnly, OnMissing::Fail)?;
            }
        }
    }
    Ok(())
}

/// Syscalls that neither the JVM nor Minecraft needs and that are useful for
/// escaping or inspecting the host. Returns EPERM for each.
fn blocked_syscalls() -> Vec<u32> {
    let mut calls = vec![
        libc::SYS_ptrace,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_process_madvise,
        libc::SYS_process_mrelease,
        libc::SYS_pidfd_getfd,
        libc::SYS_pidfd_open,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_chroot,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_open_tree,
        libc::SYS_move_mount,
        libc::SYS_fsopen,
        libc::SYS_fsmount,
        libc::SYS_fspick,
        libc::SYS_mount_setattr,
        libc::SYS_open_by_handle_at,
        libc::SYS_name_to_handle_at,
        libc::SYS_kexec_load,
        libc::SYS_kexec_file_load,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_reboot,
        libc::SYS_swapon,
        libc::SYS_swapoff,
        libc::SYS_acct,
        libc::SYS_quotactl,
        libc::SYS_init_module,
        libc::SYS_finit_module,
        libc::SYS_delete_module,
        libc::SYS_syslog,
        libc::SYS_mknod,
        libc::SYS_mknodat,
        libc::SYS_sethostname,
        libc::SYS_setdomainname,
        libc::SYS_clock_settime,
        libc::SYS_settimeofday,
        libc::SYS_clock_adjtime,
    ];
    #[cfg(any(target_arch = "x86_64", target_arch = "x86"))]
    calls.extend([libc::SYS_ioperm, libc::SYS_iopl]);
    calls.into_iter().map(|call| call as u32).collect()
}

/// Classic-BPF bytes accepted by bwrap's `--seccomp`/`SeccompSource::Single`.
fn seccomp_program() -> Vec<u8> {
    const LD_W_ABS: u16 = 0x20;
    const JEQ_K: u16 = 0x15;
    const RET_K: u16 = 0x06;
    const RET_ERRNO_EPERM: u32 = 0x0005_0001;
    const RET_ALLOW: u32 = 0x7fff_0000;

    let mut instructions: Vec<(u16, u8, u8, u32)> = vec![(LD_W_ABS, 0, 0, 0)];
    for call in blocked_syscalls() {
        instructions.push((JEQ_K, 0, 1, call));
        instructions.push((RET_K, 0, 0, RET_ERRNO_EPERM));
    }
    instructions.push((RET_K, 0, 0, RET_ALLOW));

    let mut bytes = Vec::with_capacity(instructions.len() * 8);
    for (code, jt, jf, k) in instructions {
        bytes.extend_from_slice(&code.to_ne_bytes());
        bytes.push(jt);
        bytes.push(jf);
        bytes.extend_from_slice(&k.to_ne_bytes());
    }
    bytes
}

fn create_seccomp_fd() -> bwrap_core::Result<RawFd> {
    let name = c"aotium-seccomp";
    // SAFETY: `name` is a valid NUL-terminated C string; memfd_create only reads it.
    let raw = unsafe { libc::syscall(libc::SYS_memfd_create, name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw < 0 {
        return Err(bwrap_core::Error::Io {
            message: "memfd_create for seccomp".into(),
            source: std::io::Error::last_os_error(),
        });
    }
    // SAFETY: the syscall returned a fresh owned file descriptor.
    let mut file = unsafe { std::fs::File::from_raw_fd(raw as i32) };
    file.write_all(&seccomp_program())
        .map_err(|error| bwrap_core::Error::Io {
            message: "write seccomp program".into(),
            source: error,
        })?;
    file.seek(SeekFrom::Start(0))
        .map_err(|error| bwrap_core::Error::Io {
            message: "rewind seccomp program".into(),
            source: error,
        })?;
    // Transfer ownership as a raw fd: bwrap's fd table closes it after reading.
    Ok(file.into_raw_fd())
}

fn build_config(request: &Request) -> bwrap_core::Result<Config> {
    let root = absolute(&request.root);
    let cwd = absolute(&request.cwd);
    let version_dir = root.join("versions").join(&request.version);
    let exe = absolute(Path::new(&request.exe));
    let mut ops = Vec::new();

    push_system_mounts(&mut ops)?;
    push_device_mounts(&mut ops)?;

    ops.push(SetupOp::HardenedProc {
        dest: sandbox_path("--proc", Path::new("/proc"))?,
    });
    ops.push(SetupOp::Tmpfs {
        dest: sandbox_path("--tmpfs", Path::new("/tmp"))?,
        perms: Mode::from_bits(0o1777),
        size: None,
    });
    let runtime_dir = PathBuf::from("/tmp/.aotium-runtime");
    push_dir(&mut ops, &runtime_dir, 0o700)?;

    // The allowed game tree, mapped at the same absolute paths the launch
    // command already carries. assets and libraries are read-only; only the
    // selected version directory is writable.
    if root.join("assets").is_dir() {
        push_bind_try(
            &mut ops,
            &root.join("assets"),
            &root.join("assets"),
            BindKind::ReadOnly,
        )?;
    }
    if root.join("libraries").is_dir() {
        push_bind_try(
            &mut ops,
            &root.join("libraries"),
            &root.join("libraries"),
            BindKind::ReadOnly,
        )?;
    }
    push_bind(
        &mut ops,
        &version_dir,
        &version_dir,
        BindKind::ReadWrite,
        OnMissing::Fail,
    )?;

    push_display_mounts(&mut ops, &runtime_dir, &request.display)?;
    push_launcher_assets(&mut ops, &root, &version_dir, &exe, &request.args)?;

    let mut command = Vec::with_capacity(request.args.len() + 1);
    command.push(request.exe.clone());
    command.extend(request.args.iter().cloned());

    let seccomp_fd = create_seccomp_fd()?;
    let config = Config {
        unshare_user: true,
        // A pid namespace gives the sandbox its own procfs, hiding every host
        // process. JDK 28's attach implementation understands NSpid and
        // /proc/<hostpid>/root, so Arthas still attaches by host PID.
        unshare_pid: true,
        unshare_ipc: true,
        unshare_uts: true,
        // Keep the host network namespace: LAN discovery and multiplayer depend on it.
        unshare_net: false,
        die_with_parent: request.die_with_parent,
        new_session: true,
        chdir: Some(cwd.as_os_str().to_os_string()),
        ops,
        command,
        seccomp: SeccompSource::Single(seccomp_fd),
        ..Config::default()
    };
    Ok(config)
}

/// Build the command that re-executes `helper` (the launcher binary itself) in
/// its hidden sandbox-helper mode.
///
/// The game argv (including account tokens) is serialized to the helper's stdin
/// instead of its command line. `arg0` alone is the helper marker, so the
/// sandbox pid-1 reaper inherits a clean `/proc/1/cmdline`.
pub fn wrapped_command(
    helper: &Path,
    root: &Path,
    version: &str,
    exe: &Path,
    args: &[String],
    cwd: &Path,
    die_with_parent: bool,
) -> (Command, Vec<u8>) {
    let plan = detect_display_plan();
    let request = Request {
        die_with_parent,
        isolate_abstract_unix: false,
        root: absolute(root),
        version: OsString::from(version),
        cwd: absolute(cwd),
        display: DisplayPlan {
            x11_display: plan.x11_display.clone(),
            ..plan
        },
        exe: absolute(exe).into_os_string(),
        args: args.iter().map(OsString::from).collect(),
    };
    let config = encode_request(&request);
    let mut command = Command::new(helper);
    command.arg0(HELPER_ARG);
    // Trim the environment here, before the helper exists: the helper then
    // passes it through unchanged, including to bwrap's pid-1 reaper.
    command.env_clear();
    command.envs(sanitized_env(root, version, &request.display));
    command.stdin(Stdio::piped());
    (command, config)
}

/// Build the command that runs Gamescope on the host and launches the sandbox
/// helper as its private Xwayland child.
///
/// Gamescope itself keeps the trimmed host display environment (it is the
/// trusted display proxy outside bwrap). The helper later re-executes itself
/// with only the private `DISPLAY` and the sandbox environment, so the game
/// never receives the host X11/Wayland socket or Xauthority.
pub struct GamescopeLaunch<'a> {
    pub helper: &'a Path,
    pub gamescope: &'a Path,
    pub root: &'a Path,
    pub version: &'a str,
    pub exe: &'a Path,
    pub args: &'a [String],
    pub cwd: &'a Path,
    pub die_with_parent: bool,
    pub width: u32,
    pub height: u32,
}

pub fn wrapped_gamescope_command(
    launch: GamescopeLaunch<'_>,
) -> crate::error::Result<(Command, Vec<u8>)> {
    if !abstract_unix_socket_isolation_supported() {
        return Err(crate::error::Error::missing(
            t!("core_launch_014").to_string(),
        ));
    }
    let plan = detect_display_plan();
    let Some(backend) = gamescope_backend(&plan) else {
        return Err(crate::error::Error::missing(
            t!("core_launch_013").to_string(),
        ));
    };
    let request = Request {
        die_with_parent: launch.die_with_parent,
        isolate_abstract_unix: true,
        root: absolute(launch.root),
        version: OsString::from(launch.version),
        cwd: absolute(launch.cwd),
        display: DisplayPlan {
            x11_display: plan.x11_display.clone(),
            ..plan.clone()
        },
        exe: absolute(launch.exe).into_os_string(),
        args: launch.args.iter().map(OsString::from).collect(),
    };
    let config = encode_request(&request);
    let command = gamescope_command(
        launch.helper,
        launch.gamescope,
        &plan,
        backend,
        launch.cwd,
        launch.width,
        launch.height,
    );
    Ok((command, config))
}

/// Pick the Gamescope backend for this host session.
///
/// Gamescope 3.17 has no `x11` backend; nested X11 windows go through SDL.
/// Passing the removed name makes gamescope exit before starting the helper,
/// which looks like the game crashing with no log.
fn gamescope_backend(plan: &DisplayPlan) -> Option<&'static str> {
    if plan.wayland_host.is_some() {
        Some("wayland")
    } else if plan.x11_host.is_some() {
        Some("sdl")
    } else {
        None
    }
}

/// Assemble the Gamescope argv and host environment from a resolved host plan.
fn gamescope_command(
    helper: &Path,
    gamescope: &Path,
    plan: &DisplayPlan,
    backend: &str,
    cwd: &Path,
    width: u32,
    height: u32,
) -> Command {
    let mut command = Command::new(absolute(gamescope));
    command.env_clear();
    command.envs(gamescope_env(plan));
    // Games that lock the pointer by hiding it and recentering it (Minecraft's
    // GLFW and SDL3 mouse helpers both do this) break when Gamescope keeps the
    // host pointer absolute: each recenter is immediately undone by the next
    // absolute position, so the camera snaps back. Always use the host's
    // relative mouse mode while the nested session is focused.
    command
        .arg("--backend")
        .arg(backend)
        .arg("--force-grab-cursor")
        .arg("-W")
        .arg(width.to_string())
        .arg("-H")
        .arg(height.to_string())
        .arg("-w")
        .arg(width.to_string())
        .arg("-h")
        .arg(height.to_string())
        .arg("--")
        .arg(absolute(helper))
        .arg(GAMESCOPE_HELPER_ARG);
    command.current_dir(cwd);
    command.stdin(Stdio::piped());
    command
}

/// The minimal host environment Gamescope needs to open a nested window. It is
/// outside the sandbox and talks to the host compositor/X server; the helper
/// re-exec drops this environment before bwrap starts.
fn gamescope_env(plan: &DisplayPlan) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = Vec::new();
    let pair = |name: &str, value: &OsStr| (OsString::from(name), value.to_os_string());
    env.push(pair("PATH", OsStr::new("/usr/local/bin:/usr/bin:/bin")));
    for name in [
        "HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "TMPDIR",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TZ",
    ] {
        if let Some(value) = std::env::var_os(name) {
            env.push((OsString::from(name), value));
        }
    }
    if std::env::var_os("LANG").is_none() && std::env::var_os("LC_ALL").is_none() {
        env.push(pair("LANG", OsStr::new("C.UTF-8")));
    }
    if plan.wayland_host.is_some() {
        if let Some(display) = &plan.wayland_display {
            env.push((OsString::from("WAYLAND_DISPLAY"), display.clone()));
        }
    } else if plan.x11_host.is_some() {
        if let Some(display) = &plan.x11_display {
            env.push((OsString::from("DISPLAY"), display.clone()));
        }
        if let Some(authority) = &plan.xauthority {
            env.push((
                OsString::from("XAUTHORITY"),
                authority.as_os_str().to_os_string(),
            ));
        }
    }
    env
}

/// Find the host PID of the spawned JVM among the helper's descendants.
///
/// With a pid namespace the helper's direct child is bwrap's pid-1 reaper and
/// the JVM is its child; JDK 28's attach implementation maps the host PID to
/// the inner pid through `NSpid`, so the UI/Arthas needs the host PID.
pub fn wait_for_game_pid(helper: u32, exe: &Path, timeout: std::time::Duration) -> Option<u32> {
    let want = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(pid) = game_pid(helper, &want) {
            return Some(pid);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

fn game_pid(helper: u32, want: &Path) -> Option<u32> {
    let entries = std::fs::read_dir("/proc").ok()?;
    let mut parents = std::collections::HashMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some((_, after_comm)) = stat.rsplit_once(')') else {
            continue;
        };
        let mut fields = after_comm.split_whitespace();
        let _state = fields.next();
        let Some(ppid) = fields.next().and_then(|value| value.parse::<u32>().ok()) else {
            continue;
        };
        parents.insert(pid, ppid);
    }
    for pid in parents.keys().copied() {
        let mut current = pid;
        let mut descendant = false;
        let mut depth = 0;
        while let Some(&ppid) = parents.get(&current) {
            if ppid == helper {
                descendant = true;
                break;
            }
            if ppid == current || depth > 16 {
                break;
            }
            current = ppid;
            depth += 1;
        }
        if !descendant {
            continue;
        }
        let actual = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
        if actual
            .as_ref()
            .and_then(|path| std::fs::canonicalize(path).ok())
            .as_deref()
            == Some(want)
        {
            return Some(pid);
        }
    }
    None
}

/// Whether a request should go through the sandbox helper on this platform.
#[cfg(target_os = "linux")]
pub fn enabled(disable_sandbox: bool, helper: Option<&Path>) -> Option<&Path> {
    (!disable_sandbox).then_some(helper).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_fs_and_cgroup_are_masked_with_a_read_only_tmpfs() {
        let mut ops = Vec::new();
        push_system_mounts(&mut ops).unwrap();
        let sys_bind = ops
            .iter()
            .position(|op| {
                matches!(op, SetupOp::Bind { dest, kind: BindKind::ReadOnly, .. }
                    if dest.to_string() == "/sys")
            })
            .expect("/sys must be mounted read-only");
        let mask = ops
            .iter()
            .position(|op| {
                matches!(op, SetupOp::Tmpfs { dest, perms, .. }
                    if dest.to_string() == "/sys/fs" && perms.bits() == 0o555)
            })
            .expect("/sys/fs must be masked with an empty tmpfs");
        let remount = ops
            .iter()
            .position(
                |op| matches!(op, SetupOp::RemountRo { dest } if dest.to_string() == "/sys/fs"),
            )
            .expect("/sys/fs mask must be remounted read-only");
        assert!(
            sys_bind < mask && mask < remount,
            "/sys/fs must be masked after mounting /sys and then made read-only"
        );
    }

    #[test]
    fn sound_and_shm_devices_are_not_exposed() {
        let mut ops = Vec::new();
        push_device_mounts(&mut ops).unwrap();
        assert!(
            !ops.iter().any(|op| matches!(
                op,
                SetupOp::Bind { src, dest, .. }
                    if src.to_string() == "/dev/snd" || dest.to_string() == "/dev/snd"
            )),
            "/dev/snd must not be bound into the sandbox"
        );
        let shm = ops
            .iter()
            .position(|op| {
                matches!(op, SetupOp::Tmpfs { dest, perms, .. }
                    if dest.to_string() == "/dev/shm" && perms.bits() == 0)
            })
            .expect("/dev/shm must be masked with an inaccessible tmpfs");
        let remount = ops
            .iter()
            .position(
                |op| matches!(op, SetupOp::RemountRo { dest } if dest.to_string() == "/dev/shm"),
            )
            .expect("/dev/shm mask must be remounted read-only");
        assert!(shm < remount);
    }

    #[test]
    fn helper_request_round_trips_through_stdin_bytes() {
        let request = Request {
            die_with_parent: false,
            isolate_abstract_unix: true,
            root: PathBuf::from("/root"),
            version: OsString::from("1.21.1"),
            cwd: PathBuf::from("/root/versions/1.21.1"),
            display: DisplayPlan::default(),
            exe: OsString::from("/jdk/bin/java"),
            args: vec![OsString::from("-version")],
        };
        let encoded = encode_request(&request);
        let parsed = parse_request(&encoded).unwrap();
        assert_eq!(parsed.root, request.root);
        assert_eq!(parsed.version, request.version);
        assert_eq!(parsed.exe, request.exe);
        assert_eq!(parsed.args, request.args);
        assert!(parsed.isolate_abstract_unix);
    }

    #[test]
    fn config_shares_network_and_only_mounts_allowed_game_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("game");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::create_dir_all(root.join("libraries")).unwrap();
        std::fs::create_dir_all(root.join("versions/1.21.1")).unwrap();
        std::fs::create_dir_all(root.join("versions/other")).unwrap();
        let runtime = tmp.path().join("dependencies/java/28/bin");
        std::fs::create_dir_all(&runtime).unwrap();
        let exe = runtime.join("java");
        std::fs::write(&exe, b"").unwrap();
        let request = Request {
            die_with_parent: false,
            isolate_abstract_unix: false,
            root: root.clone(),
            version: OsString::from("1.21.1"),
            cwd: root.join("versions/1.21.1"),
            display: DisplayPlan::default(),
            exe: exe.clone().into_os_string(),
            args: vec![OsString::from("-version")],
        };
        let config = build_config(&request).unwrap();
        assert!(
            config.env_ops.is_empty(),
            "the helper must pass the already-trimmed environment through unchanged"
        );
        let env = sanitized_env(&root, "1.21.1", &request.display);
        let allowed_env = [
            "HOME",
            "TMPDIR",
            "XDG_RUNTIME_DIR",
            "PATH",
            "LANG",
            "LC_ALL",
            "LC_CTYPE",
            "TZ",
            "DISPLAY",
            "WAYLAND_DISPLAY",
            "XAUTHORITY",
            "PULSE_SERVER",
            "PULSE_COOKIE",
        ];
        for (name, _) in &env {
            assert!(
                allowed_env
                    .iter()
                    .any(|allowed| name == OsStr::new(allowed)),
                "unexpected environment variable passed through: {name:?}"
            );
        }
        assert!(
            config
                .ops
                .iter()
                .any(|op| matches!(op, SetupOp::HardenedProc { .. })),
            "procfs must use the hardened read-only mount"
        );
        assert!(
            matches!(config.seccomp, SeccompSource::Single(_)),
            "the sandbox must install a seccomp filter"
        );
        assert!(
            !config.unshare_net,
            "the network namespace must stay shared"
        );
        assert!(config.unshare_user);
        assert!(
            config.unshare_pid,
            "the sandbox must have its own pid namespace"
        );
        let version = root.join("versions/1.21.1");
        let bind_targets: Vec<_> = config
            .ops
            .iter()
            .filter_map(|op| match op {
                SetupOp::Bind { dest, kind, .. } => Some((dest.to_string(), *kind)),
                _ => None,
            })
            .collect();
        assert!(
            bind_targets
                .iter()
                .any(|(path, kind)| path == &version.to_string_lossy()
                    && *kind == BindKind::ReadWrite)
        );
        assert!(bind_targets.iter().any(|(path, kind)| {
            path == &root.join("assets").to_string_lossy() && *kind == BindKind::ReadOnly
        }));
        assert!(bind_targets.iter().any(|(path, kind)| {
            path == &root.join("libraries").to_string_lossy() && *kind == BindKind::ReadOnly
        }));
        assert!(
            !bind_targets
                .iter()
                .any(|(path, _)| path.contains("versions/other")),
            "other versions must not be mounted: {bind_targets:?}"
        );
        assert!(
            !bind_targets
                .iter()
                .any(|(path, _)| path == "/" || path == "/home" || path == "/root"),
            "the host root/home must not be mounted: {bind_targets:?}"
        );
    }

    #[test]
    fn a_gamescope_display_replaces_host_display_but_keeps_audio() {
        let inherited = DisplayPlan {
            wayland_host: Some(PathBuf::from("/run/user/1000/wayland-0")),
            wayland_display: Some(OsString::from("wayland-0")),
            x11_host: Some(PathBuf::from("/tmp/.X11-unix/X0")),
            x11_display: Some(OsString::from(":0")),
            xauthority: Some(PathBuf::from("/home/user/.Xauthority")),
            pulse_host: Some(PathBuf::from("/run/user/1000/pulse/native")),
            pipewire_host: Some(PathBuf::from("/run/user/1000/pipewire-0")),
            pulse_cookie: Some(PathBuf::from("/home/user/.config/pulse/cookie")),
        };
        let display = private_gamescope_display(
            inherited,
            OsString::from(":7"),
            PathBuf::from("/tmp/.X11-unix/X7"),
        );
        assert!(display.wayland_host.is_none());
        assert!(display.wayland_display.is_none());
        assert!(display.xauthority.is_none());
        assert_eq!(
            display.x11_host.as_deref(),
            Some(Path::new("/tmp/.X11-unix/X7"))
        );
        assert_eq!(
            display.x11_display.as_deref(),
            Some(OsStr::new("/tmp/.X11-unix/X7"))
        );
        assert_eq!(
            display.pulse_host.as_deref(),
            Some(Path::new("/run/user/1000/pulse/native"))
        );
        assert_eq!(
            display.pipewire_host.as_deref(),
            Some(Path::new("/run/user/1000/pipewire-0"))
        );
        assert_eq!(
            display.pulse_cookie.as_deref(),
            Some(Path::new("/home/user/.config/pulse/cookie"))
        );
    }

    #[test]
    fn the_gamescope_command_keeps_game_arguments_out_of_its_argv() {
        let plan = DisplayPlan {
            x11_host: Some(PathBuf::from("/tmp/.X11-unix/X0")),
            x11_display: Some(OsString::from(":0")),
            xauthority: Some(PathBuf::from("/home/user/.Xauthority")),
            ..DisplayPlan::default()
        };
        let command = gamescope_command(
            Path::new("/data/aotium"),
            Path::new("/data/dependencies/gamescope/gamescope.AppImage"),
            &plan,
            gamescope_backend(&plan).unwrap(),
            Path::new("/game/versions/v"),
            1280,
            720,
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "--backend",
                "sdl",
                "--force-grab-cursor",
                "-W",
                "1280",
                "-H",
                "720",
                "-w",
                "1280",
                "-h",
                "720",
                "--",
                "/data/aotium",
                GAMESCOPE_HELPER_ARG,
            ]
        );
        assert!(
            !GAMESCOPE_HELPER_ARG.starts_with('-'),
            "gamescope rejects child arguments that start with '-'"
        );
        assert!(
            !args.iter().any(|arg| arg.contains("accessToken")),
            "the game argv travels over stdin, not gamescope's command line"
        );
        let env: Vec<(String, String)> = command
            .get_envs()
            .map(|(name, value)| {
                (
                    name.to_string_lossy().into_owned(),
                    value
                        .map(|value| value.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            })
            .collect();
        assert!(env
            .iter()
            .any(|(name, value)| name == "DISPLAY" && value == ":0"));
        assert!(env.iter().any(|(name, _)| name == "XAUTHORITY"));
        assert!(!env.iter().any(|(name, _)| name == "WAYLAND_DISPLAY"));
    }

    #[test]
    fn a_wayland_host_uses_the_wayland_backend_without_host_x11_vars() {
        let plan = DisplayPlan {
            wayland_host: Some(PathBuf::from("/run/user/1000/wayland-0")),
            wayland_display: Some(OsString::from("wayland-0")),
            x11_host: Some(PathBuf::from("/tmp/.X11-unix/X0")),
            x11_display: Some(OsString::from(":0")),
            xauthority: Some(PathBuf::from("/home/user/.Xauthority")),
            ..DisplayPlan::default()
        };
        let command = gamescope_command(
            Path::new("/data/aotium"),
            Path::new("/data/dependencies/gamescope/gamescope.AppImage"),
            &plan,
            "wayland",
            Path::new("/game/versions/v"),
            854,
            480,
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(gamescope_backend(&plan), Some("wayland"));
        assert!(args.windows(2).any(|pair| pair == ["--backend", "wayland"]));
        let env: Vec<String> = command
            .get_envs()
            .map(|(name, _)| name.to_string_lossy().into_owned())
            .collect();
        assert!(env.iter().any(|name| name == "WAYLAND_DISPLAY"));
        assert!(!env.iter().any(|name| name == "DISPLAY"));
        assert!(!env.iter().any(|name| name == "XAUTHORITY"));
    }
}
