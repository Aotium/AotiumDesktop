//! Run the game inside a bubblewrap sandbox on Linux.
//!
//! The launcher itself is multi-threaded (GPUI, Tokio, workers), while bwrap-rs
//! is a process-level sandbox launcher: it changes signal state, the fd table,
//! the environment and finally `exec`s the target. It therefore cannot run on
//! the launcher's main thread or inside the GUI process. On Linux the launcher
//! re-executes its own executable with [`HELPER_ARG`], and that fresh,
//! single-threaded helper builds and enters the sandbox.
//!
//! On an X11 host the helper also starts the policy-enforcing X11 filter
//! ([`X11_FILTER_ARG`], a host-side sibling of the helper): the sandbox gets
//! only the filter's private socket and a freshly minted cookie, never the
//! host display's own socket or cookie.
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
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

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

/// Internal argv marker that turns the launcher executable into the X11 filter
/// (`xfilter`) proxy process, a host-side sibling of the sandbox helper.
pub const X11_FILTER_ARG: &str = "--aotium-xfilter";

/// Every diagnostic the helper prints starts with this. The launcher forwards
/// only these lines into the log pane and the log file: the game's own stderr
/// would flood them, while a sandbox setup failure must never be dropped on the
/// floor as a bare "exited with code 1".
pub const HELPER_DIAGNOSTIC_PREFIX: &str = "aotium sandbox: ";

/// Keep this helper process out of `/proc/<pid>/mem`, ptrace and other
/// same-UID introspection. The game runs in its own pid namespace, but the
/// helper still carries the request (including host audio paths) in memory.
///
/// Failing here is fatal for the launch instead of a warning: the helper holds
/// the request (host audio paths, and the game command line) in its own memory,
/// so a helper that stays dumpable is a way around the sandbox for any process
/// running as the same user.
fn hide_helper_process() -> std::io::Result<()> {
    // SAFETY: prctl(PR_SET_DUMPABLE, 0) only changes this process's dumpability.
    let result = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// The kernel requires the process to be dumpable while bwrap writes the new
/// uid/gid map for the user namespace. bwrap-rs clears dumpability again in its
/// `drop_privs` before the sandbox monitor/pid-1 runs.
fn allow_helper_setup() {
    // SAFETY: prctl(PR_SET_DUMPABLE, 1) only changes this process's dumpability.
    let _ = unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 1, 0, 0, 0) };
}

/// Sandbox-private PulseAudio socket and the host-shared FIFO directory.
const PRIVATE_PULSE_SERVER: &str = "unix:/tmp/.aotium-runtime/private-pulse/native";
const PRIVATE_PULSE_DIR: &str = "/tmp/.aotium-runtime/private-pulse";
const PRIVATE_AUDIO_FIFO: &str = "/tmp/.aotium-runtime/audio.fifo";
const PRIVATE_AUDIO_FIFO_NAME: &str = "fifo";
const PRIVATE_PULSE_RATE: &str = "48000";
const PRIVATE_PULSE_CHANNELS: &str = "2";
const PRIVATE_PULSE_FORMAT: &str = "s16le";
const PRIVATE_AUDIO_PIPE_SIZE: i32 = 8192;
const PRIVATE_AUDIO_LATENCY_MSEC: &str = "30";

/// Runs inside the sandbox before the JVM. It starts a minimal PulseAudio that
/// only exposes a private Unix socket and a pipe sink to the host-created FIFO,
/// waits for the private socket (or abandons audio if PA failed), then execs
/// the game unchanged.
///
/// PulseAudio must never outlive this shell. The shell is what closes the
/// sandbox: bwrap's pid-1 reaper only returns once `wait(-1)` says ECHILD, so a
/// PulseAudio orphaned by a shell that died without running the trap would keep
/// pid 1, the helper and the host-side `pacat` bridge alive forever. The trap
/// covers HUP/INT/TERM only, so PulseAudio is additionally given a parent-death
/// signal, which the kernel delivers however the shell dies (OOM kill, SIGKILL
/// from inside the sandbox, ...).
///
/// `--exit-idle-time` is deliberately not used for that job: PulseAudio counts
/// "idle" as *zero connected clients* and arms the timer at startup, so a short
/// idle time kills audio during a slow JVM or modpack start (and the socket is
/// unlinked, with nothing restarting it).
///
/// This is only the head of the script. The game command carries the account
/// token, so it is appended by [`audio_entry_script`] and the whole script
/// reaches the shell on stdin: `/bin/sh` alone is its command line, the way
/// bwrap's pid-1 reaper is only its marker. Anything on a command line is
/// world-readable through `/proc/<pid>/cmdline` inside the sandbox.
const PRIVATE_AUDIO_ENTRY: &str = r#"P=/tmp/.aotium-runtime/private-pulse/native
D=/tmp/.aotium-runtime
PA=
cleanup() {
  if [ -n "$PA" ]; then
    kill "$PA" 2>/dev/null
    wait "$PA" 2>/dev/null
    PA=
  fi
}
trap 'cleanup; exit 143' HUP INT TERM
export PULSE_RUNTIME_PATH="$D/private-pulse"
TETHER=
if setpriv --pdeathsig KILL /bin/sh -c : 2>/dev/null; then
  TETHER="setpriv --pdeathsig KILL"
fi
$TETHER pulseaudio -n --daemonize=no --exit-idle-time=-1 --use-pid-file=no --disable-shm=1 --disallow-module-loading=1 --disallow-exit=1 --no-cpu-limit=1 --log-target=stderr --log-level=error --load="module-pipe-sink file=$D/audio.fifo format=s16le rate=48000 channels=2 sink_name=aotium" --load="module-native-protocol-unix socket=$P auth-anonymous=1" >/dev/null 2>&1 &
PA=$!
i=0
while [ ! -S "$P" ] && [ "$i" -lt 150 ] && kill -0 "$PA" 2>/dev/null; do
  sleep 0.02
  i=$((i + 1))
done
if [ ! -S "$P" ]; then
  cleanup
else
  export PULSE_SERVER="unix:$P"
  export PULSE_LATENCY_MSEC=30
  unset PULSE_COOKIE
fi
"#;

/// Quote one word for `sh` as raw bytes.
///
/// Not `to_string_lossy`: a path or argument that is not UTF-8 must reach the
/// game unchanged, and a single quote has to be spliced in from outside the
/// quotes. The game argv is otherwise only ever passed as bytes.
fn quote_os(out: &mut Vec<u8>, value: &OsStr) {
    out.push(b'\'');
    for &byte in value.as_bytes() {
        if byte == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(byte);
        }
    }
    out.push(b'\'');
}

/// The full audio entry script: [`PRIVATE_AUDIO_ENTRY`] plus the exact game
/// command, ready to be handed to the sandboxed shell on stdin.
///
/// The game is started as a child rather than `exec`'d so the cleanup trap can
/// still kill PulseAudio afterwards. Its stdin is `/dev/null`, which is what the
/// sandbox used to give it before the script took over the shell's stdin.
fn audio_entry_script(cwd: &Path, exe: &OsStr, args: &[OsString]) -> Vec<u8> {
    let mut script = Vec::with_capacity(PRIVATE_AUDIO_ENTRY.len() + 256);
    script.extend_from_slice(PRIVATE_AUDIO_ENTRY.as_bytes());
    script.extend_from_slice(b"cd ");
    quote_os(&mut script, cwd.as_os_str());
    script.extend_from_slice(b" || exit 1\n");
    quote_os(&mut script, exe);
    for arg in args {
        script.push(b' ');
        quote_os(&mut script, arg);
    }
    script.extend_from_slice(b" </dev/null\nSTATUS=$?\ncleanup\nexit \"$STATUS\"\n");
    script
}

/// Host audio bridge configuration. These host paths are used only by the
/// helper process to run the host-side `pacat` bridge; they are never mounted
/// into the sandbox or exported to the game.
#[derive(Debug, Default, Clone)]
struct AudioPlan {
    host_pulse_host: Option<PathBuf>,
    host_pulse_cookie: Option<PathBuf>,
}

/// Host display paths computed once by the launcher. The helper mounts these
/// paths and never reads or filters the environment itself.
#[derive(Debug, Default, Clone)]
struct DisplayPlan {
    wayland_host: Option<PathBuf>,
    wayland_display: Option<OsString>,
    /// Host path of the X11 socket to bind. For the host plan this is the real
    /// display socket or the private filter socket once the helper replaces the
    /// plan; for the filter path it is the proxy's listening socket.
    x11_host: Option<PathBuf>,
    /// DISPLAY value handed to the sandboxed client.
    x11_display: Option<OsString>,
    /// Path inside the sandbox the socket is bind-mounted at. `None` means
    /// the same path as `x11_host` (the host display's own path).
    x11_sandbox_path: Option<PathBuf>,
    xauthority: Option<PathBuf>,
}

/// Arguments passed from the launcher to the helper process.
struct Request {
    die_with_parent: bool,
    /// Audio was asked for by the launcher. Only used so the helper can say why
    /// the bridge is missing instead of silently launching a silent game.
    with_audio: bool,
    /// Block connections to abstract Unix sockets created outside this Landlock
    /// domain. Used for the private-X11 path so the host X server's abstract
    /// socket cannot be reached; the direct host-X11 fallback leaves it off.
    isolate_abstract_unix: bool,
    /// Put the game's X11 connection behind the policy-enforcing proxy. The
    /// helper starts the proxy and replaces `display` with its private socket
    /// and cookie before building the sandbox.
    xfilter: bool,
    root: PathBuf,
    version: OsString,
    cwd: PathBuf,
    display: DisplayPlan,
    audio: AudioPlan,
    /// Filled by the helper after creating the host FIFO bound at
    /// `/tmp/.aotium-runtime/audio.fifo`.
    audio_fifo_host: Option<PathBuf>,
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
fn refuse_when_helper_cannot_hide(error: std::io::Error) -> i32 {
    eprintln!(
        "{HELPER_DIAGNOSTIC_PREFIX}cannot hide the helper process from other processes: {error}"
    );
    2
}

pub fn run_helper_if_requested() -> Option<i32> {
    let mut argv = std::env::args_os();
    let program = argv.next();
    if program.as_deref() == Some(OsStr::new(HELPER_ARG)) {
        return Some(run_helper());
    }
    if program.as_deref() == Some(OsStr::new(X11_FILTER_ARG)) {
        return Some(run_xfilter_helper());
    }
    None
}

/// Arguments passed to the X11 filter proxy process on its stdin.
struct XfilterRequest {
    /// The real display to forward to (`":0"` or `"host:0"`).
    upstream_display: OsString,
    /// Authority file holding the cookie for the upstream display.
    upstream_auth: Option<PathBuf>,
    /// Host path the proxy is to listen on.
    listen_path: PathBuf,
    /// The cookie clients must present (minted by the sandbox helper).
    client_cookie: Vec<u8>,
}

fn encode_xfilter_request(request: &XfilterRequest) -> Vec<u8> {
    let mut out = Vec::new();
    encode_os(&mut out, &request.upstream_display);
    encode_os(
        &mut out,
        request
            .upstream_auth
            .as_deref()
            .map_or(OsStr::new(""), Path::as_os_str),
    );
    encode_os(&mut out, request.listen_path.as_os_str());
    out.extend_from_slice(&(request.client_cookie.len() as u32).to_le_bytes());
    out.extend_from_slice(&request.client_cookie);
    out
}

fn parse_xfilter_request(bytes: &[u8]) -> Result<XfilterRequest, String> {
    let mut pos = 0usize;
    let upstream_display = take_os(bytes, &mut pos)?;
    let upstream_auth = optional_path(take_os(bytes, &mut pos)?);
    let listen_path = PathBuf::from(take_os(bytes, &mut pos)?);
    let len_raw = take_bytes(bytes, &mut pos, 4)?;
    let len = u32::from_le_bytes([len_raw[0], len_raw[1], len_raw[2], len_raw[3]]) as usize;
    let client_cookie = take_bytes(bytes, &mut pos, len)?.to_vec();
    Ok(XfilterRequest {
        upstream_display,
        upstream_auth,
        listen_path,
        client_cookie,
    })
}

/// The request bytes a filter proxy reads from its stdin.
///
/// The helper builds one for the proxy it starts inside a sandboxed launch;
/// the debug tool starts its own proxy, and must speak exactly the same
/// framing without duplicating it.
pub(crate) fn xfilter_request_bytes(
    upstream_display: &OsStr,
    upstream_auth: Option<&Path>,
    listen_path: &Path,
    client_cookie: &[u8],
) -> Vec<u8> {
    encode_xfilter_request(&XfilterRequest {
        upstream_display: upstream_display.to_os_string(),
        upstream_auth: upstream_auth.map(Path::to_path_buf),
        listen_path: listen_path.to_path_buf(),
        client_cookie: client_cookie.to_vec(),
    })
}

/// The X11 filter proxy process: a re-exec of the launcher binary that runs on
/// the host, outside the sandbox, and holds the real display cookie.
///
/// It is spawned by the sandbox helper, so its lifetime is tied to the game
/// (the helper is the sandbox's monitor and lives until the sandbox is gone);
/// a parent-death signal guarantees it cannot outlive the helper.
fn run_xfilter_helper() -> i32 {
    if let Err(error) = hide_helper_process() {
        return refuse_when_helper_cannot_hide(error);
    }
    let mut bytes = Vec::new();
    if let Err(error) = std::io::stdin().read_to_end(&mut bytes) {
        eprintln!("{HELPER_DIAGNOSTIC_PREFIX}xfilter: reading the filter request: {error}");
        return 2;
    }
    let request = match parse_xfilter_request(&bytes) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}xfilter: parsing the filter request: {error}");
            return 2;
        }
    };
    let prepared = match aotium_xfilter::server::prepare(&aotium_xfilter::server::Options {
        upstream_display: request.upstream_display.to_string_lossy().into_owned(),
        upstream_auth: request.upstream_auth.clone(),
        allow_empty_auth: true,
        enforce: true,
        gate: aotium_xfilter::judge::Gate::Deny,
    }) {
        Ok(prepared) => prepared,
        Err(error) => {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}xfilter: {error}");
            return 1;
        }
    };
    let listener = match aotium_xfilter::socket::listen_at(&request.listen_path) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!(
                "{HELPER_DIAGNOSTIC_PREFIX}xfilter: listening on {}: {error}",
                request.listen_path.display()
            );
            return 1;
        }
    };
    eprintln!(
        "{HELPER_DIAGNOSTIC_PREFIX}xfilter: listening on {}, forwarding to {} ({})",
        request.listen_path.display(),
        request.upstream_display.to_string_lossy(),
        aotium_xfilter::server::format_opcodes(&prepared.extension_opcodes)
    );
    match aotium_xfilter::server::serve(
        listener,
        prepared,
        request.client_cookie,
        true,
        aotium_xfilter::judge::Gate::Deny,
    ) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}xfilter: {error}");
            1
        }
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
    let mut out = vec![
        u8::from(request.die_with_parent),
        u8::from(request.with_audio),
        u8::from(request.isolate_abstract_unix),
        u8::from(request.xfilter),
    ];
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
            .x11_sandbox_path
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
            .audio
            .host_pulse_host
            .as_deref()
            .map_or(OsStr::new(""), Path::as_os_str),
    );
    encode_os(
        &mut out,
        request
            .audio
            .host_pulse_cookie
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

/// Parse the helper request. The returned offset is where it ended: the audio
/// entry script, when there is one, follows it in the same stream and never
/// travels on a command line.
fn parse_request(bytes: &[u8]) -> Result<(Request, usize), String> {
    let mut pos = 0usize;
    let die_with_parent = *take_bytes(bytes, &mut pos, 1)?
        .first()
        .ok_or_else(|| "sandbox helper: truncated request".to_string())?
        != 0;
    let with_audio = *take_bytes(bytes, &mut pos, 1)?
        .first()
        .ok_or_else(|| "sandbox helper: truncated request".to_string())?
        != 0;
    let isolate_abstract_unix = *take_bytes(bytes, &mut pos, 1)?
        .first()
        .ok_or_else(|| "sandbox helper: truncated request".to_string())?
        != 0;
    let xfilter = *take_bytes(bytes, &mut pos, 1)?
        .first()
        .ok_or_else(|| "sandbox helper: truncated request".to_string())?
        != 0;
    let root = PathBuf::from(take_os(bytes, &mut pos)?);
    let version = take_os(bytes, &mut pos)?;
    let cwd = PathBuf::from(take_os(bytes, &mut pos)?);
    let wayland_host = optional_path(take_os(bytes, &mut pos)?);
    let wayland_display = optional_os(take_os(bytes, &mut pos)?);
    let x11_host = optional_path(take_os(bytes, &mut pos)?);
    let x11_sandbox_path = optional_path(take_os(bytes, &mut pos)?);
    let xauthority = optional_path(take_os(bytes, &mut pos)?);
    let host_pulse_host = optional_path(take_os(bytes, &mut pos)?);
    let host_pulse_cookie = optional_path(take_os(bytes, &mut pos)?);
    let exe = take_os(bytes, &mut pos)?;
    let count_raw = take_bytes(bytes, &mut pos, 4)?;
    let count =
        u32::from_le_bytes([count_raw[0], count_raw[1], count_raw[2], count_raw[3]]) as usize;
    let mut args = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        args.push(take_os(bytes, &mut pos)?);
    }
    Ok((
        Request {
            die_with_parent,
            with_audio,
            isolate_abstract_unix,
            xfilter,
            root,
            version,
            cwd,
            display: DisplayPlan {
                wayland_host,
                wayland_display,
                x11_host,
                x11_display: None,
                x11_sandbox_path,
                xauthority,
            },
            audio: AudioPlan {
                host_pulse_host,
                host_pulse_cookie,
            },
            audio_fifo_host: None,
            exe,
            args,
        },
        pos,
    ))
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Point the sandboxed command's stdin at `script`, or at `/dev/null` when there
/// is none.
///
/// `dup2` clears `FD_CLOEXEC` on the new descriptor, so the source survives
/// bwrap's exec and is still there for `/bin/sh`; bwrap only closes descriptors
/// above 2, so nothing else can take fd 0 away.
fn prepare_command_stdin(script: &[u8]) -> std::io::Result<()> {
    let source = if script.is_empty() {
        std::fs::File::open("/dev/null")?
    } else {
        match script_pipe(script)? {
            Some(pipe) => pipe,
            // Too big for a pipe buffer: a memfd still launches the game, but it
            // stays readable through `/proc/<shell>/fd` for the whole session.
            None => create_config_memfd(script)?,
        }
    };
    // SAFETY: `dup2` only replaces this process's fd 0 with a valid descriptor.
    if unsafe { libc::dup2(source.as_raw_fd(), 0) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Hand the script over through a pipe whose write end is already closed.
///
/// A seekable file is the wrong channel: `dash` moves its script descriptor to a
/// number >= 10 with `savefd` and keeps it for the session, so a memfd — or a
/// `--file` path — stays readable at `/proc/<shell>/fd/10` long after the script
/// was parsed, which is exactly what an argv-free entry was meant to stop. A
/// pipe is consumed by the read; by the time the game runs, only the trailing
/// `STATUS`/`cleanup` lines can still be buffered.
///
/// `None` when the script does not fit: the write would block with no reader
/// alive yet, so the caller has to fall back.
fn script_pipe(script: &[u8]) -> std::io::Result<Option<std::fs::File>> {
    let mut fds = [0i32; 2];
    // SAFETY: `fds` is a two-element array the kernel fills with a valid pair.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both numbers are fresh from `pipe2` and owned from here on.
    let read_end = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let mut write_end = unsafe { std::fs::File::from_raw_fd(fds[1]) };
    // A modded classpath makes the script tens of kilobytes. Grow the buffer as
    // far as an unprivileged process may; the default 64 KiB is already enough
    // for a vanilla launch.
    let want = i32::try_from(script.len()).unwrap_or(i32::MAX);
    // SAFETY: `fcntl` only adjusts the pipe's buffer, which this process owns.
    let _ = unsafe { libc::fcntl(fds[1], libc::F_SETPIPE_SZ, want) };
    let capacity = unsafe { libc::fcntl(fds[1], libc::F_GETPIPE_SZ) };
    if capacity < 0 || script.len() > capacity as usize {
        return Ok(None);
    }
    write_end.write_all(script)?;
    // EOF for the reader, and no second reference to the bytes is left.
    drop(write_end);
    Ok(Some(read_end))
}

/// Host-side audio bridge: the only process outside the sandbox that talks to
/// the host PulseAudio. It reads raw PCM from a FIFO and contains no control
/// channel back into the sandbox.
struct AudioBridge {
    dir: PathBuf,
    fifo: PathBuf,
    pacat: Child,
}

impl AudioBridge {
    /// `requested` is what the launcher asked for. The bridge is optional by
    /// design (no host PulseAudio is a supported state), so its absence is a
    /// log line rather than a refused launch — but it is never silent: a game
    /// that starts with no sound must say why.
    fn start(audio: &AudioPlan, requested: bool) -> Option<Self> {
        let unavailable = |detail: &str| {
            if requested {
                eprintln!(
                    "{HELPER_DIAGNOSTIC_PREFIX}audio bridge unavailable, the game will run without sound: {detail}"
                );
            }
        };
        let Some(host_pulse_host) = audio.host_pulse_host.as_ref() else {
            unavailable("no host PulseAudio socket was detected");
            return None;
        };
        let is_socket = std::fs::metadata(host_pulse_host)
            .map(|meta| meta.file_type().is_socket())
            .unwrap_or(false);
        if !is_socket {
            unavailable("the host PulseAudio endpoint is not a socket");
            return None;
        }
        let Some(pacat) = find_host_binary("pacat") else {
            unavailable("pacat is not installed on the host");
            return None;
        };
        if find_host_binary("pulseaudio").is_none() {
            unavailable("the pulseaudio binary is not installed on the host");
            return None;
        }
        if !private_pulse_module_available() {
            unavailable("the host PulseAudio has no module-pipe-sink");
            return None;
        }
        let Some(dir) = create_private_audio_dir() else {
            unavailable("no private audio directory could be created");
            return None;
        };
        let fifo = dir.join(PRIVATE_AUDIO_FIFO_NAME);
        let Ok(c_fifo) = std::ffi::CString::new(fifo.as_os_str().as_bytes()) else {
            let _ = std::fs::remove_dir(&dir);
            unavailable("the private audio FIFO path is not valid");
            return None;
        };
        // SAFETY: `c_fifo` is a valid NUL-terminated path and the helper has
        // not entered seccomp yet; it runs in the host mount namespace.
        if unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) } != 0 {
            let _ = std::fs::remove_dir(&dir);
            unavailable("the private audio FIFO could not be created");
            return None;
        }
        // Open the FIFO O_RDWR in the host helper before spawning pacat: this
        // keeps the pipe object alive so F_SETPIPE_SZ sticks, prevents a
        // premature EOF read, and the descriptor becomes pacat's stdin. A
        // default 64 KiB FIFO alone buffers ~341 ms at 48 kHz stereo s16le.
        // SAFETY: `c_fifo` is a valid NUL-terminated path and the helper runs
        // outside seccomp before bwrap setup.
        let input_fd = unsafe {
            libc::open(
                c_fifo.as_ptr(),
                libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if input_fd < 0 {
            let _ = std::fs::remove_file(&fifo);
            let _ = std::fs::remove_dir(&dir);
            return None;
        }
        // SAFETY: `input_fd` is a fresh owned descriptor referring to a FIFO.
        let input = unsafe { std::fs::File::from_raw_fd(input_fd) };
        // SAFETY: fcntl only adjusts the pipe capacity and blocking flag.
        let _ = unsafe { libc::fcntl(input_fd, libc::F_SETPIPE_SZ, PRIVATE_AUDIO_PIPE_SIZE) };
        let _ = unsafe { libc::fcntl(input_fd, libc::F_SETFL, 0) };
        let mut command = Command::new(pacat);
        command
            .arg("--playback")
            .arg("--raw")
            .arg(format!("--format={PRIVATE_PULSE_FORMAT}"))
            .arg(format!("--rate={PRIVATE_PULSE_RATE}"))
            .arg(format!("--channels={PRIVATE_PULSE_CHANNELS}"))
            .arg(format!("--latency-msec={PRIVATE_AUDIO_LATENCY_MSEC}"))
            .arg("--process-time-msec=10")
            .arg("--client-name=Aotium");
        command.env_clear();
        command.env("PATH", "/usr/local/bin:/usr/bin:/bin");
        command.env("LANG", "C.UTF-8");
        let mut server = OsString::from("unix:");
        server.push(host_pulse_host.as_os_str());
        command.env("PULSE_SERVER", server);
        if let Some(cookie) = &audio.host_pulse_cookie {
            command.env("PULSE_COOKIE", cookie);
        }
        command
            .stdin(Stdio::from(input))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: pre_exec runs between fork and exec; prctl is async-signal-safe.
        unsafe {
            command.pre_exec(|| {
                let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
                Ok(())
            });
        }
        match command.spawn() {
            Ok(pacat) => Some(Self { dir, fifo, pacat }),
            Err(error) => {
                let _ = std::fs::remove_file(&fifo);
                let _ = std::fs::remove_dir(&dir);
                unavailable(&format!("pacat could not be started: {error}"));
                None
            }
        }
    }
}

impl Drop for AudioBridge {
    fn drop(&mut self) {
        let _ = self.pacat.kill();
        let _ = self.pacat.wait();
        let _ = std::fs::remove_file(&self.fifo);
        let _ = std::fs::remove_dir(&self.dir);
    }
}

fn create_private_audio_dir() -> Option<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let pid = std::process::id();
    for attempt in 0..16u32 {
        let dir = PathBuf::from(format!("/tmp/aotium-audio-{pid}-{nanos}-{attempt}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Some(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// A running X11 filter proxy, owned by the sandbox helper for the life of the
/// sandbox. Dropping it kills the proxy and removes its private directory
/// (socket and client cookie); the helper exits with the sandbox, and the
/// parent-death signal guarantees the proxy cannot outlive it.
struct XfilterProxy {
    child: Child,
    dir: PathBuf,
    host_socket: PathBuf,
    sandbox_socket: PathBuf,
    auth_path: PathBuf,
    display: OsString,
}

impl Drop for XfilterProxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The sandbox path at which the filter's private socket is mounted, and the
/// DISPLAY value the game is given. A path-style DISPLAY makes libxcb connect
/// to the filesystem socket directly instead of trying the abstract socket
/// first (the abstract scope below would reject that with EPERM).
const XFILTER_SANDBOX_SOCKET: &str = "/tmp/.X11-unix/X21";
const XFILTER_DISPLAY: &str = "/tmp/.X11-unix/X21";

fn create_xfilter_dir() -> Option<PathBuf> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let pid = std::process::id();
    for attempt in 0..16u32 {
        let dir = PathBuf::from(format!("/tmp/aotium-xfilter-{pid}-{nanos}-{attempt}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Some(dir),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    None
}

/// Start the X11 filter proxy for the upstream display in `host`.
///
/// The proxy runs as a separate, non-dumpable process (a re-exec of this
/// launcher binary with [`X11_FILTER_ARG`]); it holds the real display cookie
/// and listens on a private socket in a 0700 directory. The sandbox is then
/// given that socket and a freshly minted cookie instead of the host's own
/// display and cookie -- so the game's only route to X11 is the filter.
fn start_xfilter_proxy(host: &DisplayPlan) -> Result<XfilterProxy, String> {
    let upstream_display = host
        .x11_display
        .clone()
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("DISPLAY"))
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "the host display has no DISPLAY name".to_string())?;
    let upstream_auth = host.xauthority.clone();

    let dir =
        create_xfilter_dir().ok_or_else(|| "cannot create the xfilter directory".to_string())?;
    let host_socket = dir.join("X21");
    let auth_path = dir.join("Xauthority");

    // The client cookie: written for display number 0 (what libxcb derives
    // from a path-style DISPLAY) and for the number a ":21" display would use.
    let cookie = aotium_xfilter::xauth::ensure_cookie(&auth_path, "0")
        .map_err(|error| format!("minting the client cookie: {error}"))?;
    aotium_xfilter::xauth::write_xauth_entry(
        &auth_path,
        "21",
        aotium_xfilter::xauth::COOKIE_NAME,
        &cookie,
    )
    .map_err(|error| format!("writing the client cookie: {error}"))?;

    let request = encode_xfilter_request(&XfilterRequest {
        upstream_display: upstream_display.clone(),
        upstream_auth,
        listen_path: host_socket.clone(),
        client_cookie: cookie.clone(),
    });

    let mut command = Command::new("/proc/self/exe");
    command.arg0(X11_FILTER_ARG);
    command.env_clear();
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    // SAFETY: pre_exec runs between fork and exec; prctl is async-signal-safe.
    unsafe {
        command.pre_exec(|| {
            let _ = libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
            Ok(())
        });
    }

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!("cannot start the xfilter proxy: {error}"));
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        if let Err(error) = stdin.write_all(&request) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!(
                "cannot send the request to the xfilter proxy: {error}"
            ));
        }
    }

    // Wait for the listener to appear (bind + listen happen in one call, so
    // the socket file existing means it is accepting).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if host_socket.exists() {
            break;
        }
        if let Ok(Some(status)) = child.try_wait() {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!(
                "the xfilter proxy exited before listening ({status})"
            ));
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_dir_all(&dir);
            return Err("the xfilter proxy did not start listening".to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    Ok(XfilterProxy {
        child,
        dir,
        host_socket,
        sandbox_socket: PathBuf::from(XFILTER_SANDBOX_SOCKET),
        auth_path,
        display: OsString::from(XFILTER_DISPLAY),
    })
}

fn run_helper() -> i32 {
    if let Err(error) = hide_helper_process() {
        return refuse_when_helper_cannot_hide(error);
    }
    // Undo the Rust runtime's SIGPIPE/SIGCHLD changes before anything else,
    // matching the startup order of bwrap-rs's own CLI.
    bwrap_sys::process::reset_runtime_signal_state();
    let mut request_bytes = Vec::new();
    if let Err(error) = std::io::stdin().read_to_end(&mut request_bytes) {
        eprintln!("{HELPER_DIAGNOSTIC_PREFIX}reading the helper request: {error}");
        return 2;
    }
    let (mut request, request_len) = match parse_request(&request_bytes) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}parsing the helper request: {error}");
            return 2;
        }
    };
    // Whatever follows the request is the audio entry script. It stays off the
    // command line: the sandboxed shell gets it on stdin, so `/proc/<pid>/cmdline`
    // (readable by every process in the sandbox) shows only `/bin/sh`.
    let entry_script = request_bytes.get(request_len..).unwrap_or_default();
    let bridge = AudioBridge::start(&request.audio, request.with_audio);
    if let Some(bridge) = &bridge {
        request.audio_fifo_host = Some(bridge.fifo.clone());
    }
    // Put the game's X11 connection behind the filter when this launch asked
    // for it and the host display is X11 (Wayland has no global capture or
    // input-injection surface, so the Wayland socket path is already safe).
    let _xfilter_proxy = if request.xfilter
        && request.display.wayland_host.is_none()
        && request.display.x11_host.is_some()
    {
        match start_xfilter_proxy(&request.display) {
            Ok(proxy) => {
                // The sandboxed game sees only the proxy's socket and its
                // freshly minted cookie; the host's own display socket and
                // cookie stay out of the sandbox. Abstract-socket scoping
                // blocks the host's @/tmp/.X11-unix/X0 as a second route.
                request.isolate_abstract_unix = true;
                request.display = DisplayPlan {
                    wayland_host: None,
                    wayland_display: None,
                    x11_host: Some(proxy.host_socket.clone()),
                    x11_display: Some(proxy.display.clone()),
                    x11_sandbox_path: Some(proxy.sandbox_socket.clone()),
                    xauthority: Some(proxy.auth_path.clone()),
                };
                // The sandboxed process inherits this process's environment
                // (Config has no env ops of its own). Point it at the proxy.
                std::env::set_var("DISPLAY", &proxy.display);
                std::env::set_var("XAUTHORITY", "/tmp/.aotium-runtime/Xauthority");
                Some(proxy)
            }
            Err(error) => {
                eprintln!("{HELPER_DIAGNOSTIC_PREFIX}xfilter: {error}");
                return 1;
            }
        }
    } else {
        None
    };
    // The stdin pipe carried the request. Replace it before bwrap starts: with
    // the entry script when audio is bridged, with a quiet /dev/null otherwise.
    let script = if bridge.is_some() { entry_script } else { &[] };
    if let Err(error) = prepare_command_stdin(script) {
        eprintln!("{HELPER_DIAGNOSTIC_PREFIX}preparing the sandbox stdin: {error}");
        return 2;
    }
    let privs = match StartupPrivs::acquire() {
        Ok(privs) => privs,
        Err(error) => {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}acquiring the startup privileges: {error}");
            return 1;
        }
    };
    let mut fds = match FdTable::acquire() {
        Some(fds) => fds,
        None => {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}acquiring the fd table: a table already exists");
            return 1;
        }
    };
    let config = match build_config(&request, !script.is_empty()) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}building the sandbox configuration: {error}");
            return 1;
        }
    };
    let plan = match ExecutionPlan::new(config, privs, &SystemUsernsProbe) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}preparing to enter the sandbox: {error}");
            return 1;
        }
    };
    if request.isolate_abstract_unix {
        if let Err(error) = restrict_abstract_unix_sockets() {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}restricting abstract Unix sockets: {error}");
            return 1;
        }
    }
    allow_helper_setup();
    let code = match run(&plan, &mut fds) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{HELPER_DIAGNOSTIC_PREFIX}entering the sandbox: {error}");
            1
        }
    };
    drop(bridge);
    code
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
/// Whether this kernel can scope abstract Unix sockets away from the sandbox.
///
/// The `Err` carries the kernel's own reason so the refusal names the exact
/// missing piece instead of "the sandbox is unavailable".
pub fn abstract_unix_socket_isolation_supported() -> Result<(), std::io::Error> {
    let fd = create_abstract_socket_ruleset()?;
    // SAFETY: the fd came from landlock_create_ruleset and is owned here.
    unsafe { libc::close(fd) };
    Ok(())
}

/// Restrict this process and its descendants from connecting to abstract Unix
/// sockets created outside its Landlock domain. Filesystem Unix sockets are
/// unaffected, so the mounted private display/audio sockets still work while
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

/// Bind a path the launch cannot work without.
///
/// `push_bind_try` skips a missing source, which is right for optional mounts
/// (an Xauthority cookie, a render node) and wrong for the display socket: a
/// skip there starts a game that dies later with no explanation. The caller
/// names the thing, so the failure line says which mount was missing.
fn push_bind_required(
    ops: &mut Vec<SetupOp>,
    src: &Path,
    dest: &Path,
    kind: BindKind,
    what: &'static str,
) -> bwrap_core::Result<()> {
    if !exists(src) {
        return Err(bwrap_core::Error::invalid(format!(
            "{what} does not exist: {}",
            src.display()
        )));
    }
    push_bind(ops, src, dest, kind, OnMissing::Fail)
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

/// The only `/proc/sys` entries the sandbox may see.
///
/// A client reads these for tuning hints: the two VM limits and the file limit
/// are what the JVM and the OpenAL path look at, and the random ids are what the
/// game uses to notice that it is a fresh boot. The rest of the host's sysctl
/// tree describes the host itself — its memory policy, its network stack, its
/// limits — and none of it is the game's business.
const PROC_SYS_FILES: &[&str] = &[
    "kernel/random/uuid",
    "kernel/random/boot_id",
    "vm/overcommit_memory",
    "vm/max_map_count",
    "fs/file-max",
];

/// Replace the host's `/proc/sys` with an empty tmpfs and put exactly
/// [`PROC_SYS_FILES`] back into it, read-only.
///
/// This is why `/proc` is not mounted with `subset=pid`: that option removes
/// `/proc/sys` (and every other non-pid entry) from the mount entirely, and
/// there is no way to put these five paths back into a procfs that does not have
/// the directory. See the module tests for the trade-off.
fn push_proc_sys(ops: &mut Vec<SetupOp>) -> bwrap_core::Result<()> {
    let sys = Path::new("/proc/sys");
    // Mounts onto a directory of the read-only procfs are allowed; the tmpfs
    // itself is writable only long enough to hold the directory skeleton.
    ops.push(SetupOp::Tmpfs {
        dest: sandbox_path("--tmpfs", sys)?,
        perms: Mode::from_bits(0o755),
        size: Some(64 * 1024),
    });
    let mut created: Vec<PathBuf> = Vec::new();
    for name in PROC_SYS_FILES {
        let dest = sys.join(name);
        let Some(parent) = dest.parent() else {
            continue;
        };
        if created.iter().any(|done| done == parent) {
            continue;
        }
        push_dir(ops, parent, 0o555)?;
        created.push(parent.to_path_buf());
    }
    for name in PROC_SYS_FILES {
        let source = Path::new("/proc/sys").join(name);
        // A host without the file is a reason to leave the path empty, not to
        // fail the launch.
        if !exists(&source) {
            continue;
        }
        push_bind_try(ops, &source, &sys.join(name), BindKind::ReadOnly)?;
    }
    // The game only ever reads these, and nothing in the sandbox should be able
    // to grow the tmpfs underneath them.
    ops.push(SetupOp::RemountRo {
        dest: sandbox_path("--remount-ro", sys)?,
    });
    Ok(())
}

/// Top-level `/proc` entries that stay visible to the game, or are handled by
/// a dedicated masker below.
///
/// - `self` / `thread-self`: the process's own proc view; the JVM, JDK
///   container detection and native libraries read it.
/// - `mounts`: a symlink to `self/mounts`; LWJGL/OpenAL read `/proc/mounts`.
/// - `cgroups`: JDK container detection.
/// - `net`: left visible for now because `/proc/net/if_inet6` feeds Java's
///   IPv6 interface enumeration; network isolation will replace this later.
/// - `sys`: replaced by [`push_proc_sys`]'s five-file allowlist.
/// - `asound`: masked by [`push_proc_dedicated_masks`].
///
/// Every other top-level procfs entry is host/kernel state the game does not
/// need (CPU/memory/disk/version/modules/keys, network socket tables, ACPI,
/// sysvipc, ...). F3 hardware info is allowed to degrade to `<unknown>`.
const PROC_KEEP_TOP_LEVEL: &[&str] = &[
    "self",
    "thread-self",
    "mounts",
    "cgroups",
    "sys",
    "net",
    "asound",
];

/// Mask top-level procfs directories that need handling beyond the generic
/// loop.
fn push_proc_dedicated_masks(ops: &mut Vec<SetupOp>) -> bwrap_core::Result<()> {
    // `/proc/asound` describes host sound hardware. The game goes through the
    // sandboxed PulseAudio socket, so an empty read-only tmpfs is enough.
    if Path::new("/proc/asound").is_dir() {
        mask_proc_dir(ops, Path::new("/proc/asound"))?;
    }
    Ok(())
}

fn mask_proc_dir(ops: &mut Vec<SetupOp>, dir: &Path) -> bwrap_core::Result<()> {
    ops.push(SetupOp::Tmpfs {
        dest: sandbox_path("--tmpfs", dir)?,
        perms: Mode::from_bits(0o555),
        size: None,
    });
    ops.push(SetupOp::RemountRo {
        dest: sandbox_path("--remount-ro", dir)?,
    });
    Ok(())
}

/// Hide every top-level `/proc` entry that is not in
/// [`PROC_KEEP_TOP_LEVEL`] (or a PID directory, which `hidepid` already scopes
/// to the sandbox's pid namespace).
///
/// Files and symlinks are replaced with `/dev/null`; directories become empty
/// read-only tmpfs mounts. The enumeration is done at launch time so entries
/// added by newer kernels are masked without another allowlist update.
fn push_proc_masks(ops: &mut Vec<SetupOp>) -> bwrap_core::Result<()> {
    push_proc_dedicated_masks(ops)?;
    let entries = std::fs::read_dir("/proc").map_err(|error| {
        bwrap_core::Error::invalid(format!("reading /proc for masking: {error}"))
    })?;
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| {
            bwrap_core::Error::invalid(format!("reading a /proc entry for masking: {error}"))
        })?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.chars().all(|ch| ch.is_ascii_digit()) || PROC_KEEP_TOP_LEVEL.contains(&name_str)
        {
            continue;
        }
        names.push(name);
    }
    names.sort();
    for name in names {
        let dest = Path::new("/proc").join(&name);
        let meta = std::fs::symlink_metadata(&dest).map_err(|error| {
            bwrap_core::Error::invalid(format!("stat {} for masking: {error}", dest.display()))
        })?;
        if meta.is_dir() {
            mask_proc_dir(ops, &dest)?;
        } else {
            ops.push(SetupOp::Mask {
                dest: sandbox_path("--mask", &dest)?,
            });
        }
    }
    Ok(())
}

/// Host directories under `/usr` the sandbox keeps as-is: the shared libraries
/// and the ABI loader, plus the data files the graphics and audio stack read
/// (Vulkan/GLVND vendor descriptions, fonts, ALSA and drirc configuration).
///
/// The rest of `/usr` stays invisible. That matters: `/usr` also holds `bin`
/// (2878 programs), `sbin`, `local` (whatever the user installed), `include`,
/// `src`, `lib32` (the i386 tree a 64-bit JVM never loads) and the cross
/// toolchains. A game needs none of it, and a shell inside the sandbox would
/// otherwise have a full toolbox.
const SYSTEM_USR_DIRS: &[&str] = &["/usr/lib", "/usr/lib64", "/usr/share"];

/// The only `/usr/bin` entries the sandbox gets, and only when the audio entry
/// script runs: the shell that interprets that script, the `sleep` in its
/// socket-wait loop, `setpriv` for the PulseAudio death tether, and PulseAudio
/// itself. A launch without the entry script runs the game binary directly and
/// needs no `/usr/bin` at all.
const SYSTEM_USR_BIN: &[&str] = &["sh", "sleep", "setpriv", "pulseaudio"];

/// Whether a host path is already visible in the sandbox because a mounted
/// system subtree contains it.
///
/// Used to decide that a launcher path needs no bind of its own. It has to stay
/// in step with what [`push_system_mounts`] actually mounts: a path under
/// `/usr/local` is *not* covered any more, so it gets bound explicitly instead of
/// silently disappearing.
fn system_tree_covers(path: &Path) -> bool {
    SYSTEM_USR_DIRS.iter().any(|dir| path.starts_with(dir))
        || ["/lib", "/lib64"]
            .iter()
            .any(|alias| path.starts_with(alias))
}

fn push_system_mounts(ops: &mut Vec<SetupOp>, with_entry_script: bool) -> bwrap_core::Result<()> {
    // Read-only system tree. The host root is never bind-mounted: bwrap starts
    // with an empty tmpfs root, and only these entries appear in it.
    for dir in SYSTEM_USR_DIRS {
        let path = Path::new(dir);
        if path.is_dir() {
            push_bind(ops, path, path, BindKind::ReadOnly, OnMissing::Fail)?;
        }
    }
    if with_entry_script {
        for tool in SYSTEM_USR_BIN {
            let path = Path::new("/usr/bin").join(tool);
            // The shell itself is not optional: without it the entry script
            // never runs and the launch would hang on a closed stdin instead of
            // reporting why. The other three are probed by the script itself.
            if tool == &"sh" {
                push_bind(ops, &path, &path, BindKind::ReadOnly, OnMissing::Fail)?;
            } else {
                push_bind_try(ops, &path, &path, BindKind::ReadOnly)?;
            }
        }
    }
    // `/bin`, `/lib` and `/lib64` are the aliases every ELF interpreter path and
    // loader search uses; each is a symlink into one of the mounted subtrees.
    // `/sbin` would point at the unmounted `/usr/sbin`, and the i386 `/lib32`
    // tree is never loaded by a 64-bit JVM, so both are left out.
    for link in ["/bin", "/lib", "/lib64"] {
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

    // The host's `/sys` is never bind-mounted. The graphics stack only needs
    // the render node's own device directory (see `push_gpu_sysfs`), and the
    // three CPU topology files below are what glibc reads for
    // `sysconf(_SC_NPROCESSORS_ONLN)`; everything else under `/sys` (devices,
    // buses, modules, firmware, `/sys/fs` with cgroup/bpf/fuse, power state,
    // kernel parameters) stays completely absent.
    for name in SYSFS_CPU_FILES {
        let path = Path::new("/sys/devices/system/cpu").join(name);
        if path.is_file() {
            push_bind_try(ops, &path, &path, BindKind::ReadOnly)?;
        }
    }

    Ok(())
}

/// The only `/sys` files the generic process environment needs: the CPU
/// topology entries glibc reads when a process asks how many CPUs are online.
const SYSFS_CPU_FILES: &[&str] = &["online", "possible", "present"];

fn push_device_mounts(ops: &mut Vec<SetupOp>) -> bwrap_core::Result<()> {
    ops.push(SetupOp::Dev {
        dest: sandbox_path("--dev", Path::new("/dev"))?,
    });
    // Sound device nodes are deliberately not exposed. Audio can still reach
    // the host through the PulseAudio/PipeWire sockets when present, while the
    // game has no direct ALSA/hardware access.
    // /dev/input is not exposed at all: the host input devices stay invisible
    // and the directory does not exist in the sandbox.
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
                push_gpu_sysfs(ops, &node)?;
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

/// Resolve the sysfs identity of a render node: the `/sys/dev/char/<major>:<minor>`
/// symlink, the literal target it stores, and the device directory that link
/// ultimately points through.
///
/// libdrm and Mesa resolve the render node to its parent device and read
/// `vendor`, `device`, `revision`, `uevent` and the `drm` subdirectory there.
/// Those files are the only sysfs state the game needs for GPU detection.
fn sysfs_paths_for_render_node(render_node: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(render_node).ok()?;
    let major = libc::major(meta.rdev());
    let minor = libc::minor(meta.rdev());
    sysfs_paths_for_char_device(Path::new("/sys"), major, minor)
}

fn sysfs_paths_for_char_device(
    sysfs: &Path,
    major: u32,
    minor: u32,
) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let char_link = sysfs.join(format!("dev/char/{major}:{minor}"));
    let link_target = std::fs::read_link(&char_link).ok()?;
    let render_dir = std::fs::canonicalize(&char_link).ok()?;
    let device_dir = std::fs::canonicalize(render_dir.join("device")).unwrap_or(render_dir);
    if !device_dir.starts_with(sysfs.join("devices")) {
        return None;
    }
    Some((char_link, link_target, device_dir))
}

/// Mount a render node's sysfs identity, not the whole host `/sys`.
///
/// The char-device symlink is recreated verbatim so `/sys/dev/char/<major>:<minor>`
/// resolves; the device directory (which also contains the `drm/renderD*`
/// directory the link points at) is bound read-only. Nothing else under `/sys`
/// exists in the sandbox.
fn push_gpu_sysfs_at(
    ops: &mut Vec<SetupOp>,
    char_link: &Path,
    link_target: &Path,
    device_dir: &Path,
) -> bwrap_core::Result<()> {
    ops.push(SetupOp::Symlink {
        target: host_path("--symlink", link_target)?,
        dest: sandbox_path("--symlink", char_link)?,
    });
    push_bind_try(ops, device_dir, device_dir, BindKind::ReadOnly)?;
    Ok(())
}

fn push_gpu_sysfs(ops: &mut Vec<SetupOp>, render_node: &Path) -> bwrap_core::Result<()> {
    let Some((char_link, link_target, device_dir)) = sysfs_paths_for_render_node(render_node)
    else {
        return Ok(());
    };
    push_gpu_sysfs_at(ops, &char_link, &link_target, &device_dir)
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

/// Display plan for a proxy the launcher started itself (调试 → 启动并调试
/// X11 过滤器).
///
/// The proxy's socket keeps its own absolute path inside the sandbox and its
/// cookie lands at the usual `XAUTHORITY` location, so a sandboxed game sees
/// the same display and credential shape it would get from the helper's own
/// filter. The socket lives under the host `/tmp`, which the sandbox replaces:
/// the plan mounts it explicitly rather than relying on host paths.
fn debug_display_plan(display: &str, auth: &Path) -> Option<DisplayPlan> {
    let socket = x11_socket_for(OsStr::new(display))?;
    Some(DisplayPlan {
        wayland_host: None,
        wayland_display: None,
        x11_host: Some(socket.clone()),
        x11_display: Some(OsString::from(display)),
        x11_sandbox_path: Some(socket),
        xauthority: Some(auth.to_path_buf()),
    })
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

    plan
}

fn find_host_binary(name: &str) -> Option<PathBuf> {
    ["/usr/local/bin", "/usr/bin", "/bin"]
        .into_iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
}

fn private_pulse_module_available() -> bool {
    let module = "module-pipe-sink.so";
    let Ok(entries) = std::fs::read_dir("/usr/lib") else {
        return false;
    };
    for entry in entries.flatten() {
        let root = entry.path();
        let Some(name) = root.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with("pulse-") && root.join("modules").join(module).is_file() {
            return true;
        }
        if root.join("pulseaudio").join(module).is_file() {
            return true;
        }
    }
    false
}

/// Detect the host PulseAudio endpoint for the narrow host-side pacat bridge.
/// The host socket/cookie are never mounted into the sandbox; they are only
/// used by `AudioBridge` outside bwrap.
fn detect_audio_plan() -> AudioPlan {
    let host_pulse_host = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .map(|runtime| runtime.join("pulse/native"))
        .filter(|path| {
            std::fs::metadata(path)
                .map(|meta| meta.file_type().is_socket())
                .unwrap_or(false)
        });
    if host_pulse_host.is_none()
        || find_host_binary("pacat").is_none()
        || find_host_binary("pulseaudio").is_none()
        || !private_pulse_module_available()
    {
        return AudioPlan::default();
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
    AudioPlan {
        host_pulse_host,
        host_pulse_cookie: cookie.filter(|path| exists(path)),
    }
}

/// Environment for both the helper process and the sandboxed JVM. It is built
/// in the launcher before the helper starts, so even the sandbox's pid-1 reaper
/// never carries the launcher's original environment in `/proc/1/environ`.
fn sanitized_env(
    root: &Path,
    version: &str,
    plan: &DisplayPlan,
    audio: &AudioPlan,
) -> Vec<(OsString, OsString)> {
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
    if audio.host_pulse_host.is_some() {
        env.push(pair("PULSE_SERVER", OsStr::new(PRIVATE_PULSE_SERVER)));
        env.push(pair("PULSE_RUNTIME_PATH", OsStr::new(PRIVATE_PULSE_DIR)));
        env.push(pair(
            "PULSE_LATENCY_MSEC",
            OsStr::new(PRIVATE_AUDIO_LATENCY_MSEC),
        ));
    }
    // Keep lavapipe out of the sandbox. Behind the X11 filter the CPU device's
    // X11 WSI never initialises, and the loader still asks it for presentation
    // support, which dereferences the null connection (SIGSEGV in
    // libvulkan_lvp.so, si_addr=0x1). Restricting the ICD list to hardware
    // drivers removes that device from enumeration; no hardware ICD means no
    // override and the client keeps whatever the host offers.
    if let Some(drivers) = sandbox_vulkan_driver_files() {
        env.push(pair("VK_DRIVER_FILES", drivers.as_os_str()));
        env.push(pair("VK_ICD_FILENAMES", drivers.as_os_str()));
    }
    env
}

/// The Vulkan ICDs a sandboxed client may see: every installed hardware driver,
/// minus lavapipe.
///
/// The CPU device is the only one that cannot work behind the X11 filter, so
/// it is the only one dropped. Paths come from the host, and both the ICD json
/// files and the libraries they name are already visible inside the sandbox
/// (`/usr/share`, `/usr/lib`, `/etc/vulkan`).
fn sandbox_vulkan_driver_files() -> Option<OsString> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for dir in ["/etc/vulkan/icd.d", "/usr/share/vulkan/icd.d"] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.contains("lvp") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            if !text.contains("library_path") || text.contains("libvulkan_lvp") {
                continue;
            }
            paths.push(path);
        }
    }
    if paths.is_empty() {
        return None;
    }
    let joined = paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(":");
    Some(OsString::from(joined))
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
        push_bind_required(
            ops,
            host_socket,
            &target,
            BindKind::ReadWrite,
            "the Wayland socket",
        )?;
    }

    // X11: the one display socket and its authority cookie. `x11_sandbox_path`
    // is where the socket is mounted inside the sandbox (the proxy's private
    // socket lives elsewhere on the host); for the direct path it is the same
    // path as the host socket.
    if let Some(socket) = &display.x11_host {
        let dest = display.x11_sandbox_path.as_deref().unwrap_or(socket);
        if let Some(parent) = dest.parent() {
            push_dir(ops, parent, 0o1777)?;
        }
        push_bind_required(
            ops,
            socket,
            dest,
            BindKind::ReadWrite,
            "the X11 display socket",
        )?;
        if let Some(authority) = &display.xauthority {
            let target = runtime_dir.join("Xauthority");
            push_bind_try(ops, authority, &target, BindKind::ReadOnly)?;
        }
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
        if system_tree_covers(path)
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
        system_tree_covers(path)
            || ["/bin", "/sbin"]
                .iter()
                .any(|alias| path.starts_with(alias))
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

/// Syscall allowlist copied from Modrinth's bubblewrap sandbox backend:
/// https://github.com/modrinth/code/blob/main/packages/modrinth-sandbox/src/backend/linux/bubblewrap.rs
///
/// The source list itself references moby/profiles' default seccomp profile
/// (https://github.com/moby/profiles/blob/fa50b7287199d1c781284d1a34d1395a62e57f1e/seccomp/default.json).
/// Names that do not exist on x86_64 (32-bit-only aliases, time64 variants and
/// riscv-specific calls) are omitted, matching `ScmpSyscall::from_name` skipping
/// unknown names in the source filter. Conditional syscalls handled separately
/// (`clone`, `clone3`, `socket`, `personality`, `mknod`, `mknodat`) are absent
/// from this unconditional list.
const ALLOWED_SYSCALLS: &[u32] = &[
    libc::SYS_read as u32,
    libc::SYS_write as u32,
    libc::SYS_open as u32,
    libc::SYS_close as u32,
    libc::SYS_stat as u32,
    libc::SYS_fstat as u32,
    libc::SYS_lstat as u32,
    libc::SYS_poll as u32,
    libc::SYS_lseek as u32,
    libc::SYS_mmap as u32,
    libc::SYS_mprotect as u32,
    libc::SYS_munmap as u32,
    libc::SYS_brk as u32,
    libc::SYS_rt_sigaction as u32,
    libc::SYS_rt_sigprocmask as u32,
    libc::SYS_rt_sigreturn as u32,
    libc::SYS_ioctl as u32,
    libc::SYS_pread64 as u32,
    libc::SYS_pwrite64 as u32,
    libc::SYS_readv as u32,
    libc::SYS_writev as u32,
    libc::SYS_access as u32,
    libc::SYS_pipe as u32,
    libc::SYS_select as u32,
    libc::SYS_sched_yield as u32,
    libc::SYS_mremap as u32,
    libc::SYS_msync as u32,
    libc::SYS_mincore as u32,
    libc::SYS_madvise as u32,
    libc::SYS_shmget as u32,
    libc::SYS_shmat as u32,
    libc::SYS_shmctl as u32,
    libc::SYS_dup as u32,
    libc::SYS_dup2 as u32,
    libc::SYS_pause as u32,
    libc::SYS_nanosleep as u32,
    libc::SYS_getitimer as u32,
    libc::SYS_alarm as u32,
    libc::SYS_setitimer as u32,
    libc::SYS_getpid as u32,
    libc::SYS_sendfile as u32,
    libc::SYS_connect as u32,
    libc::SYS_accept as u32,
    libc::SYS_sendto as u32,
    libc::SYS_recvfrom as u32,
    libc::SYS_sendmsg as u32,
    libc::SYS_recvmsg as u32,
    libc::SYS_shutdown as u32,
    libc::SYS_bind as u32,
    libc::SYS_listen as u32,
    libc::SYS_getsockname as u32,
    libc::SYS_getpeername as u32,
    libc::SYS_socketpair as u32,
    libc::SYS_setsockopt as u32,
    libc::SYS_getsockopt as u32,
    libc::SYS_fork as u32,
    libc::SYS_vfork as u32,
    libc::SYS_execve as u32,
    libc::SYS_exit as u32,
    libc::SYS_wait4 as u32,
    libc::SYS_kill as u32,
    libc::SYS_uname as u32,
    libc::SYS_semget as u32,
    libc::SYS_semop as u32,
    libc::SYS_semctl as u32,
    libc::SYS_shmdt as u32,
    libc::SYS_msgget as u32,
    libc::SYS_msgsnd as u32,
    libc::SYS_msgrcv as u32,
    libc::SYS_msgctl as u32,
    libc::SYS_fcntl as u32,
    libc::SYS_flock as u32,
    libc::SYS_fsync as u32,
    libc::SYS_fdatasync as u32,
    libc::SYS_truncate as u32,
    libc::SYS_ftruncate as u32,
    libc::SYS_getdents as u32,
    libc::SYS_getcwd as u32,
    libc::SYS_chdir as u32,
    libc::SYS_fchdir as u32,
    libc::SYS_rename as u32,
    libc::SYS_mkdir as u32,
    libc::SYS_rmdir as u32,
    libc::SYS_creat as u32,
    libc::SYS_link as u32,
    libc::SYS_unlink as u32,
    libc::SYS_symlink as u32,
    libc::SYS_readlink as u32,
    libc::SYS_chmod as u32,
    libc::SYS_fchmod as u32,
    libc::SYS_chown as u32,
    libc::SYS_fchown as u32,
    libc::SYS_lchown as u32,
    libc::SYS_umask as u32,
    libc::SYS_gettimeofday as u32,
    libc::SYS_getrlimit as u32,
    libc::SYS_getrusage as u32,
    libc::SYS_sysinfo as u32,
    libc::SYS_times as u32,
    libc::SYS_getuid as u32,
    libc::SYS_getgid as u32,
    libc::SYS_setuid as u32,
    libc::SYS_setgid as u32,
    libc::SYS_geteuid as u32,
    libc::SYS_getegid as u32,
    libc::SYS_setpgid as u32,
    libc::SYS_getppid as u32,
    libc::SYS_getpgrp as u32,
    libc::SYS_setsid as u32,
    libc::SYS_setreuid as u32,
    libc::SYS_setregid as u32,
    libc::SYS_getgroups as u32,
    libc::SYS_setgroups as u32,
    libc::SYS_setresuid as u32,
    libc::SYS_getresuid as u32,
    libc::SYS_setresgid as u32,
    libc::SYS_getresgid as u32,
    libc::SYS_getpgid as u32,
    libc::SYS_setfsuid as u32,
    libc::SYS_setfsgid as u32,
    libc::SYS_getsid as u32,
    libc::SYS_capget as u32,
    libc::SYS_capset as u32,
    libc::SYS_rt_sigpending as u32,
    libc::SYS_rt_sigtimedwait as u32,
    libc::SYS_rt_sigqueueinfo as u32,
    libc::SYS_rt_sigsuspend as u32,
    libc::SYS_sigaltstack as u32,
    libc::SYS_utime as u32,
    libc::SYS_statfs as u32,
    libc::SYS_fstatfs as u32,
    libc::SYS_getpriority as u32,
    libc::SYS_setpriority as u32,
    libc::SYS_sched_setparam as u32,
    libc::SYS_sched_getparam as u32,
    libc::SYS_sched_setscheduler as u32,
    libc::SYS_sched_getscheduler as u32,
    libc::SYS_sched_get_priority_max as u32,
    libc::SYS_sched_get_priority_min as u32,
    libc::SYS_sched_rr_get_interval as u32,
    libc::SYS_mlock as u32,
    libc::SYS_munlock as u32,
    libc::SYS_mlockall as u32,
    libc::SYS_munlockall as u32,
    libc::SYS_prctl as u32,
    libc::SYS_arch_prctl as u32,
    libc::SYS_adjtimex as u32,
    libc::SYS_setrlimit as u32,
    libc::SYS_sync as u32,
    libc::SYS_gettid as u32,
    libc::SYS_readahead as u32,
    libc::SYS_setxattr as u32,
    libc::SYS_lsetxattr as u32,
    libc::SYS_fsetxattr as u32,
    libc::SYS_getxattr as u32,
    libc::SYS_lgetxattr as u32,
    libc::SYS_fgetxattr as u32,
    libc::SYS_listxattr as u32,
    libc::SYS_llistxattr as u32,
    libc::SYS_flistxattr as u32,
    libc::SYS_removexattr as u32,
    libc::SYS_lremovexattr as u32,
    libc::SYS_fremovexattr as u32,
    libc::SYS_tkill as u32,
    libc::SYS_time as u32,
    libc::SYS_futex as u32,
    libc::SYS_sched_setaffinity as u32,
    libc::SYS_sched_getaffinity as u32,
    libc::SYS_set_thread_area as u32,
    libc::SYS_io_setup as u32,
    libc::SYS_io_destroy as u32,
    libc::SYS_io_getevents as u32,
    libc::SYS_io_submit as u32,
    libc::SYS_io_cancel as u32,
    libc::SYS_get_thread_area as u32,
    libc::SYS_epoll_create as u32,
    libc::SYS_epoll_ctl_old as u32,
    libc::SYS_epoll_wait_old as u32,
    libc::SYS_remap_file_pages as u32,
    libc::SYS_getdents64 as u32,
    libc::SYS_set_tid_address as u32,
    libc::SYS_restart_syscall as u32,
    libc::SYS_semtimedop as u32,
    libc::SYS_fadvise64 as u32,
    libc::SYS_timer_create as u32,
    libc::SYS_timer_settime as u32,
    libc::SYS_timer_gettime as u32,
    libc::SYS_timer_getoverrun as u32,
    libc::SYS_timer_delete as u32,
    libc::SYS_clock_gettime as u32,
    libc::SYS_clock_getres as u32,
    libc::SYS_clock_nanosleep as u32,
    libc::SYS_exit_group as u32,
    libc::SYS_epoll_wait as u32,
    libc::SYS_epoll_ctl as u32,
    libc::SYS_tgkill as u32,
    libc::SYS_utimes as u32,
    libc::SYS_mq_open as u32,
    libc::SYS_mq_unlink as u32,
    libc::SYS_mq_timedsend as u32,
    libc::SYS_mq_timedreceive as u32,
    libc::SYS_mq_notify as u32,
    libc::SYS_mq_getsetattr as u32,
    libc::SYS_waitid as u32,
    libc::SYS_ioprio_set as u32,
    libc::SYS_ioprio_get as u32,
    libc::SYS_inotify_init as u32,
    libc::SYS_inotify_add_watch as u32,
    libc::SYS_inotify_rm_watch as u32,
    libc::SYS_openat as u32,
    libc::SYS_mkdirat as u32,
    libc::SYS_fchownat as u32,
    libc::SYS_futimesat as u32,
    libc::SYS_newfstatat as u32,
    libc::SYS_unlinkat as u32,
    libc::SYS_renameat as u32,
    libc::SYS_linkat as u32,
    libc::SYS_symlinkat as u32,
    libc::SYS_readlinkat as u32,
    libc::SYS_fchmodat as u32,
    libc::SYS_faccessat as u32,
    libc::SYS_pselect6 as u32,
    libc::SYS_ppoll as u32,
    libc::SYS_set_robust_list as u32,
    libc::SYS_get_robust_list as u32,
    libc::SYS_splice as u32,
    libc::SYS_tee as u32,
    libc::SYS_sync_file_range as u32,
    libc::SYS_vmsplice as u32,
    libc::SYS_utimensat as u32,
    libc::SYS_epoll_pwait as u32,
    libc::SYS_signalfd as u32,
    libc::SYS_timerfd_create as u32,
    libc::SYS_eventfd as u32,
    libc::SYS_fallocate as u32,
    libc::SYS_timerfd_settime as u32,
    libc::SYS_timerfd_gettime as u32,
    libc::SYS_accept4 as u32,
    libc::SYS_signalfd4 as u32,
    libc::SYS_eventfd2 as u32,
    libc::SYS_epoll_create1 as u32,
    libc::SYS_dup3 as u32,
    libc::SYS_pipe2 as u32,
    libc::SYS_inotify_init1 as u32,
    libc::SYS_preadv as u32,
    libc::SYS_pwritev as u32,
    libc::SYS_rt_tgsigqueueinfo as u32,
    libc::SYS_recvmmsg as u32,
    libc::SYS_fanotify_mark as u32,
    libc::SYS_prlimit64 as u32,
    libc::SYS_name_to_handle_at as u32,
    libc::SYS_clock_adjtime as u32,
    libc::SYS_syncfs as u32,
    libc::SYS_sendmmsg as u32,
    libc::SYS_getcpu as u32,
    libc::SYS_sched_setattr as u32,
    libc::SYS_sched_getattr as u32,
    libc::SYS_renameat2 as u32,
    libc::SYS_seccomp as u32,
    libc::SYS_getrandom as u32,
    libc::SYS_memfd_create as u32,
    libc::SYS_execveat as u32,
    libc::SYS_membarrier as u32,
    libc::SYS_mlock2 as u32,
    libc::SYS_copy_file_range as u32,
    libc::SYS_preadv2 as u32,
    libc::SYS_pwritev2 as u32,
    libc::SYS_pkey_mprotect as u32,
    libc::SYS_pkey_alloc as u32,
    libc::SYS_pkey_free as u32,
    libc::SYS_statx as u32,
    333, // io_pgetevents
    libc::SYS_rseq as u32,
    335, // uretprobe
    libc::SYS_pidfd_send_signal as u32,
    libc::SYS_pidfd_open as u32,
    libc::SYS_close_range as u32,
    libc::SYS_openat2 as u32,
    libc::SYS_faccessat2 as u32,
    libc::SYS_epoll_pwait2 as u32,
    libc::SYS_landlock_create_ruleset as u32,
    libc::SYS_landlock_add_rule as u32,
    libc::SYS_landlock_restrict_self as u32,
    libc::SYS_memfd_secret as u32,
    libc::SYS_process_mrelease as u32,
    libc::SYS_futex_waitv as u32,
    451, // cachestat
    libc::SYS_fchmodat2 as u32,
    453, // map_shadow_stack
    454, // futex_wake
    455, // futex_wait
    456, // futex_requeue
    457, // statmount
    458, // listmount
    libc::SYS_mseal as u32,
    463, // setxattrat
    464, // getxattrat
    465, // listxattrat
    466, // removexattrat
];

const CLONE_NAMESPACE_FLAGS: u32 = (libc::CLONE_NEWNS
    | libc::CLONE_NEWUTS
    | libc::CLONE_NEWIPC
    | libc::CLONE_NEWUSER
    | libc::CLONE_NEWPID
    | libc::CLONE_NEWNET
    | libc::CLONE_NEWCGROUP) as u32;

/// Every syscall the filter can allow, including conditional ones. Used by
/// tests to keep allowlist and denial expectations in sync.
#[cfg(test)]
fn allowed_syscalls() -> Vec<u32> {
    let mut calls = ALLOWED_SYSCALLS.to_vec();
    for call in [
        libc::SYS_clone,
        libc::SYS_clone3,
        libc::SYS_socket,
        libc::SYS_personality,
        libc::SYS_mknod,
        libc::SYS_mknodat,
    ] {
        calls.push(call as u32);
    }
    calls
}

/// Compile the allowlist into a libseccomp filter and export it as the
/// classic-BPF bytes accepted by bwrap's `--seccomp`/`SeccompSource::Single`.
///
/// Default action (and bad-architecture action) is EPERM; only explicit
/// allowlist entries return ALLOW. libseccomp rewrites the architecture check
/// itself, which also rejects foreign syscall ABIs such as 32-bit int 0x80.
#[cfg(target_os = "linux")]
fn seccomp_program() -> Result<Vec<u8>, String> {
    use libseccomp::{ScmpAction, ScmpArgCompare, ScmpCompareOp, ScmpFilterContext, ScmpSyscall};

    let mut filter =
        ScmpFilterContext::new(ScmpAction::Errno(libc::EPERM)).map_err(|e| e.to_string())?;

    let allow = ScmpAction::Allow;
    let raw = |nr: libc::c_long| ScmpSyscall::from_raw_syscall(nr as libc::c_int);

    for &call in ALLOWED_SYSCALLS {
        filter
            .add_rule(allow, raw(call as libc::c_long))
            .map_err(|e| e.to_string())?;
    }

    // clone: allow the namespace-free case; any CLONE_NEW* flag falls through
    // to the default EPERM action, matching the Modrinth allowlist rule.
    filter
        .add_rule_conditional(
            allow,
            raw(libc::SYS_clone),
            &[ScmpArgCompare::new(
                0,
                ScmpCompareOp::MaskedEqual(CLONE_NAMESPACE_FLAGS as u64),
                0,
            )],
        )
        .map_err(|e| e.to_string())?;

    // clone3: return ENOSYS so glibc falls back to clone, as in the source.
    filter
        .add_rule(ScmpAction::Errno(libc::ENOSYS), raw(libc::SYS_clone3))
        .map_err(|e| e.to_string())?;

    // module-pipe-sink unconditionally calls mkfifo() (mknodat on modern glibc)
    // and ignores EEXIST. Allow only FIFO creation so PulseAudio can open the
    // host-created FIFO, while character/block device nodes stay denied.
    for (call, mode_arg) in [(libc::SYS_mknod, 1u32), (libc::SYS_mknodat, 2)] {
        filter
            .add_rule_conditional(
                allow,
                raw(call),
                &[ScmpArgCompare::new(
                    mode_arg,
                    ScmpCompareOp::MaskedEqual(libc::S_IFMT as u64),
                    libc::S_IFIFO as u64,
                )],
            )
            .map_err(|e| e.to_string())?;
    }

    // socket: libseccomp rejects a conditional rule for socket with EACCES, so
    // this keeps the generic allow rule matching the hand-written program.
    filter
        .add_rule(allow, raw(libc::SYS_socket))
        .map_err(|e| e.to_string())?;

    // personality: allow only the personalities the source filter permits,
    // with the default EPERM action covering every other value.
    for value in [0x0u64, 0x8, 0x20000, 0x20008, 0xffff_ffff] {
        filter
            .add_rule_conditional(
                allow,
                raw(libc::SYS_personality),
                &[ScmpArgCompare::new(0, ScmpCompareOp::Equal, value)],
            )
            .map_err(|e| e.to_string())?;
    }

    // `export_bpf_mem` is only available when libseccomp is >= 2.6.0 at build
    // time; `export_bpf` exists in every version, so write through a pipe.
    let mut fds = [0 as RawFd; 2];
    // SAFETY: fds is a valid two-element array; pipe2 writes both descriptors.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: both descriptors came from a successful pipe2 call.
    let writer = unsafe { std::fs::File::from_raw_fd(fds[1]) };
    filter.export_bpf(&writer).map_err(|e| e.to_string())?;
    drop(writer);
    // SAFETY: the read descriptor came from the same pipe2 call and is owned here.
    let mut reader = unsafe { std::fs::File::from_raw_fd(fds[0]) };
    let mut program = Vec::new();
    reader
        .read_to_end(&mut program)
        .map_err(|e| e.to_string())?;
    Ok(program)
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
    let program = seccomp_program().map_err(|error| bwrap_core::Error::Io {
        message: format!("compile seccomp program: {error}").into(),
        source: std::io::Error::other(error),
    })?;
    file.write_all(&program)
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

fn build_config(request: &Request, with_entry_script: bool) -> bwrap_core::Result<Config> {
    let root = absolute(&request.root);
    let cwd = absolute(&request.cwd);
    let version_dir = root.join("versions").join(&request.version);
    let exe = absolute(Path::new(&request.exe));
    let mut ops = Vec::new();

    push_system_mounts(&mut ops, with_entry_script)?;
    push_device_mounts(&mut ops)?;

    ops.push(SetupOp::HardenedProc {
        dest: sandbox_path("--proc", Path::new("/proc"))?,
    });
    push_proc_sys(&mut ops)?;
    push_proc_masks(&mut ops)?;
    ops.push(SetupOp::Tmpfs {
        dest: sandbox_path("--tmpfs", Path::new("/tmp"))?,
        perms: Mode::from_bits(0o1777),
        size: None,
    });
    let runtime_dir = PathBuf::from("/tmp/.aotium-runtime");
    push_dir(&mut ops, &runtime_dir, 0o700)?;
    if let Some(fifo) = &request.audio_fifo_host {
        push_dir(&mut ops, Path::new(PRIVATE_PULSE_DIR), 0o700)?;
        push_bind(
            &mut ops,
            fifo,
            Path::new(PRIVATE_AUDIO_FIFO),
            BindKind::ReadWrite,
            OnMissing::Fail,
        )?;
    }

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

    let mut command = Vec::new();
    if with_entry_script {
        // No `-c`, no operands: the script and the game argv arrive on stdin, so
        // the shell's command line is exactly `/bin/sh`. bwrap has already
        // chdir'd, and the script cd's to the same place before it starts the
        // game.
        command.push(OsString::from("/bin/sh"));
    } else {
        command.push(request.exe.clone());
        command.extend(request.args.iter().cloned());
    }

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
#[allow(clippy::too_many_arguments)]
pub fn wrapped_command(
    helper: &Path,
    root: &Path,
    version: &str,
    exe: &Path,
    args: &[String],
    cwd: &Path,
    die_with_parent: bool,
    with_audio: bool,
    use_xfilter: bool,
    debug_display: Option<(&str, &Path)>,
) -> (Command, Vec<u8>) {
    // A debug session already started the launcher's own proxy: point the
    // sandbox at that socket and cookie instead of the host display, and let
    // the helper skip its own filter so the game is not proxied twice.
    let debug_plan = debug_display.and_then(|(display, auth)| debug_display_plan(display, auth));
    let plan = debug_plan.clone().unwrap_or_else(detect_display_plan);
    let use_xfilter = use_xfilter && debug_plan.is_none();
    let audio = if with_audio {
        detect_audio_plan()
    } else {
        AudioPlan::default()
    };
    // The sandbox exposes host resource limits through cgroups just like a
    // container does; make HotSpot honour them. This is only added on the
    // sandbox launch path, so exported commands and scripts stay unchanged.
    let mut sandbox_args = Vec::with_capacity(args.len() + 1);
    sandbox_args.push(OsString::from("-XX:+UseContainerSupport"));
    sandbox_args.extend(args.iter().map(OsString::from));
    let request = Request {
        die_with_parent,
        with_audio,
        isolate_abstract_unix: false,
        xfilter: use_xfilter,
        root: absolute(root),
        version: OsString::from(version),
        cwd: absolute(cwd),
        display: DisplayPlan {
            x11_display: plan.x11_display.clone(),
            ..plan
        },
        audio,
        audio_fifo_host: None,
        exe: absolute(exe).into_os_string(),
        args: sandbox_args,
    };
    let mut config = encode_request(&request);
    // The entry script rides behind the request, never on a command line: it
    // carries the game argv, the account token included. It is appended whenever
    // audio was asked for; the helper uses it only if the bridge started.
    if request.with_audio {
        config.extend_from_slice(&audio_entry_script(
            &request.cwd,
            &request.exe,
            &request.args,
        ));
    }
    let mut command = Command::new(helper);
    command.arg0(HELPER_ARG);
    // Trim the environment here, before the helper exists: the helper then
    // passes it through unchanged, including to bwrap's pid-1 reaper.
    command.env_clear();
    command.envs(sanitized_env(
        root,
        version,
        &request.display,
        &request.audio,
    ));
    command.stdin(Stdio::piped());
    (command, config)
}

/// How long a launch waits for the JVM to appear under the sandbox helper
/// before it gives up and reports the helper's own pid.
///
/// Two seconds was not enough: with the audio bridge on, the entry script waits
/// up to three seconds for the private PulseAudio socket before it execs the
/// game, and bwrap setup plus the JVM exec add to that. When the wait expired
/// the launcher silently handed Arthas the *bwrap helper's* pid instead of the
/// game's, so the attach failed against the wrong process.
pub const GAME_PID_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Find the host PID of the spawned JVM among the helper's descendants.
///
/// With a pid namespace the helper's direct child is bwrap's pid-1 reaper and
/// the JVM is its child; JDK 28's attach implementation maps the host PID to
/// the inner pid through `NSpid`, so the UI/Arthas needs the host PID.
///
/// Returns `None` early when the helper itself is gone: the JVM only ever
/// exists under the helper, so a dead helper means no pid will ever appear and
/// there is no point burning the whole timeout.
pub fn wait_for_game_pid(helper: u32, exe: &Path, timeout: std::time::Duration) -> Option<u32> {
    let want = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(pid) = game_pid(helper, &want) {
            return Some(pid);
        }
        if !Path::new(&format!("/proc/{helper}")).exists() {
            return None;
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
        // Strict match: the process's executable is the very Java that was
        // launched. The sandbox bind-mounts the runtime at the same path, so
        // the link resolves from the host as well.
        let actual = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
        if actual
            .as_ref()
            .and_then(|path| std::fs::canonicalize(path).ok())
            .as_deref()
            == Some(want)
        {
            return Some(pid);
        }
        // The exe link can be unreadable while the JVM is still exec'ing, or
        // fail to resolve when its path does not exist in this mount
        // namespace. The comm is the executable's own name and needs no path
        // resolution; among the helper's descendants only the JVM is ever
        // called `java` (the helper, the X11 filter and `pacat` are not).
        if let Ok(comm) = std::fs::read_to_string(format!("/proc/{pid}/comm")) {
            if comm.trim_end() == "java" {
                return Some(pid);
            }
        }
    }
    None
}

/// How a launch enters the sandbox.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sandbox<'a> {
    /// The user switched the sandbox off. Nothing is hidden from the game.
    Disabled,
    /// Run the game under the helper at this path.
    Enabled(&'a Path),
}

/// Decide whether this launch goes through the sandbox helper.
///
/// A missing helper path is **not** "the sandbox is off": the launcher always
/// knows where its own executable is, so an empty path means the setup broke.
/// Returning `Ok(None)` there used to launch the game with no sandbox at all
/// while the settings still said otherwise, which is the one failure mode a
/// security switch must never have.
#[cfg(target_os = "linux")]
pub fn setup(disable_sandbox: bool, helper: Option<&Path>) -> crate::error::Result<Sandbox<'_>> {
    if disable_sandbox {
        return Ok(Sandbox::Disabled);
    }
    let Some(helper) = helper.filter(|path| !path.as_os_str().is_empty()) else {
        return Err(crate::error::Error::missing(
            t!("core_launch_015").to_string(),
        ));
    };
    if !helper.is_file() {
        return Err(crate::error::Error::missing(
            t!("core_launch_016", arg1 = helper.display()).to_string(),
        ));
    }
    Ok(Sandbox::Enabled(helper))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bind_dests(ops: &[SetupOp]) -> Vec<String> {
        ops.iter()
            .filter_map(|op| match op {
                SetupOp::Bind { dest, .. } => Some(dest.to_string()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_system_tree_is_narrowed_to_libraries_data_and_the_script_tools() {
        let mut ops = Vec::new();
        push_system_mounts(&mut ops, true).unwrap();
        let dests = bind_dests(&ops);
        // The loader, glibc, the graphics stack and the data files stay.
        for kept in ["/usr/lib", "/usr/lib64", "/usr/share"] {
            assert!(dests.iter().any(|dest| dest == kept), "{kept} must stay");
        }
        // ...and no other part of /usr does.
        for gone in [
            "/usr",
            "/usr/bin",
            "/usr/sbin",
            "/usr/lib32",
            "/usr/libexec",
            "/usr/local",
            "/usr/include",
            "/usr/src",
        ] {
            assert!(
                !dests.iter().any(|dest| dest == gone),
                "{gone} must not be mounted"
            );
        }
        // Only the four tools the entry script runs.
        let usr_bin: Vec<&String> = dests
            .iter()
            .filter(|dest| dest.starts_with("/usr/bin/"))
            .collect();
        assert_eq!(
            usr_bin,
            SYSTEM_USR_BIN
                .iter()
                .map(|tool| format!("/usr/bin/{tool}"))
                .collect::<Vec<_>>()
                .iter()
                .collect::<Vec<_>>(),
            "/usr/bin must be exactly the tools the entry script needs"
        );
        // The aliases point into the mounted subtrees; /sbin and /lib32 do not.
        let links: Vec<String> = ops
            .iter()
            .filter_map(|op| match op {
                SetupOp::Symlink { dest, .. } => Some(dest.to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(links, ["/bin", "/lib", "/lib64"]);
    }

    #[test]
    fn a_launch_without_the_entry_script_gets_no_usr_bin() {
        let mut ops = Vec::new();
        push_system_mounts(&mut ops, false).unwrap();
        let dests = bind_dests(&ops);
        assert!(
            !dests.iter().any(|dest| dest.starts_with("/usr/bin")),
            "the game binary is executed directly, so no shell tools are needed"
        );
        assert!(dests.iter().any(|dest| dest == "/usr/lib"));
    }

    #[test]
    fn launcher_paths_under_the_unmounted_usr_still_get_their_own_bind() {
        // `/usr/share` is mounted, so a path inside it needs nothing extra...
        assert!(system_tree_covers(Path::new("/usr/share/java/agent.jar")));
        assert!(system_tree_covers(Path::new("/usr/lib/x86_64-linux-gnu")));
        assert!(system_tree_covers(Path::new("/lib/x86_64-linux-gnu")));
        // ...but `/usr/local` (or `/usr/bin`) is not mounted as a tree, so the
        // launcher path has to be bound explicitly rather than assumed present.
        assert!(!system_tree_covers(Path::new("/usr/local/bin/agent.jar")));
        assert!(!system_tree_covers(Path::new("/usr/bin/java")));
        assert!(!system_tree_covers(Path::new("/usr/sbin/tool")));
    }

    #[test]
    fn the_whole_sys_tree_is_not_bind_mounted() {
        let mut ops = Vec::new();
        push_system_mounts(&mut ops, false).unwrap();
        let dests = bind_dests(&ops);
        assert!(
            !dests.iter().any(|dest| dest == "/sys"),
            "the host /sys tree must stay unmounted"
        );
        for dest in &dests {
            if dest.starts_with("/sys") {
                assert!(
                    dest.starts_with("/sys/devices/system/cpu/"),
                    "only the CPU topology files may be bound from /sys: {dest}"
                );
            }
        }
        for name in SYSFS_CPU_FILES {
            let expected = format!("/sys/devices/system/cpu/{name}");
            if Path::new(&expected).is_file() {
                assert!(
                    dests.iter().any(|dest| dest == &expected),
                    "{expected} must be bound"
                );
            }
        }
        assert!(
            !ops.iter().any(|op| matches!(
                op,
                SetupOp::Tmpfs { dest, .. } | SetupOp::RemountRo { dest }
                    if dest.to_string() == "/sys/fs"
            )),
            "/sys/fs no longer exists in the sandbox, so it needs no mask"
        );
    }

    #[test]
    fn a_render_node_gets_only_its_own_device_directory_from_sysfs() {
        let tmp = tempfile::tempdir().unwrap();
        let sysfs = tmp.path();
        let render = sysfs.join("devices/pci0000:00/0000:00:02.0/drm/renderD128");
        let device = sysfs.join("devices/pci0000:00/0000:00:02.0");
        std::fs::create_dir_all(&render).unwrap();
        std::fs::create_dir_all(sysfs.join("dev/char")).unwrap();
        std::os::unix::fs::symlink(
            "../../devices/pci0000:00/0000:00:02.0/drm/renderD128",
            sysfs.join("dev/char/226:128"),
        )
        .unwrap();
        std::os::unix::fs::symlink("../../../0000:00:02.0", render.join("device")).unwrap();

        let (char_link, link_target, device_dir) =
            sysfs_paths_for_char_device(sysfs, 226, 128).expect("render node paths");
        assert_eq!(char_link, sysfs.join("dev/char/226:128"));
        assert_eq!(
            link_target,
            PathBuf::from("../../devices/pci0000:00/0000:00:02.0/drm/renderD128")
        );
        assert_eq!(device_dir, device);

        let mut ops = Vec::new();
        push_gpu_sysfs_at(&mut ops, &char_link, &link_target, &device_dir).unwrap();
        assert_eq!(
            ops.len(),
            2,
            "one symlink and one device bind, nothing more"
        );
        assert!(matches!(
            &ops[0],
            SetupOp::Symlink { target, dest }
                if target.as_str() == "../../devices/pci0000:00/0000:00:02.0/drm/renderD128"
                    && dest.to_string() == char_link.to_string_lossy()
        ));
        assert!(matches!(
            &ops[1],
            SetupOp::Bind { src, dest, kind: BindKind::ReadOnly, .. }
                if src.as_str() == device.to_string_lossy()
                    && dest.to_string() == device.to_string_lossy()
        ));
    }

    #[test]
    fn a_missing_render_node_adds_no_sysfs_mounts() {
        let mut ops = Vec::new();
        push_gpu_sysfs(&mut ops, Path::new("/dev/dri/definitely-not-a-render-node")).unwrap();
        assert!(ops.is_empty(), "no render node means no sysfs entries");
    }

    #[test]
    fn proc_sys_is_replaced_by_only_the_entries_the_game_reads() {
        let mut ops = Vec::new();
        push_proc_sys(&mut ops).unwrap();
        let mask = ops
            .iter()
            .position(
                |op| matches!(op, SetupOp::Tmpfs { dest, .. } if dest.to_string() == "/proc/sys"),
            )
            .expect("/proc/sys must be masked with an empty tmpfs");
        let remount = ops
            .iter()
            .position(
                |op| matches!(op, SetupOp::RemountRo { dest } if dest.to_string() == "/proc/sys"),
            )
            .expect("the /proc/sys mask must be remounted read-only");
        assert!(
            mask < remount,
            "the tmpfs has to exist before it is remounted"
        );
        // Nothing but the allowlisted files may be bound back in, and each one
        // has to be read-only.
        let bound: Vec<String> = ops
            .iter()
            .filter_map(|op| match op {
                SetupOp::Bind {
                    dest,
                    kind: BindKind::ReadOnly,
                    ..
                } => Some(dest.to_string()),
                _ => None,
            })
            .collect();
        let expected: Vec<String> = PROC_SYS_FILES
            .iter()
            .map(|name| format!("/proc/sys/{name}"))
            .collect();
        assert_eq!(bound, expected);
        // Their parents exist in the tmpfs before the binds are applied.
        for op in &ops {
            if let SetupOp::Dir { dest, .. } = op {
                assert!(dest.to_string().starts_with("/proc/sys/"));
            }
        }
        let first_bind = ops
            .iter()
            .position(|op| matches!(op, SetupOp::Bind { .. }))
            .expect("there is at least one bind");
        let last_dir = ops
            .iter()
            .rposition(|op| matches!(op, SetupOp::Dir { .. }))
            .expect("the skeleton directories are created");
        assert!(last_dir < first_bind, "directories must exist before binds");
    }

    #[test]
    fn the_proc_mount_is_read_only_and_hidden() {
        // The mount itself is built in bwrap's setup; this pins the operation the
        // launcher asks for, since that is the only part visible from here.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("game");
        std::fs::create_dir_all(root.join("versions/1.21.1")).unwrap();
        let exe = tmp.path().join("dependencies/java/28/bin/java");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();
        let request = Request {
            die_with_parent: false,
            with_audio: false,
            isolate_abstract_unix: false,
            xfilter: false,
            root: root.clone(),
            version: OsString::from("1.21.1"),
            cwd: root.join("versions/1.21.1"),
            display: DisplayPlan::default(),
            audio: AudioPlan::default(),
            audio_fifo_host: None,
            exe: exe.into_os_string(),
            args: vec![OsString::from("-version")],
        };
        let config = build_config(&request, false).unwrap();
        assert!(
            config
                .ops
                .iter()
                .any(|op| matches!(op, SetupOp::HardenedProc { .. })),
            "procfs must use the hardened read-only mount"
        );
    }

    #[test]
    fn proc_global_entries_are_masked_except_the_runtime_allowlist() {
        let mut ops = Vec::new();
        push_proc_masks(&mut ops).unwrap();
        let masked: Vec<String> = ops
            .iter()
            .filter_map(|op| match op {
                SetupOp::Mask { dest } => Some(dest.to_string()),
                _ => None,
            })
            .collect();
        // The own-process view, the mount view and JDK container hints stay.
        for keep in [
            "/proc/self",
            "/proc/thread-self",
            "/proc/mounts",
            "/proc/cgroups",
            "/proc/net",
        ] {
            assert!(
                !masked.iter().any(|dest| dest == keep),
                "{keep} must stay visible"
            );
        }
        // Host/kernel state exposed by procfs is hidden; F3 hardware info may
        // show as <unknown>.
        for hidden in [
            "/proc/cpuinfo",
            "/proc/meminfo",
            "/proc/stat",
            "/proc/version",
            "/proc/loadavg",
            "/proc/uptime",
            "/proc/diskstats",
            "/proc/kcore",
            "/proc/kallsyms",
            "/proc/modules",
            "/proc/keys",
            "/proc/cmdline",
            "/proc/sysrq-trigger",
        ] {
            if exists(Path::new(hidden)) {
                assert!(
                    masked.iter().any(|dest| dest == hidden),
                    "{hidden} must be masked"
                );
            }
        }
        // No host PID directory is ever masked; hidepid scopes them instead.
        for dest in &masked {
            let name = dest.strip_prefix("/proc/").unwrap_or(dest);
            if name == "self" || name == "thread-self" {
                continue;
            }
            assert!(
                !name.chars().all(|ch| ch.is_ascii_digit()),
                "host PID directory {dest} must not appear in the mask list"
            );
        }
        // Directories that remain must be emptied with a read-only tmpfs, never
        // left visible with host contents.
        if Path::new("/proc/acpi").is_dir() {
            let tmpfs = ops.iter().position(
                |op| matches!(op, SetupOp::Tmpfs { dest, .. } if dest.to_string() == "/proc/acpi"),
            );
            let ro = ops.iter().position(
                |op| matches!(op, SetupOp::RemountRo { dest } if dest.to_string() == "/proc/acpi"),
            );
            assert!(
                tmpfs.is_some() && ro.is_some() && tmpfs < ro,
                "/proc/acpi must be emptied and remounted read-only"
            );
        }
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
        assert!(
            !ops.iter().any(|op| matches!(
                op,
                SetupOp::Bind { src, dest, .. }
                    if src.to_string() == "/dev/input" || dest.to_string() == "/dev/input"
            )),
            "/dev/input must not be bound into the sandbox"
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
    fn seccomp_uses_an_allowlist_and_denies_dangerous_syscalls() {
        let allowed = allowed_syscalls();
        for call in [
            libc::SYS_read,
            libc::SYS_write,
            libc::SYS_openat,
            libc::SYS_mmap,
            libc::SYS_execve,
            libc::SYS_clone,
            libc::SYS_clone3,
            libc::SYS_socket,
            libc::SYS_personality,
            libc::SYS_mknod,
            libc::SYS_mknodat,
        ] {
            assert!(
                allowed.contains(&(call as u32)),
                "the allowlist must include syscall {call}"
            );
        }
        for call in [
            libc::SYS_ptrace,
            libc::SYS_process_vm_readv,
            libc::SYS_process_vm_writev,
            libc::SYS_io_uring_setup,
            libc::SYS_io_uring_enter,
            libc::SYS_io_uring_register,
            libc::SYS_mount,
            libc::SYS_unshare,
            libc::SYS_bpf,
            libc::SYS_keyctl,
            libc::SYS_open_by_handle_at,
        ] {
            assert!(
                !allowed.contains(&(call as u32)),
                "the allowlist must not include syscall {call}"
            );
        }
        let program = seccomp_program().expect("compile seccomp filter");
        let eperm = 0x0005_0001u32.to_ne_bytes();
        let allow = 0x7fff_0000u32.to_ne_bytes();
        assert!(
            program.windows(4).any(|window| window == eperm),
            "the filter must return EPERM by default"
        );
        assert!(
            program.windows(4).any(|window| window == allow),
            "the filter must allow listed syscalls"
        );
    }

    #[test]
    fn seccomp_only_permits_fifo_mknod() {
        let allowed = allowed_syscalls();
        assert!(allowed.contains(&(libc::SYS_mknod as u32)));
        assert!(allowed.contains(&(libc::SYS_mknodat as u32)));
        let program = seccomp_program().expect("compile seccomp filter");
        let ififo = (libc::S_IFIFO).to_ne_bytes();
        let ifmt = (libc::S_IFMT).to_ne_bytes();
        assert!(
            program.windows(4).any(|window| window == ififo),
            "the filter must check the FIFO file type"
        );
        assert!(
            program.windows(4).any(|window| window == ifmt),
            "the filter must mask the file type"
        );
    }

    #[test]
    fn a_missing_helper_refuses_instead_of_running_unsandboxed() {
        // Explicitly off: the only case where no sandbox is the right answer.
        assert!(matches!(setup(true, None), Ok(Sandbox::Disabled)));
        // On, but the helper is unknown or unusable: refuse, never fall back.
        assert!(setup(false, None).is_err());
        assert!(setup(false, Some(Path::new(""))).is_err());
        assert!(setup(false, Some(Path::new("/nonexistent/aotium"))).is_err());
        let exe = std::env::current_exe().unwrap();
        match setup(false, Some(&exe)) {
            Ok(Sandbox::Enabled(path)) => assert_eq!(path, exe),
            other => panic!("expected the sandbox to be enabled, got {other:?}"),
        }
    }

    #[test]
    fn helper_request_round_trips_through_stdin_bytes() {
        let request = Request {
            die_with_parent: false,
            with_audio: true,
            isolate_abstract_unix: true,
            xfilter: false,
            root: PathBuf::from("/root"),
            version: OsString::from("1.21.1"),
            cwd: PathBuf::from("/root/versions/1.21.1"),
            display: DisplayPlan::default(),
            audio: AudioPlan {
                host_pulse_host: Some(PathBuf::from("/run/user/1000/pulse/native")),
                host_pulse_cookie: Some(PathBuf::from("/home/user/.config/pulse/cookie")),
            },
            audio_fifo_host: Some(PathBuf::from("/tmp/not-sent")),
            exe: OsString::from("/jdk/bin/java"),
            args: vec![OsString::from("-version")],
        };
        let mut encoded = encode_request(&request);
        let tail = b"echo payload";
        encoded.extend_from_slice(tail);
        let (parsed, request_len) = parse_request(&encoded).unwrap();
        assert_eq!(&encoded[request_len..], tail);
        assert_eq!(parsed.root, request.root);
        assert_eq!(parsed.version, request.version);
        assert_eq!(parsed.exe, request.exe);
        assert_eq!(parsed.args, request.args);
        assert_eq!(parsed.audio.host_pulse_host, request.audio.host_pulse_host);
        assert_eq!(
            parsed.audio.host_pulse_cookie,
            request.audio.host_pulse_cookie
        );
        assert!(parsed.audio_fifo_host.is_none());
        assert!(parsed.isolate_abstract_unix);
    }

    #[test]
    fn sandboxed_launch_adds_container_support_to_the_jvm_args() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("game");
        let (_command, config) = wrapped_command(
            Path::new("/bin/true"),
            &root,
            "1.21.1",
            Path::new("/jdk/bin/java"),
            &["-Xmx2G".to_string(), "net.minecraft.Main".to_string()],
            &root.join("versions/1.21.1"),
            false,
            false,
            false,
            None,
        );
        let (request, request_len) = parse_request(&config).unwrap();
        assert_eq!(request_len, config.len());
        assert_eq!(
            request.args.first().and_then(|arg| arg.to_str()),
            Some("-XX:+UseContainerSupport")
        );
        assert_eq!(
            &request.args[1..],
            &[
                OsString::from("-Xmx2G"),
                OsString::from("net.minecraft.Main")
            ]
        );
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
            with_audio: false,
            isolate_abstract_unix: false,
            xfilter: false,
            root: root.clone(),
            version: OsString::from("1.21.1"),
            cwd: root.join("versions/1.21.1"),
            display: DisplayPlan::default(),
            audio: AudioPlan::default(),
            audio_fifo_host: None,
            exe: exe.clone().into_os_string(),
            args: vec![OsString::from("-version")],
        };
        let config = build_config(&request, false).unwrap();
        assert!(
            config.env_ops.is_empty(),
            "the helper must pass the already-trimmed environment through unchanged"
        );
        let env = sanitized_env(&root, "1.21.1", &request.display, &request.audio);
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
            "PULSE_RUNTIME_PATH",
            "PULSE_LATENCY_MSEC",
            // Vulkan ICDs are narrowed to hardware drivers: lavapipe cannot
            // initialise its X11 WSI behind the filter and crashes the client
            // on a presentation-support query.
            "VK_DRIVER_FILES",
            "VK_ICD_FILENAMES",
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
        assert!(
            !bind_targets
                .iter()
                .any(|(path, _)| path.contains("pulse") || path.contains("pipewire")),
            "no host PulseAudio/PipeWire socket may be mounted: {bind_targets:?}"
        );
        assert!(
            !env.iter()
                .any(|(name, _)| matches!(name.to_str(), Some("PULSE_SERVER" | "PULSE_COOKIE"))),
            "audio was not enabled for this request"
        );
    }

    #[test]
    fn private_audio_bridge_uses_only_the_private_socket_and_fifo() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("game");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::create_dir_all(root.join("libraries")).unwrap();
        std::fs::create_dir_all(root.join("versions/1.21.1")).unwrap();
        let exe = tmp.path().join("dependencies/java/28/bin/java");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"").unwrap();
        let audio_fifo = tmp.path().join("audio.fifo");
        let c_fifo = std::ffi::CString::new(audio_fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) }, 0);
        let request = Request {
            die_with_parent: false,
            with_audio: false,
            isolate_abstract_unix: false,
            xfilter: false,
            root: root.clone(),
            version: OsString::from("1.21.1"),
            cwd: root.join("versions/1.21.1"),
            display: DisplayPlan::default(),
            audio: AudioPlan {
                host_pulse_host: Some(PathBuf::from("/run/user/1000/pulse/native")),
                host_pulse_cookie: Some(PathBuf::from("/home/user/.config/pulse/cookie")),
            },
            audio_fifo_host: Some(audio_fifo.clone()),
            exe: exe.clone().into_os_string(),
            args: vec![OsString::from("-version")],
        };
        let config = build_config(&request, true).unwrap();
        // The shell's command line is only `/bin/sh`: the script (and with it the
        // game argv) travels on stdin, so `/proc/<shell>/cmdline` inside the
        // sandbox reveals nothing.
        let command: Vec<String> = config
            .command
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(command, vec!["/bin/sh"]);
        let script = String::from_utf8(audio_entry_script(
            &request.cwd,
            &request.exe,
            &request.args,
        ))
        .unwrap();
        assert!(script.contains("--disallow-module-loading=1"));
        assert!(script.contains("/tmp/.aotium-runtime/private-pulse/native"));
        assert!(script.contains("module-pipe-sink"));
        assert!(script.contains("module-native-protocol-unix"));
        // Audio must die with the shell whatever kills it, not idle out: a short
        // exit-idle-time would quit PA (and unlink its socket) during a slow game
        // start, while exit-idle-time=-1 leaves it running until the sandbox is
        // torn down. The parent-death signal is the teardown guarantee.
        assert!(script.contains("--exit-idle-time=-1"));
        assert!(script.contains("setpriv --pdeathsig KILL"));
        assert!(script.contains("TETHER=\"setpriv --pdeathsig KILL\""));
        assert!(script.contains("trap 'cleanup; exit 143' HUP INT TERM"));
        assert!(
            !script.contains("/run/user/"),
            "the host PulseAudio socket must never appear in the sandbox entry"
        );
        // The game is a child, not an `exec`, so cleanup still runs; its stdin is
        // the /dev/null the sandbox used to give it. Nothing about the game may
        // appear before the command tail.
        let tail_start = script
            .find("\ncd '")
            .expect("the script ends with the game command");
        assert!(!script[..tail_start].contains(exe.to_string_lossy().as_ref()));
        assert!(script.contains(" </dev/null\nSTATUS=$?\ncleanup\nexit \"$STATUS\"\n"));
        assert!(!script.contains("exec "));
        let bind_targets: Vec<_> = config
            .ops
            .iter()
            .filter_map(|op| match op {
                SetupOp::Bind {
                    src, dest, kind, ..
                } => Some((src.to_string(), dest.to_string(), *kind)),
                _ => None,
            })
            .collect();
        assert!(bind_targets.iter().any(|(src, dest, kind)| {
            src == &audio_fifo.to_string_lossy()
                && dest == PRIVATE_AUDIO_FIFO
                && *kind == BindKind::ReadWrite
        }));
        assert!(
            // The PulseAudio *binary* is mounted (the private bridge runs it
            // inside the sandbox); what must never appear is the host's runtime
            // directory, its socket or the PipeWire equivalent.
            !bind_targets.iter().any(|(src, dest, _)| {
                [src, dest].iter().any(|path| {
                    path.contains("/pulse/")
                        || path.contains("pulse/native")
                        || path.contains("pipewire")
                })
            }),
            "host PulseAudio/PipeWire sockets must never be mounted: {bind_targets:?}"
        );
        let env = sanitized_env(&root, "1.21.1", &request.display, &request.audio);
        let pulse_server = env
            .iter()
            .find(|(name, _)| name == "PULSE_SERVER")
            .map(|(_, value)| value.to_string_lossy().into_owned());
        assert_eq!(pulse_server.as_deref(), Some(PRIVATE_PULSE_SERVER));
        assert!(env.iter().any(
            |(name, value)| name == "PULSE_LATENCY_MSEC" && value == PRIVATE_AUDIO_LATENCY_MSEC
        ));
        assert!(env
            .iter()
            .any(|(name, value)| name == "PULSE_RUNTIME_PATH" && value == PRIVATE_PULSE_DIR));
        assert!(!env.iter().any(|(name, _)| name == "PULSE_COOKIE"));
        assert!(
            env.iter().all(|(name, value)| name != "PULSE_SERVER"
                || !value.to_string_lossy().contains("/run/user/")),
            "the host PulseAudio socket path must never be exported"
        );
    }

    #[test]
    fn a_missing_display_socket_refuses_instead_of_starting_headless() {
        let tmp = tempfile::tempdir().unwrap();
        let mut ops = Vec::new();
        let display = DisplayPlan {
            x11_host: Some(tmp.path().join("X9")),
            x11_display: Some(OsStr::new("/tmp/.X11-unix/X9").to_os_string()),
            ..DisplayPlan::default()
        };
        let error = push_display_mounts(&mut ops, &tmp.path().join("runtime"), &display)
            .expect_err("a missing X11 socket must not be skipped");
        let text = error.to_string();
        assert!(text.contains("X11 display socket"), "{text}");
        assert!(text.contains("X9"), "{text}");
    }

    #[test]
    fn the_entry_script_arrives_through_a_consumed_pipe() {
        // `dash` moves its script descriptor to a number >= 10 and keeps it for
        // the whole session, so a seekable script stays readable at
        // `/proc/<shell>/fd/10` for as long as the game runs. A pipe is spent by
        // the read that parses it, which is what makes the entry private.
        let script = b"echo hi\n";
        let mut pipe = script_pipe(script).unwrap().expect("a small script fits");
        let mut first = Vec::new();
        pipe.read_to_end(&mut first).unwrap();
        assert_eq!(first, script);
        // Nothing left for whoever opens the descriptor next.
        let mut second = Vec::new();
        pipe.read_to_end(&mut second).unwrap();
        assert!(second.is_empty(), "the script must not be re-readable");
        // And the same descriptor cannot be rewound the way a memfd can.
        assert!(pipe.seek(SeekFrom::Start(0)).is_err());
    }

    #[test]
    fn the_entry_script_survives_quoting_and_never_lands_on_a_command_line() {
        // A single quote, a space, a newline, a `$`, a leading `-` and non-UTF-8
        // bytes all have to reach the game untouched, because the game is started
        // by a shell instead of an argv.
        let cwd = Path::new("/tmp/ga'me dir/$home");
        let exe = OsStr::new("/jdk/bin/ja'va");
        let args: Vec<OsString> = vec![
            OsString::from("-cp"),
            OsString::from("a b:c"),
            OsString::from("it's\ntwo lines"),
            OsString::from("--accessToken"),
            OsString::from("eyJ+x/y=="),
            OsString::from("--flag"),
            OsString::from(""),
            {
                use std::os::unix::ffi::OsStringExt;
                OsString::from_vec(b"raw-\xff-bytes".to_vec())
            },
        ];
        let script = audio_entry_script(cwd, exe, &args);
        // The shell alone gets to parse it: this fails loudly on a quoting bug.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("entry.sh");
        std::fs::write(&path, &script).unwrap();
        let status = std::process::Command::new("/bin/sh")
            .arg("-n")
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "the entry script is not valid sh");
        // Nothing that identifies the game may appear before the shell reads the
        // script: it is all on stdin.
        let text = String::from_utf8_lossy(&script);
        assert!(text.contains("'/jdk/bin/ja'\\''va'"));
        assert!(text.contains("'it'\\''s\ntwo lines'"));
        assert!(text.ends_with("exit \"$STATUS\"\n"));
    }

    #[test]
    fn the_helper_request_carries_the_xfilter_flag_and_sandbox_path() {
        let request = Request {
            die_with_parent: false,
            with_audio: false,
            isolate_abstract_unix: false,
            xfilter: true,
            root: PathBuf::from("/game"),
            version: OsString::from("1.21.1"),
            cwd: PathBuf::from("/game/versions/1.21.1"),
            display: DisplayPlan {
                x11_host: Some(PathBuf::from("/tmp/aotium-xfilter-1/X21")),
                x11_sandbox_path: Some(PathBuf::from("/tmp/.X11-unix/X21")),
                xauthority: Some(PathBuf::from("/tmp/aotium-xfilter-1/Xauthority")),
                ..DisplayPlan::default()
            },
            audio: AudioPlan::default(),
            audio_fifo_host: None,
            exe: OsString::from("/jdk/bin/java"),
            args: vec![OsString::from("-version")],
        };
        let encoded = encode_request(&request);
        let (parsed, _) = parse_request(&encoded).unwrap();
        assert!(
            parsed.xfilter,
            "the xfilter flag must survive the request encoding"
        );
        assert_eq!(
            parsed.display.x11_sandbox_path.as_deref(),
            Some(Path::new("/tmp/.X11-unix/X21"))
        );
        assert_eq!(
            parsed.display.x11_host.as_deref(),
            Some(Path::new("/tmp/aotium-xfilter-1/X21"))
        );
    }

    #[test]
    fn xfilter_request_round_trips() {
        let request = XfilterRequest {
            upstream_display: OsString::from(":0"),
            upstream_auth: Some(PathBuf::from("/home/user/.Xauthority")),
            listen_path: PathBuf::from("/tmp/aotium-xfilter-1/X21"),
            client_cookie: vec![0xAB; 16],
        };
        let encoded = encode_xfilter_request(&request);
        let parsed = parse_xfilter_request(&encoded).unwrap();
        assert_eq!(parsed.upstream_display, request.upstream_display);
        assert_eq!(parsed.upstream_auth, request.upstream_auth);
        assert_eq!(parsed.listen_path, request.listen_path);
        assert_eq!(parsed.client_cookie, request.client_cookie);

        let bare = XfilterRequest {
            upstream_display: OsString::from(":0"),
            upstream_auth: None,
            listen_path: PathBuf::from("/tmp/x"),
            client_cookie: vec![1, 2, 3],
        };
        let parsed = parse_xfilter_request(&encode_xfilter_request(&bare)).unwrap();
        assert!(parsed.upstream_auth.is_none());
        assert_eq!(parsed.client_cookie, vec![1, 2, 3]);
    }

    #[test]
    fn the_filter_socket_is_mounted_at_the_sandbox_path() {
        let tmp = tempfile::tempdir().unwrap();
        let host_socket = tmp.path().join("X21");
        let host_auth = tmp.path().join("Xauthority");
        std::fs::write(&host_socket, b"").unwrap();
        std::fs::write(&host_auth, b"").unwrap();
        let display = DisplayPlan {
            x11_host: Some(host_socket.clone()),
            x11_sandbox_path: Some(PathBuf::from("/tmp/.X11-unix/X21")),
            xauthority: Some(host_auth.clone()),
            ..DisplayPlan::default()
        };
        let mut ops = Vec::new();
        push_display_mounts(&mut ops, &tmp.path().join("runtime"), &display).unwrap();
        let bind = ops
            .iter()
            .find_map(|op| match op {
                SetupOp::Bind { src, dest, .. } => Some((src.to_string(), dest.to_string())),
                _ => None,
            })
            .expect("a bind");
        assert_eq!(bind.0, host_socket.to_string_lossy());
        assert_eq!(bind.1, "/tmp/.X11-unix/X21");
    }

    #[test]
    fn a_dead_helper_ends_the_pid_wait_at_once() {
        // The helper is the JVM's parent chain: once it is gone the wait must
        // not burn its whole timeout looking for a pid that can never appear.
        let started = std::time::Instant::now();
        let found = wait_for_game_pid(
            u32::MAX,
            Path::new("/bin/sh"),
            std::time::Duration::from_secs(30),
        );
        assert_eq!(found, None);
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn a_descendant_called_java_is_found_when_its_exe_path_does_not_resolve() {
        // The strict /proc/<pid>/exe match fails when the executable's path
        // does not resolve in the reader's mount namespace; the comm fallback
        // must still find the JVM. A copy of `sleep` named `java` is exactly
        // that case: a live descendant whose exe target is not the wanted one.
        let tmp = tempfile::tempdir().unwrap();
        let fake_java = tmp.path().join("java");
        std::fs::copy("/bin/sleep", &fake_java).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_java, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut child = std::process::Command::new(&fake_java)
            .arg("5")
            .spawn()
            .unwrap();
        let found = wait_for_game_pid(
            std::process::id(),
            Path::new("/nonexistent/java"),
            std::time::Duration::from_secs(2),
        );
        assert_eq!(found, Some(child.id()));
        let _ = child.kill();
        let _ = child.wait();
    }
}
