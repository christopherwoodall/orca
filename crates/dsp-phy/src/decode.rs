//! PBCH/MIB and SIB1 decoding to cell metadata (LTE, TS 36.212/36.331).
//!
//! Scope for the OTA tier: MIB (bandwidth, PHICH, system frame number) via
//! the PBCH convolutional tail-biting code + Viterbi, then SIB1 scheduling
//! handoff to the host/sim layer for full ASN.1. The firmware extracts the
//! broadcast identity (PCI from sync, ARFCN from tune) and RSRP/SNR
//! telemetry; full SIB1 ASN.1 UPER decode lives in sim-harness (host) or a
//! later firmware tier.

use crate::iq::Sample;

/// LTE MIB payload: 24 bits — dl-Bandwidth (3), phich-Config (3), sfnp (8),
/// spare (10). Decoded from the PBCH scrambler output after Viterbi.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mib {
    /// Downlink bandwidth in resource blocks code (0=6RB … 5=100RB).
    pub dl_bandwidth: u8,
    /// System frame number (8 MSBs).
    pub sfn: u8,
    /// PHICH duration bit + resource multiplier (as transmitted).
    pub phich: u8,
}

/// Decode a 40-bit PBCH code block (24 payload + 16 CRC bits already
/// checked by caller) into a MIB. Input: 40 soft/hard bits, MSB first.
pub fn decode_mib(bits: &[u8]) -> Option<Mib> {
    if bits.len() < 24 {
        return None;
    }
    let mut v = 0u32;
    for &b in bits.iter().take(24) {
        v = (v << 1) | (b & 1) as u32;
    }
    let dl_bw = ((v >> 21) & 0x7) as u8;
    let phich = ((v >> 18) & 0x7) as u8;
    let sfn = ((v >> 10) & 0xFF) as u8;
    Some(Mib {
        dl_bandwidth: dl_bw,
        sfn,
        phich,
    })
}

/// Tail-biting Viterbi (K=7, polynomials 133,171 octal) for PBCH (and can
/// be reused for other convolutional segments). Soft inputs ±127.
pub struct Viterbi133_171 {
    /// 64 states × 2 paths history — bounded, static.
    metrics: [i32; 64],
    history: [[u8; 64]; HISTORY_MAX],
    depth: usize,
}

/// Maximum decodable block (history storage bound).
pub const HISTORY_MAX: usize = 96;

const G1: u32 = 0o133; // 1011011
const G2: u32 = 0o171; // 1111001

#[inline]
fn parity(mut x: u32) -> i32 {
    x ^= x >> 16;
    x ^= x >> 8;
    x ^= x >> 4;
    x ^= x >> 2;
    x ^= x >> 1;
    (x & 1) as i32
}

#[inline]
fn conv_output(prev_state: u32, bit: u32) -> (i32, i32) {
    // Register: 7 bits, newest input at bit 0. prev_state holds the 6
    // older bits (newest of them at bit 0); the new bit enters at bit 0
    // and everything shifts toward older.
    let reg = (prev_state << 1) | (bit & 1);
    let o1 = parity(reg & G1);
    let o2 = parity(reg & G2);
    (o1, o2)
}

impl Viterbi133_171 {
    pub fn new() -> Self {
        Self {
            metrics: [0; 64],
            history: [[0; 64]; 96],
            depth: 0,
        }
    }

    /// Decode soft bits (pairs per info bit: y1,y2) into hard bits, writing
    /// into the caller's buffer (no allocation). Returns the bit count.
    /// Tail-biting: run add-compare-select twice around the block.
    pub fn decode_into(&mut self, soft: &[(i8, i8)], out: &mut [u8]) -> usize {
        let n = soft.len().min(HISTORY_MAX);
        for _round in 0..2 {
            self.metrics = [0; 64];
            self.depth = 0;
            for &(y1, y2) in soft.iter().take(n) {
                let mut new_metrics = [i32::MIN; 64];
                for s in 0..64u32 {
                    // Entering state s: the input bit is s & 1; the two
                    // predecessors differ in the shifted-out top bit.
                    let b = s & 1;
                    let base_prev = s >> 1;
                    for prev in [base_prev, base_prev | 0x20] {
                        let (o1, o2) = conv_output(prev, b);
                        let bm = (o1 * 2 - 1) * y1 as i32 + (o2 * 2 - 1) * y2 as i32;
                        let cand = self.metrics[prev as usize].saturating_add(bm);
                        if cand > new_metrics[s as usize] {
                            new_metrics[s as usize] = cand;
                            // Record WHICH predecessor survived (its top bit).
                            self.history[self.depth][s as usize] = ((prev >> 5) & 1) as u8;
                        }
                    }
                }
                self.metrics = new_metrics;
                self.depth += 1;
            }
        }
        // Traceback from the best end state (tail-biting approximation).
        let mut state = 0usize;
        let mut best = i32::MIN;
        for (s, &m) in self.metrics.iter().enumerate() {
            if m > best {
                best = m;
                state = s;
            }
        }
        let n_out = self.depth.min(out.len());
        for slot in out.iter_mut().take(n_out) {
            *slot = 0;
        }
        for t in (0..n_out).rev() {
            // The input bit that produced the transition INTO `state` is
            // state & 1 (it shifted in as the newest bit).
            out[t] = (state & 1) as u8;
            // Walk to the surviving predecessor.
            let top = self.history[t][state] as usize;
            state = (state >> 1) | (top << 5);
        }
        n_out
    }
}

impl Default for Viterbi133_171 {
    fn default() -> Self {
        Self::new()
    }
}

/// RSRP proxy: average reference-signal power over decoded sync symbols.
pub fn rsrp_proxy(samples: &[Sample]) -> u32 {
    if samples.is_empty() {
        return 0;
    }
    let total: i64 = samples.iter().map(|s| s.power()).sum();
    (total / samples.len() as i64).max(0) as u32
}

/// Reference tail-biting convolutional encoder (133/171) — used by the
/// sim-harness to build test signals (firmware only ever decodes).
#[cfg(feature = "std")]
pub fn encode_reference(bits: &[u8]) -> Vec<u8> {
    let n = bits.len();
    // Tail-biting init: register preloaded with the last 6 input bits.
    let mut reg = 0u32;
    for k in (n.saturating_sub(6))..n {
        reg = (reg << 1) | (bits[k % n] & 1) as u32;
    }
    let mut out = Vec::with_capacity(n.div_ceil(8));
    let mut cur = 0u8;
    let mut nb = 0;
    for &b in bits.iter() {
        reg = ((reg << 1) | (b & 1) as u32) & 0x7F;
        // conv_output(prev_state=reg>>1, bit=b)
        let r = reg;
        let o1 = parity(r & G1);
        let o2 = parity(r & G2);
        // Output pair packed: y1 y1 y2 y2 ... no — two code bits per input.
        cur = (cur << 1) | o1 as u8;
        nb += 1;
        if nb == 8 {
            out.push(cur);
            cur = 0;
            nb = 0;
        }
        cur = (cur << 1) | o2 as u8;
        nb += 1;
        if nb == 8 {
            out.push(cur);
            cur = 0;
            nb = 0;
        }
    }
    if nb > 0 {
        cur <<= 8 - nb;
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(msg_bits: &[u8]) -> Vec<(i8, i8)> {
        // Tail-biting convolutional encoder.
        let n = msg_bits.len();
        let mut reg = 0u32;
        // Initialize register with last bits (tail biting).
        for k in (n.saturating_sub(6))..n {
            reg = (reg << 1) | msg_bits[k % n] as u32;
        }
        let mut out = Vec::with_capacity(n);
        for &b in msg_bits.iter() {
            reg = ((reg << 1) | b as u32) & 0x7F;
            let (o1, o2) = conv_output(reg >> 1, b as u32);
            let s1 = ((o1 * 2 - 1) * 127) as i8;
            let s2 = ((o2 * 2 - 1) * 127) as i8;
            out.push((s1, s2));
        }
        out
    }

    #[test]
    fn viterbi_round_trip() {
        // 40 PBCH bits: decode the CLEAN encoded block with ZERO errors
        // (any traceback bug garbles bits even without noise), then the
        // mild-noise case must still be error-free (K=7 Viterbi corrects
        // 2 soft flips in 80 code bits with huge margin).
        let msg: Vec<u8> = (0..40u32).map(|k| (((k * 7 + 3) >> 2) & 1) as u8).collect();
        let soft = encode(&msg);
        // Clean decode.
        let mut v = Viterbi133_171::new();
        let mut dec = [0u8; 64];
        let n_bits = v.decode_into(&soft, &mut dec);
        assert_eq!(n_bits, 40);
        let errors = dec[..n_bits]
            .iter()
            .zip(msg.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            errors, 0,
            "clean decode must be bit-exact, got {errors} errors"
        );
        // Mild noise: still zero errors.
        let mut noisy = soft.clone();
        noisy[3].0 /= 3;
        noisy[17].1 = -noisy[17].1 / 2;
        let mut v = Viterbi133_171::new();
        let mut dec = [0u8; 64];
        let n_bits = v.decode_into(&noisy, &mut dec);
        let errors = dec[..n_bits]
            .iter()
            .zip(msg.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(errors, 0, "K=7 must correct 2 soft flips, got {errors}");
        // Symmetry: all-zeros and alternating patterns (state-machine
        // symmetry bugs show up on degenerate inputs).
        for name in ["zeros", "alternating", "ones"] {
            let msg: Vec<u8> = (0..40)
                .map(|k| match name {
                    "zeros" => 0,
                    "alternating" => (k % 2) as u8,
                    _ => 1,
                })
                .collect();
            let soft = encode(&msg);
            let mut v = Viterbi133_171::new();
            let mut dec = [0u8; 64];
            let n = v.decode_into(&soft, &mut dec);
            let errors = dec[..n]
                .iter()
                .zip(msg.iter())
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(errors, 0, "{name} pattern: {errors} errors");
        }
    }

    #[cfg(feature = "std")]
    #[test]
    fn viterbi_matches_reference_encoder() {
        // Cross-check the local test encoder against the public
        // encode_reference (sim-harness uses it to build PBCH payloads):
        // both must produce identical soft pairs for the same message.
        let msg: Vec<u8> = (0..40u32).map(|k| ((k * 5 + 1) & 1) as u8).collect();
        let local = encode(&msg);
        // decode_into consumes soft pairs; encode_reference packs the same
        // code bits 2-per-input into bytes MSB-first. Unpack and compare.
        let packed = super::encode_reference(&msg);
        let mut ref_soft = Vec::with_capacity(msg.len());
        for byte in packed {
            for bit_idx in 0..4 {
                let y1 = (byte >> (7 - bit_idx * 2)) & 1;
                let y2 = (byte >> (6 - bit_idx * 2)) & 1;
                ref_soft.push(((y1 as i8 * 2 - 1) * 127, (y2 as i8 * 2 - 1) * 127));
            }
        }
        assert_eq!(local.len(), ref_soft.len());
        for (l, r) in local.iter().zip(ref_soft.iter()) {
            assert_eq!(l.0.signum(), r.0.signum(), "y1 sign mismatch");
            assert_eq!(l.1.signum(), r.1.signum(), "y2 sign mismatch");
        }
        // And the reference-encoded block decodes cleanly.
        let mut v = Viterbi133_171::new();
        let mut dec = [0u8; 64];
        let n = v.decode_into(&ref_soft, &mut dec);
        assert_eq!(n, 40);
        assert!(dec[..n].iter().zip(msg.iter()).all(|(a, b)| a == b));
    }

    #[test]
    fn mib_decode() {
        // dl_bw=3 (25 RB), phich=010, sfn=0xA7.
        let mut bits = [0u8; 24];
        let v: u32 = (3 << 21) | (0b010 << 18) | (0xA7 << 10);
        for (k, slot) in bits.iter_mut().enumerate() {
            *slot = ((v >> (23 - k)) & 1) as u8;
        }
        let mib = decode_mib(&bits).unwrap();
        assert_eq!(mib.dl_bandwidth, 3);
        assert_eq!(mib.phich, 0b010);
        assert_eq!(mib.sfn, 0xA7);
    }
}

#[cfg(test)]
mod error_path_tests {
    use super::*;

    /// The only error branch in decode_mib: short input must return None.
    #[test]
    fn decode_mib_short_input_rejected() {
        assert!(decode_mib(&[0u8; 23]).is_none());
        assert!(decode_mib(&[]).is_none());
        assert!(decode_mib(&[0u8; 24]).is_some());
    }

    /// decode_into must clamp to HISTORY_MAX outputs without panicking,
    /// and truncate safely when the caller's buffer is smaller than the
    /// block depth.
    #[test]
    fn decode_into_bounds_safety() {
        // Soft block larger than HISTORY_MAX: exactly 96 outputs.
        let soft: Vec<(i8, i8)> = (0..200)
            .map(|k| {
                (
                    ((k % 2 == 0) as i32 * 254 - 127) as i8,
                    (((k / 2) % 2 == 0) as i32 * 254 - 127) as i8,
                )
            })
            .collect();
        let mut v = Viterbi133_171::new();
        let mut out = [0u8; 128];
        let n = v.decode_into(&soft, &mut out);
        assert_eq!(n, HISTORY_MAX);
        // Caller buffer smaller than depth: must not panic, returns len.
        let mut small = [0u8; 10];
        let soft: Vec<(i8, i8)> = (0..40)
            .map(|k| {
                (
                    ((k % 2) as i32 * 254 - 127) as i8,
                    ((k % 3 == 0) as i32 * 254 - 127) as i8,
                )
            })
            .collect();
        let n = v.decode_into(&soft, &mut small);
        assert_eq!(n, small.len());
    }
}
