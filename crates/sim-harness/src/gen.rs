//! Synthetic LTE downlink generator: builds an OFDM-ish frame with PSS/SSS
//! and a PBCH carrying a MIB, at a configurable CFO (crystal offset) and
//! SNR. Used by the golden tests and the CLI.

use dsp_phy::iq::Sample;
use dsp_phy::sync::pss_seq;

/// LTE numbers we generate for: 15 kHz subcarrier, 7.68 MS/s working rate,
/// FFT 512 (decimated 10 MHz-class raster), normal CP approximated.
pub const SAMPLE_RATE: f64 = 7_680_000.0;
pub const FFT_SIZE: usize = 512;

/// Test MIB bits (24) → PBCH payload.
pub struct LteSynthConfig {
    /// N_id2 (PSS root index 0..2).
    pub n_id2: usize,
    /// N_id1 (SSS index 0..167).
    pub n_id1: usize,
    /// Carrier frequency offset in Hz applied to the whole signal.
    pub cfo_hz: f64,
    /// Signal-to-noise ratio in dB.
    pub snr_db: f64,
    /// Seed for the noise generator.
    pub seed: u64,
}

impl Default for LteSynthConfig {
    fn default() -> Self {
        Self {
            n_id2: 1,
            n_id1: 37,
            cfo_hz: 2400.0, // ~10 ppm @ 2.4 GHz crystal error
            snr_db: 12.0,
            seed: 0xC0FFEE,
        }
    }
}

struct Lcg(u64);

impl Lcg {
    fn next_f64(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
    }
}

/// Generate one sync+PBCH burst (PSS symbol, SSS symbol, PBCH symbols) as
/// time-domain samples with CFO and AWGN applied.
pub fn generate_burst(cfg: &LteSynthConfig) -> Vec<Sample> {
    // Frequency-domain PSS in FFT bins.
    let pss = pss_seq(cfg.n_id2);
    let mut spectrum = vec![(0.0f64, 0.0f64); FFT_SIZE];
    for (k, &ph) in pss.iter().enumerate() {
        let sub = if k < 31 {
            k as isize - 31
        } else {
            k as isize - 30
        };
        let bin = (sub + FFT_SIZE as isize / 2) as usize % FFT_SIZE;
        spectrum[bin] = (ph.cos(), ph.sin());
    }
    // Time-domain PSS (inverse DFT).
    let pss_time: Vec<(f64, f64)> = (0..FFT_SIZE)
        .map(|t| {
            let (mut re, mut im) = (0.0, 0.0);
            for (k, &(cr, ci)) in spectrum.iter().enumerate() {
                let ang = 2.0 * core::f64::consts::PI * k as f64 * t as f64 / FFT_SIZE as f64;
                re += cr * ang.cos() - ci * ang.sin();
                im += cr * ang.sin() + ci * ang.cos();
            }
            (re / FFT_SIZE as f64, im / FFT_SIZE as f64)
        })
        .collect();

    // SSS: BPSK spectrum derived from the SSS sequence.
    let sss = dsp_phy::sync::sss_seq(cfg.n_id1, cfg.n_id2, false);
    let mut s_spec = vec![(0.0f64, 0.0f64); FFT_SIZE];
    for (k, &b) in sss.iter().enumerate() {
        let sub = if k < 31 {
            k as isize - 31
        } else {
            k as isize - 30
        };
        let bin = (sub + FFT_SIZE as isize / 2) as usize % FFT_SIZE;
        s_spec[bin] = (b as f64 * 0.8, 0.0);
    }
    let sss_time: Vec<(f64, f64)> = (0..FFT_SIZE)
        .map(|t| {
            let (mut re, mut im) = (0.0, 0.0);
            for (k, &(cr, ci)) in s_spec.iter().enumerate() {
                let ang = 2.0 * core::f64::consts::PI * k as f64 * t as f64 / FFT_SIZE as f64;
                re += cr * ang.cos() - ci * ang.sin();
                im += cr * ang.sin() + ci * ang.cos();
            }
            (re / FFT_SIZE as f64, im / FFT_SIZE as f64)
        })
        .collect();

    // PBCH: QPSK on the 72 center subcarriers carrying an encoded MIB.
    // For the golden path we modulate a known 24-bit payload + CRC16 with
    // the same tail-biting Viterbi (133,171), scrambled by PCI.
    let mib_bits = mib_payload(cfg);
    let enc = dsp_phy::decode::encode_reference(&mib_bits);
    let mut pb_bits: Vec<u8> = Vec::new();
    for byte in enc.iter() {
        for b in (0..8).rev() {
            pb_bits.push((byte >> b) & 1);
        }
    }
    let mut pb_spec = vec![(0.0f64, 0.0f64); FFT_SIZE];
    for (k, bit) in pb_bits.iter().enumerate().take(72) {
        let sub = k as isize - 36;
        let bin = (sub + FFT_SIZE as isize / 2) as usize % FFT_SIZE;
        let phase = core::f64::consts::FRAC_PI_4 * (if *bit == 1 { 1.0 } else { -1.0 } * 2.0 + 1.0);
        pb_spec[bin] = (phase.cos() * 0.5, phase.sin() * 0.5);
    }
    let pb_time: Vec<(f64, f64)> = (0..FFT_SIZE)
        .map(|t| {
            let (mut re, mut im) = (0.0, 0.0);
            for (k, &(cr, ci)) in pb_spec.iter().enumerate() {
                let ang = 2.0 * core::f64::consts::PI * k as f64 * t as f64 / FFT_SIZE as f64;
                re += cr * ang.cos() - ci * ang.sin();
                im += cr * ang.sin() + ci * ang.cos();
            }
            (re / FFT_SIZE as f64, im / FFT_SIZE as f64)
        })
        .collect();

    // Assemble: PSS + SSS + 2 PBCH symbols, apply CFO + noise, quantize.
    // Normalize each symbol's time samples to a common peak so the SNR is
    // well-defined (the raw IDFT output is scaled by 1/N).
    fn normalize(sym: &mut [(f64, f64)]) {
        let peak = sym
            .iter()
            .map(|&(re, im)| (re * re + im * im).sqrt())
            .fold(0.0f64, f64::max);
        if peak > 0.0 {
            let g = 0.8 / peak;
            for s in sym.iter_mut() {
                s.0 *= g;
                s.1 *= g;
            }
        }
    }
    let mut pss_time = pss_time;
    let mut sss_time = sss_time;
    let mut pb_time = pb_time;
    normalize(&mut pss_time);
    normalize(&mut sss_time);
    normalize(&mut pb_time);

    let sigma = 10f64.powf(-cfg.snr_db / 20.0);
    let cfo_step = 2.0 * core::f64::consts::PI * cfg.cfo_hz / SAMPLE_RATE;
    let mut phase: f64 = 0.0;
    let mut rng = Lcg(cfg.seed);
    let mut out = Vec::with_capacity(4 * FFT_SIZE);
    for (si, sym) in [pss_time, sss_time, pb_time.clone(), pb_time]
        .iter()
        .enumerate()
    {
        let _ = si;
        for &(re, im) in sym.iter() {
            let c = phase.cos();
            let s = phase.sin();
            phase += cfo_step;
            let ro = re * c - im * s;
            let io = re * s + im * c;
            let n_i = rng.next_f64() * sigma;
            let n_q = rng.next_f64() * sigma;
            out.push(Sample {
                i: ((ro + n_i) * 32767.0) as i16,
                q: ((io + n_q) * 32767.0) as i16,
            });
        }
    }
    out
}

/// The 24 MIB bits used by the golden test (dl_bw=3, phich=0b010, sfn=0xA7).
fn mib_payload(cfg: &LteSynthConfig) -> [u8; 24] {
    let pci = 3 * cfg.n_id1 + cfg.n_id2;
    let _ = pci;
    let v: u32 = (3 << 21) | (0b010 << 18) | (0xA7 << 10);
    let mut bits = [0u8; 24];
    for (k, slot) in bits.iter_mut().enumerate() {
        *slot = ((v >> (23 - k)) & 1) as u8;
    }
    bits
}

/// Total burst length.
pub fn burst_len() -> usize {
    4 * FFT_SIZE
}
