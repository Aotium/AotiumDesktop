//! libXau authority files and MIT-MAGIC-COOKIE-1 handling.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! An xauth file is a flat sequence of entries with no header and no index:
//! a big-endian family, then four big-endian-counted byte strings -- address,
//! display number, authorisation name, authorisation data.  Reading and writing
//! it here rather than shelling out to `xauth` keeps the proxy's runtime
//! requirements to the launcher binary and the X server itself, which matters
//! because the one thing the proxy must do before anything else works is find
//! a cookie.

use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

/// `FamilyLocal`: the address field is this machine's hostname.
pub const XAUTH_LOCAL: u16 = 256;
/// The only authorisation name the proxy speaks.
pub const COOKIE_NAME: &[u8] = b"MIT-MAGIC-COOKIE-1";

/// One parsed entry from an xauth file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub family: u16,
    pub address: Vec<u8>,
    pub number: Vec<u8>,
    pub name: Vec<u8>,
    pub data: Vec<u8>,
}

/// Every entry in an xauth file, in file order.
///
/// A truncated or corrupt tail yields the entries that did parse rather than
/// failing: half a file may still hold the cookie we need, and a caller that
/// then finds nothing can say so with a better message than a parse error.
pub fn read_xauth(path: &Path) -> Vec<Entry> {
    let blob = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    let mut entries = Vec::new();
    let mut at = 0usize;
    while at + 2 <= blob.len() {
        let family = u16::from_be_bytes([blob[at], blob[at + 1]]);
        at += 2;
        let mut fields: Vec<Vec<u8>> = Vec::with_capacity(4);
        let mut truncated = false;
        for _ in 0..4 {
            if at + 2 > blob.len() {
                truncated = true;
                break;
            }
            let size = u16::from_be_bytes([blob[at], blob[at + 1]]) as usize;
            at += 2;
            if at + size > blob.len() {
                truncated = true;
                break;
            }
            fields.push(blob[at..at + size].to_vec());
            at += size;
        }
        if truncated {
            break;
        }
        entries.push(Entry {
            family,
            address: fields[0].clone(),
            number: fields[1].clone(),
            name: fields[2].clone(),
            data: fields[3].clone(),
        });
    }
    entries
}

/// Append one entry for display `:number` to an xauth file.
///
/// Written as `FamilyLocal` with this machine's hostname, which is what
/// `xauth add :N` writes and what libXau looks for when a client connects over
/// the unix socket.  The file is created 0600 if it is not there: it holds the
/// credential for the display the filtered clients use.
pub fn write_xauth_entry(path: &Path, number: &str, name: &[u8], data: &[u8]) -> io::Result<()> {
    let address = hostname();
    let mut entry = Vec::new();
    entry.extend_from_slice(&XAUTH_LOCAL.to_be_bytes());
    for field in [address.as_slice(), number.as_bytes(), name, data] {
        entry.extend_from_slice(&(field.len() as u16).to_be_bytes());
        entry.extend_from_slice(field);
    }
    let mut handle = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    handle.write_all(&entry)
}

/// The MIT-MAGIC-COOKIE-1 entries for `display`, in file order.
///
/// A display often has more than one entry -- one per address family, or a
/// stale one left by an earlier session -- and they need not share a value.
/// Callers that can test a cookie should try them all rather than trust the
/// first.  The address is deliberately not matched: a cookie filed under
/// another hostname is still worth offering to the server, which is the judge
/// of it.
pub fn cookies_for(path: &Path, display_number: &str) -> Vec<Vec<u8>> {
    read_xauth(path)
        .into_iter()
        .filter(|e| e.name == COOKIE_NAME && e.number == display_number.as_bytes())
        .map(|e| e.data)
        .collect()
}

/// The display number as bytes: `":21"` -> `"21"`.
pub fn display_number(display: &str) -> &str {
    display
        .rfind(':')
        .map(|i| &display[i + 1..])
        .unwrap_or(display)
        .split('.')
        .next()
        .unwrap_or(display)
}

/// Reuse the cookie for `display_number` in `auth_path`, or mint one and write
/// it there.  Used for the proxy's private display: the launcher mints before
/// the sandbox is built, so the file exists by the time it is mounted.
pub fn ensure_cookie(auth_path: &Path, display_number: &str) -> io::Result<Vec<u8>> {
    if let Some(cookie) = cookies_for(auth_path, display_number).into_iter().next() {
        return Ok(cookie);
    }
    let cookie = random_cookie()?;
    write_xauth_entry(auth_path, display_number, COOKIE_NAME, &cookie)?;
    Ok(cookie.to_vec())
}

/// 16 random bytes for a fresh MIT-MAGIC-COOKIE-1, from the kernel CSPRNG.
pub fn random_cookie() -> io::Result<[u8; 16]> {
    let mut buf = [0u8; 16];
    let mut file = std::fs::File::open("/dev/urandom")?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

fn hostname() -> Vec<u8> {
    let mut buf = vec![0u8; 256];
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) };
    if rc != 0 {
        return b"localhost".to_vec();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    buf.truncate(end);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_an_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Xauthority");
        write_xauth_entry(&path, "21", COOKIE_NAME, &[0xAA; 16]).unwrap();
        let entries = read_xauth(&path);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].family, XAUTH_LOCAL);
        assert_eq!(entries[0].number, b"21");
        assert_eq!(entries[0].name, COOKIE_NAME);
        assert_eq!(entries[0].data, vec![0xAA; 16]);
        assert_eq!(cookies_for(&path, "21"), vec![vec![0xAA; 16]]);
    }

    #[test]
    fn truncated_tail_returns_the_parsed_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("Xauthority");
        write_xauth_entry(&path, "21", COOKIE_NAME, &[0xBB; 16]).unwrap();
        let mut blob = std::fs::read(&path).unwrap();
        blob.push(0x01); // a dangling family byte
        std::fs::write(&path, &blob).unwrap();
        assert_eq!(read_xauth(&path).len(), 1);
    }

    #[test]
    fn display_number_strips_colon_and_screen() {
        assert_eq!(display_number(":21"), "21");
        assert_eq!(display_number(":0.0"), "0");
    }
}
