//! One record line, built without `core::fmt` per field (the image budget) and written with one
//! `log!` call per flush. A line longer than the buffer is flushed early; the owner may also
//! flush mid-line to call `service()` between UART writes.
use crate::rp1;
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};
use rp1_hal::log;

/// Flushes whose UART write failed (proc1 is the only writer).
static WRITE_ERRORS: AtomicU32 = AtomicU32::new(0);

/// Record bytes this core failed to write or dropped, for `RWIN_END`.
pub fn errors() -> u32 {
    WRITE_ERRORS
        .load(Relaxed)
        .wrapping_add(rp1_hal::logging::dropped())
}

pub struct Out {
    buf: [u8; 128],
    n: usize,
}

impl Out {
    /// `RWIN_<kind> row=<row>`.
    #[inline(never)]
    pub fn row(kind: &str, row: u32) -> Self {
        let mut out = Self::new(kind);
        out.u(" row=", u64::from(row));
        out
    }

    #[inline(never)]
    pub fn new(text: &str) -> Self {
        let mut out = Self {
            buf: [0; 128],
            n: 0,
        };
        out.raw(text);
        out
    }

    #[inline(never)]
    pub fn raw(&mut self, text: &str) {
        for &b in text.as_bytes() {
            if self.n == self.buf.len() {
                self.flush();
            }
            self.buf[self.n] = b;
            self.n += 1;
        }
    }

    /// `<key><value>`, `key` including its leading space and `=`.
    #[inline(never)]
    pub fn s(&mut self, key: &str, value: &str) {
        self.raw(key);
        self.raw(value);
    }

    #[inline(never)]
    pub fn u(&mut self, key: &str, mut value: u64) {
        self.raw(key);
        let mut digits = [0u8; 20];
        let mut i = digits.len();
        loop {
            i -= 1;
            digits[i] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        // SAFETY: ASCII digits.
        self.raw(unsafe { core::str::from_utf8_unchecked(&digits[i..]) });
    }

    #[inline(never)]
    pub fn b(&mut self, key: &str, value: bool) {
        self.s(key, if value { "1" } else { "0" });
    }

    /// `digits` lowercase hex digits of `value`.
    #[inline(never)]
    pub fn hex(&mut self, value: u32, digits: u32) {
        let mut text = [0u8; 8];
        for i in 0..digits {
            let nibble = (value >> (4 * (digits - 1 - i))) & 0xf;
            text[i as usize] = b"0123456789abcdef"[nibble as usize];
        }
        // SAFETY: ASCII hex digits.
        self.raw(unsafe { core::str::from_utf8_unchecked(&text[..digits as usize]) });
    }

    #[inline(never)]
    pub fn flush(&mut self) {
        // SAFETY: only ASCII is pushed.
        let text = unsafe { core::str::from_utf8_unchecked(&self.buf[..self.n]) };
        if log!("{}", text).is_err() {
            // Load and store only: proc1 is the sole writer.
            WRITE_ERRORS.store(WRITE_ERRORS.load(Relaxed).wrapping_add(1), Relaxed);
        }
        self.n = 0;
    }

    #[inline(never)]
    pub fn end(mut self) {
        self.raw("\n");
        self.flush();
    }
}
