//! Tuning: LO control via the Espressif PHY library (libphy.a, linked via
//! the esp-phy crate). Band plan is hardcoded RX-only and clamped to the
//! measured S3 LO envelope (normal divider 2196–2806 MHz; 5/6 divider
//! 1842–2209 MHz).
//!
//! The tuning symbols (set_chanfreq, set_rf_freq_offset, stop_tx_tone) are
//! NOT exported by the bindgen module (internal libphy functions) — we
//! declare them ourselves; the linker resolves them from libphy.a.

#![allow(dead_code)]

/// Measured S3 LO lock envelopes (facts from audits).
pub const LO_NORMAL_MIN_MHZ: u32 = 2196;
pub const LO_NORMAL_MAX_MHZ: u32 = 2806;
pub const LO_ALT_MIN_MHZ: u32 = 1842;
pub const LO_ALT_MAX_MHZ: u32 = 2209;

// PHY library FFI (linked from libphy.a via the esp-phy crate).
extern "C" {
    fn set_chanfreq(mhz: i32, bandwidth: i32);
    fn set_rf_freq_offset(a: i32, mhz: i32, khz: i32);
    fn stop_tx_tone(a: i32);
}

/// esp-phy's bindgen exports we need for direct init.
use esp_phy as _;

/// Which LO divider to use for a target frequency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoDivider {
    /// Normal (2196–2806 MHz).
    Normal,
    /// 5/6 alternate divider (1842–2209 MHz requested → 2210–2651 PLL).
    Alt56,
}

/// A band-plan entry: LTE/NR band with its downlink range and name.
pub struct BandPlan {
    pub band: u8,
    pub name: &'static str,
    pub dl_low_mhz: u32,
    pub dl_high_mhz: u32,
}

/// Bands reachable on the bare ESP32-S3 (RX only).
pub const BANDS: [BandPlan; 4] = [
    BandPlan { band: 2, name: "B2 PCS", dl_low_mhz: 1930, dl_high_mhz: 1990 },
    BandPlan { band: 40, name: "B40", dl_low_mhz: 2350, dl_high_mhz: 2360 },
    BandPlan { band: 41, name: "B41", dl_low_mhz: 2496, dl_high_mhz: 2690 },
    BandPlan { band: 7, name: "B7", dl_low_mhz: 2620, dl_high_mhz: 2690 },
];

/// Resolve target MHz into (divider, mode) or None if unreachable
/// (refuses rather than mistuning — RX-only discipline).
pub fn resolve(target_mhz: u32) -> Option<LoDivider> {
    if (LO_NORMAL_MIN_MHZ..=LO_NORMAL_MAX_MHZ).contains(&target_mhz) {
        Some(LoDivider::Normal)
    } else if (LO_ALT_MIN_MHZ..=LO_ALT_MAX_MHZ).contains(&target_mhz) {
        Some(LoDivider::Alt56)
    } else {
        None
    }
}

/// Tuning result for telemetry.
pub enum TuneResult {
    Ok { mhz: u32, divider: LoDivider },
    OutOfRange { requested: u32 },
}

/// Tune the LO. MUST be called after PHY init. Returns the programmed state.
///
/// # Safety
/// PHY library functions are not thread-safe; call from one core only.
pub unsafe fn tune(target_mhz: u32) -> TuneResult {
    let Some(divider) = resolve(target_mhz) else {
        return TuneResult::OutOfRange { requested: target_mhz };
    };
    // 1. Calibrate on a known Wi-Fi channel first (always channel 1).
    set_chanfreq(2412, 0);
    // 2. Program the target frequency (MHz grid).
    set_rf_freq_offset(0, target_mhz as i32, 0);
    // 3. Ensure no TX tone is running (RX-only discipline).
    stop_tx_tone(1);
    TuneResult::Ok { mhz: target_mhz, divider }
}
