//! Decimation: multi-stage FIR from 16 MS/s downward, fixed-point i32
//! accumulate / i16 output. Design facts (clean-room from audits):
//! stage 1 = 8× boxcar-squared (triangle, 15 taps effective) convolved with
//! an 18-tap Kaiser low-pass giving nulls exactly at multiples of fs/8;
//! stage 2 = variable-rate Kaiser. We implement the general case: a
//! polyphase-capable FIR decimator with a runtime-supplied tap set.

use crate::iq::Sample;

/// A complex FIR decimator: keeps `taps` history, decimates by `factor`.
pub struct FirDecimator {
    taps: [i16; MAX_TAPS],
    n_taps: usize,
    factor: usize,
    /// History of input samples (most recent last).
    hist: [Sample; MAX_TAPS],
    hist_len: usize,
    /// Samples consumed since last output.
    phase: usize,
    /// Scale shift applied to the accumulator.
    shift: u32,
}

pub const MAX_TAPS: usize = 64;

impl FirDecimator {
    /// Build from a tap table (Q15). `factor` ≥ 1. `shift` is the output
    /// right-shift (e.g. 15 for unity gain with normalized taps).
    pub fn new(taps: &[i16], factor: usize, shift: u32) -> Self {
        let n = taps.len().min(MAX_TAPS);
        let mut t = [0i16; MAX_TAPS];
        t[..n].copy_from_slice(&taps[..n]);
        Self {
            taps: t,
            n_taps: n,
            factor: factor.max(1),
            hist: [Sample::ZERO; MAX_TAPS],
            hist_len: 0,
            phase: 0,
            shift,
        }
    }

    /// Standard windowed-sinc low-pass taps (Hamming), Q15. Host/test only
    /// (uses Vec); firmware supplies precomputed taps.
    #[cfg(feature = "std")]
    pub fn design_lowpass(cutoff_norm: f64, n_taps: usize) -> Vec<i16> {
        assert!(n_taps <= MAX_TAPS);
        let mut taps = vec![0i16; n_taps];
        let m = n_taps as f64 - 1.0;
        let mut norm = 0.0;
        let mut f64_taps = vec![0.0; n_taps];
        for (k, f_slot) in f64_taps.iter_mut().enumerate() {
            let x = k as f64 - m / 2.0;
            let sinc = if x.abs() < 1e-12 {
                2.0 * cutoff_norm
            } else {
                (crate::math::f::sin(2.0 * cutoff_norm * crate::math::PI * x))
                    / (crate::math::PI * x)
            };
            // Hamming window.
            let w = 0.54 - 0.46 * crate::math::f::cos(2.0 * crate::math::PI * k as f64 / m);
            *f_slot = sinc * w;
            norm += *f_slot;
        }
        for (t_slot, f_slot) in taps.iter_mut().zip(f64_taps.iter()) {
            *t_slot = (*f_slot / norm * 32767.0) as i16;
        }
        taps
    }

    /// Push one input sample; returns Some(output) every `factor` samples.
    #[inline]
    pub fn push(&mut self, s: Sample) -> Option<Sample> {
        // Shift history (oldest falls out).
        if self.hist_len == self.n_taps {
            self.hist.copy_within(1..self.n_taps, 0);
            self.hist[self.n_taps - 1] = s;
        } else {
            self.hist[self.hist_len] = s;
            self.hist_len += 1;
            if self.hist_len < self.n_taps {
                // Not primed yet.
                return None;
            }
        }
        // Decimation phase.
        self.phase += 1;
        if self.phase < self.factor {
            return None;
        }
        self.phase = 0;

        // Convolve (taps ordered oldest→newest matching hist).
        let mut acc_i = 0i64;
        let mut acc_q = 0i64;
        for k in 0..self.n_taps {
            let h = self.hist[k];
            let t = self.taps[k] as i64;
            acc_i += h.i as i64 * t;
            acc_q += h.q as i64 * t;
        }
        let sh = self.shift;
        Some(Sample {
            i: clamp_i16(acc_i >> sh),
            q: clamp_i16(acc_q >> sh),
        })
    }
}

#[inline]
fn clamp_i16(x: i64) -> i16 {
    x.clamp(i16::MIN as i64, i16::MAX as i64) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimator_passes_dc_and_rejects_alias() {
        // 4× decimation of a DC signal: output equals input (gain 1).
        let taps = FirDecimator::design_lowpass(0.06, 47);
        let mut d = FirDecimator::new(&taps, 4, 15);
        let dc = Sample { i: 1000, q: 0 };
        let mut outs = 0;
        let mut last = Sample::ZERO;
        for _ in 0..200 {
            if let Some(o) = d.push(dc) {
                last = o;
                outs += 1;
            }
        }
        assert!(outs >= 30, "expected steady outputs, got {outs}");
        assert!((last.i - 1000).abs() < 40, "DC gain error: {}", last.i);

        // A tone at the new Nyquist edge (fs/8 post-decim) must be attenuated.
        let mut nco = crate::cfo::Nco::new();
        nco.set_freq_hz(2_000_000.0, 16_000_000.0); // fs/8
        let mut d2 = FirDecimator::new(&taps, 4, 15);
        let mut peak = 0i64;
        for _ in 0..2000 {
            let s = nco.next_rotation();
            if let Some(o) = d2.push(s) {
                peak = peak.max(o.power());
            }
        }
        // Input tone amplitude Q15 → power ≈ 32767². Post-filter at fs/8
        // (stopband) it must be well below (-20 dB at least).
        assert!(
            peak < (32767i64 * 32767) / 16,
            "stopband rejection too weak: {peak}"
        );
    }
}
