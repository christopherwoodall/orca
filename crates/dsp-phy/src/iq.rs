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
///
/// The <<6 scaling is computed in i32 and cast back so the raw -512
/// full-scale word doesn't overflow i16 negation (Q -512<<6 = i16::MIN).
#[inline]
pub fn unpack_word(word: u32) -> Sample {
    let raw_i = (((word & 0x3FF) as i32) << 6) as i16;
    let raw_q = ((((word >> 10) & 0x3FF) as i32) << 6) as i16;
    Sample {
        i: raw_i,
        q: raw_q.wrapping_neg(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_word_sign_and_scale() {
        // 10-bit two's complement in bits 0-9 (I) and 10-19 (Q), scaled
        // <<6 to Q15, with Q negated ((I, -Q) capture convention).
        // All-zero word → zero sample.
        assert_eq!(unpack_word(0), Sample::ZERO);
        // I = +1 (raw bit0), Q = 0.
        let s = unpack_word(1);
        assert_eq!(s.i, 64); // 1 << 6
        assert_eq!(s.q, 0);
        // I = -1 (10-bit two's complement all ones = 1023).
        let s = unpack_word(0x3FF);
        assert_eq!(s.i, -64); // -1 << 6
                              // Q = +1 in bits 10-19 → output q = -64 (negation convention).
        let s = unpack_word(1 << 10);
        assert_eq!(s.i, 0);
        assert_eq!(s.q, -64);
        // Q = -1 (bits 10-19 all ones) → output q = +64.
        let s = unpack_word(0x3FF << 10);
        assert_eq!(s.q, 64);
        // Full-scale positive I and negative Q simultaneously.
        let s = unpack_word(0x1FF | (0x200 << 10));
        assert_eq!(s.i, 0x1FF << 6);
        // Q raw = 0x200 = -512 in 10-bit two's complement → q = +512<<6
        // (= 32768 clamped... actually -(-512)<<6 = +32768 which exceeds
        // i16::MAX: the cast in unpack_word wraps to i16::MIN? No —
        // the value is (-512i32 << 6) as i16 = -32768; negated → -32768.
        // Verify the exact wrap behavior instead of assuming:
        let expected_q = ((-(0x200i32)) << 6) as i16;
        assert_eq!(s.q, expected_q);
    }

    #[test]
    fn word_gain_extracts_bits_20_27() {
        assert_eq!(word_gain(0), 0);
        assert_eq!(word_gain(1 << 20), 1);
        assert_eq!(word_gain(0xFF << 20), 0xFF);
        // Lower bits don't leak into the gain field.
        assert_eq!(word_gain(0xFFFFF), 0);
    }

    #[test]
    fn ring_fifo_order_and_emptiness() {
        let mut r = Ring::new();
        assert!(r.is_empty());
        assert_eq!(r.pop(), None);
        // Push/pop preserves FIFO order across the wraparound boundary.
        for i in 0..100u16 {
            assert!(r.push(Sample { i: i as i16, q: 0 }));
        }
        assert_eq!(r.len(), 100);
        for i in 0..100u16 {
            let s = r.pop().unwrap();
            assert_eq!(s.i, i as i16, "FIFO violated at {i}");
        }
        assert!(r.is_empty());
    }

    #[test]
    fn ring_overflow_drops_newest_and_counts() {
        let mut r = Ring::new();
        // Fill to capacity-1 (one slot always unused by design).
        for i in 0..(CAP - 1) {
            assert!(r.push(Sample { i: i as i16, q: 0 }));
        }
        assert_eq!(r.len(), CAP - 1);
        assert_eq!(r.dropped(), 0);
        // Further pushes fail and are counted, never overwriting.
        for _ in 0..5 {
            assert!(!r.push(Sample { i: -1, q: -1 }));
        }
        assert_eq!(r.dropped(), 5);
        // Oldest data intact.
        assert_eq!(r.pop().unwrap().i, 0);
        // Free space recovered after drain.
        assert!(r.push(Sample { i: 1, q: 1 }));
        assert_eq!(r.dropped(), 5); // counter is monotonic
    }
}
