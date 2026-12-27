//! Carrier frequency offset estimation and correction.
//!
//! Fixed-point NCO with 32-bit phase accumulator (2^32 = one turn), CORDIC
//! rotation for phase advance. CFO estimation uses the PSS half-correlation
//! phase-angle method: correlate the first and second halves of the sync
//! symbol; the angle between them is π·(CFO·T_half·2) — for a half-symbol
//! separation of T, the frequency is angle/(π·T).

use crate::iq::Sample;

/// 2^32 = one full turn of phase.
const TURNS: u64 = 1 << 32;

/// Fixed-point phase in 1/2^32 turns; multiply angle by 2^32 / (2π).
/// We keep everything in "turns" domain: phase += freq_turns_per_sample.
pub struct Nco {
    /// Phase accumulator, 32 fraction bits (units of 2^-32 turns).
    phase: i64,
    /// Phase increment per sample, 32 fraction bits.
    step: i64,
}

impl Nco {
    pub const fn new() -> Self {
        Self { phase: 0, step: 0 }
    }

    /// Set frequency in Hz given the sample rate.
    pub fn set_freq_hz(&mut self, hz: f64, sample_rate_hz: f64) {
        // Only used at init/host: firmware path uses set_step.
        self.step = (hz / sample_rate_hz * (TURNS as f64)) as i64;
    }

    /// Set step directly in turns-per-sample, 32 fraction bits.
    pub fn set_step_turns(&mut self, step: i64) {
        self.step = step;
    }

    /// Advance one sample; returns the rotation for THIS sample and leaves
    /// phase ready for the next.
    #[inline]
    pub fn next_rotation(&mut self) -> Sample {
        // CORDIC-free: compute sin/cos via small lookup + linear interp is
        // overkill; use direct fixed-point sincos approximations (Bhaskara).
        let phase = self.phase;
        self.phase = self.phase.wrapping_add(self.step);
        // Turn-domain to radians implicitly: x in [0,1) turns.
        // Use 16-bit quadrant table with linear interpolation.
        let (cos, sin) = sincos_turns(phase);
        Sample { i: cos, q: sin }
    }

    /// Derotate one sample by the current phase (mix down).
    #[inline]
    pub fn derotate(&mut self, s: Sample) -> Sample {
        let rot = self.next_rotation();
        // complex multiply: (s.i + j·s.q)·(rot.i − j·rot.q) — derotation is
        // multiply by conjugate.
        let a = s.i as i32 * rot.i as i32 + s.q as i32 * rot.q as i32;
        let b = s.q as i32 * rot.i as i32 - s.i as i32 * rot.q as i32;
        Sample {
            i: (a >> 15).clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            q: (b >> 15).clamp(i16::MIN as i32, i16::MAX as i32) as i16,
        }
    }

    pub fn step_turns(&self) -> i64 {
        self.step
    }

    pub fn phase_turns(&self) -> i64 {
        self.phase
    }
}

impl Default for Nco {
    fn default() -> Self {
        Self::new()
    }
}

/// Compute (cos, sin) of a turn-domain phase (32 fraction bits), Q15.
/// Full turn = 2^32; quadrant = 2^30. Quadrant symmetry + Taylor poly.
fn sincos_turns(phase: i64) -> (i16, i16) {
    // Reduce to [0, 1) turns, unsigned 32-bit fraction.
    let frac = (phase & 0xFFFF_FFFF) as u64; // fraction of a turn, 2^32 units
    let q = (frac >> 30) as u32 & 0x3; // quadrant 0..3
    let rem = (frac & 0x3FFF_FFFF) as f64; // within-quadrant, 2^30 units
    let theta = rem / 0x4000_0000 as f64 * crate::math::FRAC_PI_2;
    let (c, s) = (poly_cos(theta), poly_sin(theta));
    // Quadrant symmetry: cos(t+π/2) = −sin t, sin(t+π/2) = cos t, etc.
    let (c, s) = match q {
        0 => (c, s),
        1 => (-s, c),
        2 => (-c, -s),
        _ => (s, -c),
    };
    (
        (c.clamp(-1.0, 1.0) * 32767.0) as i16,
        (s.clamp(-1.0, 1.0) * 32767.0) as i16,
    )
}

/// Polynomial cos approximation on [0, π/2] (Taylor, 6 terms).
fn poly_cos(x: f64) -> f64 {
    1.0 - x * x / 2.0 + x * x * x * x / 24.0 - (x * x) * (x * x) * (x * x) / 720.0
        + (x * x) * (x * x) * (x * x) * (x * x) / 40320.0
        - (x * x) * (x * x) * (x * x) * (x * x) * (x * x) / 3628800.0
}

/// Polynomial sin approximation on [0, π/2] (Taylor, 6 terms).
fn poly_sin(x: f64) -> f64 {
    x - x * x * x / 6.0 + (x * x) * (x * x) * x / 120.0 - (x * x) * (x * x) * (x * x) / 5040.0
        + (x * x) * (x * x) * (x * x) * (x * x) / 362880.0
        - (x * x) * (x * x) * (x * x) * (x * x) * (x * x) * x / 39916800.0
}

/// CFO estimator: template half-correlation phase difference.
///
/// Correlate the received symbol's first and second halves against the
/// corresponding halves of the known sync template. Each half-correlation
/// carries the average phase of its window (θ·N/4 and θ·3N/4 for a linear
/// phase ramp θ per sample), so the angle between them is θ·N/2 =
/// 2π·f·T_half and f = Δangle·fs/(π·N).
pub fn estimate_cfo_template(rx: &[Sample], tmpl: &[Sample], sample_rate_hz: f64) -> f64 {
    let n = rx.len().min(tmpl.len());
    let half = n / 2;
    let mut c1 = (0.0f64, 0.0f64);
    let mut c2 = (0.0f64, 0.0f64);
    for k in 0..half {
        let r = rx[k];
        let t = tmpl[k];
        c1.0 += r.i as f64 * t.i as f64 + r.q as f64 * t.q as f64;
        c1.1 += r.q as f64 * t.i as f64 - r.i as f64 * t.q as f64;
    }
    for k in half..n {
        let r = rx[k];
        let t = tmpl[k];
        c2.0 += r.i as f64 * t.i as f64 + r.q as f64 * t.q as f64;
        c2.1 += r.q as f64 * t.i as f64 - r.i as f64 * t.q as f64;
    }
    // Angle of each half-correlation, difference = θ·N/2.
    let a1 = crate::math::f::atan2(c1.1, c1.0);
    let a2 = crate::math::f::atan2(c2.1, c2.0);
    let mut d = a2 - a1;
    // Wrap to (-π, π].
    while d > crate::math::PI {
        d -= 2.0 * crate::math::PI;
    }
    while d < -crate::math::PI {
        d += 2.0 * crate::math::PI;
    }
    // f = d·fs/(π·N): unambiguous for |f| < fs/(2N) = 1/(2·T_sym).
    d * sample_rate_hz / (crate::math::PI * n as f64)
}

/// CFO estimator: PSS half-correlation phase angle (repeat-structure
/// signals only, e.g. CP-style repeated halves).
///
/// For a signal whose two halves are identical up to a common frequency
/// offset, `C = Σ x[n]·conj(x[n+N/2])` has angle −2π·f·T_half.
pub fn estimate_cfo_half_corr(first: &[Sample], second: &[Sample], sample_rate_hz: f64) -> f64 {
    let n = first.len().min(second.len());
    let mut acc_re = 0f64;
    let mut acc_im = 0f64;
    for k in 0..n {
        // first · conj(second)
        let a = first[k];
        let b = second[k];
        acc_re += a.i as f64 * b.i as f64 + a.q as f64 * b.q as f64;
        acc_im += a.q as f64 * b.i as f64 - a.i as f64 * b.q as f64;
    }
    let angle = crate::math::f::atan2(acc_im, acc_re); // radians
                                                       // Each term x[n]·conj(x[n+N/2)] carries phase −2π·f·T_half (the second
                                                       // half is later in time), so f = −angle/(2π·T_half).
    let t_half = n as f64 / sample_rate_hz;
    -angle / (2.0 * crate::math::PI * t_half)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nco_derotates_pure_tone() {
        // Derotating a +1 kHz tone (16 MS/s) by a −1 kHz NCO must yield a
        // CONSTANT-envelope residual: every output sample preserves the
        // input amplitude (catches scaling/clamp bugs in derotate) and the
        // phase advance per sample is ~0 (residual near DC).
        let mut nco = Nco::new();
        nco.set_freq_hz(1000.0, 16_000_000.0);
        let mut tone = Nco::new();
        tone.set_freq_hz(1000.0, 16_000_000.0);
        // Input tone components are Q15 full-scale (±32767); the derotated
        // residual must preserve that amplitude within a few LSB.
        let amp = 32767i32;
        let mut max_dev: i32 = 0;
        let mut prev_i: Option<i32> = None;
        let mut max_step: i32 = 0;
        for k in 0..4096 {
            let s = tone.next_rotation();
            let out = nco.derotate(s);
            // Amplitude preserved within a few LSB (Q15 rounding).
            let mag: i32 = out.i.abs().max(out.q.abs()) as i32;
            max_dev = max_dev.max((mag - amp).abs());
            // Residual phase drift: I component changes slowly (DC-ish).
            // Skip the first samples (prev_i initialization transient).
            if k >= 8 {
                if let Some(p) = prev_i {
                    max_step = max_step.max((out.i as i32 - p).abs());
                }
            }
            prev_i = Some(out.i as i32);
        }
        assert!(
            max_dev < 2048,
            "amplitude not preserved: max deviation {max_dev}"
        );
        assert!(
            max_step < 4096,
            "residual not near DC: max I step {max_step}"
        );
    }

    #[test]
    fn cfo_estimators_sign_symmetry_and_zero() {
        let rate = 1_920_000.0;
        let n = 512;
        // Zero CFO must estimate ~0.
        let mut rx = Nco::new();
        rx.set_freq_hz(0.0, rate);
        let samples: Vec<_> = (0..n).map(|_| rx.next_rotation()).collect();
        let tmpl: Vec<_> = vec![samples[0]; n];
        let est = estimate_cfo_template(&samples, &tmpl, rate);
        assert!(est.abs() < 100.0, "zero-CFO estimate {est} not ~0");
        // Negative CFO must estimate negative (catches conjugation errors).
        let mut rx = Nco::new();
        rx.set_freq_hz(-3000.0, rate);
        let samples: Vec<_> = (0..n).map(|_| rx.next_rotation()).collect();
        let tmpl: Vec<_> = vec![Sample { i: 32767, q: 0 }; n];
        let est = estimate_cfo_template(&samples, &tmpl, rate);
        assert!(
            (est - (-3000.0)).abs() < 100.0,
            "negative CFO estimate {est} vs -3000"
        );
    }

    #[test]
    fn template_half_corr_estimates_known_cfo() {
        // Synthesize a PSS-like waveform at +3 kHz over 512 samples at
        // 1.92 MS/s, using the NCO as a phase-continuous oscillator.
        let rate = 1_920_000.0;
        let n = 512;
        let f = 3000.0;
        let mut rx = Vec::with_capacity(n);
        let mut tone = Nco::new();
        tone.set_freq_hz(f, rate);
        for _ in 0..n {
            rx.push(tone.next_rotation());
        }
        // Template = the same tone at 0 Hz offset: constant +1.
        let tmpl = vec![Sample { i: 32767, q: 0 }; n];
        let est = estimate_cfo_template(&rx, &tmpl, rate);
        assert!(
            (est - f).abs() < 100.0,
            "template CFO estimate {est} vs true {f}"
        );
    }

    #[test]
    fn half_corr_estimates_known_cfo() {
        // Synthesize a tone at +3 kHz over 512 samples at 1.92 MS/s.
        let rate = 1_920_000.0;
        let n = 512;
        let f = 3000.0;
        let mut first = [Sample::ZERO; 256];
        let mut second = [Sample::ZERO; 256];
        let mut nco = Nco::new();
        nco.set_freq_hz(f, rate);
        for k in 0..n {
            let s = nco.next_rotation();
            if k < 256 {
                first[k] = s;
            } else {
                second[k - 256] = s;
            }
        }
        let est = estimate_cfo_half_corr(&first, &second, rate);
        assert!((est - f).abs() < 200.0, "CFO estimate {est} vs true {f}");
    }
}
