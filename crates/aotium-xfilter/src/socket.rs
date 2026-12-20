//! Connection setup, display parsing, and SCM_RIGHTS descriptor passthrough.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! DRI3 hands dmabuf descriptors in both directions, and a relay that cannot
//! forward them cannot serve a GL client at all -- without it, `glxinfo`
//! reports llvmpipe and the game falls back to software rendering.  The
//! descriptors ride on a unix socket's ancillary data, which neither
//! `std::os::unix::net::UnixStream` nor a plain `read`/`write` can carry, so
//! the framing here goes through `libc::recvmsg` / `libc::sendmsg`.

use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

/// Where the upstream display lives: a unix socket path, or `(host, port)`.
#[derive(Debug, Clone)]
pub enum Target {
    Unix(PathBuf),
    Tcp(String, u16),
}

/// `":20"` -> unix socket path;  `"host:20"` -> `(host, 6020)`.
pub fn parse_display(spec: &str) -> io::Result<Target> {
    let idx = spec.rfind(':').ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("bad display spec: {spec}"),
        )
    })?;
    let (host, number) = (&spec[..idx], &spec[idx + 1..]);
    let number = number.split('.').next().unwrap_or(number);
    let n: u16 = number.parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("bad display number: {number}"),
        )
    })?;
    if host.is_empty() || host == "unix" {
        Ok(Target::Unix(PathBuf::from(format!("/tmp/.X11-unix/X{n}"))))
    } else {
        let host = if host == "localhost" {
            "127.0.0.1"
        } else {
            host
        };
        Ok(Target::Tcp(host.to_string(), 6000 + n))
    }
}

/// A connected stream to an endpoint, unix or TCP.
///
/// SCM_RIGHTS only exists on unix sockets; a TCP upstream carries no
/// descriptors, which is the one place a forwarded DRI3 client over a network
/// would fall back (matching the original's documented limitation).
pub enum Stream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Stream {
    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Unix(s) => s.read(buf),
            Stream::Tcp(s) => s.read(buf),
        }
    }

    pub fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        match self {
            Stream::Unix(s) => s.write_all(buf),
            Stream::Tcp(s) => s.write_all(buf),
        }
    }

    pub fn as_raw_fd(&self) -> RawFd {
        match self {
            Stream::Unix(s) => s.as_raw_fd(),
            Stream::Tcp(s) => s.as_raw_fd(),
        }
    }

    /// Clone the underlying descriptor: a read half and a write half of the
    /// same full-duplex socket, so each relay direction owns its socket.
    pub fn try_clone(&self) -> io::Result<Stream> {
        match self {
            Stream::Unix(s) => s.try_clone().map(Stream::Unix),
            Stream::Tcp(s) => s.try_clone().map(Stream::Tcp),
        }
    }
}

/// Connect to the upstream display.
pub fn connect_upstream(target: &Target) -> io::Result<Stream> {
    match target {
        Target::Unix(path) => {
            let sock = UnixStream::connect(path)?;
            Ok(Stream::Unix(sock))
        }
        Target::Tcp(host, port) => {
            let sock = TcpStream::connect((host.as_str(), *port))?;
            sock.set_nodelay(true)?;
            Ok(Stream::Tcp(sock))
        }
    }
}

/// Read exactly `n` bytes, or `Ok(None)` once the peer closes.
///
/// Does not collect descriptors; use [`recv_fds`] for the framed header read,
/// which is the only read that can carry one.
pub fn read_exactly(stream: &mut Stream, mut n: usize) -> io::Result<Option<Vec<u8>>> {
    let mut out = Vec::with_capacity(n);
    let mut buf = [0u8; 4096];
    while n > 0 {
        let want = n.min(buf.len());
        let got = match stream.read(&mut buf[..want]) {
            Ok(0) => return Ok(None),
            Ok(got) => got,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        out.extend_from_slice(&buf[..got]);
        n -= got;
    }
    Ok(Some(out))
}

/// Read exactly `n` bytes, collecting SCM_RIGHTS descriptors into `fds`.
///
/// A descriptor is attached by the kernel to the byte position it was sent at,
/// which for an X request is its first byte -- so the read that consumes that
/// byte is the only one that can carry it.  Every framed read goes through
/// here for that reason: the header read is the interesting one, the body read
/// never carries anything.
pub fn recv_fds(
    stream: &mut Stream,
    n: usize,
    fds: &mut Vec<RawFd>,
) -> io::Result<Option<Vec<u8>>> {
    if !matches!(stream, Stream::Unix(_)) {
        // No ancillary data on TCP; plain read.
        return read_exactly(stream, n);
    }
    let fd = stream.as_raw_fd();
    let mut out = Vec::with_capacity(n);
    let mut first = true;
    while out.len() < n {
        let want = n - out.len();
        if first {
            first = false;
            let mut buf = vec![0u8; want];
            let got = unsafe { recv_one_with_fds(fd, &mut buf, fds)? };
            if got == 0 {
                return Ok(None);
            }
            out.extend_from_slice(&buf[..got]);
        } else {
            let mut buf = vec![0u8; want];
            let got = match stream.read(&mut buf) {
                Ok(0) => return Ok(None),
                Ok(got) => got,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            out.extend_from_slice(&buf[..got]);
        }
    }
    Ok(Some(out))
}

/// `sendall`, handing descriptors along and closing them afterwards.
pub fn send_fds(stream: &mut Stream, data: &[u8], fds: &mut Vec<RawFd>) -> io::Result<()> {
    if !matches!(stream, Stream::Unix(_)) || fds.is_empty() {
        // No descriptors to send (or nowhere to send them): plain write.  Any
        // fds that cannot be forwarded are closed so they do not leak.
        for fd in fds.drain(..) {
            unsafe { libc::close(fd) };
        }
        stream.write_all(data)?;
        return Ok(());
    }
    let fd = stream.as_raw_fd();
    let pending = std::mem::take(fds);
    let sent = unsafe { send_one_with_fds(fd, data, &pending)? };
    // Close the descriptors whatever the send result: they are transferred by
    // the kernel on success and useless otherwise.
    for pfd in pending {
        unsafe { libc::close(pfd) };
    }
    if sent < data.len() {
        stream.write_all(&data[sent..])?;
    }
    Ok(())
}

unsafe fn recv_one_with_fds(fd: RawFd, buf: &mut [u8], fds: &mut Vec<RawFd>) -> io::Result<usize> {
    let fds_per_msg = 253usize;
    let control_len = fds_per_msg * std::mem::size_of::<RawFd>() + 256;
    let mut control = vec![0u8; control_len];

    let mut iov = libc::iovec {
        iov_base: buf.as_mut_ptr() as *mut libc::c_void,
        iov_len: buf.len(),
    };
    let mut msg: libc::msghdr = std::mem::zeroed();
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = control.len();

    let n = libc::recvmsg(fd, &mut msg, 0);
    if n < 0 {
        return Err(io::Error::last_os_error());
    }

    let header_len = std::mem::size_of::<libc::cmsghdr>();
    let mut cmsg_ptr = libc::CMSG_FIRSTHDR(&msg);
    while !cmsg_ptr.is_null() {
        let hdr = &*cmsg_ptr;
        if hdr.cmsg_level == libc::SOL_SOCKET && hdr.cmsg_type == libc::SCM_RIGHTS {
            let data = libc::CMSG_DATA(cmsg_ptr);
            let payload = (hdr.cmsg_len as usize).saturating_sub(header_len);
            let count = payload / std::mem::size_of::<RawFd>();
            let ptr = data as *const RawFd;
            for i in 0..count {
                fds.push(*ptr.add(i));
            }
        }
        cmsg_ptr = libc::CMSG_NXTHDR(&msg, cmsg_ptr);
    }
    Ok(n as usize)
}

unsafe fn send_one_with_fds(fd: RawFd, data: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    if fds.is_empty() {
        let n = libc::send(
            fd,
            data.as_ptr() as *const libc::c_void,
            data.len(),
            libc::MSG_NOSIGNAL,
        );
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(n as usize);
    }

    let header_len = std::mem::size_of::<libc::cmsghdr>();
    let payload = std::mem::size_of_val(fds);
    let control_len = header_len + payload;
    let mut control = vec![0u8; control_len + 16]; // padding headroom

    let mut iov = libc::iovec {
        iov_base: data.as_ptr() as *mut libc::c_void,
        iov_len: data.len(),
    };
    let mut msg: libc::msghdr = std::mem::zeroed();
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
    msg.msg_controllen = control_len;

    let cmsg = libc::CMSG_FIRSTHDR(&msg);
    (*cmsg).cmsg_level = libc::SOL_SOCKET;
    (*cmsg).cmsg_type = libc::SCM_RIGHTS;
    (*cmsg).cmsg_len = control_len;
    let data_ptr = libc::CMSG_DATA(cmsg) as *mut RawFd;
    std::ptr::copy_nonoverlapping(fds.as_ptr(), data_ptr, fds.len());
    msg.msg_controllen = (*cmsg).cmsg_len;

    let n = libc::sendmsg(fd, &msg, libc::MSG_NOSIGNAL);
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(n as usize)
}

/// Bind a listening unix socket at an explicit path (the launcher's private
/// host-side socket, which is then bind-mounted into the sandbox at the path
/// the game's DISPLAY names).
pub fn listen_at(path: &std::path::Path) -> io::Result<UnixListener> {
    if path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} exists", path.display()),
        ));
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Bind a listening unix socket for `display`, returning it and the socket
/// path (which the caller must unlink on exit).
///
/// Refuses to reuse an existing socket: the cookie is the real gate, but the
/// socket should not be hijacked by a stale path either.
pub fn listen(display: &str) -> io::Result<(UnixListener, PathBuf)> {
    let path = match parse_display(display)? {
        Target::Unix(path) => path,
        Target::Tcp(..) => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "TCP display listening is not supported; use a unix :N display",
            ))
        }
    };
    if path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "{} exists: display {display} already in use (remove it if the socket is stale)",
                path.display()
            ),
        ));
    }
    let listener = UnixListener::bind(&path)?;
    // Do not let the ambient umask decide who may connect: the cookie is the
    // real gate, but the socket should not be group- or world-connectable by
    // accident.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok((listener, path))
}

/// The first free display number between `start` and `stop`, as `":N"`.
pub fn free_display(start: u16, stop: u16) -> io::Result<String> {
    for n in start..stop {
        if !std::path::Path::new(&format!("/tmp/.X11-unix/X{n}")).exists() {
            return Ok(format!(":{n}"));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("no free display number between :{start} and :{stop}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_unix_and_tcp_displays() {
        match parse_display(":21").unwrap() {
            Target::Unix(path) => assert_eq!(path, PathBuf::from("/tmp/.X11-unix/X21")),
            _ => panic!("expected unix"),
        }
        match parse_display("localhost:1").unwrap() {
            Target::Tcp(host, port) => {
                assert_eq!(host, "127.0.0.1");
                assert_eq!(port, 6001);
            }
            _ => panic!("expected tcp"),
        }
    }

    #[test]
    fn bad_display_is_an_error() {
        assert!(parse_display("no-colon-here").is_err());
        assert!(parse_display(":not-a-number").is_err());
    }
}
