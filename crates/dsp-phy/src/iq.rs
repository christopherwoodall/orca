//! I/Q sample types, 10-bit dump-engine word unpack, and a heap-free SPSC
//! ring buffer for burst/continuous capture.
//!
//! Dump-engine word layout (ESP32-S3 facts, clean-room):
//! 32-bit word = 10-bit signed I (bits 0–9), 10-bit signed Q (bits 10–19),
//! gain index (bits 20–27). Samples are conventionally (I, −Q): negate Q
//! when unpacking so downstream mixing has standard rotation sense.

/// A complex sample in Q15-ish fixed point (i16 components).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sample {
    pub i: i16,
    pub q: i16,
}

impl Sample {
    pub const ZERO: Self = Self { i: 0, q: 0 };

    /// Approximate magnitude squared (i64 to avoid overflow in sums).
    pub fn power(self) -> i64 {
        (self.i as i32 * self.i as i32 + self.q as i32 * self.q as i32) as i64
    }
}

/// Unpack a raw dump-engine word into a Q15-scaled Sample.
///
/// 10-bit signed → shift left 6 to fill i16 (same scaling as the audited
/// reference: "ring I<<6"), with Q negated ((I, −Q) convention).
#[inline]
pub fn unpack_word(word: u32) -> Sample {
    let raw_i = ((word & 0x3FF) as i16) << 6;
    let raw_q = (((word >> 10) & 0x3FF) as i16) << 6;
    Sample {
        i: raw_i,
        q: -raw_q,
    }
}

/// Gain index recorded with a sample (bits 20–27).
#[inline]
pub fn word_gain(word: u32) -> u8 {
    ((word >> 20) & 0xFF) as u8
}

/// Fixed-capacity SPSC ring buffer for complex samples, heap-free.
///
/// Producer (capture ISR/core) calls [`Ring::push`]; consumer calls
/// [`Ring::pop`]. Overflow policy: drop newest and count (never block,
/// never panic — interrupt-path safe).
pub struct Ring {
    buf: [Sample; CAP],
    head: usize, // producer index
    tail: usize, // consumer index
    dropped: u32,
}

/// Ring capacity (samples). 4096 Q15 samples = 16 KiB.
pub const CAP: usize = 4096;

impl Ring {
    pub const fn new() -> Self {
        Self {
            buf: [Sample::ZERO; CAP],
            head: 0,
            tail: 0,
            dropped: 0,
        }
    }

    /// Producer side. Returns false (and counts a drop) when full.
    #[inline]
    pub fn push(&mut self, s: Sample) -> bool {
        let next = (self.head + 1) % CAP;
        if next == self.tail {
            self.dropped += 1;
            false
        } else {
            self.buf[self.head] = s;
            self.head = next;
            true
        }
    }

    /// Consumer side. None when empty.
    #[inline]
    pub fn pop(&mut self) -> Option<Sample> {
        if self.head == self.tail {
            None
        } else {
            let s = self.buf[self.tail];
            self.tail = (self.tail + 1) % CAP;
            Some(s)
        }
    }

    pub fn len(&self) -> usize {
        (self.head + CAP - self.tail) % CAP
    }

    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Number of samples the ring can still accept.
    pub fn free(&self) -> usize {
        CAP - 1 - self.len()
    }
}

impl Default for Ring {
    fn default() -> Self {
        Self::new()
    }
}
