//! Byte order and a growable, order-aware buffer.
//!
//! Reference implementation: <https://github.com/a-d-j-i/x11_filter> (MIT).
//!
//! The X protocol negotiates byte order in the setup request's first byte
//! (`l` for little, `B` for big), after which every number on the wire follows
//! it.  Python expressed that with `struct.pack(endian + fmt, ...)`; [`Wire`]
//! is the same idea, one fixed [`Endian`] plus push methods for each width, so
//! building a reply reads like the `struct.pack` calls it replaces.

/// The byte order a connection negotiated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endian {
    Little,
    Big,
}

impl Endian {
    /// `b'l'` / `b'B'` from the setup request, or `None` for anything else.
    pub fn from_order(byte: u8) -> Option<Endian> {
        match byte {
            b'l' => Some(Endian::Little),
            b'B' => Some(Endian::Big),
            _ => None,
        }
    }

    pub fn order_byte(self) -> u8 {
        match self {
            Endian::Little => b'l',
            Endian::Big => b'B',
        }
    }

    pub fn u8(self, buf: &[u8], off: usize) -> Option<u8> {
        buf.get(off).copied()
    }

    pub fn u16(self, buf: &[u8], off: usize) -> Option<u16> {
        let b = buf.get(off..off + 2)?;
        Some(match self {
            Endian::Little => u16::from_le_bytes([b[0], b[1]]),
            Endian::Big => u16::from_be_bytes([b[0], b[1]]),
        })
    }

    pub fn i16(self, buf: &[u8], off: usize) -> Option<i16> {
        self.u16(buf, off).map(|v| v as i16)
    }

    pub fn u32(self, buf: &[u8], off: usize) -> Option<u32> {
        let b = buf.get(off..off + 4)?;
        Some(match self {
            Endian::Little => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Endian::Big => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        })
    }

    pub fn i32(self, buf: &[u8], off: usize) -> Option<i32> {
        self.u32(buf, off).map(|v| v as i32)
    }
}

/// A growable byte buffer with a fixed byte order, for building requests and
/// replies on the wire.
pub struct Wire {
    endian: Endian,
    buf: Vec<u8>,
}

impl Wire {
    pub fn new(endian: Endian) -> Wire {
        Wire {
            endian,
            buf: Vec::new(),
        }
    }

    pub fn push_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn push_raw(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }

    pub fn push_zero(&mut self, n: usize) {
        self.buf.resize(self.buf.len() + n, 0);
    }

    pub fn push_u16(&mut self, v: u16) {
        let bytes = match self.endian {
            Endian::Little => v.to_le_bytes(),
            Endian::Big => v.to_be_bytes(),
        };
        self.buf.extend_from_slice(&bytes);
    }

    pub fn push_i16(&mut self, v: i16) {
        self.push_u16(v as u16);
    }

    pub fn push_u32(&mut self, v: u32) {
        let bytes = match self.endian {
            Endian::Little => v.to_le_bytes(),
            Endian::Big => v.to_be_bytes(),
        };
        self.buf.extend_from_slice(&bytes);
    }

    pub fn push_i32(&mut self, v: i32) {
        self.push_u32(v as u32);
    }

    /// Pad the buffer up to the next 4-byte boundary.
    pub fn pad4(&mut self) {
        let n = pad4(self.buf.len());
        self.push_zero(n);
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn into_vec(self) -> Vec<u8> {
        self.buf
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }
}

/// Bytes of padding a length needs to reach the next 4-byte boundary.
pub fn pad4(n: usize) -> usize {
    (4 - n % 4) % 4
}

/// How much of a client-supplied name is worth printing.  A `WM_CLASS` is a
/// word or two; anything past this is padding meant to push the real line off
/// the screen.
pub const LABEL_LIMIT: usize = 64;

/// Clean a string the *client* chose, for printing, logging or a dialog.
///
/// Everything the proxy says about a client can quote something the client
/// named itself: `WM_CLASS`, an atom, an extension it asked for.  Those strings
/// land in three places that matter -- the operator's terminal, where an escape
/// sequence is not text but an instruction; the `--log` file, where a newline
/// forges a whole line of evidence; and the gate prompt, which is the one moment
/// the user is deciding something.  Cleaning happens on the way *out*, never on
/// the way in: the policy matches on the bytes the client actually sent.
pub fn printable(value: &str, limit: usize) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect();
    if cleaned.chars().count() <= limit {
        cleaned
    } else {
        let mut out: String = cleaned.chars().take(limit).collect();
        out.push_str("...");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pad4_rounds_up_to_four() {
        assert_eq!(pad4(0), 0);
        assert_eq!(pad4(1), 3);
        assert_eq!(pad4(2), 2);
        assert_eq!(pad4(3), 1);
        assert_eq!(pad4(4), 0);
        assert_eq!(pad4(5), 3);
    }

    #[test]
    fn wire_uses_negotiated_order() {
        let mut little = Wire::new(Endian::Little);
        little.push_u32(0x0102_0304);
        assert_eq!(little.as_slice(), &[0x04, 0x03, 0x02, 0x01]);

        let mut big = Wire::new(Endian::Big);
        big.push_u32(0x0102_0304);
        assert_eq!(big.as_slice(), &[0x01, 0x02, 0x03, 0x04]);
    }

    #[test]
    fn wire_pad4_appends_to_boundary() {
        let mut w = Wire::new(Endian::Little);
        w.push_u8(1);
        w.pad4();
        assert_eq!(w.len(), 4);
    }

    #[test]
    fn printable_strips_control_chars_and_limits_length() {
        assert_eq!(printable("hello\nworld", 64), "hello?world");
        assert_eq!(printable("abcdef", 3), "abc...");
    }

    #[test]
    fn endian_reads_match_writes() {
        let mut w = Wire::new(Endian::Big);
        w.push_u16(0x1234);
        w.push_i32(-2);
        assert_eq!(Endian::Big.u16(w.as_slice(), 0), Some(0x1234));
        assert_eq!(Endian::Big.i32(w.as_slice(), 2), Some(-2));
        // A read that runs past the end of a 6-byte buffer is None, not a panic.
        assert_eq!(Endian::Big.u32(w.as_slice(), 4), None);
    }
}
